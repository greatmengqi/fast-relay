#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Draining a Cell: hosts move, what is running finishes or is closed at the
//! deadline, and lifting the drain puts the Cell back to work.

mod support;

use relay_proto::{CellAdmissionState, DrainRequest, DrainResponse, close_codes};
use relay_sdk::SdkError;
use support::*;

async fn drain(http_url: &str, cell_id: &str, grace_ms: Option<u64>) -> DrainResponse {
    let response = admin_post(
        http_url,
        &format!("/v1/admin/cells/{cell_id}/drain"),
        &DrainRequest { grace_ms },
    )
    .await;
    assert!(
        response.status().is_success(),
        "drain answered {}",
        response.status()
    );
    response.json().await.unwrap()
}

async fn undrain(http_url: &str, cell_id: &str) -> DrainResponse {
    let response = admin_post(http_url, &format!("/v1/admin/cells/{cell_id}/undrain"), &()).await;
    assert!(
        response.status().is_success(),
        "undrain answered {}",
        response.status()
    );
    response.json().await.unwrap()
}

async fn cell_view(http_url: &str, cell_id: &str) -> relay_proto::CellView {
    status(http_url)
        .await
        .cells
        .into_iter()
        .find(|cell| cell.cell_id == cell_id)
        .unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drained_cell_hands_its_host_to_another_cell_and_keeps_the_splices_it_carries() {
    let fixture = Fixture::new();
    let (director, cells) = cluster(&fixture, &["cell-1"]).await;
    let (host, pin) = expose_assigned(&fixture, &director.http_url, ENDPOINT).await;
    let host_view = host.wait_terminated();
    let host = echo(host);
    let dialer = dialer(&fixture, &director.http_url, ENDPOINT, pin);
    let mut old_splice = dial(&dialer).await;
    assert_eq!(
        round_trip(&mut old_splice, b"before the drain").await,
        b"before the drain"
    );

    let _cell_2 = start(fixture.cell("cell-2", &director.http_url)).await;
    wait_cells(&director.http_url, &["cell-2"]).await;
    let answer = drain(&director.http_url, "cell-1", None).await;
    assert!(answer.draining && answer.notified_cell);
    assert_eq!(
        (answer.active_splices, answer.drain_deadline_unix_ms),
        (1, None)
    );

    // The host is seated on cell-2 within the drain spread, and new dialers reach it there.
    let moved = eventually("the route to move to cell-2", || async {
        let lease = lease(&fixture, &director.http_url, ENDPOINT).await;
        (lease.cell_id == "cell-2").then_some(lease)
    })
    .await;
    assert_eq!(moved.cell_id, "cell-2");
    let mut new_splice = dial(&dialer).await;
    assert_eq!(
        round_trip(&mut new_splice, b"after the drain").await,
        b"after the drain"
    );
    // The splice opened before the drain never noticed.
    assert_eq!(
        round_trip(&mut old_splice, b"still on cell-1").await,
        b"still on cell-1"
    );
    assert_eq!(metric(&cells[0].http_url, "fast_relay_splices").await, 1.0);

    let drained = cell_view(&director.http_url, "cell-1").await;
    assert!(drained.draining && drained.healthy);
    assert!(
        tokio::time::timeout(ms(50), host_view).await.is_err(),
        "the drain stopped the host"
    );
    drop(host);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_draining_cell_takes_no_new_hosts_or_dialers_and_closes_the_rest_at_its_deadline() {
    let fixture = Fixture::new();
    let (director, cells) = cluster(&fixture, &["cell-1"]).await;
    let cell = &cells[0];
    let token = fixture.host_token(ENDPOINT);
    let (mut host, _, _) = RawHost::seat(&cell.ws_url, ENDPOINT, &token).await;
    let lease = lease(&fixture, &director.http_url, ENDPOINT).await;
    let mut dialer = dial_raw(&lease, "sp-running").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut host_side = join_splice(&cell.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();

    let answer = drain(&director.http_url, "cell-1", Some(3_000)).await;
    let deadline = answer
        .drain_deadline_unix_ms
        .expect("a bounded drain has a deadline");
    assert!(deadline > relay_proto::now_unix_ms());
    // The host is told how long it has.
    let notice = host.next().await;
    let Received::Message(relay_proto::ControlMessage::Drain {
        grace_ms: Some(grace),
    }) = &notice
    else {
        panic!("expected a drain notice, got {notice:?}");
    };
    assert!(*grace <= 3_000);
    // Nothing new starts on the Cell.
    assert_eq!(
        upgrade_refusal(dial_raw(&lease, "sp-late").await.unwrap_err()),
        (503, "cell_draining".to_owned())
    );
    let late_host = ws_connect(
        &format!("{}/v1/control?endpoint=ep-late", cell.ws_url),
        Some(&fixture.host_token("ep-late")),
        &[],
    )
    .await
    .unwrap_err();
    assert_eq!(
        upgrade_refusal(late_host),
        (503, "cell_draining".to_owned())
    );
    // The Director stops sending dialers there: the only Cell is draining.
    let (status, code) = refusal(resolve(&fixture, &director.http_url, ENDPOINT).await).await;
    assert_eq!((status, code.as_str()), (503, "cell_unavailable"));

    // What was running runs until the deadline, and is closed then.
    assert_eq!(metric(&cell.http_url, "fast_relay_splices").await, 1.0);
    assert_eq!(
        splice_close(&mut dialer).await,
        (close_codes::DRAINING, "draining".to_owned())
    );
    assert_eq!(splice_close(&mut host_side).await.0, close_codes::DRAINING);
    assert!(
        relay_proto::now_unix_ms() + 50 >= deadline,
        "the splice was closed before the deadline"
    );
    assert_eq!(
        expect_close(host.next().await),
        (close_codes::DRAINING, "cell_draining".to_owned())
    );
    wait_metric(&cell.http_url, "fast_relay_controls", 0.0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn lifting_a_drain_cancels_its_deadline_and_the_cell_serves_again() {
    let fixture = Fixture::new();
    let (director, cells) = cluster(&fixture, &["cell-1"]).await;
    let cell = &cells[0];
    let (host, pin) = expose(&fixture, &cell.ws_url, ENDPOINT).await;
    let _echo = echo(host);
    let dialer = dialer(&fixture, &director.http_url, ENDPOINT, pin);
    let mut running = dial(&dialer).await;

    let drained = drain(&director.http_url, "cell-1", Some(2_000)).await;
    assert!(drained.draining);
    let lifted = undrain(&director.http_url, "cell-1").await;
    assert!(!lifted.draining && lifted.notified_cell && lifted.drain_deadline_unix_ms.is_none());

    // Well past the cancelled deadline the splice is alive and new ones are admitted.
    tokio::time::sleep(ms(2_600)).await;
    assert_eq!(round_trip(&mut running, b"survived").await, b"survived");
    let mut fresh = dial(&dialer).await;
    assert_eq!(round_trip(&mut fresh, b"fresh").await, b"fresh");
    let view = cell_view(&director.http_url, "cell-1").await;
    assert!(!view.draining && view.drain_deadline_unix_ms.is_none());
    assert_eq!(
        metric(
            &director.http_url,
            "fast_relay_drains_total{role=\"director\"}"
        )
        .await,
        2.0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_drain_pushed_while_heartbeats_race_it_still_closes_the_cell_at_its_deadline() {
    let fixture = Fixture::new();
    let director = start(fixture.director()).await;
    // Heartbeats every 10 ms: each answer repeats the drain next to the Director's push.
    let mut cell_config = fixture.cell("cell-1", &director.http_url);
    cell_config.heartbeat_interval_ms = 10;
    let cell = start(cell_config).await;
    wait_cells(&director.http_url, &["cell-1"]).await;

    for round in 0..5 {
        let endpoint = format!("ep-{round}");
        let (mut host, _, _) =
            RawHost::seat(&cell.ws_url, &endpoint, &fixture.host_token(&endpoint)).await;
        let lease = lease(&fixture, &director.http_url, &endpoint).await;
        let mut dialer = dial_raw(&lease, &format!("sp-{round}")).await.unwrap();
        host.open_splice().await;
        drain(&director.http_url, "cell-1", Some(300)).await;
        // The deadline holds however the push and the heartbeat answers interleaved.
        assert_eq!(
            splice_close(&mut dialer).await,
            (close_codes::DRAINING, "draining".to_owned()),
            "round {round}"
        );
        assert_eq!(
            expect_close(loop {
                match host.next().await {
                    Received::Message(_) => {}
                    ended @ (Received::Closed(..) | Received::Dropped) => break ended,
                }
            })
            .0,
            close_codes::DRAINING
        );
        undrain(&director.http_url, "cell-1").await;
        eventually("the cell to serve again", || async {
            (http()
                .get(format!("{}/readyz", cell.http_url))
                .send()
                .await
                .ok()?
                .status()
                .is_success())
            .then_some(())
        })
        .await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn drain_counts_splices_only_and_an_unknown_cell_is_not_found() {
    let fixture = Fixture::new();
    let (director, _cells) = cluster(&fixture, &["cell-1"]).await;
    // A placed host with no traffic: it holds a control ticket, which is not a splice.
    let (host, _pin) = expose_assigned(&fixture, &director.http_url, ENDPOINT).await;
    let _echo = echo(host);
    let answer = drain(&director.http_url, "cell-1", None).await;
    assert_eq!(
        (answer.active_splices, answer.active_leases),
        (0, 0),
        "an idle host kept the drain from looking finished"
    );
    let status = status(&director.http_url).await;
    assert_eq!(status.active_leases, 0);
    assert!(status.active_host_tickets >= 1);
    assert_eq!(status.cells[0].admission_state, CellAdmissionState::General);

    let unknown = admin_post(
        &director.http_url,
        "/v1/admin/cells/cell-nope/drain",
        &DrainRequest { grace_ms: None },
    )
    .await;
    assert_eq!(refusal(unknown).await, (404, "cell_not_found".to_owned()));
    let malformed = admin_post(&director.http_url, "/v1/admin/cells/bad%20id/undrain", &()).await;
    assert_eq!(malformed.status().as_u16(), 400);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_of_a_single_node_waits_out_a_drain_and_comes_back_when_it_is_lifted() {
    let fixture = Fixture::new();
    let server = start(fixture.combined()).await;
    let (host, pin) = expose(&fixture, &server.ws_url, ENDPOINT).await;
    let stopped = host.wait_terminated();
    let _echo = echo(host);
    let dialer = dialer(&fixture, &server.http_url, ENDPOINT, pin);
    dial(&dialer).await.close().await;

    drain(&server.http_url, "cell-local", Some(0)).await;
    wait_metric(&server.http_url, "fast_relay_controls", 0.0).await;
    let refused = dialer.connect().await;
    assert!(
        matches!(
            &refused,
            Err(SdkError::HttpStatus {
                status: 503,
                retry_after: Some(_),
                ..
            })
        ),
        "expected a paced refusal while draining, got {refused:?}"
    );
    undrain(&server.http_url, "cell-local").await;
    // The host has nowhere else to go; it keeps trying and is seated again.
    wait_metric(&server.http_url, "fast_relay_controls", 1.0).await;
    let mut stream = dial(&dialer).await;
    assert_eq!(round_trip(&mut stream, b"back").await, b"back");
    assert!(tokio::time::timeout(ms(50), stopped).await.is_err());
}
