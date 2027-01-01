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
use relay_core::auth::INTERNAL_SECRET_HEADER;
use relay_core::{Role, ServerConfig, start_cell, start_director};
use relay_proto::{LeaseVerifyRequest, TokenScope};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, SdkError};
use serde_json::json;
use support::{
    ENDPOINT, ResultExt as _, fetch_status, loopback_ephemeral, roundtrip, spawn_echo_server,
    temp_dir, wait_for,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn strict_route_epoch_fences_old_and_ahead_leases() {
    let director_dir = temp_dir();
    let cell1_dir = temp_dir();
    let cell2_dir = temp_dir();
    let echo = spawn_echo_server().await;
    let internal_secret = "integration-epoch-fencing-internal-secret";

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
        .issue_token(TokenScope::HostControl, "host-fence", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-fence",
            Some(ENDPOINT),
            120,
        )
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
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status.routes.iter().any(|route| {
                route.endpoint_id == ENDPOINT && route.cell_id == "cell-1" && route.epoch == 1
            })
        },
        "initial route on cell-1",
    )
    .await;

    let dialer = ClientDialer::new(ClientConfig::new(
        director.http_url.clone(),
        client_token,
        ENDPOINT,
    ))
    .expect("dialer");
    let resolved1 = dialer.resolve().await.expect("resolve epoch 1");
    assert_eq!(resolved1.cell_id, "cell-1");
    assert_eq!(resolved1.epoch, 1);
    let mut stream1 = dialer
        .connect_resolved(&resolved1)
        .await
        .expect("new epoch-1 lease accepted on cell-1");
    assert_eq!(roundtrip(&mut stream1, b"epoch-1").await, b"epoch-1");

    // Drain cell-1 so the host migrates and the authoritative route epoch bumps.
    let drain: relay_proto::DrainResponse = reqwest::Client::new()
        .post(format!("{}/v1/admin/cells/cell-1/drain", director.http_url))
        .bearer_auth(&admin_token)
        .json(&json!({ "deadline_ms": 0 }))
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
        || async { host.current_cell_id() == "cell-2" },
        "host migrated to cell-2",
    )
    .await;
    wait_for(
        || async {
            let probe = dialer.clone();
            probe
                .resolve()
                .await
                .is_ok_and(|resolved| resolved.cell_id == "cell-2" && resolved.epoch == 2)
        },
        "route epoch 2 on cell-2",
    )
    .await;
    let resolved2 = dialer.resolve().await.expect("resolve epoch 2");
    assert_eq!(resolved2.cell_id, "cell-2");
    assert_eq!(resolved2.epoch, 2);
    let mut stream2 = dialer
        .connect_resolved(&resolved2)
        .await
        .expect("epoch-2 lease accepted on cell-2");
    assert_eq!(roundtrip(&mut stream2, b"epoch-2").await, b"epoch-2");

    // Old epoch-1 lease presented on cell-1 is rejected with 409 epoch_stale.
    let stale = dialer
        .connect_resolved(&resolved1)
        .await
        .expect_error("stale epoch-1 lease must be rejected");
    let SdkError::HttpStatus { status, body } = &stale else {
        panic!("expected HTTP 409 epoch_stale, got {stale:?}");
    };
    assert_eq!(*status, 409, "body={body}");
    assert!(body.contains("epoch_stale"), "body={body}");

    // Director internal verification rejects both behind and ahead epochs.
    let client = reqwest::Client::new();
    for (lease, epoch) in [(&resolved1, 1_u64), (&resolved1, 99), (&resolved2, 99)] {
        let response = client
            .post(format!("{}/v1/internal/leases/verify", director.http_url))
            .header(INTERNAL_SECRET_HEADER, internal_secret)
            .json(&LeaseVerifyRequest {
                lease_id: lease.lease_id.clone(),
                endpoint_id: ENDPOINT.to_owned(),
                cell_id: lease.cell_id.clone(),
                route_epoch: Some(epoch),
            })
            .send()
            .await
            .expect("verify request");
        assert_eq!(response.status().as_u16(), 409);
        let body = response.text().await.expect("verify body");
        assert!(body.contains("epoch_stale"), "body={body}");
    }

    let metrics = support::fetch_metrics(&director.http_url).await;
    let director_line = metrics
        .lines()
        .find(|line| {
            line.starts_with("fast_relay_epoch_fencing_rejections_total{role=\"director\"}")
        })
        .expect("director epoch fencing metric present");
    let value: u64 = director_line
        .rsplit(' ')
        .next()
        .and_then(|raw| raw.parse().ok())
        .expect("metric value");
    assert!(value >= 3, "metric={director_line}");

    drop(stream1);
    drop(stream2);
    host.shutdown().await;
    cell1.shutdown().await;
    cell2.shutdown().await;
    director.shutdown().await;
}
