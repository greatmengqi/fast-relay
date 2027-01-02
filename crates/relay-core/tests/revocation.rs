#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! A revocation ends what it names, promptly, whatever the other Cells are doing.

mod support;

use std::time::{Duration, Instant};

use relay_proto::{
    HeartbeatRequest, PROTOCOL_VERSION, RevokeRequest, RevokeResponse, SeatFeed, close_codes,
};
use support::*;

/// Registers a Cell that heartbeats but whose internal address accepts connections and never answers.
async fn register_hung_cell(director_http_url: &str, cell_id: &str) {
    let hung = silent_listener().await;
    let heartbeat = HeartbeatRequest {
        protocol_version: PROTOCOL_VERSION,
        cell_id: cell_id.to_owned(),
        advertise_url: format!("ws://{hung}"),
        internal_url: format!("http://{hung}"),
        capacity: 16,
        max_hosts: 16,
        active_splices: 0,
        ready: true,
        seats: SeatFeed {
            incarnation: format!("inc-{cell_id}"),
            seq: 0,
            full: Some(Vec::new()),
            changes: Vec::new(),
        },
        active_leases: Vec::new(),
    };
    let response = http()
        .post(format!("{director_http_url}/v1/cells/heartbeat"))
        .header(relay_proto::headers::INTERNAL_SECRET, INTERNAL_SECRET)
        .json(&heartbeat)
        .send()
        .await
        .unwrap();
    assert!(response.status().is_success(), "{}", response.status());
}

async fn revoke(http_url: &str, request: &RevokeRequest) -> RevokeResponse {
    let response = admin_post(http_url, "/v1/admin/revoke", request).await;
    assert!(
        response.status().is_success(),
        "revoke answered {}",
        response.status()
    );
    response.json().await.unwrap()
}

