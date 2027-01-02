#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Two Directors sharing one PostgreSQL database are one control plane: what
//! either decides, the other knows at once.
//!
//! These tests need a real PostgreSQL server and are ignored by default.
//! Run them with `FAST_RELAY_TEST_POSTGRES_URL=postgres://... cargo test -- --ignored`.

mod support;

use std::sync::atomic::{AtomicU64, Ordering};

use relay_proto::{
    AssignRequest, AssignResponse, RevokeRequest, TokenRevokeRequest, TokenScope, close_codes,
};
use support::*;

const POSTGRES_URL_VAR: &str = "FAST_RELAY_TEST_POSTGRES_URL";
static DATABASE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Creates a private database on the test server and returns its URL.
async fn fresh_database() -> String {
    use sqlx::Connection as _;
    let admin = std::env::var(POSTGRES_URL_VAR).unwrap_or_else(|_| {
        panic!("{POSTGRES_URL_VAR} must point at a PostgreSQL server for the ignored tests")
    });
    let name = format!(
        "fr_core_{}_{}_{}",
        std::process::id(),
        relay_proto::now_unix_ms(),
        DATABASE_SEQ.fetch_add(1, Ordering::SeqCst)
    );
    let mut connection = sqlx::PgConnection::connect(&admin)
        .await
        .expect("connect to the test server");
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut connection)
        .await
        .expect("create the test database");
    connection.close().await.unwrap();
    let (base, _) = admin
        .rsplit_once('/')
        .expect("the admin url names a database");
    format!("{base}/{name}")
}

/// Two Directors on one database, and one Cell reporting to each.
struct Plane {
    a: relay_core::RunningServer,
    b: relay_core::RunningServer,
    cell_a: relay_core::RunningServer,
    cell_b: relay_core::RunningServer,
}

async fn plane(fixture: &Fixture) -> Plane {
    let database_url = fresh_database().await;
    let director = |name: &str| {
        let mut config = fixture.director();
        config.data_dir = fixture.dir.path().join(name);
        config.database_url = Some(database_url.clone());
        config
    };
    let a = start(director("director-a")).await;
    let b = start(director("director-b")).await;
    let cell_a = start(fixture.cell("cell-a", &a.http_url)).await;
    let cell_b = start(fixture.cell("cell-b", &b.http_url)).await;
    // Each Director lists both Cells, including the one that never spoke to it.
    for director in [&a, &b] {
        wait_cells(&director.http_url, &["cell-a", "cell-b"]).await;
    }
    Plane {
        a,
        b,
        cell_a,
        cell_b,
    }
}

