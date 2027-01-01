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
use relay_proto::{TokenScope, now_unix_ms};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig};
use support::{
    ENDPOINT, contains_bytes, loopback_ephemeral, roundtrip, spawn_echo_server, temp_dir,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn combined_e2ee_blind_relay() {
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
        .issue_token(TokenScope::HostControl, "host-a", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(TokenScope::ClientConnect, "client-a", Some(ENDPOINT), 120)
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
    assert_eq!(host.endpoint_id(), ENDPOINT);
    assert_eq!(host.cell_id(), "cell-local");

    let dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        client_token,
        ENDPOINT,
    ))
    .expect("dialer");

    let resolved = dialer.resolve().await.expect("resolve");
    assert_eq!(resolved.endpoint_id, ENDPOINT);
    assert_eq!(resolved.cell_id, "cell-local");
    assert!(resolved.epoch >= 1);
    assert!(resolved.expires_at_unix_ms > now_unix_ms());

    let mut stream = dialer
        .connect_resolved(&resolved)
        .await
        .expect("connect splice");
    let marker = b"blind-relay-secret-marker-7f3c1a";
    let echoed = roundtrip(&mut stream, marker).await;
    assert_eq!(echoed, marker);

    // Payloads larger than one record must be chunked, encrypted and reassembled.
    let big: Vec<u8> = (0..100_000)
        .map(|index| b"0123456789abcdef"[index % 16])
        .collect();
    stream.send(&big).await.expect("send big payload");
    let mut reassembled = Vec::with_capacity(big.len());
    while reassembled.len() < big.len() {
        let chunk = tokio::time::timeout(Duration::from_secs(5), stream.recv())
            .await
            .expect("big echo timeout")
            .expect("big echo error")
            .expect("big echo closed unexpectedly");
        reassembled.extend_from_slice(&chunk);
    }
    assert_eq!(reassembled, big);

    // The Cell only ever observed ciphertext frames: the plaintext marker must
    // not appear in any frame captured by the traffic observer.
    let snapshot = server
        .traffic_snapshot()
        .expect("combined server exposes traffic observer");
    assert!(snapshot.total_bytes > u64::try_from(marker.len()).expect("len"));
    assert!(!snapshot.frames.is_empty());
    assert!(
        !snapshot
            .frames
            .iter()
            .any(|frame| contains_bytes(frame, marker)),
        "plaintext marker leaked into blindly relayed frames"
    );
    // Handshake frames are visible to the Cell, but they are JSON metadata only.
    assert!(snapshot.total_bytes >= u64::try_from(big.len()).expect("len"));

    stream.close().await;
    host.shutdown().await;
    server.shutdown().await;
}
