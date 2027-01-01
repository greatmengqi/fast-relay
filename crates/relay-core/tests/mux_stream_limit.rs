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
use support::{ENDPOINT, WAIT_TIMEOUT, loopback_ephemeral, spawn_echo_server, temp_dir};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn echo_roundtrip(stream: &mut relay_sdk::MuxStream, payload: &[u8]) -> Vec<u8> {
    stream.write_all(payload).await.expect("stream write");
    let mut echoed = vec![0_u8; payload.len()];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut echoed))
        .await
        .expect("stream read timeout")
        .expect("stream read");
    echoed
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_stream_limit_rejects_excess_streams_without_killing_session() {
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
        .issue_token(TokenScope::HostControl, "host-limit", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-limit",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;
    let host = HostAgent::start(
        HostConfig::new(
            server.ws_url.clone(),
            host_token,
            ENDPOINT,
            echo.to_string(),
        )
        .with_max_concurrent_streams(3),
    )
    .await
    .expect("start host agent");
    let dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        client_token,
        ENDPOINT,
    ))
    .expect("dialer");
    let session = dialer.connect_mux().await.expect("connect mux");

    let mut active = Vec::new();
    for index in 0..3_u8 {
        let mut stream = session.open_stream().await.expect("open under limit");
        let payload = format!("under-limit-{index}");
        assert_eq!(
            echo_roundtrip(&mut stream, payload.as_bytes()).await,
            payload.as_bytes()
        );
        active.push(stream);
    }

    // The fourth concurrent stream is rejected by the host with a Reset; the
    // session and the three active streams survive.
    let mut excess = session.open_stream().await.expect("open client-side");
    let mut probe = [0_u8; 8];
    let read_err = tokio::time::timeout(Duration::from_secs(2), excess.read(&mut probe))
        .await
        .expect("excess read timeout")
        .expect_err("excess stream must be reset by host");
    assert!(
        read_err.to_string().contains("StreamLimitExceeded"),
        "expected StreamLimitExceeded reset, got: {read_err}"
    );
    drop(excess);
    assert!(session.is_alive());

    for (index, stream) in active.iter_mut().enumerate() {
        let payload = format!("still-active-{index}");
        assert_eq!(
            echo_roundtrip(stream, payload.as_bytes()).await,
            payload.as_bytes()
        );
    }

    // Freeing one slot allows a new stream to be accepted.
    let dropped = active.pop().expect("active stream");
    drop(dropped);
    let deadline = Instant::now() + WAIT_TIMEOUT;
    let mut replacement = loop {
        let mut candidate = session.open_stream().await.expect("open replacement");
        let payload = b"replacement-stream";
        let mut echoed = vec![0_u8; payload.len()];
        let accepted = match candidate.write_all(payload).await {
            Ok(()) => match tokio::time::timeout(
                Duration::from_millis(300),
                candidate.read_exact(&mut echoed),
            )
            .await
            {
                Ok(Ok(_)) if echoed == payload => true,
                Ok(Ok(_)) => panic!("replacement stream echoed unexpected bytes"),
                Ok(Err(err)) if err.to_string().contains("StreamLimitExceeded") => false,
                Ok(Err(err)) => panic!("replacement stream read failed: {err}"),
                Err(_) => false,
            },
            Err(err) if err.to_string().contains("StreamLimitExceeded") => false,
            Err(err) => panic!("replacement stream write failed: {err}"),
        };
        if accepted {
            break candidate;
        }
        drop(candidate);
        assert!(
            Instant::now() < deadline,
            "replacement stream never acquired freed host slot"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    assert_eq!(
        echo_roundtrip(&mut replacement, b"replacement-again").await,
        b"replacement-again"
    );
    drop(replacement);
    active.clear();

    // Client-side limit is also enforced locally without closing the session.
    session.close().await;
    let limited = dialer
        .connect_mux_with_config(relay_sdk::MuxConfig::default().with_max_concurrent_streams(2))
        .await
        .expect("connect limited mux");
    let stream_a = limited.open_stream().await.expect("open a");
    let stream_b = limited.open_stream().await.expect("open b");
    let error = limited
        .open_stream()
        .await
        .expect_err("third stream must exceed client limit");
    assert!(
        matches!(error, SdkError::StreamLimitExceeded { limit: 2 }),
        "unexpected limit error: {error:?}"
    );
    drop(stream_a);
    drop(stream_b);
    drop(limited);

    host.shutdown().await;
    server.shutdown().await;
}
