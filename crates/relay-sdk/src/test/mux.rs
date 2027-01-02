#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::time::Duration;

use pretty_assertions::assert_eq;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use super::*;
use crate::test_support::secure_pair;

const STEP: Duration = Duration::from_secs(5);

async fn sessions(dialer: MuxConfig, host: MuxConfig) -> (MuxSession, MuxSession) {
    let (dialer_stream, host_stream) = secure_pair(HandshakeMode::MuxV1).await;
    (
        MuxSession::client(dialer_stream, dialer).unwrap(),
        MuxSession::host(host_stream, host).unwrap(),
    )
}

async fn pair() -> (MuxSession, MuxSession) {
    sessions(MuxConfig::default(), MuxConfig::default()).await
}

async fn within<T>(future: impl Future<Output = T>) -> T {
    tokio::time::timeout(STEP, future)
        .await
        .expect("the step did not finish in time")
}

fn pattern(len: usize, seed: usize) -> Vec<u8> {
    (0..len)
        .map(|index| u8::try_from((index * 31 + seed) % 251).unwrap())
        .collect()
}

#[tokio::test]
async fn a_raw_splice_cannot_carry_a_mux_session() {
    let (dialer, host) = secure_pair(HandshakeMode::Raw).await;
    assert!(matches!(
        MuxSession::client(dialer, MuxConfig::default()),
        Err(SdkError::Mux(_))
    ));
    assert!(matches!(
        MuxSession::host(host, MuxConfig::default()),
        Err(SdkError::Mux(_))
    ));
}

#[tokio::test]
async fn frames_reach_only_the_stream_they_were_sent_on_and_releasing_one_leaves_the_other() {
    let (dialer, mut host) = pair().await;
    let mut first = dialer.open_stream().await.unwrap();
    let mut second = dialer.open_stream().await.unwrap();
    let mut first_host = within(host.accept_stream()).await.unwrap();
    let mut second_host = within(host.accept_stream()).await.unwrap();
    assert_eq!(
        (first_host.id(), second_host.id()),
        (first.id(), second.id())
    );

    second.write_all(b"for the second").await.unwrap();
    first.write_all(b"for the first").await.unwrap();
    let mut buffer = [0_u8; 32];
    let read = within(first_host.read(&mut buffer)).await.unwrap();
    assert_eq!(&buffer[..read], b"for the first");
    let read = within(second_host.read(&mut buffer)).await.unwrap();
    assert_eq!(&buffer[..read], b"for the second");

    // The first stream is released; the second is still usable in both directions.
    first.reset(ResetCode::Cancelled);
    let error = within(first_host.read(&mut buffer)).await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    second_host.write_all(b"still here").await.unwrap();
    let read = within(second.read(&mut buffer)).await.unwrap();
    assert_eq!(&buffer[..read], b"still here");
}

#[tokio::test]
async fn every_stream_ends_with_an_error_when_the_session_closes() {
    let (dialer, mut host) = pair().await;
    let mut first = dialer.open_stream().await.unwrap();
    let mut second = dialer.open_stream().await.unwrap();
    let mut first_host = within(host.accept_stream()).await.unwrap();
    let _second_host = within(host.accept_stream()).await.unwrap();

    within(host.close()).await;
    let mut buffer = [0_u8; 8];
    for stream in [&mut first, &mut second] {
        let error = within(stream.read(&mut buffer)).await.unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::ConnectionAborted);
    }
    assert_eq!(
        within(first_host.read(&mut buffer))
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::ConnectionAborted
    );
    within(async {
        while dialer.is_alive() {
            tokio::time::sleep(Duration::from_millis(5)).await
        }
    })
    .await;
    assert!(matches!(
        dialer.open_stream().await,
        Err(SdkError::Closed { .. })
    ));
    assert_eq!(
        within(host.accept_stream()).await.map(|stream| stream.id()),
        None
    );
}

#[tokio::test]
async fn one_direction_can_finish_while_the_other_keeps_flowing() {
    let (dialer, mut host) = pair().await;
    let mut stream = dialer.open_stream().await.unwrap();
    let mut host_stream = within(host.accept_stream()).await.unwrap();

    stream.write_all(b"request").await.unwrap();
    stream.shutdown().await.unwrap();
    let mut request = Vec::new();
    within(host_stream.read_to_end(&mut request)).await.unwrap();
    assert_eq!(request, b"request");
    assert_eq!(
        stream.write(b"more").await.unwrap_err().kind(),
        std::io::ErrorKind::BrokenPipe
    );

    // The host answers after the dialer has finished writing.
    host_stream.write_all(b"response").await.unwrap();
    host_stream.shutdown().await.unwrap();
    let mut response = Vec::new();
    within(stream.read_to_end(&mut response)).await.unwrap();
    assert_eq!(response, b"response");
}

