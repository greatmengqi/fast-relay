#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use relay_core::auth::INTERNAL_SECRET_HEADER;
use relay_core::{Role, ServerConfig, start_cell, start_combined, start_director};
use relay_proto::{
    HeartbeatRequest, LeaseVerifyRequest, LeaseVerifyResponse, PROTOCOL_VERSION, ResolveRequest,
    TokenScope,
};
use relay_sdk::{HostAgent, HostConfig};
use support::{ENDPOINT, loopback_ephemeral, spawn_echo_server, temp_dir, wait_for};

fn spawn_resolve_flood(
    base_url: String,
    token: String,
    deadline: Instant,
) -> tokio::task::JoinHandle<(u32, u32, u32, u32)> {
    tokio::spawn(async move {
        let client = reqwest::Client::new();
        let resolve_body = ResolveRequest {
            endpoint_id: ENDPOINT.to_owned(),
        };
        let mut accepted = 0_u32;
        let mut limited = 0_u32;
        let mut other = 0_u32;
        let mut server_errors = 0_u32;
        while Instant::now() < deadline {
            let response = client
                .post(format!("{base_url}/v1/resolve"))
                .bearer_auth(&token)
                .json(&resolve_body)
                .send()
                .await
                .expect("resolve flood request");
            match response.status().as_u16() {
                200 => accepted += 1,
                429 => limited += 1,
                500..=599 => server_errors += 1,
                _ => other += 1,
            }
        }
        (accepted, limited, other, server_errors)
    })
}

