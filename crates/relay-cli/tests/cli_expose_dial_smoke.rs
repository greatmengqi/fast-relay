#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use relay_core::{ServerConfig, start_combined};
use relay_proto::TokenScope;
use support::{ChildGuard, free_port, spawn_cli, start_echo_server, wait_for_tcp};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn cli_expose_and_dial_roundtrip() {
    let dir: TempDir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().to_string_lossy().into_owned();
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
    let _expose = ChildGuard::new(spawn_cli(&[
        "--data-dir",
        &data_dir,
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
    let _dial = ChildGuard::new(spawn_cli(&[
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
