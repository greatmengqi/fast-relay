#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::fs;
use std::path::Path;

use relay_core::{Role, ServerConfig, start_combined, start_director};
use support::{loopback_ephemeral, temp_dir};

fn write_ui_fixture(dir: &Path) {
    fs::create_dir_all(dir.join("assets")).expect("create fixture assets");
    fs::write(
        dir.join("index.html"),
        "<!doctype html><html><head><link rel=\"stylesheet\" href=\"/ui/assets/app.css\"></head>\
         <body><div id=\"root\"></div><script type=\"module\" src=\"/ui/assets/app.js\"></script></body></html>",
    )
    .expect("write index.html");
    fs::write(
        dir.join("assets/app.js"),
        "console.log(\"FAST RELAY CONSOLE FIXTURE\");",
    )
    .expect("write app.js");
    fs::write(dir.join("assets/app.css"), "body { background: #090d14; }").expect("write app.css");
}

fn header_value(response: &reqwest::Response, name: reqwest::header::HeaderName) -> Option<&str> {
    response
        .headers()
        .get(name)
        .and_then(|value| value.to_str().ok())
}

fn assert_html_security_headers(response: &reqwest::Response) {
    let csp = header_value(response, reqwest::header::CONTENT_SECURITY_POLICY)
        .expect("HTML response must include Content-Security-Policy");
    assert!(csp.contains("default-src 'self'"));
    assert!(csp.contains("script-src 'self'"));
    assert!(csp.contains("style-src 'self' 'unsafe-inline'"));
    assert!(csp.contains("connect-src 'self' http: https: ws: wss:"));
    assert_eq!(
        header_value(response, reqwest::header::X_FRAME_OPTIONS),
        Some("DENY")
    );
    assert_eq!(
        header_value(response, reqwest::header::REFERRER_POLICY),
        Some("no-referrer")
    );
}