fn spawn_control_plane_probes(
    base_url: String,
    secret: String,
    deadline: Instant,
) -> tokio::task::JoinHandle<u32> {
    tokio::spawn(async move {
        let client = reqwest::Client::new();
        let heartbeat = HeartbeatRequest {
            protocol_version: PROTOCOL_VERSION,
            cell_id: "probe-cell".to_owned(),
            advertise_url: "ws://127.0.0.1:1".to_owned(),
            internal_url: "http://127.0.0.1:1".to_owned(),
            capacity: 1,
            active_splices: 0,
            endpoints: Vec::new(),
            draining: false,
            cell_incarnation: "inc-probe".to_owned(),
            ready: true,
            active_lease_ids: Vec::new(),
        };
        let verify = LeaseVerifyRequest {
            lease_id: "missing-lease".to_owned(),
            endpoint_id: ENDPOINT.to_owned(),
            cell_id: "cell-1".to_owned(),
            route_epoch: None,
        };
        let mut rounds = 0_u32;
        while Instant::now() < deadline {
            let health = client
                .get(format!("{base_url}/healthz"))
                .send()
                .await
                .expect("health probe");
            assert_eq!(health.status().as_u16(), 200);

            let metrics = client
                .get(format!("{base_url}/metrics"))
                .send()
                .await
                .expect("metrics probe");
            assert_eq!(metrics.status().as_u16(), 200);

            let heartbeat_response = client
                .post(format!("{base_url}/v1/cells/heartbeat"))
                .header(INTERNAL_SECRET_HEADER, &secret)
                .json(&heartbeat)
                .send()
                .await
                .expect("heartbeat probe");
            assert_eq!(heartbeat_response.status().as_u16(), 200);

            let verify_response = client
                .post(format!("{base_url}/v1/internal/leases/verify"))
                .header(INTERNAL_SECRET_HEADER, &secret)
                .json(&verify)
                .send()
                .await
                .expect("lease verify probe");
            assert_eq!(verify_response.status().as_u16(), 200);
            let verdict: LeaseVerifyResponse = verify_response.json().await.expect("verify json");
            assert!(!verdict.valid);

            rounds += 1;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        rounds
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn per_ip_resolve_flood_does_not_rate_limit_control_plane_or_mark_cell_offline() {
    let dir_director = temp_dir();
    let dir_cell = temp_dir();
    let echo = spawn_echo_server().await;
    let internal_secret = "rate-limit-control-plane-secret";

    let director = start_director(
        ServerConfig::default()
            .with_role(Role::Director)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir_director.path())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(50)
            .with_cell_timeout_ms(400)
            .with_rate_limits(1_000_000, 1_000_000, 1, 2),
    )
    .await
    .expect("start director");
    let authority = director.authority().expect("director authority");
    let host_token = authority
        .issue_token(
            TokenScope::HostControl,
            "host-rate-limit",
            Some(ENDPOINT),
            120,
        )
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-rate-limit",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;

    let cell = start_cell(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir_cell.path())
            .with_cell_id("cell-1")
            .with_director_url(director.http_url.clone())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(50),
    )
    .await
    .expect("start cell");
    let director_state = director.director_state().expect("director state");
    wait_for(
        || {
            let state = director_state.clone();
            async move {
                state
                    .store
                    .get_cell("cell-1")
                    .await
                    .expect("read cell")
                    .is_some_and(|cell| cell.healthy)
            }
        },
        "cell registered and healthy",
    )
    .await;

    let host = HostAgent::start(HostConfig::new(
        cell.ws_url.clone(),
        host_token,
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host");
    wait_for(
        || {
            let state = director_state.clone();
            async move {
                state
                    .store
                    .list_routes()
                    .await
                    .expect("read routes")
                    .iter()
                    .any(|route| route.endpoint_id == ENDPOINT && route.cell_id == "cell-1")
            }
        },
        "host route registered on cell-1",
    )
    .await;

    // Let the per-IP bucket refill after the Cell's one-time JWKS fetch.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let heartbeat_before = director_state
        .store
        .get_cell("cell-1")
        .await
        .expect("read cell")
        .expect("cell exists")
        .last_heartbeat_unix_ms;

    let deadline = Instant::now() + Duration::from_millis(1_300);
    let flood_url = director.http_url.clone();
    let flood = spawn_resolve_flood(flood_url, client_token.clone(), deadline);
    let probes = spawn_control_plane_probes(
        director.http_url.clone(),
        internal_secret.to_owned(),
        deadline,
    );
    tokio::time::sleep(Duration::from_millis(900)).await;
    let cell_mid_flood = director_state
        .store
        .get_cell("cell-1")
        .await
        .expect("read cell during flood")
        .expect("cell remains registered");
    assert!(
        cell_mid_flood.healthy,
        "cell must stay healthy under resolve flood"
    );
    assert!(
        cell_mid_flood
            .endpoints
            .iter()
            .any(|endpoint| endpoint == ENDPOINT),
        "cell must retain endpoint under resolve flood"
    );
    assert!(
        cell_mid_flood.last_heartbeat_unix_ms > heartbeat_before,
        "cell heartbeats must keep reaching the director during the flood"
    );
    let routes_mid_flood = director_state
        .store
        .list_routes()
        .await
        .expect("read routes");
    assert!(
        routes_mid_flood
            .iter()
            .any(|route| route.endpoint_id == ENDPOINT && route.cell_id == "cell-1"),
        "endpoint route must not be marked offline during the flood"
    );

    let (accepted, limited, other, server_errors) = flood.await.expect("flood task");
    assert!(accepted >= 1, "expected some resolves through the limiter");
    assert!(limited > 0, "expected resolve flood to hit per-IP 429s");
    assert_eq!(other, 0, "unexpected resolve statuses during flood");
    assert_eq!(server_errors, 0, "resolve flood produced HTTP 5xx");
    let rounds = probes.await.expect("probe task");
    assert!(rounds > 0, "exempt route probes must execute");

    host.shutdown().await;
    cell.shutdown().await;
    director.shutdown().await;
}

async fn resolve_status_with_forwarded_for(
    base_url: &str,
    token: &str,
    forwarded_for: Option<&str>,
) -> u16 {
    let mut builder = reqwest::Client::new()
        .post(format!("{base_url}/v1/resolve"))
        .bearer_auth(token)
        .json(&ResolveRequest {
            endpoint_id: ENDPOINT.to_owned(),
        });
    if let Some(value) = forwarded_for {
        builder = builder.header("x-forwarded-for", value);
    }
    builder
        .send()
        .await
        .expect("resolve request")
        .status()
        .as_u16()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exhausted_buckets_keep_exempt_paths_available() {
    let dir = temp_dir();
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_rate_limits(1, 1, 1, 1),
    )
    .await
    .expect("start combined");
    let token = server
        .authority()
        .expect("authority")
        .issue_token(
            TokenScope::ClientConnect,
            "client-exempt-paths",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;
    let client = reqwest::Client::new();
    let base_url = server.http_url.clone();
    wait_for(
        || async {
            client
                .get(format!("{base_url}/readyz"))
                .send()
                .await
                .is_ok_and(|response| response.status().as_u16() == 200)
        },
        "combined server ready before exhaust",
    )
    .await;

    let first = resolve_status_with_forwarded_for(&base_url, &token, None).await;
    assert_ne!(first, 429, "first resolve should consume the bucket");
    let second = resolve_status_with_forwarded_for(&base_url, &token, None).await;
    assert_eq!(second, 429, "second resolve must be rate limited");

    for path in [
        "/healthz",
        "/readyz",
        "/metrics",
        "/v1/jwks.json",
        "/ui",
        "/ui/assets/app.js",
    ] {
        let response = client
            .get(format!("{base_url}{path}"))
            .send()
            .await
            .expect("exempt GET request");
        assert_eq!(
            response.status().as_u16(),
            200,
            "exempt path {path} must stay available"
        );
    }
    let root = client
        .get(format!("{base_url}/"))
        .send()
        .await
        .expect("root request");
    assert_ne!(root.status().as_u16(), 429, "root path must be exempt");

    let heartbeat = client
        .post(format!("{base_url}/v1/cells/heartbeat"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("heartbeat request");
    assert_ne!(
        heartbeat.status().as_u16(),
        429,
        "internal heartbeat path must be exempt"
    );
    let verify = client
        .post(format!("{base_url}/v1/internal/leases/verify"))
        .json(&serde_json::json!({}))
        .send()
        .await
        .expect("internal verify request");
    assert_ne!(
        verify.status().as_u16(),
        429,
        "internal API path must be exempt"
    );
    assert_eq!(
        resolve_status_with_forwarded_for(&base_url, &token, None).await,
        429,
        "resolve must remain rate limited after exempt probes"
    );

    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn untrusted_spoofed_forwarded_for_is_ignored() {
    let dir = temp_dir();
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_rate_limits(1_000_000, 1_000_000, 1, 1),
    )
    .await
    .expect("start combined");
    let token = server
        .authority()
        .expect("authority")
        .issue_token(
            TokenScope::ClientConnect,
            "client-spoof-xff",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;

    let first =
        resolve_status_with_forwarded_for(&server.http_url, &token, Some("203.0.113.10")).await;
    assert_ne!(first, 429);
    let second =
        resolve_status_with_forwarded_for(&server.http_url, &token, Some("203.0.113.11")).await;
    assert_eq!(
        second, 429,
        "untrusted peers must not gain independent buckets from spoofed XFF"
    );
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn trusted_proxy_forwarded_for_limits_clients_independently() {
    let dir = temp_dir();
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_rate_limits(1_000_000, 1_000_000, 1, 1)
            .with_trusted_proxies(vec!["127.0.0.1/32".to_owned(), "10.0.0.0/8".to_owned()]),
    )
    .await
    .expect("start combined");
    let token = server
        .authority()
        .expect("authority")
        .issue_token(
            TokenScope::ClientConnect,
            "client-trusted-xff",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;

    let client_a_chain = "198.51.100.5, 10.1.2.3";
    assert_ne!(
        resolve_status_with_forwarded_for(&server.http_url, &token, Some(client_a_chain)).await,
        429
    );
    assert_eq!(
        resolve_status_with_forwarded_for(&server.http_url, &token, Some(client_a_chain)).await,
        429,
        "same forwarded client must share one bucket after skipping trusted hops"
    );
    let client_b_chain = "198.51.100.6, 10.9.8.7";
    assert_ne!(
        resolve_status_with_forwarded_for(&server.http_url, &token, Some(client_b_chain)).await,
        429,
        "different forwarded clients must have independent buckets"
    );
    assert_eq!(
        resolve_status_with_forwarded_for(&server.http_url, &token, Some(client_b_chain)).await,
        429
    );

    assert_ne!(
        resolve_status_with_forwarded_for(&server.http_url, &token, Some("not-an-ip")).await,
        429,
        "malformed XFF falls back to the peer bucket"
    );
    assert_eq!(
        resolve_status_with_forwarded_for(&server.http_url, &token, Some("not-an-ip")).await,
        429,
        "malformed XFF must reuse the peer bucket"
    );
    server.shutdown().await;
}
