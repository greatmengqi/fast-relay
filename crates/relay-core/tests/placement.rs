#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Where the Director puts hosts, and what a placement that moved on does to
//! the credentials issued under the old one.

mod support;

use std::collections::BTreeMap;

use relay_proto::{AssignRequest, AssignResponse, close_codes};
use support::*;

async fn assign(
    http_url: &str,
    fixture: &Fixture,
    endpoint: &str,
    reconnect: bool,
) -> reqwest::Response {
    http()
        .post(format!("{http_url}/v1/assign"))
        .bearer_auth(fixture.host_token(endpoint))
        .json(&AssignRequest {
            endpoint_id: endpoint.to_owned(),
            reconnect,
        })
        .send()
        .await
        .unwrap()
}

async fn placed(
    http_url: &str,
    fixture: &Fixture,
    endpoint: &str,
    reconnect: bool,
) -> AssignResponse {
    let response = assign(http_url, fixture, endpoint, reconnect).await;
    assert!(
        response.status().is_success(),
        "assign answered {}",
        response.status()
    );
    response.json().await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn idle_hosts_are_spread_over_the_cells_instead_of_piling_onto_one() {
    let fixture = Fixture::new();
    let (director, _cells) = cluster(&fixture, &["cell-1", "cell-2", "cell-3"]).await;
    let mut per_cell: BTreeMap<String, u32> = BTreeMap::new();
    for index in 0..30 {
        let placement = placed(&director.http_url, &fixture, &format!("ep-{index}"), true).await;
        *per_cell.entry(placement.cell_id).or_default() += 1;
    }
    // None of the hosts carries traffic, so load alone cannot tell the Cells apart.
    assert_eq!(per_cell.len(), 3, "{per_cell:?}");
    assert!(
        per_cell.values().all(|count| (8..=12).contains(count)),
        "{per_cell:?}"
    );
    let status = status(&director.http_url).await;
    assert_eq!(
        status
            .cells
            .iter()
            .map(|cell| cell.assigned_routes)
            .sum::<u32>(),
        30
    );
    assert_eq!(status.active_host_tickets, 30);
    assert_eq!(
        status.active_leases, 0,
        "host tickets were counted as splice leases"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_placed_host_stays_where_it_is_until_it_asks_to_move_off_a_cell_that_is_gone() {
    let fixture = Fixture::new();
    let (director, mut cells) = cluster(&fixture, &["cell-1", "cell-2"]).await;
    let first = placed(&director.http_url, &fixture, ENDPOINT, true).await;
    // Asking again, as a reconnect or as a renewal, names the same Cell and epoch.
    for reconnect in [true, false, true] {
        let again = placed(&director.http_url, &fixture, ENDPOINT, reconnect).await;
        assert_eq!(
            (again.cell_id.as_str(), again.route_epoch),
            (first.cell_id.as_str(), first.route_epoch)
        );
        assert_ne!(again.token, first.token, "a ticket was handed out twice");
    }

    // Its Cell dies. A renewal still names it; only a reconnect moves the host.
    let dead = cells
        .iter()
        .position(|cell| cell.ws_url == first.cell_ws_url)
        .unwrap();
    cells.remove(dead).shutdown().await;
    eventually("the director to notice the dead cell", || async {
        status(&director.http_url)
            .await
            .cells
            .iter()
            .any(|cell| cell.cell_id == first.cell_id && !cell.healthy)
            .then_some(())
    })
    .await;
    let renewal = placed(&director.http_url, &fixture, ENDPOINT, false).await;
    assert_eq!(
        (renewal.cell_id.as_str(), renewal.route_epoch),
        (first.cell_id.as_str(), first.route_epoch)
    );
    let moved = placed(&director.http_url, &fixture, ENDPOINT, true).await;
    assert_ne!(moved.cell_id, first.cell_id);
    assert_eq!(
        moved.route_epoch,
        first.route_epoch + 1,
        "a move raises the epoch by exactly one"
    );

    // With no Cell left, the answer is "come back later", never a verdict on the credential.
    cells.remove(0).shutdown().await;
    eventually("the director to notice the second dead cell", || async {
        status(&director.http_url)
            .await
            .cells
            .iter()
            .all(|cell| !cell.healthy)
            .then_some(())
    })
    .await;
    let response = assign(&director.http_url, &fixture, "ep-new", true).await;
    assert_eq!(
        response
            .headers()
            .get("retry-after")
            .and_then(|value| value.to_str().ok()),
        Some("2")
    );
    assert_eq!(
        refusal(response).await,
        (503, "no_cell_available".to_owned())
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_lease_issued_before_the_host_moved_is_refused_as_stale_and_a_new_resolve_finds_it() {
    let fixture = Fixture::new();
    let director = start(fixture.director()).await;
    let cell_1 = start(fixture.cell("cell-1", &director.http_url)).await;
    wait_cells(&director.http_url, &["cell-1"]).await;
    let (host, pin) = expose_assigned(&fixture, &director.http_url, ENDPOINT).await;
    let _echo = echo(host);
    let dialer = dialer(&fixture, &director.http_url, ENDPOINT, pin);
    let mut stream = dial(&dialer).await;
    assert_eq!(round_trip(&mut stream, b"on cell-1").await, b"on cell-1");
    let stale = lease(&fixture, &director.http_url, ENDPOINT).await;
    assert_eq!(stale.cell_id, "cell-1");

    let cell_2 = start(fixture.cell("cell-2", &director.http_url)).await;
    wait_cells(&director.http_url, &["cell-2"]).await;
    cell_1.shutdown().await;
    // The host notices, asks the Director, and is seated on cell-2 at a higher epoch.
    let fresh = eventually("the route to move", || async {
        let response = resolve(&fixture, &director.http_url, ENDPOINT).await;
        let lease: relay_proto::ResolveResponse = if response.status().is_success() {
            response.json().await.ok()?
        } else {
            return None;
        };
        (lease.cell_id == "cell-2").then_some(lease)
    })
    .await;
    assert!(fresh.epoch > stale.epoch);

    // The old lease names an epoch that is over, even when shown to the host's new Cell.
    let mut moved_lease = stale.clone();
    moved_lease.cell_url = cell_2.ws_url.clone();
    let refused = upgrade_refusal(dial_raw(&moved_lease, "sp-stale").await.unwrap_err());
    assert!(matches!(refused.0, 403 | 409), "{refused:?}");
    // The SDK dialer resolves again by itself and gets through.
    let mut stream = dial(&dialer).await;
    assert_eq!(round_trip(&mut stream, b"on cell-2").await, b"on cell-2");
    assert_eq!(metric(&cell_2.http_url, "fast_relay_splices").await, 1.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_seat_a_host_left_behind_on_its_old_cell_is_closed_as_stale_once_it_is_seated_elsewhere()
 {
    let fixture = Fixture::new();
    let (director, cells) = cluster(&fixture, &["cell-1", "cell-2"]).await;
    let first = placed(&director.http_url, &fixture, ENDPOINT, true).await;
    let (mut old, _, _) = RawHost::seat(&first.cell_ws_url, ENDPOINT, &first.token).await;

    // The operator drains the host's Cell; the host is told, and asks for a new place.
    let drain = relay_proto::DrainRequest { grace_ms: None };
    assert!(
        admin_post(
            &director.http_url,
            &format!("/v1/admin/cells/{}/drain", first.cell_id),
            &drain
        )
        .await
        .status()
        .is_success()
    );
    loop {
        match old.next().await {
            Received::Message(relay_proto::ControlMessage::Drain { .. }) => break,
            Received::Message(_) => {}
            ended @ (Received::Closed(..) | Received::Dropped) => {
                panic!("expected a drain notice, got {ended:?}")
            }
        }
    }
    let second = placed(&director.http_url, &fixture, ENDPOINT, true).await;
    assert_ne!(second.cell_id, first.cell_id);
    assert_eq!(second.route_epoch, first.route_epoch + 1);
    let (_new, _, _) = RawHost::seat(&second.cell_ws_url, ENDPOINT, &second.token).await;

    // The Director sees the newer seat and has the old Cell close the one left behind.
    assert_eq!(
        expect_close(old.next().await),
        (close_codes::EPOCH_STALE, "placement_moved".to_owned())
    );
    // A ticket of the old placement seats nobody on the new Cell, and the old one takes no new hosts.
    let stale_on_new = ws_connect(
        &format!("{}/v1/control?endpoint={ENDPOINT}", second.cell_ws_url),
        Some(&first.token),
        &[],
    )
    .await
    .unwrap_err();
    assert_eq!(
        upgrade_refusal(stale_on_new),
        (403, "wrong_cell".to_owned())
    );
    let back_on_old = ws_connect(
        &format!("{}/v1/control?endpoint={ENDPOINT}", first.cell_ws_url),
        Some(&first.token),
        &[],
    )
    .await
    .unwrap_err();
    assert_eq!(
        upgrade_refusal(back_on_old),
        (503, "cell_draining".to_owned())
    );
    drop(cells);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_hosts_claiming_one_endpoint_do_not_evict_each_other_in_a_loop() {
    let fixture = Fixture::new();
    let server = start(fixture.combined()).await;
    let (first, _) = expose(&fixture, &server.ws_url, ENDPOINT).await;
    let first_ended = first.wait_terminated();
    let (second, second_pin) = expose(&fixture, &server.ws_url, ENDPOINT).await;

    // The first host lost its seat to the second and does not snatch it straight back.
    eventually("the first host to lose its seat", || async {
        (first.status() == relay_sdk::HostStatus::Reconnecting).then_some(())
    })
    .await;
    tokio::time::sleep(ms(2_500)).await;
    assert_eq!(
        first.status(),
        relay_sdk::HostStatus::Reconnecting,
        "the first host reconnected and took the seat back"
    );
    assert!(matches!(
        second.status(),
        relay_sdk::HostStatus::Registered { .. }
    ));
    assert_eq!(
        metric(
            &server.http_url,
            "fast_relay_control_handshakes_total{kind=\"seated\"}"
        )
        .await,
        2.0
    );
    assert!(
        tokio::time::timeout(ms(50), first_ended).await.is_err(),
        "being superseded is not a reason to stop for good"
    );

    let _echo = echo(second);
    let mut stream = dial(&dialer(&fixture, &server.http_url, ENDPOINT, second_pin)).await;
    assert_eq!(
        round_trip(&mut stream, b"second host").await,
        b"second host"
    );
}
