#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Native TLS: connections that never finish their handshake hold nobody else up.

mod support;

use std::time::{Duration, Instant};

use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, HostIdentity, HostIdentityPin};
use support::*;
use tokio::io::AsyncReadExt as _;
use tokio::net::TcpStream;

struct Tls {
    cert_pem: Vec<u8>,
}

/// A node serving HTTPS and WSS with a certificate for 127.0.0.1.
async fn tls_node(
    fixture: &Fixture,
    edit: impl FnOnce(&mut relay_core::ServerConfig),
) -> (relay_core::RunningServer, Tls) {
    let certified =
        rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned(), "localhost".to_owned()])
            .unwrap();
    let cert_pem = certified.cert.pem();
    let (cert_path, key_path) = (
        fixture.dir.path().join("tls-cert.pem"),
        fixture.dir.path().join("tls-key.pem"),
    );
    std::fs::write(&cert_path, &cert_pem).unwrap();
    std::fs::write(&key_path, certified.signing_key.serialize_pem()).unwrap();
    let mut config = fixture.combined();
    config.tls_cert_path = Some(cert_path);
    config.tls_key_path = Some(key_path);
    edit(&mut config);
    (
        start(config).await,
        Tls {
            cert_pem: cert_pem.into_bytes(),
        },
    )
}

fn https(tls: &Tls) -> reqwest::Client {
    reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&tls.cert_pem).unwrap())
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap()
}

