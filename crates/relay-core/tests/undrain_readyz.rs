#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::time::Duration;

use pretty_assertions::assert_eq;
use relay_core::{Role, ServerConfig, start_cell, start_director};
use relay_proto::{DrainResponse, TokenScope};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig};
use serde_json::json;
use support::{
    ENDPOINT, fetch_status, loopback_ephemeral, roundtrip, spawn_echo_server, temp_dir, wait_for,
};

async fn fetch_ready(url: &str) -> (u16, String) {
    let response = reqwest::Client::new()
        .get(format!("{url}/readyz"))
        .send()
        .await
        .expect("readyz request");
    let status = response.status().as_u16();
    let body = response.text().await.expect("readyz body");
    (status, body)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undrain_restores_cell_readiness_and_traffic() {
    let director_dir = temp_dir();
    let cell_dir = temp_dir();
    let echo = spawn_echo_server().await;
    let internal_secret = "integration-undrain-readyz-internal-secret";

    let director = start_director(
        ServerConfig::default()
            .with_role(Role::Director)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(director_dir.path())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(50)
            .with_cell_timeout_ms(2_000),
    )
    .await
    .expect("start director");
    let authority = director.authority().expect("authority");
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops", None, 120)
        .expect("admin token")
        .0;
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-undrain", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-undrain",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;

    let cell = start_cell(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(cell_dir.path())
            .with_cell_id("cell-ready")
            .with_director_url(director.http_url.clone())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(50),
    )
    .await
    .expect("start cell");
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status
                .cells
                .iter()
                .any(|cell| cell.cell_id == "cell-ready" && cell.healthy && cell.ready)
        },
        "cell registered",
    )
    .await;

    let (director_status, director_body) = fetch_ready(&director.http_url).await;
    assert_eq!(director_status, 200, "body={director_body}");
    assert!(director_body.contains("\"status\":\"ready\""));
    let (cell_status, cell_body) = fetch_ready(&cell.http_url).await;
    assert_eq!(cell_status, 200, "body={cell_body}");
    assert!(cell_body.contains("\"status\":\"ready\""));

    let host = HostAgent::start(
        HostConfig::new(cell.ws_url.clone(), host_token, ENDPOINT, echo.to_string())
            .with_reconnect_delays(Duration::from_millis(25), Duration::from_millis(120)),
    )
    .await
    .expect("start host");
    let dialer = ClientDialer::new(ClientConfig::new(
        director.http_url.clone(),
        client_token,
        ENDPOINT,
    ))
    .expect("dialer");
    wait_for(
        || async { dialer.resolve().await.is_ok() },
        "endpoint registered and resolvable",
    )
    .await;
    let mut stream = dialer.connect().await.expect("connect before drain").1;
    assert_eq!(
        roundtrip(&mut stream, b"before-drain").await,
        b"before-drain"
    );
    drop(stream);

    let drain: DrainResponse = reqwest::Client::new()
        .post(format!(
            "{}/v1/admin/cells/cell-ready/drain",
            director.http_url
        ))
        .bearer_auth(&admin_token)
        .json(&json!({ "deadline_ms": 10_000 }))
        .send()
        .await
        .expect("drain request")
        .error_for_status()
        .expect("drain status")
        .json()
        .await
        .expect("drain json");
    assert!(drain.draining && drain.notified_cell);

    wait_for(
        || async { fetch_ready(&cell.http_url).await.0 == 503 },
        "cell readiness fails while draining",
    )
    .await;
    let (_, draining_body) = fetch_ready(&cell.http_url).await;
    assert!(
        draining_body.contains("cell_draining"),
        "body={draining_body}"
    );
    assert_eq!(fetch_ready(&director.http_url).await.0, 200);
    assert!(
        dialer.resolve().await.is_err(),
        "draining cell must not resolve"
    );
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status
                .cells
                .iter()
                .find(|cell| cell.cell_id == "cell-ready")
                .is_some_and(|cell| cell.draining && cell.endpoints.is_empty())
        },
        "drained cell heartbeat reports no endpoints",
    )
    .await;

    let undrain: DrainResponse = reqwest::Client::new()
        .post(format!(
            "{}/v1/admin/cells/cell-ready/undrain",
            director.http_url
        ))
        .bearer_auth(&admin_token)
        .json(&json!({}))
        .send()
        .await
        .expect("undrain request")
        .error_for_status()
        .expect("undrain status")
        .json()
        .await
        .expect("undrain json");
    assert_eq!(undrain.cell_id, "cell-ready");
    assert!(!undrain.draining);
    assert!(undrain.notified_cell);

    wait_for(
        || async { fetch_ready(&cell.http_url).await.0 == 200 },
        "cell readiness recovers after undrain",
    )
    .await;
    // Undrain is idempotent and authoritative state stays non-draining.
    let second: DrainResponse = reqwest::Client::new()
        .post(format!(
            "{}/v1/admin/cells/cell-ready/undrain",
            director.http_url
        ))
        .bearer_auth(&admin_token)
        .json(&json!({}))
        .send()
        .await
        .expect("second undrain request")
        .error_for_status()
        .expect("second undrain status")
        .json()
        .await
        .expect("second undrain json");
    assert!(!second.draining);

    wait_for(
        || async { dialer.resolve().await.is_ok() },
        "endpoint resolvable after undrain",
    )
    .await;
    let mut recovered = dialer.connect().await.expect("connect after undrain").1;
    assert_eq!(
        roundtrip(&mut recovered, b"after-undrain").await,
        b"after-undrain"
    );
    let status = fetch_status(&director.http_url, &admin_token).await;
    let listed = status
        .cells
        .iter()
        .find(|cell| cell.cell_id == "cell-ready")
        .expect("cell listed");
    assert!(!listed.draining);

    host.shutdown().await;
    cell.shutdown().await;
    director.shutdown().await;
}
