#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use relay_core::{ServerConfig, start_combined};
use relay_proto::{DrainResponse, TokenScope};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, MuxConfig};
use serde_json::json;
use support::{ENDPOINT, loopback_ephemeral, spawn_echo_server, temp_dir, wait_for};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const STREAM_COUNT: usize = 32;
const LOAD_CHUNK_BYTES: usize = 4_096;
const LOAD_MIN_BYTES: u64 = 4 * 1_024 * 1_024;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn in_flight_mux_drain_under_load_delivers_close_4002_to_every_stream() {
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
        .issue_token(
            TokenScope::HostControl,
            "host-drain-load",
            Some(ENDPOINT),
            120,
        )
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-drain-load",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops-drain-load", None, 120)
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

    let mut streams = Vec::with_capacity(STREAM_COUNT);
    for index in 0..STREAM_COUNT {
        let mut stream = session.open_stream().await.expect("open active stream");
        let payload = format!("drain-load-{index:02}");
        tokio::time::timeout(Duration::from_secs(5), async {
            stream
                .write_all(payload.as_bytes())
                .await
                .expect("warmup write");
            let mut echoed = vec![0_u8; payload.len()];
            stream.read_exact(&mut echoed).await.expect("warmup read");
            assert_eq!(echoed, payload.as_bytes());
        })
        .await
        .expect("stream warmup timeout");
        streams.push(stream);
    }

    let sent = Arc::new(AtomicU64::new(0));
    let echoed = Arc::new(AtomicU64::new(0));
    let mut load_tasks = Vec::with_capacity(STREAM_COUNT * 2);
    for stream in streams {
        let (mut reader, mut writer) = stream.into_split();

        let sent_counter = Arc::clone(&sent);
        load_tasks.push(tokio::spawn(async move {
            let chunk = [0x5A_u8; LOAD_CHUNK_BYTES];
            loop {
                match writer.write_all(&chunk).await {
                    Ok(()) => {
                        sent_counter.fetch_add(LOAD_CHUNK_BYTES as u64, Ordering::Relaxed);
                    }
                    Err(err) => return format!("write: {err}"),
                }
            }
        }));

        let echoed_counter = Arc::clone(&echoed);
        load_tasks.push(tokio::spawn(async move {
            let mut buffer = [0_u8; LOAD_CHUNK_BYTES * 2];
            loop {
                match reader.read(&mut buffer).await {
                    Ok(0) => return "read: unexpected EOF without close frame".to_owned(),
                    Ok(read) => {
                        echoed_counter.fetch_add(read as u64, Ordering::Relaxed);
                    }
                    Err(err) => return format!("read: {err}"),
                }
            }
        }));
    }

    let load_deadline = Instant::now() + Duration::from_secs(15);
    while sent.load(Ordering::Relaxed) < LOAD_MIN_BYTES
        || echoed.load(Ordering::Relaxed) < LOAD_MIN_BYTES
    {
        assert!(
            Instant::now() < load_deadline,
            "load did not reach {} bytes: sent={} echoed={}",
            LOAD_MIN_BYTES,
            sent.load(Ordering::Relaxed),
            echoed.load(Ordering::Relaxed)
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let drain: DrainResponse = reqwest::Client::new()
        .post(format!(
            "{}/v1/admin/cells/cell-local/drain",
            server.http_url
        ))
        .bearer_auth(&admin_token)
        .json(&json!({ "deadline_ms": 0 }))
        .send()
        .await
        .expect("drain request")
        .error_for_status()
        .expect("drain 2xx")
        .json()
        .await
        .expect("drain json");
    assert!(drain.draining);
    assert!(drain.notified_cell);

    wait_for(
        || async { !session.is_alive() },
        "mux session closed after drain",
    )
    .await;
    assert_eq!(
        session.closed_code(),
        Some(4002),
        "client must observe WebSocket close 4002 for drain"
    );

    let errors = tokio::time::timeout(Duration::from_secs(5), async {
        let mut errors = Vec::with_capacity(load_tasks.len());
        for task in load_tasks {
            errors.push(task.await.expect("load task join"));
        }
        errors
    })
    .await
    .expect("all stream load tasks must terminate after drain");

    assert_eq!(errors.len(), STREAM_COUNT * 2);
    for (index, error) in errors.iter().enumerate() {
        let lower = error.to_lowercase();
        assert!(
            error.contains("code=4002"),
            "task {index} did not observe close 4002: {error}"
        );
        assert!(
            error.contains("reason=draining"),
            "task {index} did not observe draining reason: {error}"
        );
        assert!(
            !error.contains("code=1002"),
            "task {index} observed protocol error 1002: {error}"
        );
        assert!(
            !error.contains("code=1006"),
            "task {index} observed abnormal closure 1006: {error}"
        );
        assert!(
            !lower.contains("connection reset"),
            "task {index} observed TCP reset: {error}"
        );
    }

    session.close().await;
    host.shutdown().await;
    server.shutdown().await;
}