fn endpoint_revoke() -> RevokeRequest {
    RevokeRequest {
        endpoint_id: Some(ENDPOINT.into()),
        lease_id: None,
        reason: "test".into(),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revocation_reaches_the_live_cell_while_other_cells_hang() {
    let fixture = Fixture::new();
    let mut director_config = fixture.director();
    director_config.revoke_cell_timeout_ms = 500;
    director_config.revoke_budget_ms = 1_500;
    director_config.cell_timeout_ms = 60_000;
    director_config.dead_cell_retention_ms = 600_000;
    let director = start(director_config).await;
    // The hung Cells sort before the live one, so a one-by-one push would reach them first.
    register_hung_cell(&director.http_url, "cell-a-hung").await;
    register_hung_cell(&director.http_url, "cell-b-hung").await;
    let live = start(fixture.cell("cell-z-live", &director.http_url)).await;
    wait_cells(&director.http_url, &["cell-z-live"]).await;

    let (mut host, _, _) =
        RawHost::seat(&live.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let lease = lease(&fixture, &director.http_url, ENDPOINT).await;
    let mut dialer = dial_raw(&lease, "sp-revoked").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut host_side = join_splice(&live.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();

    let started = Instant::now();
    let answer = revoke(&director.http_url, &endpoint_revoke()).await;
    let took = started.elapsed();
    assert!(took < Duration::from_secs(3), "the revoke took {took:?}");
    assert!(answer.revoked);
    // The live Cell confirmed. Its own heartbeat may have closed the splice a
    // moment before the push arrived, in which case the push found nothing left.
    assert_eq!(answer.notified_cells, 1);
    assert!(answer.kicked_splices <= 1, "{answer:?}");
    assert_eq!(answer.unconfirmed_cells, ["cell-a-hung", "cell-b-hung"]);

    assert_eq!(
        splice_close(&mut dialer).await,
        (close_codes::REVOKED, "revoked".to_owned())
    );
    assert_eq!(splice_close(&mut host_side).await.0, close_codes::REVOKED);
    wait_metric(&live.http_url, "fast_relay_splices", 0.0).await;
    assert_eq!(
        metric(
            &director.http_url,
            "fast_relay_revoke_unconfirmed_cells_total"
        )
        .await,
        2.0
    );
    // The lease that was revoked admits nobody any more.
    assert_eq!(
        upgrade_refusal(dial_raw(&lease, "sp-again").await.unwrap_err()),
        (401, "lease_revoked".to_owned())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revocation_whose_push_was_lost_is_applied_by_the_cells_next_heartbeat() {
    let fixture = Fixture::new();
    let mut director_config = fixture.director();
    director_config.revoke_cell_timeout_ms = 200;
    director_config.revoke_budget_ms = 400;
    let director = start(director_config).await;
    // The Cell heartbeats fine, but the address the Director pushes to swallows everything.
    let mut cell_config = fixture.cell("cell-1", &director.http_url);
    cell_config.internal_url = Some(format!("http://{}", silent_listener().await));
    cell_config.heartbeat_interval_ms = 300;
    let cell = start(cell_config).await;
    wait_cells(&director.http_url, &["cell-1"]).await;

    let (mut host, _, _) =
        RawHost::seat(&cell.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let lease = lease(&fixture, &director.http_url, ENDPOINT).await;
    let mut revoked = dial_raw(&lease, "sp-revoked").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut revoked_host_side = join_splice(&cell.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    // A second splice under another lease must survive the first one's revocation.
    let other_lease = self::lease(&fixture, &director.http_url, ENDPOINT).await;
    let mut kept = dial_raw(&other_lease, "sp-kept").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let _kept_host_side = join_splice(&cell.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    wait_metric(&cell.http_url, "fast_relay_splices", 2.0).await;

    let request = RevokeRequest {
        endpoint_id: None,
        lease_id: Some(lease.lease_id.clone()),
        reason: "test".into(),
    };
    let answer = revoke(&director.http_url, &request).await;
    assert_eq!((answer.notified_cells, answer.kicked_splices), (0, 0));
    assert_eq!(answer.unconfirmed_cells, ["cell-1"]);

    // No push arrived, yet the splice is closed as revoked within a few heartbeats.
    assert_eq!(
        splice_close(&mut revoked).await,
        (close_codes::REVOKED, "revoked".to_owned())
    );
    assert_eq!(
        splice_close(&mut revoked_host_side).await.0,
        close_codes::REVOKED
    );
    wait_metric(&cell.http_url, "fast_relay_splices", 1.0).await;
    // The other splice is untouched several heartbeats later.
    tokio::time::sleep(ms(900)).await;
    assert_eq!(metric(&cell.http_url, "fast_relay_splices").await, 1.0);
    futures_util::SinkExt::send(
        &mut kept,
        tokio_tungstenite::tungstenite::Message::binary(vec![1_u8; 8]),
    )
    .await
    .unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn revoking_an_endpoint_ends_its_splices_and_its_leases_but_not_the_host_or_other_endpoints()
{
    let fixture = Fixture::new();
    let server = start(fixture.combined()).await;
    let (host, pin) = expose(&fixture, &server.ws_url, ENDPOINT).await;
    let _echo = echo(host);
    let (other_host, other_pin) = expose(&fixture, &server.ws_url, "ep-other").await;
    let _other_echo = echo(other_host);
    let dialer = dialer(&fixture, &server.http_url, ENDPOINT, pin);
    let mut stream = dial(&dialer).await;
    assert_eq!(round_trip(&mut stream, b"before").await, b"before");
    let mut other = dial(&support::dialer(
        &fixture,
        &server.http_url,
        "ep-other",
        other_pin,
    ))
    .await;
    let unused = lease(&fixture, &server.http_url, ENDPOINT).await;

    let answer = revoke(&server.http_url, &endpoint_revoke()).await;
    assert!(
        answer.revoked && answer.kicked_splices <= 1 && answer.unconfirmed_cells.is_empty(),
        "{answer:?}"
    );
    assert!(answer.revoked_leases >= 2, "{answer:?}");
    let ended = within("the revoked splice to end", stream.recv()).await;
    let Err(relay_sdk::SdkError::Closed { code, .. }) = &ended else {
        panic!("expected a revoked close, got {ended:?}");
    };
    assert_eq!(*code, close_codes::REVOKED);
    // A lease issued before the revocation, and never used, is dead as well.
    assert_eq!(
        upgrade_refusal(dial_raw(&unused, "sp-unused").await.unwrap_err()),
        (401, "lease_revoked".to_owned())
    );
    assert_eq!(round_trip(&mut other, b"untouched").await, b"untouched");

    // The host keeps its seat: the operator ended sessions, not the service.
    assert_eq!(metric(&server.http_url, "fast_relay_controls").await, 2.0);
    let mut again = dial(&dialer).await;
    assert_eq!(round_trip(&mut again, b"after").await, b"after");
    assert_eq!(
        metric(
            &server.http_url,
            "fast_relay_revocations_total{role=\"combined\"}"
        )
        .await,
        1.0
    );
    assert!(status(&server.http_url).await.revocations_total >= 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoke_request_must_name_what_it_revokes() {
    let fixture = Fixture::new();
    let server = start(fixture.combined()).await;
    let nothing = RevokeRequest {
        endpoint_id: None,
        lease_id: None,
        reason: "test".into(),
    };
    assert_eq!(
        admin_post(&server.http_url, "/v1/admin/revoke", &nothing)
            .await
            .status()
            .as_u16(),
        400
    );
    let malformed = RevokeRequest {
        endpoint_id: Some("bad id".into()),
        lease_id: None,
        reason: "test".into(),
    };
    assert_eq!(
        admin_post(&server.http_url, "/v1/admin/revoke", &malformed)
            .await
            .status()
            .as_u16(),
        400
    );
    // Revoking something nobody holds succeeds and reports that nothing was affected.
    let unknown = RevokeRequest {
        endpoint_id: None,
        lease_id: Some("lease-unknown".into()),
        reason: "test".into(),
    };
    let answer = revoke(&server.http_url, &unknown).await;
    assert_eq!((answer.revoked_leases, answer.kicked_splices), (0, 0));
}
