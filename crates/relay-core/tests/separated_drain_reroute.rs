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
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, SdkError};
use serde_json::json;
use support::{
    ENDPOINT, ResultExt as _, fetch_status, loopback_ephemeral, roundtrip, spawn_echo_server,
    temp_dir, wait_for,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn separated_director_cells_drain_reroute() {
    let dir_director = temp_dir();
    let dir_cell1 = temp_dir();
    let dir_cell2 = temp_dir();
    let echo = spawn_echo_server().await;
    let internal_secret = "integration-test-shared-internal-secret";

    let director = start_director(
        ServerConfig::default()
            .with_role(Role::Director)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir_director.path())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(100)
            .with_cell_timeout_ms(2_000),
    )
    .await
    .expect("start director");
    let authority = director.authority().expect("director authority");
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops", None, 120)
        .expect("admin token")
        .0;
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-1", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(TokenScope::ClientConnect, "client-1", Some(ENDPOINT), 120)
        .expect("client token")
        .0;

    let cell1 = start_cell(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir_cell1.path())
            .with_cell_id("cell-1")
            .with_director_url(director.http_url.clone())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(100),
    )
    .await
    .expect("start cell-1");
    let cell2 = start_cell(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir_cell2.path())
            .with_cell_id("cell-2")
            .with_director_url(director.http_url.clone())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(100),
    )
    .await
    .expect("start cell-2");

    // Both cells must register through HTTP heartbeats.
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status.cells.len() == 2
        },
        "two cells registered with director",
    )
    .await;
    let status = fetch_status(&director.http_url, &admin_token).await;
    let registered_cell1 = status
        .cells
        .iter()
        .find(|cell| cell.cell_id == "cell-1")
        .expect("cell-1 in status");
    let registered_cell2 = status
        .cells
        .iter()
        .find(|cell| cell.cell_id == "cell-2")
        .expect("cell-2 in status");
    assert!(registered_cell1.healthy);
    assert!(registered_cell2.healthy);
    assert_eq!(registered_cell1.advertise_url, cell1.ws_url);
    assert_eq!(registered_cell2.advertise_url, cell2.ws_url);

    // Register the same endpoint on both cells; cell-1 wins the first route.
    let host1 = HostAgent::start(HostConfig::new(
        cell1.ws_url.clone(),
        host_token.clone(),
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host on cell-1");
    assert_eq!(host1.cell_id(), "cell-1");
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status
                .routes
                .iter()
                .any(|route| route.endpoint_id == ENDPOINT && route.cell_id == "cell-1")
        },
        "route assigned to cell-1",
    )
    .await;

    let host2 = HostAgent::start(HostConfig::new(
        cell2.ws_url.clone(),
        host_token.clone(),
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host on cell-2");
    assert_eq!(host2.cell_id(), "cell-2");
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status.cells.iter().any(|cell| {
                cell.cell_id == "cell-2" && cell.endpoints.iter().any(|e| e == ENDPOINT)
            })
        },
        "cell-2 heartbeat reports endpoint",
    )
    .await;
    // Existing healthy route stays sticky on cell-1.
    let status = fetch_status(&director.http_url, &admin_token).await;
    let route = status
        .routes
        .iter()
        .find(|route| route.endpoint_id == ENDPOINT)
        .expect("route present");
    assert_eq!(route.cell_id, "cell-1");

    let dialer = ClientDialer::new(ClientConfig::new(
        director.http_url.clone(),
        client_token,
        ENDPOINT,
    ))
    .expect("dialer");
    let resolved1 = dialer.resolve().await.expect("resolve with two cells");
    assert_eq!(resolved1.cell_id, "cell-1");
    assert_eq!(resolved1.cell_url, cell1.ws_url);
    let mut stream1 = dialer
        .connect_resolved(&resolved1)
        .await
        .expect("connect via cell-1");
    assert_eq!(roundtrip(&mut stream1, b"via-cell-1").await, b"via-cell-1");

    // Drain cell-1 with an immediate deadline: in-flight splices are kicked and
    // new resolves must be routed to cell-2.
    let drain: DrainResponse = reqwest::Client::new()
        .post(format!("{}/v1/admin/cells/cell-1/drain", director.http_url))
        .bearer_auth(&admin_token)
        .json(&json!({ "deadline_ms": 0 }))
        .send()
        .await
        .expect("drain request")
        .error_for_status()
        .expect("drain 2xx")
        .json()
        .await
        .expect("drain json");
    assert_eq!(drain.cell_id, "cell-1");
    assert!(drain.draining);
    assert!(drain.notified_cell);

    let kicked = tokio::time::timeout(Duration::from_secs(2), stream1.recv())
        .await
        .expect("drain deadline should kick in-flight splice");
    match kicked {
        Err(SdkError::Closed { code, .. }) => assert_eq!(code, 4002),
        other => panic!("expected close code 4002 after drain deadline, got {other:?}"),
    }

    let resolved2 = dialer.resolve().await.expect("resolve after drain");
    assert_eq!(resolved2.cell_id, "cell-2");
    assert_eq!(resolved2.cell_url, cell2.ws_url);
    let mut stream2 = dialer
        .connect_resolved(&resolved2)
        .await
        .expect("connect via cell-2");
    assert_eq!(
        roundtrip(&mut stream2, b"via-cell-2-after-drain").await,
        b"via-cell-2-after-drain"
    );
    stream2.close().await;

    // The draining cell rejects new splices even when presented with an old lease.
    let stale = dialer
        .connect_resolved(&resolved1)
        .await
        .expect_error("draining cell must reject new splices");
    assert_eq!(stale.http_status(), Some(503), "error={stale:?}");

    let status = fetch_status(&director.http_url, &admin_token).await;
    let drained_cell = status
        .cells
        .iter()
        .find(|cell| cell.cell_id == "cell-1")
        .expect("cell-1 still listed");
    assert!(drained_cell.draining);

    host1.shutdown().await;
    host2.shutdown().await;
    cell1.shutdown().await;
    cell2.shutdown().await;
    director.shutdown().await;
}