async fn assign(http_url: &str, token: &str, endpoint: &str) -> reqwest::Response {
    http()
        .post(format!("{http_url}/v1/assign"))
        .bearer_auth(token)
        .json(&AssignRequest {
            endpoint_id: endpoint.to_owned(),
            reconnect: true,
        })
        .send()
        .await
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn a_host_placed_by_one_director_is_resolved_by_the_other() {
    let fixture = Fixture::new();
    let plane = plane(&fixture).await;
    let (host, pin) = expose_assigned(&fixture, &plane.a.http_url, ENDPOINT).await;
    let _echo = echo(host);

    // The dialer only ever talks to the other Director.
    let mut stream = dial(&dialer(&fixture, &plane.b.http_url, ENDPOINT, pin)).await;
    assert_eq!(
        round_trip(&mut stream, b"across directors").await,
        b"across directors"
    );
    let (from_a, from_b) = (
        status(&plane.a.http_url).await,
        status(&plane.b.http_url).await,
    );
    assert_eq!(from_a.routes, from_b.routes);
    assert_eq!(from_a.routes.len(), 1);
    assert_eq!(from_b.active_leases, 1);
    for director in [&plane.a, &plane.b] {
        let ready = http()
            .get(format!("{}/readyz", director.http_url))
            .send()
            .await
            .unwrap();
        assert!(ready.status().is_success());
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn both_directors_asked_at_once_place_a_host_once() {
    let fixture = Fixture::new();
    let plane = plane(&fixture).await;
    let token = fixture.host_token(ENDPOINT);
    let mut asks = Vec::new();
    for index in 0..24 {
        let url = if index % 2 == 0 {
            plane.a.http_url.clone()
        } else {
            plane.b.http_url.clone()
        };
        let token = token.clone();
        asks.push(tokio::spawn(async move {
            let response = assign(&url, &token, ENDPOINT).await;
            assert!(
                response.status().is_success(),
                "assign answered {}",
                response.status()
            );
            response.json::<AssignResponse>().await.unwrap()
        }));
    }
    let mut placements = Vec::new();
    for ask in asks {
        let placement = ask.await.unwrap();
        placements.push((placement.cell_id, placement.route_epoch));
    }
    placements.dedup();
    assert_eq!(
        placements.len(),
        1,
        "the Directors disagreed: {placements:?}"
    );
    assert_eq!(status(&plane.a.http_url).await.routes.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn a_revocation_made_at_one_director_ends_a_splice_on_a_cell_of_the_other() {
    let fixture = Fixture::new();
    let plane = plane(&fixture).await;
    // The host sits on the Cell that reports to Director A.
    let (mut host, _, _) = RawHost::seat(
        &plane.cell_a.ws_url,
        ENDPOINT,
        &fixture.host_token(ENDPOINT),
    )
    .await;
    let lease = lease(&fixture, &plane.b.http_url, ENDPOINT).await;
    assert_eq!(lease.cell_id, "cell-a");
    let mut dialer = dial_raw(&lease, "sp-revoked").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut host_side = join_splice(&plane.cell_a.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();

    // The operator talks to Director B.
    let request = RevokeRequest {
        endpoint_id: Some(ENDPOINT.into()),
        lease_id: None,
        reason: "test".into(),
    };
    let answer: relay_proto::RevokeResponse =
        admin_post(&plane.b.http_url, "/v1/admin/revoke", &request)
            .await
            .json()
            .await
            .unwrap();
    assert!(
        answer.revoked && answer.unconfirmed_cells.is_empty(),
        "{answer:?}"
    );
    assert!(answer.kicked_splices <= 1, "{answer:?}");
    assert_eq!(splice_close(&mut dialer).await.0, close_codes::REVOKED);
    assert_eq!(splice_close(&mut host_side).await.0, close_codes::REVOKED);
    // Director A refuses the revoked lease too: the Cell asks A, B recorded it.
    assert_eq!(
        upgrade_refusal(dial_raw(&lease, "sp-again").await.unwrap_err()),
        (401, "lease_revoked".to_owned())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn a_credential_revoked_at_one_director_is_refused_by_the_other_and_by_every_cell() {
    let fixture = Fixture::new();
    let plane = plane(&fixture).await;
    let (token, claims) = fixture
        .authority
        .issue(
            TokenScope::HostBase {
                endpoint: ENDPOINT.into(),
            },
            "host-subject",
            3_600,
        )
        .unwrap();
    assert!(
        assign(&plane.b.http_url, &token, ENDPOINT)
            .await
            .status()
            .is_success()
    );

    let revoke = TokenRevokeRequest {
        jti: claims.jti,
        expires_at_unix_secs: claims.exp,
        reason: "test".into(),
    };
    assert!(
        admin_post(&plane.a.http_url, "/v1/admin/tokens/revoke", &revoke)
            .await
            .status()
            .is_success()
    );
    for director in [&plane.a, &plane.b] {
        assert_eq!(
            refusal(assign(&director.http_url, &token, ENDPOINT).await).await,
            (401, "token_revoked".to_owned())
        );
    }
    for cell in [&plane.cell_a, &plane.cell_b] {
        let direct = ws_connect(
            &format!("{}/v1/control?endpoint={ENDPOINT}", cell.ws_url),
            Some(&token),
            &[],
        )
        .await
        .unwrap_err();
        assert_eq!(upgrade_refusal(direct), (401, "token_revoked".to_owned()));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn a_drain_ordered_at_one_director_reaches_a_cell_that_reports_to_the_other() {
    let fixture = Fixture::new();
    let plane = plane(&fixture).await;
    let drain = relay_proto::DrainRequest { grace_ms: None };
    let answer: relay_proto::DrainResponse =
        admin_post(&plane.b.http_url, "/v1/admin/cells/cell-a/drain", &drain)
            .await
            .json()
            .await
            .unwrap();
    assert!(answer.draining);
    eventually("cell-a to stop being ready", || async {
        (http()
            .get(format!("{}/readyz", plane.cell_a.http_url))
            .send()
            .await
            .ok()?
            .status()
            .as_u16()
            == 503)
            .then_some(())
    })
    .await;
    // New hosts go to the other Cell, whichever Director is asked.
    for (index, director) in [&plane.a, &plane.b, &plane.a, &plane.b]
        .into_iter()
        .enumerate()
    {
        let placement: AssignResponse = assign(
            &director.http_url,
            &fixture.host_token(&format!("ep-{index}")),
            &format!("ep-{index}"),
        )
        .await
        .json()
        .await
        .unwrap();
        assert_eq!(placement.cell_id, "cell-b");
    }
    assert!(
        admin_post(&plane.a.http_url, "/v1/admin/cells/cell-a/undrain", &())
            .await
            .status()
            .is_success()
    );
    wait_ready(&plane.cell_a.http_url).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn losing_one_director_leaves_the_other_serving_hosts_and_dialers() {
    let fixture = Fixture::new();
    let Plane {
        a,
        b,
        cell_a,
        cell_b,
    } = plane(&fixture).await;
    let (host, pin) = expose_assigned(&fixture, &b.http_url, ENDPOINT).await;
    let _echo = echo(host);
    let dialer = dialer(&fixture, &b.http_url, ENDPOINT, pin);
    let mut before = dial(&dialer).await;

    a.shutdown().await;
    cell_a.shutdown().await;
    eventually("the surviving director to notice the dead cell", || async {
        status(&b.http_url)
            .await
            .cells
            .iter()
            .any(|cell| cell.cell_id == "cell-a" && !cell.healthy)
            .then_some(())
    })
    .await;
    // Director B keeps placing, resolving and answering the operator.
    let placement: AssignResponse = eventually("a placement on the surviving cell", || async {
        let response = assign(&b.http_url, &fixture.host_token("ep-new"), "ep-new").await;
        if response.status().is_success() {
            response.json().await.ok()
        } else {
            None
        }
    })
    .await;
    assert_eq!(placement.cell_id, "cell-b");
    let mut after = dial(&dialer).await;
    assert_eq!(
        round_trip(&mut after, b"one director left").await,
        b"one director left"
    );
    assert_eq!(round_trip(&mut before, b"still open").await, b"still open");
    assert!(
        status(&b.http_url)
            .await
            .cells
            .iter()
            .any(|cell| cell.cell_id == "cell-b" && cell.healthy)
    );
    drop(cell_b);
}

/// A Director whose database connection runs through a proxy that can swallow
/// traffic without closing anything.
async fn director_behind_a_freezable_database(
    fixture: &Fixture,
) -> (relay_core::RunningServer, Proxy) {
    let database_url = fresh_database().await;
    let (authority, path) = database_url
        .split_once("://")
        .unwrap()
        .1
        .rsplit_once('/')
        .unwrap();
    let (user, host) = authority.rsplit_once('@').unwrap();
    let proxy = Proxy::start(host.parse().expect("the test server is given as ip:port")).await;
    let mut config = fixture.director();
    config.database_url = Some(format!("postgres://{user}@{}/{path}", proxy.addr));
    config.readiness_timeout_ms = 500;
    config.readiness_cache_ms = 1_000;
    config.db_acquire_timeout_ms = 2_000;
    config.db_statement_timeout_ms = 2_000;
    (start(config).await, proxy)
}

async fn ready_status(http_url: String) -> u16 {
    http()
        .get(format!("{http_url}/readyz"))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn readiness_probes_during_a_database_outage_are_answered_together_and_soon() {
    let fixture = Fixture::new();
    let (director, proxy) = director_behind_a_freezable_database(&fixture).await;
    assert_eq!(ready_status(director.http_url.clone()).await, 200);

    proxy.freeze();
    tokio::time::sleep(ms(1_100)).await;
    let started = std::time::Instant::now();
    let probes: Vec<_> = (0..20)
        .map(|_| tokio::spawn(ready_status(director.http_url.clone())))
        .collect();
    for probe in probes {
        assert_eq!(probe.await.unwrap(), 503);
    }
    // Twenty probes waited for one database ping under its own short deadline,
    // not for twenty two-second pool timeouts in a row.
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "the probes took {:?}",
        started.elapsed()
    );
    // Liveness is a separate question and is unaffected.
    assert_eq!(
        http()
            .get(format!("{}/healthz", director.http_url))
            .send()
            .await
            .unwrap()
            .status()
            .as_u16(),
        200
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn a_host_asking_while_the_database_cannot_be_read_is_told_to_retry_and_nothing_is_booked() {
    let fixture = Fixture::new();
    let (director, proxy) = director_behind_a_freezable_database(&fixture).await;
    let cell = start(fixture.cell("cell-1", &director.http_url)).await;
    wait_cells(&director.http_url, &["cell-1"]).await;

    proxy.freeze();
    let response = assign(&director.http_url, &fixture.host_token(ENDPOINT), ENDPOINT).await;
    // Not a verdict on the credential, and not a placement: come back shortly.
    assert_eq!(
        response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok()),
        Some("2")
    );
    assert_eq!(
        refusal(response).await,
        (503, "store_unavailable".to_owned())
    );
    let resolved = resolve(&fixture, &director.http_url, ENDPOINT).await;
    assert_eq!(resolved.status().as_u16(), 503);

    // The database answers again. Whatever was in flight when it stopped left nothing behind.
    proxy.thaw();
    eventually("the director to be ready again", || async {
        (ready_status(director.http_url.clone()).await == 200).then_some(())
    })
    .await;
    let after = status(&director.http_url).await;
    assert!(
        after.routes.is_empty(),
        "a placement was booked by a request that was told to retry: {:?}",
        after.routes
    );
    assert_eq!(after.active_host_tickets, 0);
    // And the same request now succeeds, at the first epoch.
    wait_cells(&director.http_url, &["cell-1"]).await;
    let placed: AssignResponse =
        assign(&director.http_url, &fixture.host_token(ENDPOINT), ENDPOINT)
            .await
            .json()
            .await
            .unwrap();
    assert_eq!((placed.cell_id.as_str(), placed.route_epoch), ("cell-1", 1));
    drop(cell);
}
