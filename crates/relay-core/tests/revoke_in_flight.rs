#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use relay_core::{ServerConfig, start_combined};
use relay_proto::TokenScope;
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, SdkError};
use support::{
    ENDPOINT, ResultExt as _, loopback_ephemeral, post_revoke, roundtrip, spawn_echo_server,
    temp_dir,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn in_flight_revoke_kicks_splice_and_rejects_old_lease() {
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
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops", None, 120)
        .expect("admin token")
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
    let resolved = dialer.resolve().await.expect("resolve");
    let mut stream = dialer
        .connect_resolved(&resolved)
        .await
        .expect("connect splice");
    assert_eq!(
        roundtrip(&mut stream, b"before-revoke").await,
        b"before-revoke"
    );

    let started = Instant::now();
    let revoked = post_revoke(&server.http_url, &admin_token, ENDPOINT).await;
    assert!(revoked.revoked);
    assert!(revoked.revoked_leases >= 1, "revoked={revoked:?}");
    assert!(revoked.notified_cells >= 1, "revoked={revoked:?}");
    assert!(revoked.kicked_splices >= 1, "revoked={revoked:?}");

    let kicked = tokio::time::timeout(Duration::from_secs(2), stream.recv())
        .await
        .expect("in-flight splice should be kicked promptly");
    let elapsed = started.elapsed();
    match kicked {
        Err(SdkError::Closed { code, .. }) => assert_eq!(code, 4001),
        other => panic!("expected close code 4001 after revoke, got {other:?}"),
    }
    assert!(
        elapsed < Duration::from_secs(2),
        "revocation took too long: {elapsed:?}"
    );

    // Reusing the revoked lease ticket must be rejected by the Cell.
    let error = dialer
        .connect_resolved(&resolved)
        .await
        .expect_error("revoked lease must be rejected");
    assert_eq!(error.http_status(), Some(401), "error={error:?}");

    // The endpoint itself stays available for new leases.
    let fresh = dialer.resolve().await.expect("fresh resolve");
    let mut stream2 = dialer
        .connect_resolved(&fresh)
        .await
        .expect("connect with fresh lease");
    assert_eq!(
        roundtrip(&mut stream2, b"after-revoke").await,
        b"after-revoke"
    );
    stream2.close().await;

    host.shutdown().await;
    server.shutdown().await;
}
