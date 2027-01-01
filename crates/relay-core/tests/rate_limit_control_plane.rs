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
use relay_core::{Role, ServerConfig, start_cell, start_director};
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