#[tokio::test]
async fn a_writer_stops_at_the_window_until_the_reader_takes_data() {
    let (dialer, mut host) = pair().await;
    let stream = dialer.open_stream().await.unwrap();
    let mut host_stream = within(host.accept_stream()).await.unwrap();
    let window = usize::try_from(INITIAL_STREAM_WINDOW_BYTES).unwrap();
    let payload = pattern(window * 3, 1);

    let (mut reader, mut writer) = stream.into_split();
    let sent = payload.clone();
    let mut writing = tokio::spawn(async move {
        writer.write_all(&sent).await.unwrap();
        writer.shutdown().await.unwrap();
    });
    // Nobody reads: the writer cannot get past the window.
    assert!(
        tokio::time::timeout(Duration::from_millis(300), &mut writing)
            .await
            .is_err(),
        "the writer ignored the window"
    );

    let mut received = Vec::new();
    within(host_stream.read_to_end(&mut received))
        .await
        .unwrap();
    within(writing).await.unwrap();
    assert_eq!(received.len(), payload.len());
    assert!(received == payload, "data arrived changed");
    host_stream.shutdown().await.unwrap();
    let mut rest = Vec::new();
    within(reader.read_to_end(&mut rest)).await.unwrap();
    assert!(rest.is_empty());
}

#[tokio::test]
async fn large_transfers_on_several_streams_arrive_intact_in_both_directions() {
    let (dialer, mut host) = pair().await;
    let serving = tokio::spawn(async move {
        let mut echoes = Vec::new();
        for _ in 0..4 {
            let stream = host.accept_stream().await.unwrap();
            echoes.push(tokio::spawn(async move {
                let (mut reader, mut writer) = stream.into_split();
                tokio::io::copy(&mut reader, &mut writer).await.unwrap();
                writer.shutdown().await.unwrap();
            }));
        }
        for echo in echoes {
            echo.await.unwrap();
        }
        host
    });
    let mut transfers = Vec::new();
    for seed in 0..4 {
        let stream = dialer.open_stream().await.unwrap();
        transfers.push(tokio::spawn(async move {
            let payload = pattern(700_000, seed);
            let (mut reader, mut writer) = stream.into_split();
            let sent = payload.clone();
            let writing = tokio::spawn(async move {
                writer.write_all(&sent).await.unwrap();
                writer.shutdown().await.unwrap();
            });
            let mut received = Vec::new();
            reader.read_to_end(&mut received).await.unwrap();
            writing.await.unwrap();
            received == payload
        }));
    }
    for transfer in transfers {
        assert!(
            tokio::time::timeout(Duration::from_secs(30), transfer)
                .await
                .unwrap()
                .unwrap(),
            "a transfer arrived changed"
        );
    }
    let _host = within(serving).await.unwrap();
}

#[tokio::test]
async fn the_stream_limit_turns_away_only_the_stream_over_it() {
    let limit = MuxConfig::default().with_max_concurrent_streams(2);
    let (dialer, mut host) = sessions(limit, MuxConfig::default()).await;
    let first = dialer.open_stream().await.unwrap();
    let _second = dialer.open_stream().await.unwrap();
    assert!(matches!(
        dialer.open_stream().await,
        Err(SdkError::StreamLimitExceeded { limit: 2 })
    ));
    // A released stream makes room again.
    drop(first);
    let mut third = dialer.open_stream().await.unwrap();
    for _ in 0..3 {
        within(host.accept_stream()).await.unwrap();
    }
    third.write_all(b"x").await.unwrap();

    // The host enforces its own limit on a dialer that does not.
    let (dialer, mut host) = sessions(
        MuxConfig::default(),
        MuxConfig::default().with_max_concurrent_streams(1),
    )
    .await;
    let mut kept = dialer.open_stream().await.unwrap();
    let mut refused = dialer.open_stream().await.unwrap();
    let mut kept_host = within(host.accept_stream()).await.unwrap();
    let mut buffer = [0_u8; 8];
    let error = within(refused.read(&mut buffer)).await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    assert!(error.to_string().contains("StreamLimitExceeded"), "{error}");
    kept.write_all(b"kept").await.unwrap();
    let read = within(kept_host.read(&mut buffer)).await.unwrap();
    assert_eq!(&buffer[..read], b"kept");
    assert!(dialer.is_alive());
}

#[tokio::test]
async fn a_stream_dropped_unfinished_is_reset_for_its_peer() {
    let (dialer, mut host) = pair().await;
    let mut stream = dialer.open_stream().await.unwrap();
    stream.write_all(b"partial").await.unwrap();
    let mut host_stream = within(host.accept_stream()).await.unwrap();
    let mut buffer = [0_u8; 16];
    let read = within(host_stream.read(&mut buffer)).await.unwrap();
    assert_eq!(&buffer[..read], b"partial");
    drop(stream);
    assert_eq!(
        within(host_stream.read(&mut buffer))
            .await
            .unwrap_err()
            .kind(),
        std::io::ErrorKind::ConnectionReset
    );
    assert_eq!(
        host_stream.write(b"late").await.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionReset
    );
}

