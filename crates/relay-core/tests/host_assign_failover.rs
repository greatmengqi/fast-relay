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

async fn drain_cell(director_url: &str, admin_token: &str, cell_id: &str) -> DrainResponse {
    reqwest::Client::new()
        .post(format!("{director_url}/v1/admin/cells/{cell_id}/drain"))
        .bearer_auth(admin_token)
        .json(&json!({ "deadline_ms": 0 }))
        .send()
        .await
        .expect("drain request")
        .error_for_status()
        .expect("drain status")
        .json()
        .await
        .expect("drain json")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_assign_migrates_on_cell_drain_and_cell_down() {
    let director_dir = temp_dir();
    let cell1_dir = temp_dir();
    let cell2_dir = temp_dir();
    let cell3_dir = temp_dir();
    let echo = spawn_echo_server().await;
    let internal_secret = "integration-host-assign-internal-secret";

    let director = start_director(
        ServerConfig::default()
            .with_role(Role::Director)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(director_dir.path())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(50)
            .with_cell_timeout_ms(500),
    )
    .await
    .expect("start director");
    let authority = director.authority().expect("authority");
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops", None, 120)
        .expect("admin token")
        .0;
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-ha", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(TokenScope::ClientConnect, "client-ha", Some(ENDPOINT), 120)
        .expect("client token")
        .0;

    let cell1 = start_cell(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(cell1_dir.path())
            .with_cell_id("cell-1")
            .with_director_url(director.http_url.clone())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(50),
    )
    .await
    .expect("start cell-1");
    let cell2 = start_cell(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(cell2_dir.path())
            .with_cell_id("cell-2")
            .with_director_url(director.http_url.clone())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(50),
    )
    .await
    .expect("start cell-2");
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status.cells.len() == 2 && status.cells.iter().all(|cell| cell.healthy && cell.ready)
        },
        "two ready cells registered",
    )
    .await;

    // HA host mode obtains its Cell through the single Director URL.
    let host = HostAgent::start(
        HostConfig::new_ha(
            director.http_url.clone(),
            host_token.clone(),
            ENDPOINT,
            echo.to_string(),
        )
        .with_reconnect_delays(Duration::from_millis(25), Duration::from_millis(120)),
    )
    .await
    .expect("start HA host");
    assert_eq!(host.current_cell_id(), "cell-1");
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status.routes.iter().any(|route| {
                route.endpoint_id == ENDPOINT && route.cell_id == "cell-1" && route.epoch == 1
            })
        },
        "initial route assigned on cell-1",
    )
    .await;

    let dialer = ClientDialer::new(ClientConfig::new(
        director.http_url.clone(),
        client_token.clone(),
        ENDPOINT,
    ))
    .expect("dialer");
    let mut stream = dialer.connect().await.expect("connect via cell-1").1;
    assert_eq!(
        roundtrip(&mut stream, b"before-drain").await,
        b"before-drain"
    );

    // Draining the active Cell makes the host call /v1/assign and move.
    let drain = drain_cell(&director.http_url, &admin_token, "cell-1").await;
    assert!(drain.notified_cell);
    wait_for(
        || async { host.current_cell_id() == "cell-2" },
        "host migrated to cell-2 after drain",
    )
    .await;
    wait_for(
        || async {
            let probe = dialer.clone();
            probe
                .resolve()
                .await
                .is_ok_and(|resolved| resolved.cell_id == "cell-2" && resolved.epoch >= 2)
        },
        "route moved to cell-2 with bumped epoch",
    )
    .await;
    let mut migrated = dialer.connect().await.expect("connect via cell-2").1;
    assert_eq!(
        roundtrip(&mut migrated, b"after-drain").await,
        b"after-drain"
    );

    // Add a third Cell, then stop cell-2 entirely: HostAgent reassigns on failure.
    let cell3 = start_cell(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(cell3_dir.path())
            .with_cell_id("cell-3")
            .with_director_url(director.http_url.clone())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(50),
    )
    .await
    .expect("start cell-3");
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status
                .cells
                .iter()
                .any(|cell| cell.cell_id == "cell-3" && cell.healthy && cell.ready)
        },
        "cell-3 registered",
    )
    .await;
    cell2.shutdown().await;
    wait_for(
        || async { host.current_cell_id() == "cell-3" },
        "host migrated to cell-3 after cell-2 down",
    )
    .await;
    wait_for(
        || async {
            let probe = dialer.clone();
            probe
                .resolve()
                .await
                .is_ok_and(|resolved| resolved.cell_id == "cell-3" && resolved.epoch >= 3)
        },
        "route moved to cell-3 with bumped epoch",
    )
    .await;
    let mut recovered = dialer.connect().await.expect("connect via cell-3").1;
    assert_eq!(
        roundtrip(&mut recovered, b"after-cell-down").await,
        b"after-cell-down"
    );

    host.shutdown().await;
    cell3.shutdown().await;
    cell1.shutdown().await;
    director.shutdown().await;
}
