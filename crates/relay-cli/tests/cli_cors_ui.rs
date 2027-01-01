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
use std::process::{Command, Stdio};

use support::{BIN, ChildGuard, free_port, spawn_cli, wait_for_http};

fn write_ui_fixture(dir: &Path) {
    fs::create_dir_all(dir.join("assets")).expect("create fixture assets");
    fs::write(
        dir.join("index.html"),
        "<!doctype html><html><body>console fixture<script src=\"/ui/assets/app.js\"></script></body></html>",
    )
    .expect("write index.html");
    fs::write(dir.join("assets/app.js"), "console.log('fixture');").expect("write app.js");
}

fn spawn_cli_with_env(args: &[&str], envs: &[(&str, &str)]) -> ChildGuard {
    let mut command = Command::new(BIN);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in envs {
        command.env(key, value);
    }
    ChildGuard::new(command.spawn().expect("spawn fast-relay"))
}

#[tokio::test]
async fn cli_serve_ui_dir_and_cors_origin_flags() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("data");
    let ui_dir = dir.path().join("dist");
    write_ui_fixture(&ui_dir);
    let port = free_port();
    let http_url = format!("http://127.0.0.1:{port}");
    let origin = "http://console.example.test:5173";
    let _serve = ChildGuard::new(spawn_cli(&[
        "--data-dir",
        &data_dir.to_string_lossy(),
        "serve",
        "--role",
        "combined",
        "--listen",
        &format!("127.0.0.1:{port}"),
        "--cell-id",
        "cell-ui-cli",
        "--cors-origin",
        origin,
        "--ui-dir",
        &ui_dir.to_string_lossy(),
    ]));
    wait_for_http(&format!("{http_url}/healthz"), "serve /healthz").await;

    let client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("http client");
    let root = client
        .get(format!("{http_url}/"))
        .send()
        .await
        .expect("root");
    assert!(root.status().is_redirection());
    let ui = client
        .get(format!("{http_url}/ui"))
        .send()
        .await
        .expect("ui");
    assert_eq!(ui.status(), reqwest::StatusCode::OK);
    let html = ui.text().await.expect("html");
    assert!(html.contains("/ui/assets/app.js"));

    let health = client
        .get(format!("{http_url}/healthz"))
        .header(reqwest::header::ORIGIN, origin)
        .send()
        .await
        .expect("health with origin");
    assert_eq!(
        health
            .headers()
            .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|value| value.to_str().ok()),
        Some(origin)
    );

    let preflight = client
        .request(
            reqwest::Method::OPTIONS,
            format!("{http_url}/v1/admin/status"),
        )
        .header(reqwest::header::ORIGIN, origin)
        .header(reqwest::header::ACCESS_CONTROL_REQUEST_METHOD, "GET")
        .header(
            reqwest::header::ACCESS_CONTROL_REQUEST_HEADERS,
            "authorization, x-fast-relay-admin-secret",
        )
        .send()
        .await
        .expect("preflight");
    assert_eq!(preflight.status(), reqwest::StatusCode::NO_CONTENT);
    assert_eq!(
        preflight
            .headers()
            .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|value| value.to_str().ok()),
        Some(origin)
    );
}

#[tokio::test]
async fn cli_serve_toml_and_env_configure_ui_and_cors() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("data");
    let ui_dir = dir.path().join("dist");
    write_ui_fixture(&ui_dir);
    let port = free_port();
    let http_url = format!("http://127.0.0.1:{port}");
    let origin = "http://env-console.example.test";
    let config_path = dir.path().join("fast-relay.toml");
    fs::write(
        &config_path,
        format!(
            "role = \"combined\"\nlisten = \"127.0.0.1:{port}\"\ncell_id = \"cell-toml\"\nui_dir = {:?}\n",
            ui_dir.to_string_lossy()
        ),
    )
    .expect("write config");
    let _serve = spawn_cli_with_env(
        &[
            "--data-dir",
            &data_dir.to_string_lossy(),
            "serve",
            "--config",
            &config_path.to_string_lossy(),
        ],
        &[("FAST_RELAY_CORS_ORIGIN", origin)],
    );
    wait_for_http(&format!("{http_url}/healthz"), "serve /healthz").await;

    let client = reqwest::Client::new();
    let ui = client
        .get(format!("{http_url}/ui"))
        .header(reqwest::header::ORIGIN, origin)
        .send()
        .await
        .expect("ui");
    assert_eq!(ui.status(), reqwest::StatusCode::OK);
    assert_eq!(
        ui.headers()
            .get(reqwest::header::ACCESS_CONTROL_ALLOW_ORIGIN)
            .and_then(|value| value.to_str().ok()),
        Some(origin)
    );
    let html = ui.text().await.expect("html");
    assert!(html.contains("console fixture"));
}