#[tokio::test]
async fn ui_dir_serves_console_and_root_redirect_without_embedding() {
    let data_dir = temp_dir();
    let ui_dir = temp_dir();
    write_ui_fixture(ui_dir.path());
    let server = start_combined(
        ServerConfig::default()
            .with_role(Role::Combined)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(data_dir.path())
            .with_internal_secret("ui-dir-test-internal-secret")
            .with_ui_dir(ui_dir.path()),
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

    for path in ["/ui", "/ui/"] {
        let index = client
            .get(format!("{}{path}", server.http_url))
            .send()
            .await
            .expect("GET ui index");
        assert_eq!(index.status(), reqwest::StatusCode::OK, "{path}");
        assert_html_security_headers(&index);
        assert!(
            header_value(&index, reqwest::header::CONTENT_TYPE)
                .is_some_and(|value| value.starts_with("text/html"))
        );
        assert_eq!(
            header_value(&index, reqwest::header::CACHE_CONTROL),
            Some("no-cache")
        );
        let html = index.text().await.expect("html body");
        assert!(html.contains("/ui/assets/app.js"));
    }

    let script = client
        .get(format!("{}/ui/assets/app.js", server.http_url))
        .send()
        .await
        .expect("GET app.js");
    assert_eq!(script.status(), reqwest::StatusCode::OK);
    assert!(
        header_value(&script, reqwest::header::CONTENT_TYPE)
            .is_some_and(|value| value.starts_with("text/javascript"))
    );
    assert!(
        header_value(&script, reqwest::header::X_CONTENT_TYPE_OPTIONS)
            .is_some_and(|value| value == "nosniff")
    );
    let js = script.text().await.expect("js body");
    assert!(js.contains("FAST RELAY CONSOLE FIXTURE"));

    let css = client
        .get(format!("{}/ui/assets/app.css", server.http_url))
        .send()
        .await
        .expect("GET app.css");
    assert_eq!(css.status(), reqwest::StatusCode::OK);
    assert!(
        header_value(&css, reqwest::header::CONTENT_TYPE)
            .is_some_and(|value| value.starts_with("text/css"))
    );

    let spa_route = client
        .get(format!("{}/ui/cells/cell-1", server.http_url))
        .send()
        .await
        .expect("GET SPA route");
    assert_eq!(spa_route.status(), reqwest::StatusCode::OK);
    assert_html_security_headers(&spa_route);
    let fallback = spa_route.text().await.expect("fallback body");
    assert!(fallback.contains("/ui/assets/app.js"));

    let missing_asset = client
        .get(format!("{}/ui/assets/missing.js", server.http_url))
        .send()
        .await
        .expect("GET missing asset");
    assert_eq!(missing_asset.status(), reqwest::StatusCode::NOT_FOUND);

    let traversal = client
        .get(format!("{}/ui/%2e%2e/%2e%2e/Cargo.toml", server.http_url))
        .send()
        .await
        .expect("GET traversal attempt");
    assert_eq!(traversal.status(), reqwest::StatusCode::NOT_FOUND);

    server.shutdown().await;
}

#[tokio::test]
async fn without_ui_dir_no_ui_routes_are_mounted() {
    let data_dir = temp_dir();
    let server = start_combined(
        ServerConfig::default()
            .with_role(Role::Combined)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(data_dir.path())
            .with_internal_secret("ui-none-test-internal-secret"),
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
    assert_eq!(root.status(), reqwest::StatusCode::NOT_FOUND);
    let ui = client
        .get(format!("{}/ui", server.http_url))
        .send()
        .await
        .expect("GET /ui");
    assert_eq!(ui.status(), reqwest::StatusCode::NOT_FOUND);
    let health = client
        .get(format!("{}/healthz", server.http_url))
        .send()
        .await
        .expect("GET /healthz");
    assert_eq!(health.status(), reqwest::StatusCode::OK);

    server.shutdown().await;
}

#[tokio::test]
async fn cors_origin_headers_and_preflight_are_configurable() {
    let data_dir = temp_dir();
    let origin = "http://console.example.test:5173";
    let server = start_director(
        ServerConfig::default()
            .with_role(Role::Director)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(data_dir.path())
            .with_internal_secret("cors-test-internal-secret")
            .with_cors_origin(origin),
    )
    .await
    .expect("start director");
    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("http client");

    let health = client
        .get(format!("{}/healthz", server.http_url))
        .header(reqwest::header::ORIGIN, origin)
        .send()
        .await
        .expect("GET healthz with origin");
    assert_eq!(health.status(), reqwest::StatusCode::OK);
    assert_eq!(
        header_value(&health, reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN),
        Some(origin)
    );
    assert!(
        header_value(&health, reqwest::header::VARY).is_some_and(|value| value.contains("Origin"))
    );

    let jwks = client
        .get(format!("{}/v1/jwks.json", server.http_url))
        .header(reqwest::header::ORIGIN, origin)
        .send()
        .await
        .expect("GET jwks with origin");
    assert_eq!(jwks.status(), reqwest::StatusCode::OK);
    assert_eq!(
        header_value(&jwks, reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN),
        Some(origin)
    );

    let preflight = client
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/v1/admin/status", server.http_url),
        )
        .header(reqwest::header::ORIGIN, origin)
        .header(reqwest::header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
        .header(
            reqwest::header::ACCESS_CONTROL_REQUEST_HEADERS,
            "authorization, content-type, x-fast-relay-admin-secret",
        )
        .send()
        .await
        .expect("OPTIONS preflight");
    assert_eq!(preflight.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(
        header_value(&preflight, reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN),
        Some(origin)
    );
    assert!(
        header_value(&preflight, reqwest::header::ACCESS_CONTROL_ALLOW_METHODS)
            .is_some_and(|value| value.contains("POST") && value.contains("GET"))
    );
    assert!(
        header_value(&preflight, reqwest::header::ACCESS_CONTROL_ALLOW_HEADERS)
            .is_some_and(|value| value.contains("x-fast-relay-admin-secret"))
    );

    let denied = client
        .get(format!("{}/healthz", server.http_url))
        .header(reqwest::header::ORIGIN, "http://evil.example.test")
        .send()
        .await
        .expect("GET healthz with denied origin");
    assert_eq!(denied.status(), reqwest::StatusCode::OK);
    assert_eq!(
        header_value(&denied, reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN),
        None
    );

    let no_origin = client
        .get(format!("{}/healthz", server.http_url))
        .send()
        .await
        .expect("GET healthz without origin");
    assert_eq!(
        header_value(&no_origin, reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN),
        None
    );

    server.shutdown().await;
}

#[tokio::test]
async fn cors_accepts_electron_desktop_scheme_origin() {
    let data_dir = temp_dir();
    let origin = "fast-relay-console://app";
    let server = start_director(
        ServerConfig::default()
            .with_role(Role::Director)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(data_dir.path())
            .with_internal_secret("cors-desktop-scheme-secret")
            .with_cors_origin(origin),
    )
    .await
    .expect("start director with desktop scheme origin");
    let client = reqwest::Client::new();

    let preflight = client
        .request(
            reqwest::Method::OPTIONS,
            format!("{}/v1/admin/status", server.http_url),
        )
        .header(reqwest::header::ORIGIN, origin)
        .header(reqwest::header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
        .send()
        .await
        .expect("OPTIONS preflight for desktop origin");
    assert_eq!(preflight.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(
        header_value(&preflight, reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN),
        Some(origin)
    );

    let health = client
        .get(format!("{}/healthz", server.http_url))
        .header(reqwest::header::ORIGIN, origin)
        .send()
        .await
        .expect("GET healthz for desktop origin");
    assert_eq!(health.status(), reqwest::StatusCode::OK);
    assert_eq!(
        header_value(&health, reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN),
        Some(origin)
    );
    server.shutdown().await;
}

#[tokio::test]
async fn cors_is_disabled_by_default_and_wildcard_is_rejected() {
    let data_dir = temp_dir();
    let server = start_director(
        ServerConfig::default()
            .with_role(Role::Director)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(data_dir.path())
            .with_internal_secret("cors-default-test-internal-secret"),
    )
    .await
    .expect("start director");
    let client = reqwest::Client::new();
    let response = client
        .get(format!("{}/healthz", server.http_url))
        .header(reqwest::header::ORIGIN, "http://console.example.test")
        .send()
        .await
        .expect("GET healthz");
    assert_eq!(
        header_value(&response, reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN),
        None
    );
    server.shutdown().await;

    let wildcard_dir = temp_dir();
    let err = start_director(
        ServerConfig::default()
            .with_role(Role::Director)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(wildcard_dir.path())
            .with_internal_secret("cors-wildcard-test-internal-secret")
            .with_cors_origin("*"),
    )
    .await
    .err()
    .expect("wildcard origin must fail");
    assert!(err.to_string().contains("wildcard"));
}

#[tokio::test]
async fn invalid_ui_dir_is_rejected_at_startup() {
    let data_dir = temp_dir();
    let missing = temp_dir();
    let missing_path = missing.path().join("does-not-exist");
    let err = start_combined(
        ServerConfig::default()
            .with_role(Role::Combined)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(data_dir.path())
            .with_internal_secret("ui-invalid-test-internal-secret")
            .with_ui_dir(missing_path),
    )
    .await
    .err()
    .expect("missing ui dir must fail");
    assert!(err.to_string().contains("ui_dir"));

    let empty_ui = temp_dir();
    let data_dir_two = temp_dir();
    let err = start_combined(
        ServerConfig::default()
            .with_role(Role::Combined)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(data_dir_two.path())
            .with_internal_secret("ui-empty-test-internal-secret")
            .with_ui_dir(empty_ui.path()),
    )
    .await
    .err()
    .expect("ui dir without index must fail");
    assert!(err.to_string().contains("index.html"));
}

#[tokio::test]
async fn director_cell_metrics_proxy_requires_admin_and_returns_cell_metrics() {
    use relay_core::start_cell;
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