#[tokio::test]
async fn only_the_dialer_opens_streams_and_a_zero_limit_is_refused() {
    let (_dialer, host) = pair().await;
    assert!(matches!(host.open_stream().await, Err(SdkError::Mux(_))));
    let (dialer, _host) = secure_pair(HandshakeMode::MuxV1).await;
    let zero = MuxConfig::default().with_max_concurrent_streams(0);
    assert!(matches!(
        MuxSession::client(dialer, zero),
        Err(SdkError::Config(_))
    ));
}

#[tokio::test]
async fn a_frame_that_breaks_the_protocol_ends_the_session_for_both_sides() {
    let (dialer_stream, host_stream) = secure_pair(HandshakeMode::MuxV1).await;
    let mut host = MuxSession::host(host_stream, MuxConfig::default()).unwrap();
    let (mut raw_sender, mut raw_receiver) = dialer_stream.split();
    raw_sender
        .send(&MuxFrame::Open { stream_id: 5 }.encode().unwrap())
        .await
        .unwrap();
    let mut accepted = within(host.accept_stream()).await.unwrap();
    // A stream id may be used once.
    raw_sender
        .send(&MuxFrame::Open { stream_id: 5 }.encode().unwrap())
        .await
        .unwrap();
    let mut buffer = [0_u8; 8];
    assert_eq!(
        within(accepted.read(&mut buffer)).await.unwrap_err().kind(),
        std::io::ErrorKind::ConnectionAborted
    );
    assert_eq!(host.closed_code(), Some(PROTOCOL_ERROR_CLOSE));
    let closed = within(async {
        loop {
            match raw_receiver.recv().await {
                Ok(Some(_)) => {}
                ended @ (Ok(None) | Err(_)) => break ended,
            }
        }
    })
    .await;
    assert!(
        matches!(
            closed,
            Err(SdkError::Closed {
                code: PROTOCOL_ERROR_CLOSE,
                ..
            })
        ),
        "{closed:?}"
    );
}

#[tokio::test]
async fn a_peer_that_sends_past_the_window_loses_that_stream_only() {
    let (dialer_stream, host_stream) = secure_pair(HandshakeMode::MuxV1).await;
    let mut host = MuxSession::host(host_stream, MuxConfig::default()).unwrap();
    let (mut raw_sender, _raw_receiver) = dialer_stream.split();
    raw_sender
        .send(&MuxFrame::Open { stream_id: 1 }.encode().unwrap())
        .await
        .unwrap();
    raw_sender
        .send(&MuxFrame::Open { stream_id: 2 }.encode().unwrap())
        .await
        .unwrap();
    let mut flooded = within(host.accept_stream()).await.unwrap();
    let mut other = within(host.accept_stream()).await.unwrap();
    let chunk = vec![1_u8; MAX_MUX_DATA_PAYLOAD_BYTES];
    let window = usize::try_from(INITIAL_STREAM_WINDOW_BYTES).unwrap();
    for _ in 0..=window / chunk.len() + 1 {
        raw_sender
            .send(
                &MuxFrame::Data {
                    stream_id: 1,
                    payload: chunk.clone(),
                }
                .encode()
                .unwrap(),
            )
            .await
            .unwrap();
    }
    raw_sender
        .send(
            &MuxFrame::Data {
                stream_id: 2,
                payload: b"fine".to_vec(),
            }
            .encode()
            .unwrap(),
        )
        .await
        .unwrap();

    let mut buffer = [0_u8; 8];
    let read = within(other.read(&mut buffer)).await.unwrap();
    assert_eq!(&buffer[..read], b"fine");
    let mut sink = Vec::new();
    let error = within(flooded.read_to_end(&mut sink)).await.unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::ConnectionReset);
    assert!(host.is_alive());
}

#[tokio::test]
async fn a_stream_bridged_to_tcp_passes_the_half_close_through() {
    let (dialer, mut host) = pair().await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target.local_addr().unwrap();
    let service = tokio::spawn(async move {
        let (mut tcp, _) = target.accept().await.unwrap();
        // Reads until the client finished writing, and only then answers.
        let mut request = Vec::new();
        tcp.read_to_end(&mut request).await.unwrap();
        tcp.write_all(&request.iter().rev().copied().collect::<Vec<u8>>())
            .await
            .unwrap();
        tcp.shutdown().await.unwrap();
    });
    let bridging = tokio::spawn(async move {
        let stream = host.accept_stream().await.unwrap();
        let tcp = tokio::net::TcpStream::connect(target_addr).await.unwrap();
        bridge_mux_stream_tcp(stream, tcp).await.unwrap();
        host
    });

    let mut stream = dialer.open_stream().await.unwrap();
    stream.write_all(b"abc").await.unwrap();
    stream.shutdown().await.unwrap();
    let mut response = Vec::new();
    within(stream.read_to_end(&mut response)).await.unwrap();
    assert_eq!(response, b"cba");
    within(service).await.unwrap();
    let _host = within(bridging).await.unwrap();
}
