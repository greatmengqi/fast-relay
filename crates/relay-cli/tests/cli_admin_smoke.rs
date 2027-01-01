#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use pretty_assertions::assert_eq;
use relay_proto::{AdminStatusResponse, DrainResponse, RevokeResponse};
use support::{ChildGuard, free_port, run_cli, spawn_cli, wait_for_http};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_serve_token_status_revoke_drain() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().to_string_lossy().into_owned();

    let admin = run_cli(&[
        "--data-dir",
        &data_dir,
        "token",
        "issue",
        "--scope",
        "admin",
        "--subject",
        "ops",
        "--ttl",
        "300",
    ]);
    assert_eq!(admin["scope"], "admin");
    assert_eq!(admin["subject"], "ops");
    let admin_token = admin["token"].as_str().expect("admin token").to_owned();
    assert_eq!(admin_token.split('.').count(), 3);

    let host = run_cli(&[
        "--data-dir",
        &data_dir,
        "token",
        "issue",
        "--scope",
        "host",
        "--endpoint",
        "echo@cli",
        "--subject",
        "host-cli",
    ]);
    assert_eq!(host["endpoint"], "echo@cli");
    let client = run_cli(&[
        "--data-dir",
        &data_dir,
        "token",
        "issue",
        "--scope",
        "client",
        "--endpoint",
        "echo@cli",
        "--subject",
        "client-cli",
    ]);
    assert_eq!(client["endpoint"], "echo@cli");

    // `fast-relay serve` using the same data dir (same ES256 signing key).
    let port = free_port();
    let http_url = format!("http://127.0.0.1:{port}");
    let _serve = ChildGuard::new(spawn_cli(&[
        "--data-dir",
        &data_dir,
        "serve",
        "--role",
        "combined",
        "--listen",
        &format!("127.0.0.1:{port}"),
        "--cell-id",
        "cell-cli",
    ]));
    wait_for_http(&format!("{http_url}/healthz"), "serve /healthz").await;

    let status_json = run_cli(&[
        "--director",
        &http_url,
        "--admin-token",
        &admin_token,
        "status",
    ]);
    let status: AdminStatusResponse = serde_json::from_value(status_json).expect("status response");
    assert_eq!(status.role, "combined");
    assert_eq!(status.cells.len(), 1);
    assert_eq!(status.cells[0].cell_id, "cell-cli");

    let revoke_json = run_cli(&[
        "--director",
        &http_url,
        "--admin-token",
        &admin_token,
        "revoke",
        "--endpoint",
        "echo@cli",
        "--reason",
        "cli-smoke",
    ]);
    let revoke: RevokeResponse = serde_json::from_value(revoke_json).expect("revoke response");
    assert_eq!(revoke.revoked_leases, 0);

    let drain_json = run_cli(&[
        "--director",
        &http_url,
        "--admin-token",
        &admin_token,
        "cell",
        "drain",
        "cell-cli",
        "--deadline-ms",
        "1000",
    ]);
    let drain: DrainResponse = serde_json::from_value(drain_json).expect("drain response");
    assert_eq!(drain.cell_id, "cell-cli");
    assert!(drain.draining);
    assert!(drain.notified_cell);
}
