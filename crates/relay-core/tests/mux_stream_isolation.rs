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
use relay_proto::TokenScope;
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, ResetCode};
use support::{ENDPOINT, loopback_ephemeral, spawn_echo_server, temp_dir};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn half_close_and_reset_are_isolated_per_stream() {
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
        .issue_token(TokenScope::HostControl, "host-iso", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(TokenScope::ClientConnect, "client-iso", Some(ENDPOINT), 120)
        .expect("client token")
        .0;
    let host = HostAgent::start(HostConfig::new(
        server.ws_url.clone(),
        host_token,
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host agent");
    let dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        client_token,
        ENDPOINT,
    ))
    .expect("dialer");
    let session = dialer.connect_mux().await.expect("connect mux");

    // One stream half-closes its write side and still expects the echoed
    // response before EOF.
    let mut half = session.open_stream().await.expect("open half-close stream");
    let half_payload = b"half-close-request-9c2a";
    half.write_all(half_payload).await.expect("half write");
    half.shutdown().await.expect("half shutdown");

    // Another stream is actively aborted in the middle of traffic.
    let mut reset = session.open_stream().await.expect("open reset stream");
    reset
        .write_all(b"reset-stream-payload")
        .await
        .expect("reset write");
    let mut probe = [0_u8; 20];
    reset
        .read_exact(&mut probe)
        .await
        .expect("reset echo probe");
    assert_eq!(&probe, b"reset-stream-payload");
    reset.reset(ResetCode::Cancelled);
    let reset_read = tokio::time::timeout(Duration::from_secs(2), reset.read(&mut probe))
        .await
        .expect("reset read timeout")
        .expect_err("reset stream read should fail");
    assert!(
        reset_read.to_string().contains("Cancelled"),
        "unexpected reset read error: {reset_read}"
    );
    let reset_write = reset
        .write_all(b"after-reset")
        .await
        .expect_err("reset write should fail");
    assert!(
        reset_write.to_string().contains("Cancelled"),
        "unexpected reset write error: {reset_write}"
    );
    drop(reset);

    // Unrelated streams continue to round-trip normally.
    let mut steady = session.open_stream().await.expect("open steady stream");
    for index in 0..4 {
        let payload = format!("steady-stream-{index}-still-works").into_bytes();
        steady.write_all(&payload).await.expect("steady write");
        let mut echoed = vec![0_u8; payload.len()];
        steady.read_exact(&mut echoed).await.expect("steady read");
        assert_eq!(echoed, payload);
    }
    steady.shutdown().await.expect("steady shutdown");
    let mut steady_tail = Vec::new();
    steady
        .read_to_end(&mut steady_tail)
        .await
        .expect("steady read end");
    assert!(steady_tail.is_empty());

    // Half-closed stream receives the complete echoed body and EOF.
    let mut half_echoed = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), half.read_to_end(&mut half_echoed))
        .await
        .expect("half read timeout")
        .expect("half read");
    assert_eq!(half_echoed, half_payload);
    assert!(session.is_alive());

    // Dropping an unfinished stream also resets just that stream.
    let leftover = session.open_stream().await.expect("open leftover stream");
    let leftover_id = leftover.id();
    drop(leftover);
    let mut fresh = session.open_stream().await.expect("open after drop");
    assert!(fresh.id() > leftover_id);
    fresh
        .write_all(b"fresh-after-drop")
        .await
        .expect("fresh write");
    let mut fresh_echo = vec![0_u8; 16];
    fresh.read_exact(&mut fresh_echo).await.expect("fresh read");
    assert_eq!(&fresh_echo, b"fresh-after-drop");
    drop(fresh);

    session.close().await;
    host.shutdown().await;
    server.shutdown().await;
}
