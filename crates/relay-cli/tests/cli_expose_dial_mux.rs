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

const CONNECTIONS: usize = 16;

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn cli_expose_dial_mux_carries_many_connections_over_one_splice() {
    let dir: TempDir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().to_string_lossy().into_owned();
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr("127.0.0.1:0".parse().expect("addr"))
            .with_data_dir(dir.path())
            .with_cell_id("cell-cli-mux")
            .with_max_splices_per_endpoint(1),
    )
    .await
    .expect("start combined");
    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(
            TokenScope::HostControl,
            "host-cli-mux",
            Some("echo@cli"),
            120,
        )
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-cli-mux",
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
        "--max-streams",
        "64",
    ]));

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
        "--max-streams",
        "64",
    ]));
    wait_for_tcp(dial_addr, "dial listener").await;

    let mut tasks = Vec::with_capacity(CONNECTIONS);
    for index in 0..CONNECTIONS {
        tasks.push(tokio::spawn(async move {
            let marker = format!("cli-mux-secret-marker-{index:02}-");
            let payload = marker.repeat(2000).into_bytes();
            assert!(payload.len() > 32 * 1024, "payload should span mux frames");
            let mut tcp = TcpStream::connect(dial_addr)
                .await
                .expect("connect dial listener");
            tcp.write_all(&payload).await.expect("write local payload");
            tcp.shutdown().await.expect("half-close local tcp");
            let mut echoed = Vec::with_capacity(payload.len());
            tokio::time::timeout(Duration::from_secs(15), tcp.read_to_end(&mut echoed))
                .await
                .expect("local echo timeout")
                .expect("local echo read");
            assert_eq!(echoed.len(), payload.len());
            assert_eq!(echoed, payload);
        }));
    }
    for task in tasks {
        tokio::time::timeout(Duration::from_secs(20), task)
            .await
            .expect("connection task timeout")
            .expect("connection task join");
    }

    let metrics = reqwest::Client::new()
        .get(format!("{}/metrics", server.http_url))
        .send()
        .await
        .expect("metrics request")
        .text()
        .await
        .expect("metrics body");
    assert!(
        metrics.contains("fast_relay_splices 1\n"),
        "all CLI connections must use one splice:\n{metrics}"
    );

    server.shutdown().await;
}
