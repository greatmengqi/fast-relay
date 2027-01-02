#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! However a splice ends, its slot is given back exactly once.

mod support;

use std::net::SocketAddr;

use relay_proto::{CellRevokeRequest, RevokeRequest, close_codes};
use support::*;
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpStream;

const SLOTS: &str = "fast_relay_splices";

/// A single node that allows one splice per endpoint, so a slot that was not
/// given back is seen at once as a refused dial. A waiting dialer is given
/// `host_timeout_ms` before the Cell gives up on its host.
async fn node_with_host_timeout(
    fixture: &Fixture,
    host_timeout_ms: u64,
) -> relay_core::RunningServer {
    let mut config = fixture.combined();
    config.max_splices_per_endpoint = std::num::NonZeroU32::MIN;
    config.host_timeout_ms = host_timeout_ms;
    start(config).await
}

/// The same node with a host timeout no test can run into by being slow.
async fn node(fixture: &Fixture) -> relay_core::RunningServer {
    node_with_host_timeout(fixture, 60_000).await
}

/// The endpoint's only slot is free: a new dial is admitted, joined and carried.
async fn assert_slot_is_free(
    fixture: &Fixture,
    server: &relay_core::RunningServer,
    host: &mut RawHost,
) {
    wait_metric(&server.http_url, SLOTS, 0.0).await;
    let lease = lease(fixture, &server.http_url, ENDPOINT).await;
    let probe = format!("sp-probe-{}", relay_proto::ids::random_id("n"));
    let mut dialer = dial_raw(&lease, &probe)
        .await
        .expect("the slot was not given back");
    let (splice_id, ticket, generation) = host.open_splice().await;
    assert_eq!(splice_id, probe);
    // Joined at once, so the probe does not depend on how long a dialer may wait for its host.
    let _host_side = join_splice(&server.ws_url, &splice_id, &ticket, generation)
        .await
        .expect("the probe could not be joined");
    assert_eq!(metric(&server.http_url, SLOTS).await, 1.0);
    futures_util::SinkExt::close(&mut dialer).await.unwrap();
    wait_metric(&server.http_url, SLOTS, 0.0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_slot_is_given_back_when_the_dialer_hangs_up_while_waiting_or_after_connecting() {
    let fixture = Fixture::new();
    let server = node(&fixture).await;
    let (mut host, _, _) =
        RawHost::seat(&server.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;

    // Hangs up while the host has not joined yet.
    let mut waiting = dial_raw(&lease, "sp-waiting").await.unwrap();
    let (_, ticket, generation) = host.open_splice().await;
    assert_eq!(metric(&server.http_url, SLOTS).await, 1.0);
    // The slot is taken: a second dial for the endpoint is refused meanwhile.
    assert_eq!(
        upgrade_refusal(dial_raw(&lease, "sp-second").await.unwrap_err()),
        (429, "quota_exceeded".to_owned())
    );
    futures_util::SinkExt::close(&mut waiting).await.unwrap();
    assert_slot_is_free(&fixture, &server, &mut host).await;
    // The ticket of the abandoned splice joins nothing.
    assert_eq!(
        upgrade_refusal(
            join_splice(&server.ws_url, "sp-waiting", &ticket, generation)
                .await
                .unwrap_err()
        )
        .0,
        401
    );

    // Hangs up after both sides are connected.
    let created = "fast_relay_splices_created_total{role=\"combined\"}";
    let created_before = metric(&server.http_url, created).await;
    let mut connected = dial_raw(&lease, "sp-connected").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut host_side = join_splice(&server.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    wait_metric(&server.http_url, created, created_before + 1.0).await;
    futures_util::SinkExt::close(&mut connected).await.unwrap();
    assert_eq!(splice_close(&mut host_side).await.0, 1000);
    assert_slot_is_free(&fixture, &server, &mut host).await;
    // A ticket is good for one join.
    assert_eq!(
        upgrade_refusal(
            join_splice(&server.ws_url, &splice_id, &ticket, generation)
                .await
                .unwrap_err()
        )
        .0,
        401
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_slot_is_given_back_when_the_lease_is_refused_or_the_host_never_joins() {
    let fixture = Fixture::new();
    let server = node_with_host_timeout(&fixture, 1_000).await;
    let (mut host, _, _) =
        RawHost::seat(&server.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;

    // The lease was revoked between the resolve and the dial.
    let revoke = RevokeRequest {
        endpoint_id: None,
        lease_id: Some(lease.lease_id.clone()),
        reason: "test".into(),
    };
    assert!(
        admin_post(&server.http_url, "/v1/admin/revoke", &revoke)
            .await
            .status()
            .is_success()
    );
    assert_eq!(
        upgrade_refusal(dial_raw(&lease, "sp-revoked").await.unwrap_err()),
        (401, "lease_revoked".to_owned())
    );
    assert_slot_is_free(&fixture, &server, &mut host).await;

    // The host is told, and does nothing.
    let lease = self::lease(&fixture, &server.http_url, ENDPOINT).await;
    let mut dialer = dial_raw(&lease, "sp-ignored").await.unwrap();
    host.open_splice().await;
    assert_eq!(
        splice_close(&mut dialer).await,
        (close_codes::HOST_TIMEOUT, "host_timeout".to_owned())
    );
    assert_eq!(
        metric(
            &server.http_url,
            "fast_relay_host_timeouts_total{role=\"combined\"}"
        )
        .await,
        1.0
    );
    assert_slot_is_free(&fixture, &server, &mut host).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_slot_is_given_back_when_a_newer_control_replaces_the_host_or_the_host_leaves() {
    let fixture = Fixture::new();
    let server = node(&fixture).await;
    let token = fixture.host_token(ENDPOINT);
    let (mut host, _, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;

    let mut waiting = dial_raw(&lease, "sp-replaced").await.unwrap();
    host.open_splice().await;
    let (mut newer, _, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    assert_eq!(
        splice_close(&mut waiting).await.0,
        close_codes::ENDPOINT_OFFLINE
    );
    assert_slot_is_free(&fixture, &server, &mut newer).await;

    // A connected splice ends with its host's Control connection.
    let mut connected = dial_raw(&lease, "sp-host-left").await.unwrap();
    let (splice_id, ticket, generation) = newer.open_splice().await;
    let mut host_side = join_splice(&server.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    drop(newer);
    assert_eq!(
        splice_close(&mut connected).await.0,
        close_codes::ENDPOINT_OFFLINE
    );
    assert_eq!(
        splice_close(&mut host_side).await.0,
        close_codes::ENDPOINT_OFFLINE
    );
    wait_metric(&server.http_url, SLOTS, 0.0).await;
    wait_metric(&server.http_url, "fast_relay_controls", 0.0).await;
    // With nobody seated a dial is refused before any slot is taken.
    assert_eq!(
        upgrade_refusal(dial_raw(&lease, "sp-nobody").await.unwrap_err()),
        (404, "endpoint_offline".to_owned())
    );
    assert_eq!(metric(&server.http_url, SLOTS).await, 0.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_slot_is_given_back_when_the_splice_is_revoked_or_the_cell_drains() {
    let fixture = Fixture::new();
    let (director, cells) = cluster(&fixture, &["cell-1"]).await;
    let cell = &cells[0];
    let (mut host, _, _) =
        RawHost::seat(&cell.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let lease = lease(&fixture, &director.http_url, ENDPOINT).await;
    let connect = |splice_id: &'static str| {
        let lease = lease.clone();
        async move { dial_raw(&lease, splice_id).await.unwrap() }
    };

    let mut revoked = connect("sp-revoked").await;
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut host_side = join_splice(&cell.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    let push = CellRevokeRequest {
        endpoint_id: None,
        lease_id: Some(lease.lease_id.clone()),
        reason: "test".into(),
    };
    let pushed = http()
        .post(format!("{}/v1/internal/revoke", cell.http_url))
        .header(relay_proto::headers::INTERNAL_SECRET, INTERNAL_SECRET)
        .json(&push)
        .send()
        .await
        .unwrap();
    assert!(pushed.status().is_success());
    assert_eq!(
        splice_close(&mut revoked).await,
        (close_codes::REVOKED, "revoked".to_owned())
    );
    assert_eq!(splice_close(&mut host_side).await.0, close_codes::REVOKED);
    wait_metric(&cell.http_url, SLOTS, 0.0).await;

    // Drain with an immediate deadline: what is still running is closed.
    let fresh = self::lease(&fixture, &director.http_url, ENDPOINT).await;
    let mut draining = dial_raw(&fresh, "sp-drained").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut host_side = join_splice(&cell.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    let drain = relay_proto::DrainRequest { grace_ms: Some(0) };
    assert!(
        admin_post(&director.http_url, "/v1/admin/cells/cell-1/drain", &drain)
            .await
            .status()
            .is_success()
    );
    assert_eq!(
        splice_close(&mut draining).await,
        (close_codes::DRAINING, "draining".to_owned())
    );
    assert_eq!(splice_close(&mut host_side).await.0, close_codes::DRAINING);
    wait_metric(&cell.http_url, SLOTS, 0.0).await;
    wait_metric(&cell.http_url, "fast_relay_controls", 0.0).await;
}

/// Sends a complete, valid upgrade request and resets the connection at once.
async fn abort_upgrade(addr: SocketAddr, lease_token: &str, splice_id: &str) {
    let Ok(mut tcp) = TcpStream::connect(addr).await else {
        return;
    };
    let request = format!(
        "GET /v1/splice?splice_id={splice_id} HTTP/1.1\r\nhost: {addr}\r\nconnection: upgrade\r\nupgrade: websocket\r\n\
         sec-websocket-version: 13\r\nsec-websocket-key: dGhlIHNhbXBsZSBub25jZQ==\r\nauthorization: Bearer {lease_token}\r\n\r\n"
    );
    if tcp.write_all(request.as_bytes()).await.is_ok() {
        // WHY: linger 0 turns the close into a reset, which is the point: the server
        // never sees a clean end. With a zero timeout the drop does not block.
        #[allow(deprecated)]
        let lingering = tcp.set_linger(Some(std::time::Duration::ZERO));
        lingering.unwrap();
    }
    drop(tcp);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn upgrades_aborted_at_every_moment_leave_no_slot_behind() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.max_splices_per_endpoint = std::num::NonZeroU32::new(64).unwrap();
    config.host_timeout_ms = 300;
    let server = start(config).await;
    let (_host, _, _) =
        RawHost::seat(&server.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;

    let mut aborts = Vec::new();
    for round in 0..40_u32 {
        for index in 0..20_u32 {
            let (addr, token) = (server.addr, lease.lease_token.clone());
            aborts.push(tokio::spawn(async move {
                // A different pause each time, so the reset lands before, during and after the upgrade.
                tokio::time::sleep(std::time::Duration::from_micros(u64::from(index) * 150)).await;
                abort_upgrade(addr, &token, &format!("sp-abort-{round}-{index}")).await;
            }));
        }
        tokio::time::sleep(ms(10)).await;
    }
    for abort in aborts {
        abort.await.unwrap();
    }
    // Every slot comes back once its host timeout has passed, at the latest.
    wait_metric(&server.http_url, SLOTS, 0.0).await;
    let mut dialer = dial_raw(&lease, "sp-after-aborts")
        .await
        .expect("aborted upgrades used up the endpoint's slots");
    futures_util::SinkExt::close(&mut dialer).await.unwrap();
}
