#![allow(clippy::expect_used, clippy::unwrap_used, clippy::panic)]

//! CLI smoke tests that execute the real `fast-relay` binary.

use std::net::{SocketAddr, TcpListener as StdTcpListener};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use relay_core::{ServerConfig, start_combined};
use relay_proto::{AdminStatusResponse, DrainResponse, RevokeResponse, TokenScope};
use serde_json::Value;
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const BIN: &str = env!("CARGO_BIN_EXE_fast-relay");

fn run_cli(args: &[&str]) -> Value {
    let output = Command::new(BIN)
        .args(args)
        .output()
        .expect("spawn fast-relay");
    assert!(
        output.status.success(),
        "fast-relay {args:?} failed with {:?}\nstdout: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("cli stdout must be JSON")
}

fn free_port() -> u16 {
    let listener = StdTcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
    listener.local_addr().expect("local addr").port()
}

fn spawn_cli(args: &[&str]) -> Child {
    Command::new(BIN)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn fast-relay")
}

async fn wait_for_http(url: &str, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(8);
    let client = reqwest::Client::new();
    loop {
        if let Ok(response) = client.get(url).send().await
            && response.status().is_success()
        {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn wait_for_tcp(addr: SocketAddr, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if TcpStream::connect(addr).await.is_ok() {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

struct ChildGuard(Child);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn start_echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo");
    let addr = listener.local_addr().expect("echo addr");
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let (mut reader, mut writer) = socket.into_split();
                let _ = tokio::io::copy(&mut reader, &mut writer).await;
            });
        }
    });
    addr
}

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
    let _serve = ChildGuard(spawn_cli(&[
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_expose_and_dial_roundtrip() {
    let dir: TempDir = tempfile::tempdir().expect("tempdir");
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr("127.0.0.1:0".parse().expect("addr"))
            .with_data_dir(dir.path())
            .with_cell_id("cell-cli-dial"),
    )
    .await
    .expect("start combined");
    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-cli", Some("echo@cli"), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-cli",
            Some("echo@cli"),
            120,
        )
        .expect("client token")
        .0;

    let echo_addr = start_echo_server().await;
    let _expose = ChildGuard(spawn_cli(&[
        "expose",
        "--endpoint",
        "echo@cli",
        "--target",
        &echo_addr.to_string(),
        "--cell",
        &server.ws_url,
        "--token",
        &host_token,
    ]));

    // Wait until the host has registered on the cell.
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        if let Some(cell) = server.cell_state()
            && cell
                .endpoint_ids()
                .iter()
                .any(|endpoint| endpoint == "echo@cli")
        {
            break;
        }
        assert!(Instant::now() < deadline, "host did not register");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let dial_port = free_port();
    let dial_addr: SocketAddr = format!("127.0.0.1:{dial_port}").parse().expect("dial addr");
    let _dial = ChildGuard(spawn_cli(&[
        "--director",
        &server.http_url,
        "dial",
        "--endpoint",
        "echo@cli",
        "--listen",
        &dial_addr.to_string(),
        "--token",
        &client_token,
    ]));
    wait_for_tcp(dial_addr, "dial listener").await;

    let mut tcp = TcpStream::connect(dial_addr).await.expect("connect dial");
    let payload = b"hello-fast-relay-cli-dial";
    tcp.write_all(payload).await.expect("write dial payload");
    let mut echoed = vec![0_u8; payload.len()];
    tokio::time::timeout(Duration::from_secs(5), tcp.read_exact(&mut echoed))
        .await
        .expect("echo timeout")
        .expect("echo read");
    assert_eq!(echoed, payload);
    drop(tcp);

    server.shutdown().await;
}
