#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! What an operator console sees and does through the Director: status,
//! admission, per-Cell metrics, and the browser-facing headers.

mod support;

use relay_proto::{
    AdmissionMembership, AdmissionResponse, AdmissionSelectorView, ApplyAdmissionRequest,
    AssignRequest, AssignResponse, CellAdmissionState, LeaseKind, SeatState,
};
use support::*;

async fn admin_get(http_url: &str, path: &str) -> reqwest::Response {
    http()
        .get(format!("{http_url}{path}"))
        .header(relay_proto::headers::ADMIN_SECRET, ADMIN_SECRET)
        .send()
        .await
        .unwrap()
}

async fn selector(http_url: &str) -> AdmissionSelectorView {
    admin_get(http_url, "/v1/admin/admission")
        .await
        .json()
        .await
        .unwrap()
}

async fn assign(http_url: &str, fixture: &Fixture, endpoint: &str) -> AssignResponse {
    let response = http()
        .post(format!("{http_url}/v1/assign"))
        .bearer_auth(fixture.host_token(endpoint))
        .json(&AssignRequest {
            endpoint_id: endpoint.to_owned(),
            reconnect: true,
        })
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_success(),
        "assign answered {}",
        response.status()
    );
    response.json().await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn status_lists_cells_routes_seats_and_leases_as_they_are() {
    let fixture = Fixture::new();
    let server = start(fixture.combined()).await;
    let (host, pin) = expose(&fixture, &server.ws_url, ENDPOINT).await;
    let _echo = echo(host);
    let mut stream = dial(&dialer(&fixture, &server.http_url, ENDPOINT, pin.clone())).await;
    assert_eq!(round_trip(&mut stream, b"x").await, b"x");

    let status = eventually("the splice to be reported", || async {
        let status = status(&server.http_url).await;
        (status.cells[0].active_splices == 1).then_some(status)
    })
    .await;
    assert_eq!(
        (status.role.as_str(), status.version.as_str()),
        ("combined", env!("CARGO_PKG_VERSION"))
    );
    assert!(
        status
            .server_time_unix_ms
            .abs_diff(relay_proto::now_unix_ms())
            < 5_000
    );
    let cell = &status.cells[0];
    assert_eq!(
        (
            cell.cell_id.as_str(),
            cell.healthy,
            cell.ready,
            cell.draining
        ),
        ("cell-local", true, true, false)
    );
    assert_eq!(
        (cell.admission_state, cell.endpoints.as_slice()),
        (
            CellAdmissionState::General,
            [ENDPOINT.to_owned()].as_slice()
        )
    );
    assert_eq!(cell.advertise_url, server.ws_url);
    let route = &status.routes[0];
    assert_eq!(
        (
            route.endpoint_id.as_str(),
            route.cell_id.as_str(),
            route.seat_state
        ),
        (ENDPOINT, "cell-local", Some(SeatState::Active))
    );
    // The key the host proved is shown, so an operator can hand dialers the pin.
    let relay_sdk::HostIdentityPin::Pinned(key) = pin else {
        panic!("the host has a key")
    };
    assert_eq!(
        route.host_public_key.as_deref(),
        Some(relay_proto::hex::encode(&key).as_str())
    );
    assert_eq!((status.active_leases, status.active_host_tickets), (1, 0));
    assert_eq!(status.leases.len(), 1);
    assert_eq!(
        (
            status.leases[0].kind,
            status.leases[0].endpoint_id.as_str(),
            status.leases[0].subject.as_str()
        ),
        (LeaseKind::Splice, ENDPOINT, "client-subject")
    );
    assert_eq!(status.admission.generation, 0);
    assert_eq!(status.admission.membership.general, ["cell-local"]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_operator_retires_a_cell_from_new_hosts_with_a_compare_and_set_on_what_it_read() {
    let fixture = Fixture::new();
    let (director, _cells) = cluster(&fixture, &["cell-1", "cell-2"]).await;
    let kept = assign(&director.http_url, &fixture, "ep-kept").await;
    let read = selector(&director.http_url).await;
    assert_eq!((read.generation, read.membership.general.len()), (0, 2));

    // cell-1 keeps the hosts it has and gets no others.
    let retired: Vec<String> = vec![kept.cell_id.clone()];
    let open: Vec<String> = read
        .membership
        .general
        .iter()
        .filter(|cell| **cell != kept.cell_id)
        .cloned()
        .collect();
    let change = ApplyAdmissionRequest {
        attempt_id: "attempt-retire-0001".into(),
        expected_generation: read.generation,
        expected_membership_sha256: Some(read.membership_sha256.clone()),
        membership: AdmissionMembership {
            existing_only: retired.clone(),
            migration_only: Vec::new(),
            general: open.clone(),
        },
    };
    let applied: AdmissionResponse = admin_post(&director.http_url, "/v1/admin/admission", &change)
        .await
        .json()
        .await
        .unwrap();
    assert!(applied.changed);
    assert_eq!(
        (
            applied.selector.generation,
            applied.selector.attempt_id.as_deref()
        ),
        (1, Some("attempt-retire-0001"))
    );
    // The same attempt again is the same answer, not a second change.
    let replayed: AdmissionResponse =
        admin_post(&director.http_url, "/v1/admin/admission", &change)
            .await
            .json()
            .await
            .unwrap();
    assert!(!replayed.changed);
    assert_eq!(replayed.selector, applied.selector);

    // Every new host lands on the open Cell; the host already on the retired one stays.
    for index in 0..6 {
        assert_eq!(
            assign(&director.http_url, &fixture, &format!("ep-new-{index}"))
                .await
                .cell_id,
            open[0]
        );
    }
    assert_eq!(
        assign(&director.http_url, &fixture, "ep-kept")
            .await
            .cell_id,
        kept.cell_id
    );
    let status = status(&director.http_url).await;
    let state_of = |cell_id: &str| {
        status
            .cells
            .iter()
            .find(|cell| cell.cell_id == cell_id)
            .unwrap()
            .admission_state
    };
    assert_eq!(
        (state_of(&retired[0]), state_of(&open[0])),
        (
            CellAdmissionState::ExistingOnly,
            CellAdmissionState::General
        )
    );

    // A change decided from a stale read is refused, and so is reopening a retired Cell.
    let stale = ApplyAdmissionRequest {
        attempt_id: "attempt-stale-0001".into(),
        ..change.clone()
    };
    assert_eq!(
        refusal(admin_post(&director.http_url, "/v1/admin/admission", &stale).await).await,
        (409, "admission_refused".to_owned())
    );
    let current = selector(&director.http_url).await;
    let reopen = ApplyAdmissionRequest {
        attempt_id: "attempt-reopen-0001".into(),
        expected_generation: current.generation,
        expected_membership_sha256: Some(current.membership_sha256),
        membership: AdmissionMembership {
            existing_only: Vec::new(),
            migration_only: Vec::new(),
            general: vec!["cell-1".into(), "cell-2".into()],
        },
    };
    assert_eq!(
        admin_post(&director.http_url, "/v1/admin/admission", &reopen)
            .await
            .status()
            .as_u16(),
        409
    );
    let incomplete = ApplyAdmissionRequest {
        attempt_id: "attempt-partial-0001".into(),
        expected_generation: current.generation,
        expected_membership_sha256: None,
        membership: AdmissionMembership {
            existing_only: retired,
            migration_only: Vec::new(),
            general: Vec::new(),
        },
    };
    assert_eq!(
        admin_post(&director.http_url, "/v1/admin/admission", &incomplete)
            .await
            .status()
            .as_u16(),
        400
    );
    assert_eq!(selector(&director.http_url).await.generation, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_director_fetches_a_cells_metrics_for_the_operator() {
    let fixture = Fixture::new();
    let (director, cells) = cluster(&fixture, &["cell-1"]).await;
    let (_host, _, _) =
        RawHost::seat(&cells[0].ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let proxied = eventually("the cell's metrics through the director", || async {
        let response = admin_get(&director.http_url, "/v1/admin/cells/cell-1/metrics").await;
        let text = response
            .status()
            .is_success()
            .then_some(response.text().await.ok()?)?;
        text.lines()
            .any(|line| line == "fast_relay_controls 1")
            .then_some(text)
    })
    .await;
    // They are the Cell's numbers, not the Director's.
    assert!(proxied.contains("fast_relay_control_handshakes_total{kind=\"seated\"} 1"));
    assert_eq!(metric(&director.http_url, "fast_relay_controls").await, 0.0);

    assert_eq!(
        refusal(admin_get(&director.http_url, "/v1/admin/cells/cell-nope/metrics").await).await,
        (404, "cell_not_found".to_owned())
    );
    let unauthenticated = http()
        .get(format!(
            "{}/v1/admin/cells/cell-1/metrics",
            director.http_url
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(unauthenticated.status().as_u16(), 401);
    // A Cell that stopped answering is reported as such, promptly.
    for cell in cells {
        cell.shutdown().await;
    }
    assert_eq!(
        refusal(admin_get(&director.http_url, "/v1/admin/cells/cell-1/metrics").await).await,
        (503, "cell_unreachable".to_owned())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_console_on_an_allowed_origin_may_call_the_api_and_no_other_origin_may() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.cors_origins = relay_core::List(vec!["https://console.example".into()]);
    let server = start(config).await;
    let preflight = |origin: &'static str| {
        let request = http()
            .request(
                reqwest::Method::OPTIONS,
                format!("{}/v1/admin/status", server.http_url),
            )
            .header("origin", origin)
            .header("access-control-request-method", "GET")
            .header(
                "access-control-request-headers",
                "authorization,x-fast-relay-admin-secret",
            );
        async move { request.send().await.unwrap() }
    };
    let allowed = preflight("https://console.example").await;
    assert!(allowed.status().is_success());
    let header = |response: &reqwest::Response, name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };
    assert_eq!(
        header(&allowed, "access-control-allow-origin").as_deref(),
        Some("https://console.example")
    );
    let allowed_headers = header(&allowed, "access-control-allow-headers")
        .unwrap()
        .to_ascii_lowercase();
    assert!(
        allowed_headers.contains("authorization")
            && allowed_headers.contains("x-fast-relay-admin-secret"),
        "{allowed_headers}"
    );
    assert_eq!(
        header(&allowed, "access-control-allow-credentials"),
        None,
        "cookies are never part of the API"
    );

    for origin in [
        "https://evil.example",
        "https://console.example.evil.example",
        "null",
    ] {
        let refused = preflight(origin).await;
        assert_eq!(
            header(&refused, "access-control-allow-origin"),
            None,
            "{origin}"
        );
    }
    // The actual request carries the header too, and a failing one still does, so the console can read the error.
    let actual = http()
        .get(format!("{}/v1/admin/status", server.http_url))
        .header("origin", "https://console.example")
        .send()
        .await
        .unwrap();
    assert_eq!(actual.status().as_u16(), 401);
    assert_eq!(
        header(&actual, "access-control-allow-origin").as_deref(),
        Some("https://console.example")
    );

    // Without configured origins there is no CORS answer at all.
    let closed = start(fixture_config_without_cors(&fixture)).await;
    let response = http()
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/v1/admin/status", closed.http_url),
        )
        .header("origin", "https://console.example")
        .header("access-control-request-method", "GET")
        .send()
        .await
        .unwrap();
    assert_eq!(header(&response, "access-control-allow-origin"), None);
}

fn fixture_config_without_cors(fixture: &Fixture) -> relay_core::ServerConfig {
    let mut config = fixture.combined();
    config.data_dir = fixture.dir.path().join("no-cors");
    config
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_console_bundle_is_served_only_when_configured_with_headers_a_browser_needs() {
    let fixture = Fixture::new();
    let ui_dir = fixture.dir.path().join("console");
    std::fs::create_dir_all(ui_dir.join("assets")).unwrap();
    std::fs::write(
        ui_dir.join("index.html"),
        "<!doctype html><title>console</title>",
    )
    .unwrap();
    std::fs::write(ui_dir.join("assets/app-3f9a.js"), "console.log('app')").unwrap();
    std::fs::write(fixture.dir.path().join("outside.txt"), "outside the bundle").unwrap();
    let mut config = fixture.combined();
    config.ui_dir = Some(ui_dir);
    let server = start(config).await;
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let get = |path: &'static str| {
        let request = client.get(format!("{}{path}", server.http_url));
        async move { request.send().await.unwrap() }
    };
    let header = |response: &reqwest::Response, name: &str| {
        response
            .headers()
            .get(name)
            .and_then(|value| value.to_str().ok())
            .map(str::to_owned)
    };

    let root = get("/").await;
    assert_eq!(
        (root.status().as_u16(), header(&root, "location").as_deref()),
        (303, Some("/ui"))
    );
    let index = get("/ui/").await;
    assert_eq!(index.status().as_u16(), 200);
    assert_eq!(header(&index, "cache-control").as_deref(), Some("no-cache"));
    assert_eq!(header(&index, "x-frame-options").as_deref(), Some("DENY"));
    assert_eq!(
        header(&index, "x-content-type-options").as_deref(),
        Some("nosniff")
    );
    assert_eq!(
        header(&index, "referrer-policy").as_deref(),
        Some("no-referrer")
    );
    let policy = header(&index, "content-security-policy").unwrap();
    assert!(
        policy.contains("default-src 'self'")
            && policy.contains("frame-ancestors 'none'")
            && policy.contains("script-src 'self'"),
        "{policy}"
    );
    assert!(
        index
            .text()
            .await
            .unwrap()
            .contains("<title>console</title>")
    );

    let asset = get("/ui/assets/app-3f9a.js").await;
    assert_eq!(asset.status().as_u16(), 200);
    assert_eq!(
        header(&asset, "cache-control").as_deref(),
        Some("public, max-age=31536000, immutable")
    );
    assert!(
        header(&asset, "content-type")
            .unwrap()
            .contains("javascript")
    );
    // A client-side route gets the application shell.
    let route = get("/ui/cells/cell-1").await;
    assert_eq!(route.status().as_u16(), 200);
    assert!(
        route
            .text()
            .await
            .unwrap()
            .contains("<title>console</title>")
    );
    // Nothing outside the bundle is reachable through it.
    for escape in [
        "/ui/../outside.txt",
        "/ui/%2e%2e/outside.txt",
        "/ui/assets/../../outside.txt",
    ] {
        let response = get(escape).await;
        let body = response.text().await.unwrap();
        assert!(
            !body.contains("outside the bundle"),
            "{escape} escaped the bundle"
        );
    }

    // Without ui_dir the binary serves no UI at all.
    let bare = start(fixture_config_without_cors(&fixture)).await;
    for path in ["/", "/ui", "/ui/index.html"] {
        assert_eq!(
            client
                .get(format!("{}{path}", bare.http_url))
                .send()
                .await
                .unwrap()
                .status()
                .as_u16(),
            404,
            "{path}"
        );
    }
}
