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
use relay_core::{ServerConfig, start_combined};
use relay_proto::{DrainResponse, TokenScope};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig};
use serde_json::json;
use support::{
    ENDPOINT, fetch_metrics, loopback_ephemeral, post_revoke, roundtrip, spawn_echo_server,
    temp_dir,
};

fn labelled_counter(metrics: &str, name: &str, labels: &str) -> Option<u64> {
    let prefix = format!("{name}{labels} ");
    metrics.lines().find_map(|line| {
        line.strip_prefix(&prefix)
            .and_then(|value| value.trim().parse::<u64>().ok())
    })
}

fn assert_valid_prometheus_shape(metrics: &str) {
    let mut samples = 0_usize;
    for line in metrics.lines().filter(|line| !line.trim().is_empty()) {
        if line.starts_with('#') {
            continue;
        }
        let (_, value) = line.rsplit_once(' ').expect("sample must contain value");
        value
            .parse::<f64>()
            .unwrap_or_else(|_| panic!("invalid sample value in line: {line}"));
        samples += 1;
    }
    assert!(samples > 10, "expected full metrics exposition:\n{metrics}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn combined_metrics_count_revoke_and_drain_once_with_labels_and_histogram() {
    let dir = temp_dir();
    let echo = spawn_echo_server().await;
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path()),
    )
    .await
    .expect("start combined");
    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-metrics", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-metrics",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops-metrics", None, 120)
        .expect("admin token")
        .0;

    let host = HostAgent::start(HostConfig::new(
        server.ws_url.clone(),
        host_token,
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host");
    let dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        client_token,
        ENDPOINT,
    ))
    .expect("dialer");
    let mut stream = dialer.connect().await.expect("connect").1;
    assert_eq!(
        roundtrip(&mut stream, b"before-revoke").await,
        b"before-revoke"
    );

    let revoked = post_revoke(&server.http_url, &admin_token, ENDPOINT).await;
    assert!(revoked.revoked);
    assert_eq!(revoked.kicked_splices, 1, "revoked={revoked:?}");

    let drain: DrainResponse = reqwest::Client::new()
        .post(format!(
            "{}/v1/admin/cells/cell-local/drain",
            server.http_url
        ))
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
    assert!(drain.draining);
    assert!(drain.notified_cell);

    let metrics = fetch_metrics(&server.http_url).await;
    assert_valid_prometheus_shape(&metrics);
    assert_eq!(
        labelled_counter(
            &metrics,
            "fast_relay_revocations_total",
            "{role=\"combined\"}"
        ),
        Some(1),
        "revocation must not double count:\n{metrics}"
    );
    assert_eq!(
        labelled_counter(
            &metrics,
            "fast_relay_kicked_splices_total",
            "{role=\"combined\"}"
        ),
        Some(1),
        "kicked splices must not double count:\n{metrics}"
    );
    assert_eq!(
        labelled_counter(&metrics, "fast_relay_drains_total", "{role=\"combined\"}"),
        Some(1),
        "drain must not double count:\n{metrics}"
    );
    assert_eq!(
        labelled_counter(&metrics, "fast_relay_resolve_total", "{role=\"combined\"}"),
        Some(1),
        "resolve counter label missing:\n{metrics}"
    );
    assert!(metrics.contains("fast_relay_splices_created_total{role=\"combined\"} 1"));
    assert!(metrics.contains("fast_relay_control_registrations_total{role=\"combined\"} 1"));
    assert!(metrics.contains("# TYPE fast_relay_resolve_duration_seconds histogram"));
    assert!(metrics.contains("fast_relay_resolve_duration_seconds_bucket"));
    assert!(metrics.contains("fast_relay_resolve_duration_seconds_sum"));
    assert!(metrics.contains("fast_relay_resolve_duration_seconds_count"));
    assert!(metrics.contains("fast_relay_splices 0"));
    // Draining notifies existing HostControl sessions with close code 4002 so
    // HA host agents immediately reassign to another Cell.
    assert!(metrics.contains("fast_relay_controls 0"));

    host.shutdown().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn shutdown_cancels_active_control_and_splice_tasks_promptly() {
    let dir = temp_dir();
    let echo = spawn_echo_server().await;
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path()),
    )
    .await
    .expect("start combined");
    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(
            TokenScope::HostControl,
            "host-shutdown",
            Some(ENDPOINT),
            120,
        )
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-shutdown",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;
    let host = HostAgent::start(HostConfig::new(
        server.ws_url.clone(),
        host_token,
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host");
    let dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        client_token,
        ENDPOINT,
    ))
    .expect("dialer");
    let mut stream = dialer.connect().await.expect("connect").1;
    assert_eq!(
        roundtrip(&mut stream, b"still-active").await,
        b"still-active"
    );

    let started = Instant::now();
    server.shutdown().await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(3),
        "graceful shutdown hung for {elapsed:?}"
    );

    let closed = tokio::time::timeout(Duration::from_secs(2), stream.recv()).await;
    assert!(
        matches!(closed, Ok(Ok(None) | Err(_))),
        "active splice stream should observe shutdown, got {closed:?}"
    );
    host.shutdown().await;
}
