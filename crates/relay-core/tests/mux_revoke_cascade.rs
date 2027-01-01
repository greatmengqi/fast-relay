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
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, MuxConfig};
use support::{
    ENDPOINT, ResultExt as _, WAIT_TIMEOUT, loopback_ephemeral, post_revoke, spawn_echo_server,
    temp_dir, wait_for,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn in_flight_revoke_kicks_mux_session_and_all_streams() {
    let dir = temp_dir();
    let echo = spawn_echo_server().await;
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_max_splices_per_endpoint(1),
    )
    .await
    .expect("start combined");
    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-revoke", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-revoke",
            Some(ENDPOINT),
            120,
        )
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
    let resolved = dialer.resolve().await.expect("resolve mux lease");
    let session = dialer
        .connect_mux_resolved(&resolved, MuxConfig::default())
        .await
        .expect("connect mux splice");

    let mut streams = Vec::new();
    for index in 0..4_u8 {
        let mut stream = session.open_stream().await.expect("open active stream");
        let payload = format!("revoke-active-stream-{index}");
        stream
            .write_all(payload.as_bytes())
            .await
            .expect("write active");
        let mut echoed = vec![0_u8; payload.len()];
        stream.read_exact(&mut echoed).await.expect("read active");
        assert_eq!(echoed, payload.as_bytes());
        streams.push(stream);
    }

    let started = Instant::now();
    let revoked = post_revoke(&server.http_url, &admin_token, ENDPOINT).await;
    assert!(revoked.revoked);
    assert!(revoked.kicked_splices >= 1, "revoked={revoked:?}");

    wait_for(
        || async { !session.is_alive() },
        "mux session closed after revoke",
    )
    .await;
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "mux session revocation took too long: {elapsed:?}"
    );
    assert_eq!(session.closed_code(), Some(4001));

    for (index, mut stream) in streams.into_iter().enumerate() {
        let mut buffer = [0_u8; 16];
        let read_err = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buffer))
            .await
            .expect("stream read timeout after revoke")
            .expect_err("stream read must fail after revoke");
        let read_message = read_err.to_string();
        assert!(
            read_message.contains("code=4001") && read_message.contains("reason=revoked"),
            "stream {index} read error missing 4001/revoked: {read_message}"
        );

        let write_err =
            tokio::time::timeout(Duration::from_secs(2), stream.write_all(b"after-revoke"))
                .await
                .expect("stream write timeout after revoke")
                .expect_err("stream write must fail after revoke");
        let write_message = write_err.to_string();
        assert!(
            write_message.contains("code=4001") && write_message.contains("reason=revoked"),
            "stream {index} write error missing 4001/revoked: {write_message}"
        );
    }

    // The lease that backed the mux splice cannot reconnect.
    let error = dialer
        .connect_mux_resolved(&resolved, MuxConfig::default())
        .await
        .expect_error("revoked lease must be rejected for mux reconnect");
    assert_eq!(error.http_status(), Some(401), "error={error:?}");
    let raw_error = dialer
        .connect_resolved(&resolved)
        .await
        .expect_error("revoked lease must be rejected for raw reconnect");
    assert_eq!(raw_error.http_status(), Some(401), "error={raw_error:?}");

    // A fresh lease still works after revocation.
    let deadline = Instant::now() + WAIT_TIMEOUT;
    let fresh_session = loop {
        match dialer.resolve().await {
            Ok(fresh) => match dialer
                .connect_mux_resolved(&fresh, MuxConfig::default())
                .await
            {
                Ok(session) => break session,
                Err(error) if error.http_status() == Some(429) && Instant::now() < deadline => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
                Err(error) => panic!("fresh mux splice failed after revoke: {error:?}"),
            },
            Err(error) => panic!("fresh resolve failed after revoke: {error:?}"),
        }
    };
    let mut fresh_stream = fresh_session
        .open_stream()
        .await
        .expect("open fresh stream");
    fresh_stream
        .write_all(b"fresh-after-revoke")
        .await
        .expect("fresh write");
    let mut fresh_echo = vec![0_u8; 18];
    fresh_stream
        .read_exact(&mut fresh_echo)
        .await
        .expect("fresh read");
    assert_eq!(&fresh_echo, b"fresh-after-revoke");
    drop(fresh_stream);
    fresh_session.close().await;

    host.shutdown().await;
    server.shutdown().await;
}
