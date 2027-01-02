#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! The relay forwards what it cannot read: data crosses intact, and nothing
//! the Cell sends on carries the plaintext.

mod support;

use relay_sdk::{HostIdentity, HostIdentityPin, MuxConfig, SdkError};
use support::*;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

const SECRET_TEXT: &[u8] = b"PLAINTEXT-THAT-THE-RELAY-MUST-NEVER-SEE-0123456789";

/// A single node whose Cell is only reachable through a recording proxy, so
/// every byte the Cell sends to a host or a dialer is captured.
async fn recorded_node(fixture: &Fixture) -> (relay_core::RunningServer, Proxy) {
    let proxy = Proxy::bind().await;
    let mut config = fixture.combined();
    config.advertise_url = Some(proxy.ws_url());
    let server = start(config).await;
    proxy.forward_to(server.addr);
    (server, proxy)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_raw_splice_carries_data_both_ways_and_the_cell_only_forwards_ciphertext() {
    let fixture = Fixture::new();
    let (server, proxy) = recorded_node(&fixture).await;
    let (host, pin) = expose(&fixture, &proxy.ws_url(), ENDPOINT).await;
    let _echo = echo(host);
    let dialer = dialer(&fixture, &server.http_url, ENDPOINT, pin);

    let mut stream = dial(&dialer).await;
    let mut payload = SECRET_TEXT.repeat(40);
    payload.extend((0..100_000_u32).map(|value| u8::try_from(value % 251).unwrap()));
    assert_eq!(round_trip(&mut stream, &payload).await, payload);
    stream.close().await;

    // The recording does see cleartext where there is some: control messages name the endpoint.
    assert!(proxy.carried_to_client(ENDPOINT.as_bytes()).await);
    assert!(
        proxy.bytes_to_client().await > 2 * payload.len(),
        "the traffic did not pass the recorder"
    );
    assert!(
        !proxy.carried_to_client(SECRET_TEXT).await,
        "the Cell forwarded plaintext"
    );
    assert!(
        !proxy.carried_to_client(&SECRET_TEXT[..16]).await,
        "the Cell forwarded part of the plaintext"
    );
    wait_metric(&server.http_url, "fast_relay_splices", 0.0).await;
    assert!(
        metric(&server.http_url, "fast_relay_splice_bytes_relayed_total").await
            >= 2.0 * payload.len() as f64
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_multiplexed_splice_carries_isolated_streams_and_the_cell_sees_one_ciphertext_stream() {
    let fixture = Fixture::new();
    let (server, proxy) = recorded_node(&fixture).await;
    let (mut host, pin) = expose(&fixture, &proxy.ws_url(), ENDPOINT).await;
    let serving = tokio::spawn(async move {
        let splice = host.accept().await.unwrap();
        let mut session = relay_sdk::MuxSession::host(splice.stream, MuxConfig::default()).unwrap();
        while let Some(stream) = session.accept_stream().await {
            tokio::spawn(async move {
                let (mut reader, mut writer) = stream.into_split();
                let mut request = Vec::new();
                reader.read_to_end(&mut request).await.unwrap();
                request.reverse();
                writer.write_all(&request).await.unwrap();
                writer.shutdown().await.unwrap();
            });
        }
        host
    });
    let dialer = dialer(&fixture, &server.http_url, ENDPOINT, pin);
    let session = eventually("a mux session", || async {
        dialer.connect_mux(MuxConfig::default()).await.ok()
    })
    .await;

    let mut replies = Vec::new();
    for index in 0..8_u8 {
        let mut stream = session.open_stream().await.unwrap();
        replies.push(tokio::spawn(async move {
            let mut request = SECRET_TEXT.to_vec();
            request.extend(std::iter::repeat_n(index, 50_000));
            stream.write_all(&request).await.unwrap();
            stream.shutdown().await.unwrap();
            let mut reply = Vec::new();
            stream.read_to_end(&mut reply).await.unwrap();
            request.reverse();
            reply == request
        }));
    }
    for reply in replies {
        assert!(
            within("a stream reply", reply).await.unwrap(),
            "a stream received another stream's data"
        );
    }
    // Eight streams, one splice: the Cell has no idea the streams exist.
    assert_eq!(metric(&server.http_url, "fast_relay_splices").await, 1.0);
    assert!(
        !proxy.carried_to_client(SECRET_TEXT).await,
        "the Cell forwarded plaintext"
    );
    session.close().await;
    wait_metric(&server.http_url, "fast_relay_splices", 0.0).await;
    drop(within("the host to finish", serving).await.unwrap());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_dialer_that_pinned_another_key_refuses_the_host_the_relay_connects_it_to() {
    let fixture = Fixture::new();
    let server = start(fixture.combined()).await;
    let (host, real_pin) = expose(&fixture, &server.ws_url, ENDPOINT).await;
    let _echo = echo(host);
    // The dialer expects a key the relay cannot make this host prove.
    let other = HostIdentityPin::Pinned(HostIdentity::generate().unwrap().public_key_bytes());
    let mismatched = dialer(&fixture, &server.http_url, ENDPOINT, other);
    let error = eventually("the pin check", || async {
        match mismatched.connect().await {
            Err(error @ SdkError::HostKeyMismatch { .. }) => Some(error),
            Err(_) => None,
            Ok(_) => panic!("a host with the wrong key was accepted"),
        }
    })
    .await;
    assert!(matches!(error, SdkError::HostKeyMismatch { .. }));

    // The right pin, and no pin at all, both connect to the same host.
    for pin in [real_pin, HostIdentityPin::Unpinned] {
        let mut stream = dial(&dialer(&fixture, &server.http_url, ENDPOINT, pin)).await;
        assert_eq!(round_trip(&mut stream, b"ping").await, b"ping");
    }
}
