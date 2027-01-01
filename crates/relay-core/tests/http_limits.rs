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
use relay_core::{ServerConfig, start_combined};
use relay_proto::{ErrorResponse, ResolveRequest, RevokeRequest, TokenScope};
use support::{ENDPOINT, fetch_metrics, loopback_ephemeral, temp_dir};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn per_ip_rate_limit_rejects_with_429_json_and_metric() {
    let dir = temp_dir();
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_rate_limits(1_000, 1_000, 1, 1),
    )
    .await
    .expect("start combined");
    let client = reqwest::Client::new();
    let resolve_url = format!("{}/v1/resolve", server.http_url);
    let resolve_body = ResolveRequest {
        endpoint_id: ENDPOINT.to_owned(),
    };

    let first = client
        .post(&resolve_url)
        .json(&resolve_body)
        .send()
        .await
        .expect("first resolve");
    assert_ne!(first.status().as_u16(), 429);

    let limited = client
        .post(&resolve_url)
        .json(&resolve_body)
        .send()
        .await
        .expect("second resolve");
    assert_eq!(limited.status().as_u16(), 429);
    let body: ErrorResponse = limited.json().await.expect("429 json");
    assert_eq!(body.error, "rate_limited");

    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let metrics = fetch_metrics(&server.http_url).await;
    assert!(metrics.contains("fast_relay_rate_limited_total{scope=\"ip\"} 1"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn global_rate_limit_rejects_with_429_json_and_metric() {
    let dir = temp_dir();
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_rate_limits(1, 1, 1_000, 1_000),
    )
    .await
    .expect("start combined");
    let client = reqwest::Client::new();
    let resolve_url = format!("{}/v1/resolve", server.http_url);
    let resolve_body = ResolveRequest {
        endpoint_id: ENDPOINT.to_owned(),
    };

    let first = client
        .post(&resolve_url)
        .json(&resolve_body)
        .send()
        .await
        .expect("first resolve");
    assert_ne!(first.status().as_u16(), 429);
    let limited = client
        .post(&resolve_url)
        .json(&resolve_body)
        .send()
        .await
        .expect("second resolve");
    assert_eq!(limited.status().as_u16(), 429);
    let body: ErrorResponse = limited.json().await.expect("429 json");
    assert_eq!(body.error, "rate_limited");

    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let metrics = fetch_metrics(&server.http_url).await;
    assert!(metrics.contains("fast_relay_rate_limited_total{scope=\"global\"} 1"));
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_request_body_is_rejected_with_413() {
    let dir = temp_dir();
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_max_request_body_bytes(128),
    )
    .await
    .expect("start combined");
    let authority = server.authority().expect("authority");
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops-body", None, 120)
        .expect("admin token")
        .0;
    let client = reqwest::Client::new();

    let oversized = RevokeRequest {
        endpoint_id: Some(ENDPOINT.to_owned()),
        lease_id: None,
        reason: "x".repeat(512),
    };
    let response = client
        .post(format!("{}/v1/admin/revoke", server.http_url))
        .bearer_auth(&admin_token)
        .json(&oversized)
        .send()
        .await
        .expect("oversized revoke request");
    assert_eq!(response.status().as_u16(), 413);

    let small = RevokeRequest {
        endpoint_id: Some(ENDPOINT.to_owned()),
        lease_id: None,
        reason: "ok".to_owned(),
    };
    let accepted = client
        .post(format!("{}/v1/admin/revoke", server.http_url))
        .bearer_auth(&admin_token)
        .json(&small)
        .send()
        .await
        .expect("small revoke request");
    assert_eq!(accepted.status().as_u16(), 200);
    server.shutdown().await;
}
