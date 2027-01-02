#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use pretty_assertions::assert_eq;
use relay_core::auth::INTERNAL_SECRET_HEADER;
use relay_core::{ServerConfig, start_combined};
use relay_proto::{HeartbeatRequest, PROTOCOL_VERSION, ResolveRequest, TokenScope, now_unix_ms};
use support::{ENDPOINT, loopback_ephemeral, temp_dir};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_resolve_and_heartbeat_writes_return_no_500_or_locked_errors() {
    let dir = temp_dir();
    let internal_secret = "sqlite-concurrency-secret";
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_internal_secret(internal_secret)
            .with_cell_timeout_ms(30_000)
            .with_rate_limits(100_000, 100_000, 100_000, 100_000),
    )
    .await
    .expect("start combined");
    let authority = server.authority().expect("authority");
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-concurrency",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;
    let base_url = server.http_url.clone();
    let client = reqwest::Client::new();
    let heartbeat = HeartbeatRequest {
        protocol_version: PROTOCOL_VERSION,
        cell_id: "cell-stress".to_owned(),
        advertise_url: "ws://127.0.0.1:1".to_owned(),
        internal_url: "http://127.0.0.1:1".to_owned(),
        capacity: 100,
        active_splices: 0,
        endpoints: vec![ENDPOINT.to_owned()],
        draining: false,
        cell_incarnation: "inc-stress".to_owned(),
        ready: true,
        active_lease_ids: Vec::new(),
    };
    let seed = client
        .post(format!("{base_url}/v1/cells/heartbeat"))
        .header(INTERNAL_SECRET_HEADER, internal_secret)
        .json(&heartbeat)
        .send()
        .await
        .expect("seed heartbeat");
    assert_eq!(seed.status().as_u16(), 200);

    let mut tasks = Vec::new();
    for _ in 0..32_u32 {
        let client = client.clone();
        let url = format!("{base_url}/v1/resolve");
        let token = client_token.clone();
        tasks.push(tokio::spawn(async move {
            let body = ResolveRequest {
                endpoint_id: ENDPOINT.to_owned(),
            };
            for _ in 0..5_u32 {
                let response = client
                    .post(&url)
                    .bearer_auth(&token)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|err| format!("resolve send failed: {err}"))?;
                let status = response.status().as_u16();
                let body = response
                    .text()
                    .await
                    .map_err(|err| format!("resolve body failed: {err}"))?;
                if status != 200 {
                    return Err(format!("resolve returned HTTP {status}: {body}"));
                }
                if body.contains("database is locked") {
                    return Err(format!("resolve leaked locked error: {body}"));
                }
            }
            Ok(())
        }));
    }
    for _ in 0..4_u32 {
        let client = client.clone();
        let url = format!("{base_url}/v1/cells/heartbeat");
        let body = heartbeat.clone();
        tasks.push(tokio::spawn(async move {
            for _ in 0..20_u32 {
                let response = client
                    .post(&url)
                    .header(INTERNAL_SECRET_HEADER, internal_secret)
                    .json(&body)
                    .send()
                    .await
                    .map_err(|err| format!("heartbeat send failed: {err}"))?;
                let status = response.status().as_u16();
                let response_body = response
                    .text()
                    .await
                    .map_err(|err| format!("heartbeat body failed: {err}"))?;
                if status != 200 {
                    return Err(format!("heartbeat returned HTTP {status}: {response_body}"));
                }
                if response_body.contains("database is locked") {
                    return Err(format!("heartbeat leaked locked error: {response_body}"));
                }
            }
            Ok(())
        }));
    }

    let mut failures = Vec::new();
    for task in tasks {
        match task.await.expect("concurrency task join") {
            Ok(()) => {}
            Err(err) => failures.push(err),
        }
    }
    assert!(
        failures.is_empty(),
        "concurrent store writes failed: {failures:?}"
    );

    let director_state = server.director_state().expect("director state");
    assert_eq!(
        director_state
            .store
            .count_active_leases(now_unix_ms())
            .await
            .expect("count active leases"),
        32 * 5
    );
    server.shutdown().await;
}
