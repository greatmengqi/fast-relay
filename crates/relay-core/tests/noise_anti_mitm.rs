#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use pretty_assertions::assert_eq;
use relay_core::{ServerConfig, start_combined};
use relay_proto::TokenScope;
use relay_sdk::{
    ClientConfig, ClientDialer, HostAgent, HostConfig, HostIdentity, HostIdentityPin, SdkError,
};
use support::{
    ENDPOINT, ResultExt as _, contains_bytes, loopback_ephemeral, roundtrip, spawn_echo_server,
    temp_dir,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn noise_xx_rejects_wrong_host_pin_and_keeps_traffic_blind() {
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
        .issue_token(TokenScope::HostControl, "host-noise", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-noise",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;

    let identity_path = dir.path().join("host-identity.key");
    let identity = HostIdentity::load_or_create(&identity_path).expect("host identity");
    let host = HostAgent::start(
        HostConfig::new(
            server.ws_url.clone(),
            host_token,
            ENDPOINT,
            echo.to_string(),
        )
        .with_identity(identity.clone()),
    )
    .await
    .expect("start host agent");
    let pinned_hex = identity.public_key_hex();
    assert_eq!(host.public_key_hex(), pinned_hex);
    assert_eq!(pinned_hex.len(), 64);

    let wrong_pin_dialer = ClientDialer::new(
        ClientConfig::new(server.http_url.clone(), client_token.clone(), ENDPOINT)
            .with_host_public_key([0x5a; 32]),
    )
    .expect("wrong pin dialer");
    let mismatch = wrong_pin_dialer
        .connect()
        .await
        .expect_error("wrong host pin must fail handshake");
    assert!(
        matches!(&mismatch, SdkError::HostKeyMismatch { .. }),
        "expected HostKeyMismatch, got {mismatch:?}"
    );
    let SdkError::HostKeyMismatch { expected, actual } = mismatch else {
        unreachable!("matched HostKeyMismatch above");
    };
    assert_eq!(expected, "5a".repeat(32));
    assert_eq!(actual, pinned_hex);

    let pin = HostIdentityPin::from_hex(&pinned_hex).expect("parse pinned hex");
    let dialer = ClientDialer::new(
        ClientConfig::new(server.http_url.clone(), client_token, ENDPOINT).with_host_pin(pin),
    )
    .expect("pinned dialer");
    let mut stream = dialer.connect().await.expect("pinned connect").1;
    let marker = b"noise-xx-blind-marker-9c2e";
    assert_eq!(roundtrip(&mut stream, marker).await, marker);
    stream.close().await;

    let snapshot = server
        .traffic_snapshot()
        .expect("combined server exposes traffic observer");
    assert!(!snapshot.frames.is_empty());
    assert!(
        !snapshot
            .frames
            .iter()
            .any(|frame| contains_bytes(frame, marker)),
        "plaintext marker leaked into relayed frames"
    );

    let reloaded = HostIdentity::load_or_create(&identity_path).expect("reload identity");
    assert_eq!(reloaded.public_key_hex(), pinned_hex);

    host.shutdown().await;
    server.shutdown().await;
}
