#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use relay_core::{Role, ServerConfig, start_combined};
use support::{loopback_ephemeral, temp_dir};

#[tokio::test]
async fn embedded_noc_console_is_served() {
    let data_dir = temp_dir();
    let server = start_combined(
        ServerConfig::default()
            .with_role(Role::Combined)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(data_dir.path())
            .with_internal_secret("ui-test-internal-secret"),
    )
    .await
    .expect("start combined server");

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("http client");

    let root = client
        .get(format!("{}/", server.http_url))
        .send()
        .await
        .expect("GET /");
    assert!(root.status().is_redirection());
    assert_eq!(
        root.headers()
            .get(reqwest::header::LOCATION)
            .and_then(|value| value.to_str().ok()),
        Some("/ui")
    );

    let index = client
        .get(format!("{}/ui", server.http_url))
        .send()
        .await
        .expect("GET /ui");
    assert_eq!(index.status(), reqwest::StatusCode::OK);
    assert!(
        index
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/html"))
    );
    let html = index.text().await.expect("html body");
    assert!(html.contains("/ui/assets/app.js"));
    assert!(html.contains("/ui/assets/app.css"));

    let script = client
        .get(format!("{}/ui/assets/app.js", server.http_url))
        .send()
        .await
        .expect("GET app.js");
    assert_eq!(script.status(), reqwest::StatusCode::OK);
    assert!(
        script
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/javascript"))
    );
    let js = script.text().await.expect("js body");
    assert!(js.contains("NOC TELEMETRY CONTROL ROOM"));
    assert!(js.contains("FAST RELAY · DIRECTOR CONSOLE"));
    assert!(js.contains("LIVE EVENT FEED"));
    assert!(js.contains("PROMETHEUS TRENDS"));
    assert!(js.contains("ADMIN API PLAYGROUND"));
    assert!(!js.contains("VARIANT A"));

    let css = client
        .get(format!("{}/ui/assets/app.css", server.http_url))
        .send()
        .await
        .expect("GET app.css");
    assert_eq!(css.status(), reqwest::StatusCode::OK);
    assert!(
        css.headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/css"))
    );

    server.shutdown().await;
}

#[tokio::test]
async fn director_cell_metrics_proxy_requires_admin_and_returns_cell_metrics() {
    use relay_core::{start_cell, start_director};
    use relay_proto::TokenScope;
    use support::{fetch_status, wait_for};

    let dir_director = temp_dir();
    let dir_cell = temp_dir();
    let internal_secret = "ui-proxy-internal-secret";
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
    let cell = start_cell(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir_cell.path())
            .with_cell_id("cell-1")
            .with_director_url(director.http_url.clone())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(100),
    )
    .await
    .expect("start cell-1");

    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status.cells.len() == 1
        },
        "one cell registered with director",
    )
    .await;

    let client = reqwest::Client::new();
    let metrics_url = format!("{}/v1/admin/cells/cell-1/metrics", director.http_url);
    let unauthorized = client
        .get(&metrics_url)
        .send()
        .await
        .expect("unauthenticated metrics request");
    assert_eq!(unauthorized.status(), reqwest::StatusCode::UNAUTHORIZED);

    let proxied = client
        .get(&metrics_url)
        .bearer_auth(&admin_token)
        .send()
        .await
        .expect("proxied metrics request");
    assert_eq!(proxied.status(), reqwest::StatusCode::OK);
    assert!(
        proxied
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| value.starts_with("text/plain"))
    );
    let body = proxied.text().await.expect("proxied metrics body");
    assert!(body.contains("fast_relay_splices"));
    assert!(body.contains("fast_relay_splice_bytes_relayed_total"));

    let unknown = client
        .get(format!(
            "{}/v1/admin/cells/missing-cell/metrics",
            director.http_url
        ))
        .bearer_auth(&admin_token)
        .send()
        .await
        .expect("unknown cell metrics request");
    assert_eq!(unknown.status(), reqwest::StatusCode::NOT_FOUND);

    cell.shutdown().await;
    director.shutdown().await;
}
