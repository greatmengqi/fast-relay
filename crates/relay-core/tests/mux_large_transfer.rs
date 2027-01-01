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
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig};
use support::{ENDPOINT, loopback_ephemeral, spawn_echo_server, temp_dir};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn pattern(seed: u8, len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| {
            let offset = u8::try_from(index % 251).expect("modulo fits u8");
            seed.wrapping_add(offset)
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 6)]
async fn large_concurrent_transfers_and_slow_consumer_backpressure() {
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
        .issue_token(TokenScope::HostControl, "host-large", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-large",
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
    let session = dialer.connect_mux().await.expect("connect mux");

    // Slow consumer stream: the writer starts sending 3 MiB while nobody reads
    // the echo side, so backpressure must stall only this stream.
    let slow = session.open_stream().await.expect("open slow stream");
    let (mut slow_reader, mut slow_writer) = slow.into_split();
    let slow_payload = pattern(0x5a, 3 * 1024 * 1024);
    let slow_expected = slow_payload.clone();
    let slow_task = tokio::spawn(async move {
        slow_writer
            .write_all(&slow_payload)
            .await
            .expect("slow write");
        slow_writer.shutdown().await.expect("slow shutdown");
    });
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(
        !slow_task.is_finished(),
        "slow stream writer should be blocked by flow-control backpressure"
    );

    // Other streams must make progress concurrently while the slow stream is
    // stalled, and each carries far more than the 32 KiB frame limit.
    let fast_size = 768 * 1024;
    let mut fast_tasks = Vec::new();
    for index in 0..4_u8 {
        let mut stream = session.open_stream().await.expect("open fast stream");
        let payload = pattern(0x10 + index, fast_size);
        let expected = payload.clone();
        fast_tasks.push(tokio::spawn(async move {
            stream.write_all(&payload).await.expect("fast write");
            stream.shutdown().await.expect("fast shutdown");
            let mut echoed = Vec::with_capacity(expected.len());
            tokio::time::timeout(Duration::from_secs(20), stream.read_to_end(&mut echoed))
                .await
                .expect("fast read timeout")
                .expect("fast read");
            assert_eq!(echoed, expected);
        }));
    }
    for task in fast_tasks {
        tokio::time::timeout(Duration::from_secs(20), task)
            .await
            .expect("fast task timeout")
            .expect("fast task join");
    }
    assert!(
        !slow_task.is_finished(),
        "slow stream must stay stalled until its consumer reads"
    );

    // Resume consuming the slow stream; buffered and remaining data must drain
    // without truncation, corruption, or deadlock.
    let mut slow_echoed = Vec::with_capacity(slow_expected.len());
    let read_result = tokio::time::timeout(
        Duration::from_secs(30),
        slow_reader.read_to_end(&mut slow_echoed),
    )
    .await
    .expect("slow read timeout");
    read_result.expect("slow read");
    tokio::time::timeout(Duration::from_secs(5), slow_task)
        .await
        .expect("slow writer task timeout")
        .expect("slow writer task join");
    assert_eq!(slow_echoed.len(), slow_expected.len());
    assert_eq!(slow_echoed, slow_expected);

    // The splice is still healthy after the large transfers.
    let mut final_stream = session.open_stream().await.expect("open final stream");
    final_stream
        .write_all(b"after-large-transfers")
        .await
        .expect("final write");
    let mut final_echo = vec![0_u8; 21];
    final_stream
        .read_exact(&mut final_echo)
        .await
        .expect("final read");
    assert_eq!(&final_echo, b"after-large-transfers");
    drop(final_stream);

    session.close().await;
    host.shutdown().await;
    server.shutdown().await;
}
