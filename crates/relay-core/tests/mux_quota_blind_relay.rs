#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::collections::HashSet;
use std::time::Duration;

use pretty_assertions::assert_eq;
use relay_core::{ServerConfig, start_combined};
use relay_proto::{MuxFrame, TokenScope};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig};
use support::{
    ENDPOINT, contains_bytes, fetch_metrics, loopback_ephemeral, parse_metric, spawn_echo_server,
    temp_dir,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const STREAMS: usize = 20;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_mux_splice_carries_many_concurrent_streams_blindly() {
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
        .issue_token(TokenScope::HostControl, "host-mux", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(TokenScope::ClientConnect, "client-mux", Some(ENDPOINT), 120)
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
    let session = dialer.connect_mux().await.expect("connect mux splice");
    assert!(session.is_alive());

    let mut streams = Vec::with_capacity(STREAMS);
    let mut ids = HashSet::new();
    let mut payloads = Vec::with_capacity(STREAMS);
    for index in 0..STREAMS {
        let stream = session.open_stream().await.expect("open mux stream");
        assert!(
            ids.insert(stream.id()),
            "duplicate stream id {}",
            stream.id()
        );
        let marker = format!("mux-blind-secret-marker-{index:02}-7f3c1a");
        let payload = marker.repeat(200 + index).into_bytes();
        payloads.push(payload);
        streams.push(stream);
    }

    let mut tasks = Vec::with_capacity(STREAMS);
    for (stream, payload) in streams.into_iter().zip(payloads.iter().cloned()) {
        tasks.push(tokio::spawn(async move {
            let mut stream = stream;
            stream.write_all(&payload).await.expect("mux write");
            stream.shutdown().await.expect("mux half close");
            let mut echoed = Vec::with_capacity(payload.len());
            tokio::time::timeout(Duration::from_secs(8), stream.read_to_end(&mut echoed))
                .await
                .expect("mux read timeout")
                .expect("mux read");
            (echoed, payload)
        }));
    }
    for task in tasks {
        let (echoed, payload) = task.await.expect("stream task join");
        assert_eq!(echoed, payload);
    }

    // The Cell carries every logical stream over exactly one splice.
    let metrics = fetch_metrics(&server.http_url).await;
    assert_eq!(
        parse_metric(&metrics, "fast_relay_splices"),
        Some(1),
        "metrics:\n{metrics}"
    );
    let snapshot = server
        .traffic_snapshot()
        .expect("combined server exposes traffic observer");
    assert!(snapshot.total_bytes > 0);
    for index in 0..STREAMS {
        let marker = format!("mux-blind-secret-marker-{index:02}-7f3c1a");
        assert!(
            !snapshot
                .frames
                .iter()
                .any(|frame| contains_bytes(frame, marker.as_bytes())),
            "plaintext marker leaked into blindly relayed frames"
        );
    }
    // None of the frames observed by the Cell is a decodable mux frame, so
    // stream ids and control metadata stay inside the E2EE boundary.
    assert!(
        !snapshot
            .frames
            .iter()
            .any(|frame| MuxFrame::decode(frame).is_ok()),
        "mux frame metadata leaked to the Cell"
    );

    session.close().await;
    host.shutdown().await;
    server.shutdown().await;
}
