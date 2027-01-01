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
use relay_proto::{HandshakeMode, TokenScope};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, MuxConfig, MuxTunnel};
use support::{
    ENDPOINT, ResultExt as _, fetch_metrics, loopback_ephemeral, parse_metric, spawn_echo_server,
    temp_dir, wait_for,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn raw_single_stream_still_works_alongside_mux() {
    let dir = temp_dir();
    let echo = spawn_echo_server().await;
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_max_splices_per_endpoint(2),
    )
    .await
    .expect("start combined");
    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-compat", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-compat",
            Some(ENDPOINT),
            120,
        )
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

    let (_resolved, mut raw) = dialer.connect().await.expect("raw connect");
    assert_eq!(raw.mode(), HandshakeMode::Raw);
    let raw_payload = b"legacy-raw-single-stream";
    assert_eq!(support::roundtrip(&mut raw, raw_payload).await, raw_payload);

    let session = dialer
        .connect_mux()
        .await
        .expect("mux connect alongside raw");
    let mut mux_stream = session.open_stream().await.expect("open mux stream");
    let mux_payload = b"mux-stream-alongside-raw";
    mux_stream.write_all(mux_payload).await.expect("mux write");
    let mut mux_echo = vec![0_u8; mux_payload.len()];
    mux_stream
        .read_exact(&mut mux_echo)
        .await
        .expect("mux read");
    assert_eq!(mux_echo, mux_payload);

    // Both raw and mux traffic are still isolated and alive.
    assert_eq!(
        support::roundtrip(&mut raw, b"raw-still-alive").await,
        b"raw-still-alive"
    );
    let mux_payload2 = b"mux-still-alive";
    mux_stream
        .write_all(mux_payload2)
        .await
        .expect("mux write 2");
    let mut mux_echo2 = vec![0_u8; mux_payload2.len()];
    mux_stream
        .read_exact(&mut mux_echo2)
        .await
        .expect("mux read 2");
    assert_eq!(mux_echo2, mux_payload2);

    raw.close().await;
    drop(mux_stream);
    session.close().await;
    host.shutdown().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn mux_tunnel_lazily_reuses_and_rebuilds_single_splice() {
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
        .issue_token(TokenScope::HostControl, "host-tunnel", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-tunnel",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;
    let host = HostAgent::start(HostConfig::new(
        server.ws_url.clone(),
        host_token.clone(),
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host agent");
    let dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        client_token.clone(),
        ENDPOINT,
    ))
    .expect("dialer");
    let tunnel = MuxTunnel::new(dialer, MuxConfig::default());

    assert!(!tunnel.has_live_session().await, "tunnel must start lazily");
    let mut stream_a = tunnel.open_stream().await.expect("first tunnel stream");
    assert!(tunnel.has_live_session().await);
    stream_a
        .write_all(b"tunnel-a")
        .await
        .expect("tunnel a write");
    let mut echo_a = vec![0_u8; 8];
    stream_a
        .read_exact(&mut echo_a)
        .await
        .expect("tunnel a read");
    assert_eq!(&echo_a, b"tunnel-a");

    let mut streams = Vec::new();
    for index in 0..8_u8 {
        let mut stream = tunnel.open_stream().await.expect("shared tunnel stream");
        let payload = format!("tunnel-shared-{index}");
        stream
            .write_all(payload.as_bytes())
            .await
            .expect("tunnel write");
        let mut echoed = vec![0_u8; payload.len()];
        stream.read_exact(&mut echoed).await.expect("tunnel read");
        assert_eq!(echoed, payload.as_bytes());
        streams.push(stream);
    }
    let metrics = fetch_metrics(&server.http_url).await;
    assert_eq!(
        parse_metric(&metrics, "fast_relay_splices"),
        Some(1),
        "all tunnel streams must share one splice:\n{metrics}"
    );

    // Shut the host down: the cached mux splice dies and active streams get a
    // host-gone cascade.
    host.shutdown().await;
    wait_for(
        || async { !tunnel.has_live_session().await },
        "tunnel cached session closed after host shutdown",
    )
    .await;
    let mut probe = [0_u8; 8];
    let stream_err = tokio::time::timeout(Duration::from_secs(2), streams[0].read(&mut probe))
        .await
        .expect("stream error timeout after host shutdown")
        .expect_err("stream should fail after host shutdown");
    assert!(
        stream_err.to_string().contains("code=4404"),
        "expected host_gone 4404 cascade, got: {stream_err}"
    );
    wait_for(
        || async {
            parse_metric(&fetch_metrics(&server.http_url).await, "fast_relay_splices") == Some(0)
        },
        "cell splice gauge released after host shutdown",
    )
    .await;

    // Restart the host; the next open_stream lazily rebuilds the single splice.
    let host2 = HostAgent::start(HostConfig::new(
        server.ws_url.clone(),
        host_token,
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("restart host agent");
    let mut rebuilt = tunnel.open_stream().await.expect("rebuilt tunnel stream");
    assert!(tunnel.has_live_session().await);
    rebuilt
        .write_all(b"tunnel-rebuilt")
        .await
        .expect("rebuilt write");
    let mut rebuilt_echo = vec![0_u8; 14];
    rebuilt
        .read_exact(&mut rebuilt_echo)
        .await
        .expect("rebuilt read");
    assert_eq!(&rebuilt_echo, b"tunnel-rebuilt");
    let metrics = fetch_metrics(&server.http_url).await;
    assert_eq!(
        parse_metric(&metrics, "fast_relay_splices"),
        Some(1),
        "rebuilt tunnel should hold one splice:\n{metrics}"
    );

    tunnel.close().await;
    assert!(!tunnel.has_live_session().await);

    // Auth failures are surfaced normally to callers rather than retried away.
    let bad_dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        "not-a-valid-token",
        ENDPOINT,
    ))
    .expect("bad dialer");
    let bad_tunnel = MuxTunnel::new(bad_dialer, MuxConfig::default());
    let auth_error = bad_tunnel
        .open_stream()
        .await
        .expect_error("invalid token must fail tunnel open");
    assert!(
        matches!(auth_error.http_status(), Some(401 | 403)),
        "unexpected auth error: {auth_error:?}"
    );
    assert!(!bad_tunnel.has_live_session().await);

    host2.shutdown().await;
    server.shutdown().await;
}