async fn healthz(tls: &Tls, http_url: &str) -> Duration {
    let started = Instant::now();
    let response = https(tls)
        .get(format!("{http_url}/healthz"))
        .send()
        .await
        .expect("the TLS port did not answer");
    assert!(response.status().is_success());
    started.elapsed()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn connections_that_never_start_a_handshake_do_not_block_anyone_and_are_dropped_in_time() {
    let fixture = Fixture::new();
    let (server, tls) = tls_node(&fixture, |config| config.tls_handshake_timeout_ms = 1_500).await;
    assert!(server.http_url.starts_with("https://"));
    healthz(&tls, &server.http_url).await;

    // Anyone can open a TCP connection and say nothing; no credential is involved.
    let mut silent = Vec::new();
    for _ in 0..32 {
        silent.push(TcpStream::connect(server.addr).await.unwrap());
    }
    for _ in 0..5 {
        let took = healthz(&tls, &server.http_url).await;
        assert!(
            took < Duration::from_secs(2),
            "a request waited {took:?} behind silent connections"
        );
    }

    // Each silent connection is closed by the server once its handshake deadline passes.
    let started = Instant::now();
    for mut connection in silent {
        let mut byte = [0_u8; 1];
        let read = within(
            "a silent connection to be closed",
            connection.read(&mut byte),
        )
        .await;
        assert!(
            matches!(read, Ok(0) | Err(_)),
            "the server sent data to a peer that said nothing"
        );
    }
    assert!(
        started.elapsed() < Duration::from_secs(6),
        "silent connections lingered {:?}",
        started.elapsed()
    );
    assert_eq!(
        tls_metric(
            &tls,
            &server.http_url,
            "fast_relay_tls_handshakes_total{kind=\"timed_out\"}"
        )
        .await,
        32.0
    );
    assert!(
        tls_metric(
            &tls,
            &server.http_url,
            "fast_relay_tls_handshakes_total{kind=\"completed\"}"
        )
        .await
            >= 6.0
    );
}

async fn tls_metric(tls: &Tls, http_url: &str, sample: &str) -> f64 {
    let body = https(tls)
        .get(format!("{http_url}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    body.lines()
        .find_map(|line| {
            line.strip_prefix(sample)
                .and_then(|rest| rest.strip_prefix(' '))
        })
        .map_or(0.0, |value| value.trim().parse().unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn handshakes_in_progress_are_capped_and_a_real_client_is_served_as_soon_as_a_slot_frees() {
    let fixture = Fixture::new();
    let (server, tls) = tls_node(&fixture, |config| {
        config.tls_handshake_timeout_ms = 1_000;
        config.max_tls_handshakes = std::num::NonZeroU32::new(4).unwrap();
    })
    .await;
    // Three times as many silent connections as there are handshake slots.
    let mut silent = Vec::new();
    for _ in 0..12 {
        silent.push(TcpStream::connect(server.addr).await.unwrap());
    }
    // The client queues behind them, and is served: the silent ones time out
    // four at a time, one second per batch. Its own deadline is far beyond that.
    let patient = reqwest::Client::builder()
        .add_root_certificate(reqwest::Certificate::from_pem(&tls.cert_pem).unwrap())
        .timeout(Duration::from_secs(60))
        .build()
        .unwrap();
    let started = Instant::now();
    let response = patient
        .get(format!("{}/healthz", server.http_url))
        .send()
        .await
        .expect("the client was never served");
    assert!(response.status().is_success());
    let took = started.elapsed();
    // It did wait for slots: without the cap it would have been served at once.
    assert!(
        took >= Duration::from_millis(900),
        "the cap was not enforced: served after {took:?}"
    );
    assert!(took < Duration::from_secs(30), "the client waited {took:?}");
    drop(silent);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_peer_that_speaks_something_else_fails_its_own_handshake_only() {
    use tokio::io::AsyncWriteExt as _;
    let fixture = Fixture::new();
    let (server, tls) = tls_node(&fixture, |_| {}).await;
    let mut plain = TcpStream::connect(server.addr).await.unwrap();
    plain
        .write_all(b"GET /healthz HTTP/1.1\r\nhost: x\r\n\r\n")
        .await
        .unwrap();
    let mut answer = Vec::new();
    let _read = within(
        "the refused connection to end",
        plain.read_to_end(&mut answer),
    )
    .await;
    assert!(
        !answer.windows(4).any(|window| window == b"200 "),
        "plain HTTP was served on the TLS port"
    );
    healthz(&tls, &server.http_url).await;
    assert_eq!(
        tls_metric(
            &tls,
            &server.http_url,
            "fast_relay_tls_handshakes_total{kind=\"failed\"}"
        )
        .await,
        1.0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_and_a_dialer_that_trust_the_certificate_relay_over_wss_and_others_are_refused() {
    let fixture = Fixture::new();
    let (server, tls) = tls_node(&fixture, |_| {}).await;
    assert!(server.ws_url.starts_with("wss://"));
    let identity = HostIdentity::generate().unwrap();
    let pin = HostIdentityPin::Pinned(identity.public_key_bytes());
    let host = HostConfig::direct(
        &server.ws_url,
        ENDPOINT,
        fixture.host_token(ENDPOINT),
        identity,
    )
    .with_ca_cert_pem(tls.cert_pem.clone());
    let _echo = echo(HostAgent::start(host).await.unwrap());

    let trusting = ClientConfig::new(
        &server.http_url,
        ENDPOINT,
        fixture.client_token(ENDPOINT),
        pin.clone(),
    )
    .with_ca_cert_pem(tls.cert_pem.clone());
    let mut stream = dial(&ClientDialer::new(trusting).unwrap()).await;
    assert_eq!(round_trip(&mut stream, b"over wss").await, b"over wss");

    // Without the certificate neither side gets as far as presenting a credential.
    let untrusting = ClientConfig::new(
        &server.http_url,
        ENDPOINT,
        fixture.client_token(ENDPOINT),
        pin,
    )
    .with_timeouts(ms(2_000), ms(2_000));
    assert!(
        ClientDialer::new(untrusting)
            .unwrap()
            .connect()
            .await
            .is_err()
    );
    let host = HostConfig::direct(
        &server.ws_url,
        "ep-2",
        fixture.host_token("ep-2"),
        HostIdentity::generate().unwrap(),
    )
    .with_timeouts(ms(2_000), ms(2_000));
    assert!(HostAgent::start(host).await.is_err());
}
