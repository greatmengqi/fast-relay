#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use relay_proto::HandshakeMode;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

use super::*;
use crate::test_support::{SPLICE_ID, secure_pair, silent_listener, ws_pair};

#[tokio::test]
async fn connecting_to_a_peer_that_accepts_and_says_nothing_gives_up_in_time() {
    let (addr, listener) = silent_listener().await;
    let url = format!("ws://{addr}/v1/control");
    let started = Instant::now();
    let request = WsRequest {
        url: &url,
        bearer: Some("token"),
        headers: &[],
        ca_cert_pem: None,
    };
    let error = connect_ws(request, Duration::from_millis(300))
        .await
        .unwrap_err();
    assert!(
        matches!(error, SdkError::Timeout("websocket connect")),
        "{error}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "gave up after {:?}",
        started.elapsed()
    );
    listener.abort();
}

#[tokio::test]
async fn a_refused_upgrade_keeps_its_status_error_code_and_retry_after() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/v1/splice", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (mut tcp, _) = listener.accept().await.unwrap();
        let mut request = [0_u8; 2048];
        let _read = tcp.read(&mut request).await.unwrap();
        let body = r#"{"error":"cell_draining","message":"cell is draining"}"#;
        let response = format!(
            "HTTP/1.1 503 Service Unavailable\r\ncontent-type: application/json\r\nretry-after: 7\r\ncontent-length: {}\r\n\r\n{body}",
            body.len()
        );
        tcp.write_all(response.as_bytes()).await.unwrap();
    });
    let request = WsRequest {
        url: &url,
        bearer: None,
        headers: &[],
        ca_cert_pem: None,
    };
    let error = connect_ws(request, Duration::from_secs(5))
        .await
        .unwrap_err();
    let SdkError::HttpStatus {
        status,
        body,
        retry_after,
    } = &error
    else {
        panic!("unexpected error: {error}");
    };
    assert_eq!(*status, 503);
    assert_eq!(body, "cell_draining: cell is draining");
    assert_eq!(*retry_after, Some(Duration::from_secs(7)));
    server.await.unwrap();
}

#[tokio::test]
async fn a_ca_bundle_without_a_certificate_is_a_configuration_error() {
    let request = WsRequest {
        url: "wss://127.0.0.1:1",
        bearer: None,
        headers: &[],
        ca_cert_pem: Some(b"not a pem"),
    };
    let error = connect_ws(request, Duration::from_secs(1))
        .await
        .unwrap_err();
    assert!(matches!(error, SdkError::Config(_)), "{error}");
}

#[tokio::test]
async fn the_handshake_gives_up_on_a_host_that_never_answers() {
    let (dialer, _host) = ws_pair().await;
    let started = Instant::now();
    let error = client_handshake(
        dialer,
        SPLICE_ID,
        Duration::from_millis(200),
        HandshakeMode::Raw,
        &HostIdentityPin::Unpinned,
    )
    .await
    .unwrap_err();
    assert!(
        matches!(error, SdkError::Timeout("server_hello")),
        "{error}"
    );
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test]
async fn a_dialer_refuses_a_host_whose_key_is_not_the_pinned_one() {
    let identity = HostIdentity::generate().unwrap();
    let other = HostIdentity::generate().unwrap();
    let pin = HostIdentityPin::Pinned(other.public_key_bytes());
    let (dialer, host) = ws_pair().await;
    let timeout = Duration::from_secs(5);
    let (dialed, _hosted) = tokio::join!(
        client_handshake(dialer, SPLICE_ID, timeout, HandshakeMode::Raw, &pin),
        host_handshake(host, SPLICE_ID, timeout, &identity),
    );
    let error = dialed.unwrap_err();
    let SdkError::HostKeyMismatch { expected, actual } = &error else {
        panic!("unexpected error: {error}");
    };
    assert_eq!(*expected, other.public_key_hex());
    assert_eq!(*actual, identity.public_key_hex());
}

#[tokio::test]
async fn a_host_refuses_a_hello_that_names_another_splice() {
    let identity = HostIdentity::generate().unwrap();
    let (dialer, host) = ws_pair().await;
    let timeout = Duration::from_secs(5);
    let (_dialed, hosted) = tokio::join!(
        client_handshake(
            dialer,
            "sp-other",
            timeout,
            HandshakeMode::Raw,
            &HostIdentityPin::Unpinned
        ),
        host_handshake(host, SPLICE_ID, timeout, &identity),
    );
    assert!(matches!(hosted.unwrap_err(), SdkError::Handshake(_)));
}

#[tokio::test]
async fn records_larger_than_one_chunk_arrive_whole_and_in_order() {
    let (mut dialer, mut host) = secure_pair(HandshakeMode::Raw).await;
    let payload: Vec<u8> = (0..100_000_u32)
        .map(|value| u8::try_from(value % 251).unwrap())
        .collect();
    dialer.send(&payload).await.unwrap();
    let mut received = Vec::new();
    while received.len() < payload.len() {
        received.extend(host.recv().await.unwrap().unwrap());
    }
    assert_eq!(received, payload);
    host.send(b"pong").await.unwrap();
    assert_eq!(dialer.recv().await.unwrap().unwrap(), b"pong");
}

#[tokio::test]
async fn a_normal_close_ends_the_stream_and_any_other_code_is_an_error() {
    let (dialer, mut host) = secure_pair(HandshakeMode::Raw).await;
    dialer.close().await;
    assert_eq!(host.recv().await.unwrap(), None);

    let (dialer, host) = secure_pair(HandshakeMode::Raw).await;
    let (mut sender, _receiver) = host.split();
    sender.close_with(4001, "revoked").await.unwrap();
    let (_dialer_sender, mut dialer_receiver) = dialer.split();
    let error = dialer_receiver.recv().await.unwrap_err();
    let SdkError::Closed { code, reason } = &error else {
        panic!("unexpected error: {error}");
    };
    assert_eq!((*code, reason.as_str()), (4001, "revoked"));
}

#[tokio::test]
async fn a_raw_bridge_delivers_what_was_sent_before_either_side_finished() {
    let (dialer, host) = secure_pair(HandshakeMode::Raw).await;
    let target = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let target_addr = target.local_addr().unwrap();
    let echo = tokio::spawn(async move {
        let (mut tcp, _) = target.accept().await.unwrap();
        let mut request = [0_u8; 5];
        tcp.read_exact(&mut request).await.unwrap();
        tcp.write_all(b"world").await.unwrap();
        tcp.shutdown().await.unwrap();
        request
    });
    let host_side = tokio::spawn(async move {
        bridge_secure_tcp(host, TcpStream::connect(target_addr).await.unwrap()).await
    });

    let (mut sender, mut receiver) = dialer.split();
    sender.send(b"hello").await.unwrap();
    assert_eq!(receiver.recv().await.unwrap().unwrap(), b"world");
    // The target finished its stream: the splice ends cleanly for the dialer too.
    assert_eq!(receiver.recv().await.unwrap(), None);
    assert_eq!(&echo.await.unwrap(), b"hello");
    host_side.await.unwrap().unwrap();
}
