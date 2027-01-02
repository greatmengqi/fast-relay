#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! A host placed by a Director stays reachable: across ticket expiry, a Cell
//! that dies silently, a Cell that refuses one ticket, and a drain.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use relay_proto::TokenScope;
use relay_sdk::{
    ClientConfig, ClientDialer, HostAgent, HostConfig, HostIdentity, HostIdentityPin, HostStatus,
    SdkError, TerminationReason,
};
use support::*;
use tokio::net::TcpListener;

async fn seated_cell(host: &relay_sdk::HostHandle) -> String {
    eventually("the host to be seated", || async { host.current_cell_id() }).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_keeps_taking_dialers_after_its_control_ticket_expired() {
    let fixture = Fixture::new();
    let mut director_config = fixture.director();
    // Tickets live two seconds; the host stays connected far longer than that.
    director_config.host_ticket_ttl_secs = 2;
    let director = start(director_config).await;
    let mut cell_config = fixture.cell("cell-1", &director.http_url);
    cell_config.expired_auth_grace_ms = 300;
    let cell = start(cell_config).await;
    wait_cells(&director.http_url, &["cell-1"]).await;

    let (host, pin) = expose_assigned(&fixture, &director.http_url, ENDPOINT).await;
    let HostStatus::Registered { generation, .. } = host.status() else {
        panic!("the host is not seated")
    };
    let waiter = host.wait_terminated();
    let _echo = echo(host);
    let dialer = dialer(&fixture, &director.http_url, ENDPOINT, pin);
    let mut before = dial(&dialer).await;
    assert_eq!(
        round_trip(&mut before, b"before expiry").await,
        b"before expiry"
    );

    // Three ticket lifetimes later the first ticket is long dead.
    tokio::time::sleep(Duration::from_secs(6)).await;
    let mut after = within("a splice after the ticket expired", dialer.connect())
        .await
        .expect("the host stopped taking dialers");
    assert_eq!(
        round_trip(&mut after, b"after expiry").await,
        b"after expiry"
    );
    // The splice opened before is still alive too.
    assert_eq!(round_trip(&mut before, b"still here").await, b"still here");

    // The seat was renewed in place: same Control connection, never re-seated.
    let seat = status(&director.http_url).await;
    let cell_view = seat
        .cells
        .iter()
        .find(|cell| cell.cell_id == "cell-1")
        .unwrap();
    assert!(cell_view.endpoints.contains(&ENDPOINT.to_owned()));
    assert_eq!(
        metric(
            &cell.http_url,
            "fast_relay_control_handshakes_total{kind=\"seated\"}"
        )
        .await,
        1.0,
        "the host had to reconnect (first generation {generation})"
    );
    assert!(
        tokio::time::timeout(ms(50), waiter).await.is_err(),
        "the agent stopped"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_moves_to_another_cell_when_its_cell_goes_silent_without_closing() {
    let fixture = Fixture::new();
    let director = start(fixture.director()).await;
    // cell-1 is reached through a proxy that can freeze, so it can vanish without a FIN or RST.
    let proxy = Proxy::bind().await;
    let mut first = fixture.cell("cell-1", &director.http_url);
    first.advertise_url = Some(proxy.ws_url());
    let cell_1 = start(first).await;
    proxy.forward_to(cell_1.addr);
    wait_cells(&director.http_url, &["cell-1"]).await;

    let (host, pin) = expose_assigned(&fixture, &director.http_url, ENDPOINT).await;
    assert_eq!(seated_cell(&host).await, "cell-1");
    let _cell_2 = start(fixture.cell("cell-2", &director.http_url)).await;
    wait_cells(&director.http_url, &["cell-2"]).await;

    // The Cell process dies and its network path swallows everything.
    proxy.freeze();
    cell_1.shutdown().await;
    let frozen_at = Instant::now();
    let moved = eventually("the host to move to cell-2", || async {
        host.current_cell_id().filter(|cell| cell == "cell-2")
    })
    .await;
    assert_eq!(moved, "cell-2");
    // Silence limit 1 s, Director health window 1 s, reconnect spread up to 3 s.
    assert!(
        frozen_at.elapsed() < Duration::from_secs(20),
        "moving took {:?}",
        frozen_at.elapsed()
    );

    let _echo = echo(host);
    let mut stream = dial(&dialer(&fixture, &director.http_url, ENDPOINT, pin)).await;
    assert_eq!(round_trip(&mut stream, b"on cell-2").await, b"on cell-2");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connecting_to_a_peer_that_accepts_and_never_answers_gives_up_within_the_timeout() {
    let silent = silent_listener().await;
    let fixture = Fixture::new();
    let timeouts = (ms(400), ms(400));

    let direct = HostConfig::direct(
        format!("ws://{silent}"),
        ENDPOINT,
        fixture.host_token(ENDPOINT),
        HostIdentity::generate().unwrap(),
    )
    .with_timeouts(timeouts.0, timeouts.1);
    let started = Instant::now();
    let error = HostAgent::start(direct).await.unwrap_err();
    assert!(matches!(error, SdkError::Timeout(_)), "{error}");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the host waited {:?}",
        started.elapsed()
    );

    let assigned = HostConfig::assigned(
        format!("http://{silent}"),
        ENDPOINT,
        fixture.host_token(ENDPOINT),
        HostIdentity::generate().unwrap(),
    )
    .with_timeouts(timeouts.0, timeouts.1);
    let started = Instant::now();
    assert!(HostAgent::start(assigned).await.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the assign call waited {:?}",
        started.elapsed()
    );

    let config = ClientConfig::new(
        format!("http://{silent}"),
        ENDPOINT,
        fixture.client_token(ENDPOINT),
        HostIdentityPin::Unpinned,
    )
    .with_timeouts(timeouts.0, timeouts.1);
    let started = Instant::now();
    assert!(ClientDialer::new(config).unwrap().connect().await.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "the dialer waited {:?}",
        started.elapsed()
    );
}

/// A front for one Cell that can drop every connection it carries and
/// refuse the next Control upgrades with 401, as a Cell does while it has not
/// fetched a rotated key yet.
struct Front {
    addr: std::net::SocketAddr,
    refuse_next: Arc<AtomicUsize>,
    refused: Arc<AtomicUsize>,
    drop_all: tokio::sync::watch::Sender<u64>,
}

impl Front {
    async fn bind() -> (Self, TcpListener) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (drop_all, _) = tokio::sync::watch::channel(0);
        (
            Self {
                addr,
                refuse_next: Arc::new(AtomicUsize::new(0)),
                refused: Arc::new(AtomicUsize::new(0)),
                drop_all,
            },
            listener,
        )
    }

    fn serve(&self, listener: TcpListener, target: std::net::SocketAddr) {
        use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
        let (refuse_next, refused, drop_all) = (
            Arc::clone(&self.refuse_next),
            Arc::clone(&self.refused),
            self.drop_all.clone(),
        );
        tokio::spawn(async move {
            while let Ok((mut client, _)) = listener.accept().await {
                let (refuse_next, refused, mut dropped) = (
                    Arc::clone(&refuse_next),
                    Arc::clone(&refused),
                    drop_all.subscribe(),
                );
                tokio::spawn(async move {
                    let mut head = vec![0_u8; 4096];
                    let Ok(read) = client.read(&mut head).await else {
                        return;
                    };
                    let is_control = head[..read]
                        .windows(11)
                        .any(|window| window == b"/v1/control");
                    let refuse = is_control
                        && refuse_next
                            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |left| {
                                left.checked_sub(1)
                            })
                            .is_ok();
                    if refuse {
                        refused.fetch_add(1, Ordering::SeqCst);
                        let body = r#"{"error":"unauthorized","message":"token signed by an unknown key"}"#;
                        let answer = format!(
                            "HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: {}\r\n\r\n{body}",
                            body.len()
                        );
                        client.write_all(answer.as_bytes()).await.unwrap();
                        return;
                    }
                    let Ok(mut server) = tokio::net::TcpStream::connect(target).await else {
                        return;
                    };
                    server.write_all(&head[..read]).await.unwrap();
                    tokio::select! {
                        _ = tokio::io::copy_bidirectional(&mut client, &mut server) => {}
                        _ = dropped.changed() => {}
                    }
                });
            }
        });
    }

    fn drop_connections(&self) {
        self.drop_all.send_modify(|generation| *generation += 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_refusal_from_a_cell_does_not_stop_a_placed_host() {
    let fixture = Fixture::new();
    let director = start(fixture.director()).await;
    let (front, listener) = Front::bind().await;
    let mut cell_config = fixture.cell("cell-1", &director.http_url);
    cell_config.advertise_url = Some(format!("ws://{}", front.addr));
    let cell = start(cell_config).await;
    front.serve(listener, cell.addr);
    wait_cells(&director.http_url, &["cell-1"]).await;

    let (host, pin) = expose_assigned(&fixture, &director.http_url, ENDPOINT).await;
    assert_eq!(seated_cell(&host).await, "cell-1");
    let terminated = host.wait_terminated();

    // The Control connection drops, and the Cell refuses the ticket of the next attempt.
    front.refuse_next.store(1, Ordering::SeqCst);
    front.drop_connections();
    eventually("the cell to refuse a ticket", || async {
        (front.refused.load(Ordering::SeqCst) == 1).then_some(())
    })
    .await;

    // The host asks the Director again and is seated; it did not stop.
    wait_metric(
        &cell.http_url,
        "fast_relay_control_handshakes_total{kind=\"seated\"}",
        2.0,
    )
    .await;
    assert_eq!(seated_cell(&host).await, "cell-1");
    assert!(
        tokio::time::timeout(ms(100), terminated).await.is_err(),
        "one refusal from a cell stopped the host for good"
    );
    let _echo = echo(host);
    let mut stream = dial(&dialer(&fixture, &director.http_url, ENDPOINT, pin)).await;
    assert_eq!(round_trip(&mut stream, b"recovered").await, b"recovered");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_whose_own_credential_the_director_refuses_stops_and_says_why() {
    let fixture = Fixture::new();
    let (director, cells) = cluster(&fixture, &["cell-1"]).await;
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
    let config = HostConfig::assigned(
        &director.http_url,
        ENDPOINT,
        token,
        HostIdentity::generate().unwrap(),
    )
    .with_timeouts(ms(3_000), ms(3_000))
    .with_liveness(ms(100), ms(1_000));
    let host = HostAgent::start(config).await.unwrap();
    assert_eq!(seated_cell(&host).await, "cell-1");

    // The operator revokes the host's credential, then its Cell goes away.
    let revoke = relay_proto::TokenRevokeRequest {
        jti: claims.jti,
        expires_at_unix_secs: claims.exp,
        reason: "test".into(),
    };
    assert!(
        admin_post(&director.http_url, "/v1/admin/tokens/revoke", &revoke)
            .await
            .status()
            .is_success()
    );
    for cell in cells {
        cell.shutdown().await;
    }
    let reason = within("the agent to stop", host.wait_terminated()).await;
    assert!(
        matches!(&reason, TerminationReason::CredentialRefused { detail } if detail.contains("401")),
        "{reason}"
    );
    assert_eq!(host.status(), HostStatus::Terminated(reason));
    assert_eq!(host.current_cell_id(), None);

    // A credential that is refused from the start never produces an agent at all.
    let refused = HostConfig::assigned(
        &director.http_url,
        ENDPOINT,
        fixture.client_token(ENDPOINT),
        HostIdentity::generate().unwrap(),
    );
    let error = HostAgent::start(refused).await.unwrap_err();
    assert_eq!(error.http_status(), Some(403));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutting_a_host_down_ends_the_agent_with_that_reason() {
    let fixture = Fixture::new();
    let server = start(fixture.combined()).await;
    let (host, _pin) = expose(&fixture, &server.ws_url, ENDPOINT).await;
    wait_metric(&server.http_url, "fast_relay_controls", 1.0).await;
    let terminated = host.wait_terminated();
    host.shutdown().await;
    assert_eq!(
        within("the agent to stop", terminated).await,
        TerminationReason::Shutdown
    );
    wait_metric(&server.http_url, "fast_relay_controls", 0.0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_shut_down_while_it_waits_to_reconnect_stops_at_once_and_asks_nobody_again() {
    let fixture = Fixture::new();
    let (director, cells) = cluster(&fixture, &["cell-1"]).await;
    let (host, _pin) = expose_assigned(&fixture, &director.http_url, ENDPOINT).await;
    assert_eq!(seated_cell(&host).await, "cell-1");
    let placed_before = metric(
        &director.http_url,
        "fast_relay_assigns_total{kind=\"placed\"}",
    )
    .await
        + metric(
            &director.http_url,
            "fast_relay_assigns_total{kind=\"kept\"}",
        )
        .await;

    // The Cell goes away; the host notices and starts waiting out its reconnect spread.
    for cell in cells {
        cell.shutdown().await;
    }
    eventually("the host to notice", || async {
        (host.status() == HostStatus::Reconnecting).then_some(())
    })
    .await;
    let terminated = host.wait_terminated();
    let started = Instant::now();
    host.shutdown().await;
    assert_eq!(
        within("the agent to stop", terminated).await,
        TerminationReason::Shutdown
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "shutdown took {:?}",
        started.elapsed()
    );

    // Nothing is asked of the Director after the shutdown.
    tokio::time::sleep(Duration::from_secs(4)).await;
    let asked = |outcome: &'static str| {
        let url = director.http_url.clone();
        async move {
            metric(
                &url,
                &format!("fast_relay_assigns_total{{kind=\"{outcome}\"}}"),
            )
            .await
        }
    };
    let total_after = asked("placed").await
        + asked("kept").await
        + asked("no_cell_available").await
        + asked("capacity_exhausted").await;
    let waited_out = total_after - placed_before;
    assert!(
        waited_out <= 1.0,
        "the stopped host asked the director {waited_out} more times"
    );
    let settled = total_after;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let later = asked("placed").await
        + asked("kept").await
        + asked("no_cell_available").await
        + asked("capacity_exhausted").await;
    assert_eq!(later, settled);
}
