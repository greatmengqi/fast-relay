#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Stopping a node tells every peer, and finishes within the configured grace.

mod support;

use std::time::{Duration, Instant};

use support::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn stopping_a_node_closes_controls_and_splices_as_going_away_and_returns_in_time() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.shutdown_grace_ms = 2_000;
    let server = start(config).await;
    let (mut host, _, _) =
        RawHost::seat(&server.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;
    let mut connected = dial_raw(&lease, "sp-connected").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut host_side = join_splice(&server.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    let mut waiting = dial_raw(&lease, "sp-waiting").await.unwrap();
    host.open_splice().await;
    let addr = server.addr;

    let started = Instant::now();
    server.shutdown().await;
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "shutdown took {:?}",
        started.elapsed()
    );

    for (what, socket) in [
        ("connected dialer", &mut connected),
        ("host side", &mut host_side),
        ("waiting dialer", &mut waiting),
    ] {
        assert_eq!(
            splice_close(socket).await,
            (1001, "server_shutdown".to_owned()),
            "{what}"
        );
    }
    assert_eq!(
        expect_close(host.next().await),
        (1001, "server_shutdown".to_owned())
    );
    // Nothing listens there any more.
    assert!(tokio::net::TcpStream::connect(addr).await.is_err());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_survives_its_node_restarting_on_the_same_address() {
    let fixture = Fixture::new();
    let first = start(fixture.combined()).await;
    let addr = first.addr;
    let (host, pin) = expose(&fixture, &first.ws_url, ENDPOINT).await;
    let stopped = host.wait_terminated();
    let _echo = echo(host);
    let dialer = dialer(&fixture, &first.http_url, ENDPOINT, pin);
    dial(&dialer).await.close().await;

    first.shutdown().await;
    let mut config = fixture.combined();
    config.listen_addr = addr;
    let second = eventually("the address to be free again", || {
        let config = config.clone();
        async move { relay_core::start_server(config).await.ok() }
    })
    .await;
    // The host reconnects on its own and dialers reach it again, on a node that remembers nothing in memory.
    let mut stream = dial(&dialer).await;
    assert_eq!(
        round_trip(&mut stream, b"after the restart").await,
        b"after the restart"
    );
    assert!(tokio::time::timeout(ms(50), stopped).await.is_err());
    assert_eq!(metric(&second.http_url, "fast_relay_controls").await, 1.0);
}
