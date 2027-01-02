#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Behaviour every store backend must share. Each case runs on SQLite, and on
//! PostgreSQL when the ignored tests are run against a real server.

mod support;

use std::collections::BTreeMap;

use pretty_assertions::assert_eq;
use relay_proto::{
    ActiveLease, AdmissionMembership, CellAdmissionState, LeaseKind, LeaseVerdict, SeatState,
};
use relay_store::{
    AdmissionChange, AdmissionError, AssignOutcome, DrainChange, IntentState, MaintenancePolicy,
    ResolveOutcome, StoreError, admission,
};
use support::*;

macro_rules! contract {
    ($($name:ident),* $(,)?) => {
        mod sqlite {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                super::$name(super::open(super::Backend::Sqlite).await).await;
            })*
        }
        mod postgres {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            #[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
            async fn $name() {
                super::$name(super::open(super::Backend::Postgres).await).await;
            })*
        }
    };
}

contract!(
    heartbeats_register_cells_and_track_incarnations,
    seat_feed_resyncs_when_the_cell_restarts_with_a_new_incarnation,
    seat_feed_asks_for_a_snapshot_after_a_gap_and_changes_nothing,
    seat_changes_apply_only_at_or_above_the_seat_generation,
    seats_of_a_silent_cell_stay_unverifiable_never_gone,
    a_newer_seat_elsewhere_fences_the_older_one_in_either_feed_order,
    direct_seats_take_routes_with_monotonic_epochs,
    heartbeat_cost_does_not_grow_with_the_number_of_endpoints,
    assign_spreads_idle_hosts_evenly_across_general_cells,
    assign_is_sticky_and_keeps_its_epoch_across_asks,
    only_a_reconnect_moves_a_host_and_the_move_is_exact_and_idempotent,
    assign_changes_nothing_when_replacement_capacity_is_insufficient,
    route_epoch_is_monotonic_and_a_late_report_cannot_lower_it,
    a_reported_seat_epoch_above_the_row_raises_the_next_epoch,
    concurrent_assigns_for_one_endpoint_settle_on_one_placement,
    concurrent_placements_of_different_hosts_never_exceed_max_hosts,
    assign_is_atomic_when_its_last_write_fails,
    admission_states_gate_fresh_and_migrating_hosts,
    resolve_tells_unknown_offline_and_unavailable_apart,
    lease_verdicts_cover_every_refusal,
    revocation_reconcile_tells_revoked_from_expired,
    revocation_reconcile_trusts_the_lease_row_over_clocks,
    drain_is_persisted_with_its_deadline_and_counts_only_splice_leases,
    every_drain_decision_gets_a_higher_generation_which_heartbeats_report,
    revoked_tokens_are_remembered,
    selector_rejects_a_membership_changed_after_it_was_inspected,
    selector_allows_one_concurrent_change_and_never_reopens_retired_cells,
    selector_adds_exact_migration_only_cells_after_the_boundary,
    a_dead_existing_only_cell_keeps_its_assignment,
    a_cell_that_heartbeats_again_keeps_its_routes,
    maintenance_purges_by_retention_and_forgets_the_cursor_of_dead_cells,
);

fn policy(now_ms: u64) -> MaintenancePolicy {
    MaintenancePolicy {
        now_ms,
        healthy_after_ms: HEALTHY_AFTER,
        dead_cell_retention_ms: 600_000,
        revocation_retention_ms: 3_600_000,
    }
}

async fn heartbeats_register_cells_and_track_incarnations(t: TestStore) {
    let store = t.store.as_ref();
    let mut cell = FakeCell::new("cell-1");
    assert_eq!(store.get_cell("cell-1").await.unwrap(), None);
    cell.beat(store, NOW).await;
    let first = store.get_cell("cell-1").await.unwrap().unwrap();
    assert_eq!(
        (first.capacity, first.max_hosts, first.incarnations_seen),
        (1_024, 1_000, 1)
    );
    assert_eq!(first.admission, CellAdmissionState::General);
    assert!(first.is_healthy(HEALTHY_AFTER) && !first.is_healthy(NOW + 1));

    cell.active_splices = 7;
    cell.beat(store, NOW + 50).await;
    cell.restart("cell-1-inc-2");
    cell.beat(store, NOW + 100).await;
    let later = store.get_cell("cell-1").await.unwrap().unwrap();
    assert_eq!(
        (
            later.active_splices,
            later.incarnations_seen,
            later.last_heartbeat_ms
        ),
        (7, 2, NOW + 100)
    );
    assert_eq!(later.incarnation, "cell-1-inc-2");

    cell.ready = false;
    cell.beat(store, NOW + 150).await;
    assert!(
        !store
            .get_cell("cell-1")
            .await
            .unwrap()
            .unwrap()
            .is_healthy(HEALTHY_AFTER)
    );
    assert_eq!(store.list_cells().await.unwrap().len(), 1);
    store.ping().await.unwrap();
}

async fn seat_feed_resyncs_when_the_cell_restarts_with_a_new_incarnation(t: TestStore) {
    let store = t.store.as_ref();
    let mut cell = FakeCell::new("cell-a");
    cell.join("host-1", None, 1);
    cell.join("host-2", None, 1);
    cell.beat(store, NOW).await;
    assert_eq!(
        store.get_cell("cell-a").await.unwrap().unwrap().endpoints,
        ["host-1", "host-2"]
    );

    cell.restart("restarted");
    cell.join("host-2", None, 5);
    // The Director does not know the new incarnation: changes alone are refused.
    let refused = store
        .heartbeat(&cell.heartbeat(NOW + 10, false))
        .await
        .unwrap();
    assert!(refused.seat_resync_required);
    assert_eq!(
        store.get_cell("cell-a").await.unwrap().unwrap().endpoints,
        ["host-1", "host-2"]
    );

    let applied = cell.beat(store, NOW + 20).await;
    assert!(!applied.seat_resync_required);
    assert_eq!(
        store.get_cell("cell-a").await.unwrap().unwrap().endpoints,
        ["host-2"]
    );
    assert_eq!(
        store.resolve_route("host-1", HEALTHY_AFTER).await.unwrap(),
        ResolveOutcome::HostOffline
    );
}

async fn seat_feed_asks_for_a_snapshot_after_a_gap_and_changes_nothing(t: TestStore) {
    let store = t.store.as_ref();
    let mut cell = FakeCell::new("cell-a");
    cell.join("host-1", None, 1);
    cell.beat(store, NOW).await;

    // Changes 2..=8 never reach the Director.
    for lost in 0..7 {
        cell.join(&format!("lost-{lost}"), None, 2);
    }
    cell.pending.clear();
    cell.join("host-9", None, 3);
    let gapped = store
        .heartbeat(&cell.heartbeat(NOW + 10, false))
        .await
        .unwrap();
    assert!(gapped.seat_resync_required);
    assert_eq!(
        store.get_cell("cell-a").await.unwrap().unwrap().endpoints,
        ["host-1"]
    );

    cell.beat(store, NOW + 20).await;
    assert_eq!(
        store
            .get_cell("cell-a")
            .await
            .unwrap()
            .unwrap()
            .endpoints
            .len(),
        9
    );
    // Once caught up, an unchanged page is accepted as is.
    assert!(
        !store
            .heartbeat(&cell.heartbeat(NOW + 30, false))
            .await
            .unwrap()
            .seat_resync_required
    );
}

async fn seat_changes_apply_only_at_or_above_the_seat_generation(t: TestStore) {
    let store = t.store.as_ref();
    let mut cell = FakeCell::new("cell-a");
    cell.join("host-1", None, 1);
    let current = cell.join("host-1", None, 2);
    cell.beat(store, NOW).await;
    let seat_state = || async {
        store
            .list_routes()
            .await
            .unwrap()
            .into_iter()
            .find(|r| r.endpoint_id == "host-1")
            .unwrap()
            .seat_state
    };
    assert_eq!(seat_state().await, Some(SeatState::Active));

    // A late report about the replaced Control connection changes nothing.
    let stale = support::seat("host-1", None, current - 1, 1);
    cell.seq += 1;
    cell.pending.push(relay_proto::SeatChange {
        seq: cell.seq,
        kind: relay_proto::SeatChangeKind::Leave,
        seat: stale,
        close_code: Some(4009),
    });
    cell.beat(store, NOW + 10).await;
    assert_eq!(seat_state().await, Some(SeatState::Active));

    cell.set_state("host-1", SeatState::DrainOnly);
    cell.beat(store, NOW + 20).await;
    assert_eq!(seat_state().await, Some(SeatState::DrainOnly));
    assert_eq!(
        store.resolve_route("host-1", HEALTHY_AFTER).await.unwrap(),
        ResolveOutcome::HostOffline
    );
    cell.set_state("host-1", SeatState::Active);
    cell.beat(store, NOW + 30).await;
    assert!(matches!(
        store.resolve_route("host-1", HEALTHY_AFTER).await.unwrap(),
        ResolveOutcome::Placed(_)
    ));
}

async fn seats_of_a_silent_cell_stay_unverifiable_never_gone(t: TestStore) {
    let store = t.store.as_ref();
    let mut cell = FakeCell::new("cell-a");
    cell.join("host-1", None, 1);
    cell.beat(store, NOW).await;

    // The Cell goes silent: its heartbeats stop arriving.
    let silent_since = NOW + 30_000;
    assert_eq!(
        store.resolve_route("host-1", silent_since).await.unwrap(),
        ResolveOutcome::CellUnavailable
    );
    let report = store.maintain(&policy(NOW + 60_000)).await.unwrap();
    assert_eq!((report.routes, report.seats), (0, 0));
    assert_eq!(
        store.get_cell("cell-a").await.unwrap().unwrap().endpoints,
        ["host-1"]
    );
    assert_eq!(store.list_routes().await.unwrap().len(), 1);

    // It comes back with nothing new to say and is trusted again without a snapshot.
    let back = store
        .heartbeat(&cell.heartbeat(NOW + 61_000, false))
        .await
        .unwrap();
    assert!(!back.seat_resync_required);
    assert!(matches!(
        store.resolve_route("host-1", NOW + 60_500).await.unwrap(),
        ResolveOutcome::Placed(_)
    ));
}

async fn a_newer_seat_elsewhere_fences_the_older_one_in_either_feed_order(t: TestStore) {
    for newer_first in [false, true] {
        let store = t.store.as_ref();
        let endpoint = format!("host-{newer_first}");
        let mut cells = cells(
            store,
            &[&format!("a-{newer_first}"), &format!("b-{newer_first}")],
        )
        .await;
        let (first, _, _) = placed(&assign(store, &endpoint, false, NOW).await);
        let (old_index, new_index) = if cells[0].id == first { (0, 1) } else { (1, 0) };
        // The host then moves: the old Cell dies as far as the Director can tell.
        cells[old_index].ready = false;
        cells[old_index].beat(store, NOW + 1).await;
        let (second, epoch, moved) = placed(&assign(store, &endpoint, true, NOW + 2).await);
        assert_eq!(
            (second.as_str(), epoch, moved),
            (cells[new_index].id.as_str(), 2, true)
        );
        cells[old_index].ready = true;

        let old_generation = cells[old_index].join(&endpoint, Some(1), 10);
        cells[new_index].join(&endpoint, Some(2), 2_000);
        let order = if newer_first {
            [new_index, old_index]
        } else {
            [old_index, new_index]
        };
        let mut outcomes = BTreeMap::new();
        for index in order {
            let outcome = cells[index].beat(store, NOW + 10).await;
            outcomes.insert(index, outcome);
        }
        // Whatever the order, the old Cell ends up told to drop the seat.
        let told = cells[old_index].beat(store, NOW + 20).await;
        assert_eq!(told.fenced_seats.len(), 1, "newer_first={newer_first}");
        assert_eq!(
            (
                told.fenced_seats[0].endpoint_id.as_str(),
                told.fenced_seats[0].generation
            ),
            (endpoint.as_str(), old_generation)
        );
        assert!(
            cells[new_index]
                .beat(store, NOW + 20)
                .await
                .fenced_seats
                .is_empty()
        );
        let ResolveOutcome::Placed(placement) =
            store.resolve_route(&endpoint, HEALTHY_AFTER).await.unwrap()
        else {
            panic!("the newer seat must be reachable");
        };
        assert_eq!((placement.cell_id, placement.epoch), (second, 2));

        // Reporting the leave acknowledges the fence.
        cells[old_index].leave(&endpoint);
        assert!(
            cells[old_index]
                .beat(store, NOW + 30)
                .await
                .fenced_seats
                .is_empty()
        );
        // Retire this round's Cells so the next round places among its own.
        for cell in &mut cells {
            cell.ready = false;
            cell.beat(store, NOW + 40).await;
        }
    }
}

async fn direct_seats_take_routes_with_monotonic_epochs(t: TestStore) {
    let store = t.store.as_ref();
    let mut cells = cells(store, &["cell-1", "cell-2"]).await;
    cells[0].join("host-1", None, 1_000);
    cells[0].beat(store, NOW).await;
    let route = || async {
        store
            .list_routes()
            .await
            .unwrap()
            .into_iter()
            .next()
            .unwrap()
    };
    assert_eq!(
        (route().await.cell_id.as_str(), route().await.epoch),
        ("cell-1", 1)
    );

    // The same host attaches to another Cell within the clock-skew margin: the seat that holds the route keeps it.
    cells[1].join("host-1", None, 1_500);
    let loser = cells[1].beat(store, NOW + 10).await;
    assert_eq!(loser.fenced_seats.len(), 1);
    assert_eq!(
        (route().await.cell_id.as_str(), route().await.epoch),
        ("cell-1", 1)
    );

    // A clearly later attach takes the route and bumps the epoch exactly once.
    cells[1].leave("host-1");
    cells[1].join("host-1", None, 5_000);
    assert!(cells[1].beat(store, NOW + 20).await.fenced_seats.is_empty());
    assert_eq!(
        (route().await.cell_id.as_str(), route().await.epoch),
        ("cell-2", 2)
    );
    assert_eq!(cells[0].beat(store, NOW + 30).await.fenced_seats.len(), 1);

    // Leaving keeps the route and its epoch; returning to the first Cell bumps it again.
    cells[1].leave("host-1");
    cells[1].beat(store, NOW + 40).await;
    assert_eq!(
        store.resolve_route("host-1", HEALTHY_AFTER).await.unwrap(),
        ResolveOutcome::HostOffline
    );
    cells[0].leave("host-1");
    cells[0].join("host-1", None, 9_000);
    cells[0].beat(store, NOW + 50).await;
    assert_eq!(
        (route().await.cell_id.as_str(), route().await.epoch),
        ("cell-1", 3)
    );
}

async fn heartbeat_cost_does_not_grow_with_the_number_of_endpoints(t: TestStore) {
    let store = t.store.as_ref();
    let mut cost = Vec::new();
    for (index, endpoints) in [10_usize, 2_000].into_iter().enumerate() {
        let mut cell = FakeCell::new(&format!("cell-{index}"));
        cell.max_hosts = 100_000;
        cell.beat(store, NOW).await;
        for n in 0..endpoints {
            cell.join(&format!("c{index}-host-{n}"), None, 1);
        }
        let before = t.operations();
        cell.beat(store, NOW + 10).await;
        let with_changes = t.operations() - before;
        assert_eq!(
            store
                .get_cell(&cell.id)
                .await
                .unwrap()
                .unwrap()
                .endpoints
                .len(),
            endpoints
        );

        let before = t.operations();
        cell.beat(store, NOW + 20).await;
        let unchanged = t.operations() - before;
        let before = t.operations();
        let mut snapshot = cell.heartbeat(NOW + 30, true);
        snapshot.active_leases = (0..endpoints.min(relay_proto::MAX_HEARTBEAT_ACTIVE_LEASES))
            .map(|n| ActiveLease {
                lease_id: format!("lease_{n}"),
                endpoint_id: format!("c{index}-host-{n}"),
                issued_at_unix_ms: 1,
            })
            .collect();
        store.heartbeat(&snapshot).await.unwrap();
        cost.push((with_changes, unchanged, t.operations() - before));
    }
    assert_eq!(
        cost[0], cost[1],
        "operations must not depend on the endpoint count"
    );
    // A heartbeat with nothing to report touches the Cell row and reads its fences.
    assert_eq!(cost[0].1, 2);
}

async fn assign_spreads_idle_hosts_evenly_across_general_cells(t: TestStore) {
    let store = t.store.as_ref();
    cells(store, &["cell-1", "cell-2", "cell-3"]).await;
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    for host in 0..30 {
        let (cell, epoch, moved) =
            placed(&assign(store, &format!("h{host}@test"), false, NOW).await);
        assert_eq!((epoch, moved), (1, true));
        *counts.entry(cell).or_default() += 1;
    }
    assert_eq!(counts.values().copied().collect::<Vec<_>>(), [10, 10, 10]);
    let loads: Vec<u32> = store
        .list_cells()
        .await
        .unwrap()
        .iter()
        .map(|cell| cell.assigned_routes)
        .collect();
    assert_eq!(loads, [10, 10, 10]);
}

async fn assign_is_sticky_and_keeps_its_epoch_across_asks(t: TestStore) {
    let store = t.store.as_ref();
    let mut cells = cells(store, &["cell-1", "cell-2"]).await;
    let first = placed(&assign(store, "host-1", false, NOW).await);
    assert_eq!((first.1, first.2), (1, true));
    for reconnect in [false, true, false] {
        let again = placed(&assign(store, "host-1", reconnect, NOW + 1).await);
        assert_eq!(again, (first.0.clone(), 1, false));
    }
    // Other hosts arriving do not disturb it, and its ticket verifies at its epoch.
    for host in 0..6 {
        assign(store, &format!("other-{host}"), false, NOW + 2).await;
    }
    let AssignOutcome::Assigned { lease, .. } = assign(store, "host-1", false, NOW + 3).await
    else {
        panic!("placed host must stay placed");
    };
    assert_eq!(
        (lease.kind, lease.epoch, lease.cell_id.as_str()),
        (LeaseKind::HostAssign, 1, first.0.as_str())
    );
    let check = store
        .verify_lease(
            &lease.lease_id,
            LeaseKind::HostAssign,
            "host-1",
            &first.0,
            1,
            NOW + 4,
        )
        .await
        .unwrap();
    assert_eq!(check.verdict, LeaseVerdict::Valid);
    cells[0].beat(store, NOW + 5).await;
}

async fn only_a_reconnect_moves_a_host_and_the_move_is_exact_and_idempotent(t: TestStore) {
    let store = t.store.as_ref();
    let mut cells = cells(store, &["cell-1", "cell-2", "cell-3"]).await;
    let (home, _, _) = placed(&assign(store, "host-1", false, NOW).await);
    let home_index = cells.iter().position(|cell| cell.id == home).unwrap();
    let load = |cell: &str| {
        let cell = cell.to_owned();
        async move {
            store
                .get_cell(&cell)
                .await
                .unwrap()
                .unwrap()
                .assigned_routes
        }
    };

    // The home Cell stops reporting. A renewal still answers the placement the host holds.
    let dead_after = NOW + 100;
    for cell in cells.iter_mut().filter(|cell| cell.id != home) {
        cell.beat(store, dead_after).await;
    }
    let mut renewal = assign_input("host-1", false, dead_after);
    renewal.healthy_after_ms = dead_after;
    assert_eq!(
        placed(&store.assign_route(&renewal).await.unwrap()),
        (home.clone(), 1, false)
    );

    // A reconnect moves it: the epoch advances exactly once and the counts follow.
    let mut reconnect = assign_input("host-1", true, dead_after);
    reconnect.healthy_after_ms = dead_after;
    let (target, epoch, moved) = placed(&store.assign_route(&reconnect).await.unwrap());
    assert_ne!(target, home);
    assert_eq!((epoch, moved), (2, true));
    assert_eq!((load(&home).await, load(&target).await), (0, 1));

    // Asking again changes nothing more.
    let mut retry = assign_input("host-1", true, dead_after);
    retry.healthy_after_ms = dead_after;
    assert_eq!(
        placed(&store.assign_route(&retry).await.unwrap()),
        (target.clone(), 2, false)
    );
    assert_eq!((load(&home).await, load(&target).await), (0, 1));

    // A draining Cell keeps renewing hosts but gives up reconnecting ones.
    store
        .set_cell_drain(
            &target,
            DrainChange::Drain { deadline_ms: None },
            dead_after,
        )
        .await
        .unwrap();
    let mut renew_on_draining = assign_input("host-1", false, dead_after);
    renew_on_draining.healthy_after_ms = dead_after;
    assert_eq!(
        placed(&store.assign_route(&renew_on_draining).await.unwrap()).1,
        2
    );
    let mut leave_draining = assign_input("host-1", true, dead_after);
    leave_draining.healthy_after_ms = dead_after;
    let (third, epoch, moved) = placed(&store.assign_route(&leave_draining).await.unwrap());
    assert!(third != target && third != home);
    assert_eq!((epoch, moved), (3, true));
    cells[home_index].beat(store, dead_after + 1).await;
}

async fn assign_changes_nothing_when_replacement_capacity_is_insufficient(t: TestStore) {
    let store = t.store.as_ref();
    let mut source = FakeCell::new("a-source");
    let mut replacement = FakeCell::new("b-replacement");
    replacement.max_hosts = 1;
    source.beat(store, NOW).await;
    assert_eq!(
        placed(&assign(store, "host-1", false, NOW).await).0,
        "a-source"
    );
    replacement.beat(store, NOW).await;
    assert_eq!(
        placed(&assign(store, "host-2", false, NOW).await).0,
        "b-replacement"
    );

    // The source dies; the only other Cell is full.
    let later = NOW + 100;
    replacement.beat(store, later).await;
    let mut reconnect = assign_input("host-1", true, later);
    reconnect.healthy_after_ms = later;
    assert_eq!(
        store.assign_route(&reconnect).await.unwrap(),
        AssignOutcome::CapacityExhausted
    );
    let routes: Vec<(String, String, u64)> = store
        .list_routes()
        .await
        .unwrap()
        .into_iter()
        .map(|r| (r.endpoint_id, r.cell_id, r.epoch))
        .collect();
    assert_eq!(
        routes,
        [
            ("host-1".to_owned(), "a-source".to_owned(), 1),
            ("host-2".to_owned(), "b-replacement".to_owned(), 1)
        ]
    );
    let loads: Vec<u32> = store
        .list_cells()
        .await
        .unwrap()
        .iter()
        .map(|cell| cell.assigned_routes)
        .collect();
    assert_eq!(loads, [1, 1]);
    assert_eq!(
        store
            .count_active_leases(LeaseKind::HostAssign, None, later)
            .await
            .unwrap(),
        2
    );

    // With no Cell at all that may take it, the answer says so.
    store
        .set_cell_drain(
            "b-replacement",
            DrainChange::Drain { deadline_ms: None },
            later,
        )
        .await
        .unwrap();
    let mut again = assign_input("host-1", true, later);
    again.healthy_after_ms = later;
    assert_eq!(
        store.assign_route(&again).await.unwrap(),
        AssignOutcome::NoCellAvailable
    );
}

async fn route_epoch_is_monotonic_and_a_late_report_cannot_lower_it(t: TestStore) {
    let store = t.store.as_ref();
    let mut cells = cells(store, &["cell-1", "cell-2"]).await;
    let (first, _, _) = placed(&assign(store, "host-1", false, NOW).await);
    let (first_index, other_index) = if cells[0].id == first { (0, 1) } else { (1, 0) };

    // The Cell dies long enough for maintenance to forget its routes.
    let later = NOW + 700_000;
    cells[other_index].beat(store, later).await;
    let mut maintenance = policy(later);
    maintenance.healthy_after_ms = later;
    assert_eq!(store.maintain(&maintenance).await.unwrap().routes, 1);
    assert!(store.list_routes().await.unwrap().is_empty());

    // A new placement still books above every epoch ever handed out.
    let mut fresh = assign_input("host-1", false, later);
    fresh.healthy_after_ms = later;
    assert_eq!(
        placed(&store.assign_route(&fresh).await.unwrap()),
        (cells[other_index].id.clone(), 2, true)
    );

    // The dead Cell returns and reports its old seat: the route and epoch stay, the seat is fenced.
    cells[first_index].join("host-1", Some(1), 50);
    let late = cells[first_index].beat(store, later + 1).await;
    assert_eq!(late.fenced_seats.len(), 1);
    let route = store.list_routes().await.unwrap().remove(0);
    assert_eq!(
        (route.cell_id, route.epoch),
        (cells[other_index].id.clone(), 2)
    );
}

async fn a_reported_seat_epoch_above_the_row_raises_the_next_epoch(t: TestStore) {
    let store = t.store.as_ref();
    let mut cells = cells(store, &["cell-1", "cell-2"]).await;
    let (home, epoch, _) = placed(&assign(store, "host-1", false, NOW).await);
    assert_eq!(epoch, 1);
    let home_index = cells.iter().position(|cell| cell.id == home).unwrap();
    // The host presents a ticket from an epoch this database never recorded
    // (it was issued just before a failover to an older copy).
    cells[home_index].join("host-1", Some(41), 10);
    assert!(
        cells[home_index]
            .beat(store, NOW + 1)
            .await
            .fenced_seats
            .is_empty()
    );
    let route = store.list_routes().await.unwrap().remove(0);
    assert_eq!((route.cell_id.as_str(), route.epoch), (home.as_str(), 41));

    let later = NOW + 100;
    cells[1 - home_index].beat(store, later).await;
    let mut reconnect = assign_input("host-1", true, later);
    reconnect.healthy_after_ms = later;
    assert_eq!(placed(&store.assign_route(&reconnect).await.unwrap()).1, 42);
}

async fn concurrent_assigns_for_one_endpoint_settle_on_one_placement(t: TestStore) {
    let store = t.store.clone();
    cells(store.as_ref(), &["cell-1", "cell-2", "cell-3"]).await;
    let asks = (0..8).map(|_| {
        let store = store.clone();
        tokio::spawn(async move { placed(&assign(store.as_ref(), "host-1", false, NOW).await) })
    });
    let answers: Vec<(String, u64, bool)> = futures_util::future::join_all(asks)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    let (cell, epoch, _) = answers[0].clone();
    assert!(
        answers
            .iter()
            .all(|answer| (answer.0.as_str(), answer.1) == (cell.as_str(), epoch))
    );
    assert_eq!(epoch, 1);
    assert_eq!(answers.iter().filter(|answer| answer.2).count(), 1);
    assert_eq!(store.list_routes().await.unwrap().len(), 1);
    assert_eq!(
        store
            .count_active_leases(LeaseKind::HostAssign, None, NOW)
            .await
            .unwrap(),
        8
    );
}

async fn concurrent_placements_of_different_hosts_never_exceed_max_hosts(t: TestStore) {
    // Each placement holds only its own endpoint's mutex. Counting a Cell's
    // hosts and writing the route must still be one step, or every placement
    // that read the count before the others committed lands on the same Cell.
    for round in 0..3_u64 {
        let store = t.store.clone();
        let (small, roomy) = (format!("small-{round}"), format!("roomy-{round}"));
        for (id, max_hosts) in [(&small, 2), (&roomy, 3)] {
            let mut cell = FakeCell::new(id);
            cell.max_hosts = max_hosts;
            cell.beat(store.as_ref(), NOW).await;
        }
        let asks = (0..12).map(|host| {
            let store = store.clone();
            tokio::spawn(async move {
                assign(
                    store.as_ref(),
                    &format!("host-{round}-{host}"),
                    true,
                    NOW + 1,
                )
                .await
            })
        });
        let outcomes: Vec<AssignOutcome> = futures_util::future::join_all(asks)
            .await
            .into_iter()
            .map(Result::unwrap)
            .collect();
        let placed_hosts = outcomes
            .iter()
            .filter(|outcome| matches!(outcome, AssignOutcome::Assigned { .. }))
            .count();
        let refused = outcomes
            .iter()
            .filter(|outcome| **outcome == AssignOutcome::CapacityExhausted)
            .count();
        assert_eq!((placed_hosts, refused), (5, 7), "round {round}");
        let loads: Vec<(String, u32)> = store
            .list_cells()
            .await
            .unwrap()
            .into_iter()
            .filter(|cell| cell.cell_id == small || cell.cell_id == roomy)
            .map(|cell| (cell.cell_id, cell.assigned_routes))
            .collect();
        assert_eq!(loads, [(roomy, 3), (small, 2)], "round {round}");
        // The Cells of this round are full for good; the next round brings its own.
    }
}

async fn assign_is_atomic_when_its_last_write_fails(t: TestStore) {
    let store = t.store.as_ref();
    cells(store, &["cell-1"]).await;
    let taken = assign_input("host-1", false, NOW);
    store.assign_route(&taken).await.unwrap();

    // Recording the ticket is the placement's last write; here it collides.
    let mut colliding = assign_input("host-2", false, NOW);
    colliding.lease_id = taken.lease_id.clone();
    let error = store.assign_route(&colliding).await.unwrap_err();
    assert!(
        matches!(&error, StoreError::Database(db) if db.class == relay_store::FailureClass::Conflict),
        "{error}"
    );
    assert!(!error.is_transient());
    let routes: Vec<String> = store
        .list_routes()
        .await
        .unwrap()
        .into_iter()
        .map(|r| r.endpoint_id)
        .collect();
    assert_eq!(routes, ["host-1"]);
    assert_eq!(
        store.resolve_route("host-2", HEALTHY_AFTER).await.unwrap(),
        ResolveOutcome::Unknown
    );
    assert_eq!(
        store
            .get_cell("cell-1")
            .await
            .unwrap()
            .unwrap()
            .assigned_routes,
        1
    );
    // The same host can be placed afterwards, from epoch 1.
    assert_eq!(placed(&assign(store, "host-2", false, NOW).await).1, 1);
}

async fn admission_states_gate_fresh_and_migrating_hosts(t: TestStore) {
    let store = t.store.as_ref();
    let mut cells = cells(store, &["c1", "c2", "c3"]).await;
    assert_eq!(placed(&assign(store, "resident", false, NOW).await).1, 1);
    let resident_cell = placed(&assign(store, "resident", false, NOW).await).0;
    for cell in ["c1", "c2", "c3"] {
        let state = if cell == resident_cell {
            CellAdmissionState::ExistingOnly
        } else {
            CellAdmissionState::MigrationOnly
        };
        store.set_cell_admission(cell, state, NOW).await.unwrap();
    }
    // Nothing is open to a fresh host, but the resident keeps its Cell.
    assert_eq!(
        assign(store, "newcomer", false, NOW).await,
        AssignOutcome::NoCellAvailable
    );
    assert_eq!(
        placed(&assign(store, "resident", true, NOW).await),
        (resident_cell.clone(), 1, false)
    );

    // When the resident's Cell dies, migration-only Cells take it.
    let later = NOW + 100;
    for cell in cells.iter_mut().filter(|cell| cell.id != resident_cell) {
        cell.beat(store, later).await;
    }
    let mut reconnect = assign_input("resident", true, later);
    reconnect.healthy_after_ms = later;
    let (target, epoch, _) = placed(&store.assign_route(&reconnect).await.unwrap());
    assert_ne!(target, resident_cell);
    assert_eq!(epoch, 2);
    assert_eq!(
        store
            .set_cell_admission("missing", CellAdmissionState::General, NOW)
            .await
            .unwrap_err()
            .to_string(),
        "cell_not_found"
    );
}

async fn resolve_tells_unknown_offline_and_unavailable_apart(t: TestStore) {
    let store = t.store.as_ref();
    let mut cells = cells(store, &["cell-1"]).await;
    assert_eq!(
        store.resolve_route("host-1", HEALTHY_AFTER).await.unwrap(),
        ResolveOutcome::Unknown
    );
    // Placed but not yet connected.
    assign(store, "host-1", false, NOW).await;
    assert_eq!(
        store.resolve_route("host-1", HEALTHY_AFTER).await.unwrap(),
        ResolveOutcome::HostOffline
    );
    cells[0].join("host-1", Some(1), 5);
    cells[0].beat(store, NOW + 1).await;
    let ResolveOutcome::Placed(placement) =
        store.resolve_route("host-1", HEALTHY_AFTER).await.unwrap()
    else {
        panic!("a seated host on a healthy Cell resolves");
    };
    assert_eq!(
        (
            placement.cell_id.as_str(),
            placement.cell_url.as_str(),
            placement.epoch
        ),
        ("cell-1", "ws://cell-1.test:9000", 1)
    );

    store
        .set_cell_drain("cell-1", DrainChange::Drain { deadline_ms: None }, NOW + 2)
        .await
        .unwrap();
    assert_eq!(
        store.resolve_route("host-1", HEALTHY_AFTER).await.unwrap(),
        ResolveOutcome::CellUnavailable
    );
    store
        .set_cell_drain("cell-1", DrainChange::Undrain, NOW + 3)
        .await
        .unwrap();
    assert!(matches!(
        store.resolve_route("host-1", HEALTHY_AFTER).await.unwrap(),
        ResolveOutcome::Placed(_)
    ));
    assert_eq!(
        store.resolve_route("host-1", NOW + 50).await.unwrap(),
        ResolveOutcome::CellUnavailable
    );
}

async fn lease_verdicts_cover_every_refusal(t: TestStore) {
    let store = t.store.as_ref();
    let mut cells = cells(store, &["cell-1", "cell-2"]).await;
    let (home, _, _) = placed(&assign(store, "host-1", false, NOW).await);
    let other = if home == "cell-1" { "cell-2" } else { "cell-1" };
    let insert = |id: &'static str, endpoint: &'static str, cell: String, epoch: u64, ttl: u64| async move {
        store
            .insert_lease(&splice_lease(id, endpoint, &cell, epoch, NOW, ttl))
            .await
            .unwrap();
    };
    insert("good", "host-1", home.clone(), 1, 30_000).await;
    insert("short", "host-1", home.clone(), 1, 10).await;
    insert("revoked", "host-1", home.clone(), 1, 30_000).await;
    insert("elsewhere", "host-1", other.to_owned(), 1, 30_000).await;
    assert!(
        store
            .revoke_lease("revoked", "test", NOW + 1)
            .await
            .unwrap()
    );
    assert!(
        !store
            .revoke_lease("revoked", "test", NOW + 2)
            .await
            .unwrap()
    );

    let verdict = |lease: &'static str,
                   kind,
                   endpoint: &'static str,
                   cell: String,
                   epoch: u64,
                   now: u64| async move {
        store
            .verify_lease(lease, kind, endpoint, &cell, epoch, now)
            .await
            .unwrap()
    };
    let valid = verdict(
        "good",
        LeaseKind::Splice,
        "host-1",
        home.clone(),
        1,
        NOW + 5,
    )
    .await;
    assert_eq!(
        (valid.verdict, valid.issued_at_ms),
        (LeaseVerdict::Valid, Some(NOW))
    );
    for (lease, kind, endpoint, cell, epoch, now, expected) in [
        (
            "missing",
            LeaseKind::Splice,
            "host-1",
            home.clone(),
            1,
            NOW + 5,
            LeaseVerdict::Unknown,
        ),
        // A splice lease is never a host ticket, and the other way round.
        (
            "good",
            LeaseKind::HostAssign,
            "host-1",
            home.clone(),
            1,
            NOW + 5,
            LeaseVerdict::Unknown,
        ),
        (
            "good",
            LeaseKind::Splice,
            "host-2",
            home.clone(),
            1,
            NOW + 5,
            LeaseVerdict::EndpointMismatch,
        ),
        (
            "revoked",
            LeaseKind::Splice,
            "host-1",
            home.clone(),
            1,
            NOW + 5,
            LeaseVerdict::Revoked,
        ),
        (
            "short",
            LeaseKind::Splice,
            "host-1",
            home.clone(),
            1,
            NOW + 10,
            LeaseVerdict::Expired,
        ),
        (
            "good",
            LeaseKind::Splice,
            "host-1",
            other.to_owned(),
            1,
            NOW + 5,
            LeaseVerdict::NotHere,
        ),
        (
            "elsewhere",
            LeaseKind::Splice,
            "host-1",
            other.to_owned(),
            1,
            NOW + 5,
            LeaseVerdict::NotHere,
        ),
        (
            "good",
            LeaseKind::Splice,
            "host-1",
            home.clone(),
            2,
            NOW + 5,
            LeaseVerdict::EpochStale,
        ),
    ] {
        let check = verdict(lease, kind, endpoint, cell, epoch, now).await;
        assert_eq!(
            (check.verdict, check.issued_at_ms),
            (expected, None),
            "{lease} as {kind:?}"
        );
    }

    // After the host moves, the lease issued for the old placement is stale there and not held elsewhere.
    let later = NOW + 100;
    let other_index = cells.iter().position(|cell| cell.id == other).unwrap();
    cells[other_index].beat(store, later).await;
    let mut reconnect = assign_input("host-1", true, later);
    reconnect.healthy_after_ms = later;
    assert_eq!(
        placed(&store.assign_route(&reconnect).await.unwrap()).0,
        other
    );
    assert_eq!(
        verdict("good", LeaseKind::Splice, "host-1", home.clone(), 1, later)
            .await
            .verdict,
        LeaseVerdict::NotHere
    );
    assert_eq!(
        store
            .get_lease("good")
            .await
            .unwrap()
            .unwrap()
            .grant
            .cell_id,
        home
    );
    assert_eq!(store.get_lease("missing").await.unwrap(), None);
}

async fn revocation_reconcile_tells_revoked_from_expired(t: TestStore) {
    let store = t.store.as_ref();
    let mut cell = FakeCell::new("cell-1");
    cell.beat(store, NOW).await;
    for (id, endpoint) in [
        ("l-keep", "host-a"),
        ("l-single", "host-a"),
        ("l-old", "host-b"),
    ] {
        store
            .insert_lease(&splice_lease(id, endpoint, "cell-1", 1, NOW, 30_000))
            .await
            .unwrap();
    }
    assert!(
        store
            .revoke_lease("l-single", "compromised", NOW + 100)
            .await
            .unwrap()
    );
    assert_eq!(
        store
            .revoke_endpoint("host-b", "compromised", NOW + 200)
            .await
            .unwrap(),
        1
    );
    store
        .insert_lease(&splice_lease(
            "l-new",
            "host-b",
            "cell-1",
            1,
            NOW + 500,
            30_000,
        ))
        .await
        .unwrap();
    assert_eq!(store.count_revocations().await.unwrap(), 2);

    let active = |id: &str, endpoint: &str, issued: u64| ActiveLease {
        lease_id: id.to_owned(),
        endpoint_id: endpoint.to_owned(),
        issued_at_unix_ms: issued,
    };
    cell.active_leases = vec![
        active("l-keep", "host-a", NOW),
        active("l-single", "host-a", NOW),
        active("l-old", "host-b", NOW),
        // Issued after the endpoint-wide revocation: a new, valid splice.
        active("l-new", "host-b", NOW + 500),
        // Long expired and purged: unknown to the Director, but never revoked.
        active("l-gone", "host-a", 1),
    ];
    let outcome = cell.beat(store, NOW + 1_000).await;
    assert_eq!(outcome.revoked_lease_ids, ["l-old", "l-single"]);

    // Expired leases go long before revocations do, except the revoked ones:
    // their rows are what the verdict is read from. The verdict does not change.
    let much_later = NOW + 200_000;
    cell.beat(store, much_later).await;
    assert_eq!(store.maintain(&policy(much_later)).await.unwrap().leases, 2);
    assert_eq!(store.get_lease("l-keep").await.unwrap(), None);
    assert_eq!(store.get_lease("l-new").await.unwrap(), None);
    for id in ["l-single", "l-old"] {
        let row = store.get_lease(id).await.unwrap().unwrap();
        assert!(row.revoked_at_ms.is_some(), "{id}");
    }
    assert_eq!(
        cell.beat(store, much_later + 1).await.revoked_lease_ids,
        ["l-old", "l-single"]
    );

    // Past the retention window the revocations go, and those rows with them.
    let retention_over = NOW + 4_000_000;
    cell.beat(store, retention_over).await;
    let report = store.maintain(&policy(retention_over)).await.unwrap();
    assert_eq!((report.leases, report.revocations), (2, 2));
    assert_eq!(store.count_revocations().await.unwrap(), 0);
    assert_eq!(store.get_lease("l-single").await.unwrap(), None);
}

async fn revocation_reconcile_trusts_the_lease_row_over_clocks(t: TestStore) {
    // Leases are stamped by the Director that issued them and revocations by the
    // one that recorded them. Their clocks differ, and a millisecond holds more
    // than one event, so the order of two stamps is not the order of the events.
    let store = t.store.as_ref();
    let mut cell = FakeCell::new("cell-1");
    // A directly attached host: the endpoint is placed at epoch 1 without a ticket lease.
    cell.join("host-a", None, NOW);
    cell.beat(store, NOW).await;
    let active = |id: &str, issued: u64| ActiveLease {
        lease_id: id.to_owned(),
        endpoint_id: "host-a".to_owned(),
        issued_at_unix_ms: issued,
    };
    let lease =
        |id: &str, issued: u64, ttl: u64| splice_lease(id, "host-a", "cell-1", 1, issued, ttl);

    // Issued before the revocation by a Director whose clock runs ahead.
    store
        .insert_lease(&lease("l-fast-clock", NOW + 50, 30_000))
        .await
        .unwrap();
    // Expired before the revocation; its splice is still running.
    store
        .insert_lease(&lease("l-expired", NOW - 5_000, 1_000))
        .await
        .unwrap();
    assert_eq!(
        store
            .revoke_endpoint("host-a", "compromised", NOW)
            .await
            .unwrap(),
        1
    );
    // Issued after the revocation: in the same millisecond, and by a slow clock.
    store
        .insert_lease(&lease("l-same-ms", NOW, 30_000))
        .await
        .unwrap();
    store
        .insert_lease(&lease("l-slow-clock", NOW - 50, 30_000))
        .await
        .unwrap();

    let revoked_at =
        |id: &'static str| async move { store.get_lease(id).await.unwrap().unwrap().revoked_at_ms };
    assert_eq!(revoked_at("l-fast-clock").await, Some(NOW));
    assert_eq!(revoked_at("l-same-ms").await, None);
    assert_eq!(revoked_at("l-slow-clock").await, None);

    cell.active_leases = vec![
        active("l-fast-clock", NOW + 50),
        active("l-expired", NOW - 5_000),
        active("l-same-ms", NOW),
        active("l-slow-clock", NOW - 50),
    ];
    // What was revoked is closed, and only that: the endpoint's older splices,
    // expired lease or not, and nothing issued since.
    assert_eq!(
        cell.beat(store, NOW + 100).await.revoked_lease_ids,
        ["l-expired", "l-fast-clock"]
    );
    for (id, verdict) in [
        ("l-fast-clock", LeaseVerdict::Revoked),
        ("l-same-ms", LeaseVerdict::Valid),
        ("l-slow-clock", LeaseVerdict::Valid),
    ] {
        // The Cell's own check and the reconcile agree about every live lease.
        let check = store
            .verify_lease(id, LeaseKind::Splice, "host-a", "cell-1", 1, NOW + 100)
            .await
            .unwrap();
        assert_eq!(check.verdict, verdict, "{id}");
    }

    // Long after every lease expired, maintenance has removed none of these rows:
    // each is stamped at or before the revocation, so without its row the stamps
    // alone would decide, and for three of the four they would decide wrongly.
    let expired_long_ago = NOW + 200_000;
    cell.beat(store, expired_long_ago).await;
    assert_eq!(
        store
            .maintain(&policy(expired_long_ago))
            .await
            .unwrap()
            .leases,
        0
    );
    assert_eq!(
        cell.beat(store, expired_long_ago + 1)
            .await
            .revoked_lease_ids,
        ["l-expired", "l-fast-clock"]
    );

    // A later revocation of the endpoint covers the splices the first one did not.
    let again = expired_long_ago + 2;
    assert_eq!(
        store
            .revoke_endpoint("host-a", "again", again)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        cell.beat(store, again + 1).await.revoked_lease_ids,
        ["l-expired", "l-fast-clock", "l-same-ms", "l-slow-clock"]
    );

    // Once both revocations are past their retention, the rows go with them.
    let retention_over = again + 4_000_000;
    cell.beat(store, retention_over).await;
    let report = store.maintain(&policy(retention_over)).await.unwrap();
    assert_eq!((report.leases, report.revocations), (4, 2));
}

async fn drain_is_persisted_with_its_deadline_and_counts_only_splice_leases(t: TestStore) {
    let store = t.store.as_ref();
    let mut cell = FakeCell::new("cell-1");
    cell.beat(store, NOW).await;
    // A host ticket is recorded for the Cell but is not a splice.
    assign(store, "host-1", false, NOW).await;
    assert_eq!(
        store
            .count_active_leases(LeaseKind::Splice, Some("cell-1"), NOW)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        store
            .count_active_leases(LeaseKind::HostAssign, Some("cell-1"), NOW)
            .await
            .unwrap(),
        1
    );
    store
        .insert_lease(&splice_lease("s1", "host-1", "cell-1", 1, NOW, 30_000))
        .await
        .unwrap();
    store
        .insert_lease(&splice_lease("s2", "host-1", "cell-9", 1, NOW, 30_000))
        .await
        .unwrap();
    assert_eq!(
        store
            .count_active_leases(LeaseKind::Splice, Some("cell-1"), NOW)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        store
            .count_active_leases(LeaseKind::Splice, None, NOW)
            .await
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .count_active_leases(LeaseKind::Splice, None, NOW + 30_000)
            .await
            .unwrap(),
        0
    );
    assert_eq!(store.list_active_leases(NOW, 2).await.unwrap().len(), 2);

    let drained = store
        .set_cell_drain(
            "cell-1",
            DrainChange::Drain {
                deadline_ms: Some(NOW + 5_000),
            },
            NOW,
        )
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (drained.draining, drained.drain_deadline_ms),
        (true, Some(NOW + 5_000))
    );
    // Any Director answers the Cell's next heartbeat with the same deadline.
    let told = cell.beat(store, NOW + 10).await;
    assert_eq!(
        (told.draining, told.drain_deadline_ms),
        (true, Some(NOW + 5_000))
    );

    let lifted = store
        .set_cell_drain("cell-1", DrainChange::Undrain, NOW + 20)
        .await
        .unwrap()
        .unwrap();
    assert_eq!((lifted.draining, lifted.drain_deadline_ms), (false, None));
    let told = cell.beat(store, NOW + 30).await;
    assert_eq!((told.draining, told.drain_deadline_ms), (false, None));
    assert_eq!(
        store
            .set_cell_drain("missing", DrainChange::Undrain, NOW)
            .await
            .unwrap(),
        None
    );
}

async fn every_drain_decision_gets_a_higher_generation_which_heartbeats_report(t: TestStore) {
    let store = t.store.as_ref();
    let mut cell = FakeCell::new("cell-1");
    let mut other = FakeCell::new("cell-2");
    // A Cell nobody has decided anything about is at generation zero, not draining.
    let fresh = cell.beat(store, NOW).await;
    assert_eq!((fresh.draining, fresh.drain_generation), (false, 0));
    other.beat(store, NOW).await;

    let decide = |change: DrainChange, at: u64| async move {
        store
            .set_cell_drain("cell-1", change, at)
            .await
            .unwrap()
            .unwrap()
    };
    let drained = decide(
        DrainChange::Drain {
            deadline_ms: Some(NOW + 5_000),
        },
        NOW + 1,
    )
    .await;
    assert_eq!((drained.draining, drained.drain_generation), (true, 1));
    let told = cell.beat(store, NOW + 2).await;
    assert_eq!(
        (told.draining, told.drain_deadline_ms, told.drain_generation),
        (true, Some(NOW + 5_000), 1)
    );

    let lifted = decide(DrainChange::Undrain, NOW + 3).await;
    assert_eq!((lifted.draining, lifted.drain_generation), (false, 2));
    // Repeating a decision is a decision too: the Cell must be able to order it after the one before.
    let lifted_again = decide(DrainChange::Undrain, NOW + 4).await;
    assert_eq!(
        (lifted_again.draining, lifted_again.drain_generation),
        (false, 3)
    );
    let redrained = decide(DrainChange::Drain { deadline_ms: None }, NOW + 5).await;
    assert_eq!(
        (
            redrained.draining,
            redrained.drain_deadline_ms,
            redrained.drain_generation
        ),
        (true, None, 4)
    );

    // Heartbeats never move the generation, and report the decision in force.
    for step in 0..3 {
        let told = cell.beat(store, NOW + 10 + step).await;
        assert_eq!((told.draining, told.drain_generation), (true, 4));
    }
    // Generations are per Cell.
    assert_eq!(other.beat(store, NOW + 20).await.drain_generation, 0);
    let listed = store.list_cells().await.unwrap();
    let generations: Vec<(String, u64)> = listed
        .into_iter()
        .map(|cell| (cell.cell_id, cell.drain_generation))
        .collect();
    assert_eq!(
        generations,
        [("cell-1".to_owned(), 4), ("cell-2".to_owned(), 0)]
    );

    // Concurrent decisions each get a generation of their own.
    let decisions: Vec<_> = (0..8_u64)
        .map(|index| {
            let change = if index % 2 == 0 {
                DrainChange::Undrain
            } else {
                DrainChange::Drain { deadline_ms: None }
            };
            store.set_cell_drain("cell-1", change, NOW + 30 + index)
        })
        .collect();
    let mut seen = Vec::new();
    for decision in decisions {
        seen.push(decision.await.unwrap().unwrap().drain_generation);
    }
    seen.sort_unstable();
    assert_eq!(seen, [5, 6, 7, 8, 9, 10, 11, 12]);
}

async fn revoked_tokens_are_remembered(t: TestStore) {
    let store = t.store.as_ref();
    assert!(!store.is_token_revoked("jti-1").await.unwrap());
    assert!(
        store
            .revoke_token("jti-1", "leaked", NOW + 1_000, NOW)
            .await
            .unwrap()
    );
    assert!(
        !store
            .revoke_token("jti-1", "again", NOW + 9_000, NOW + 1)
            .await
            .unwrap()
    );
    assert!(store.is_token_revoked("jti-1").await.unwrap());
    assert!(!store.is_token_revoked("jti-2").await.unwrap());
    // Kept until the token would have expired anyway, then dropped.
    assert_eq!(
        store
            .maintain(&policy(NOW + 999))
            .await
            .unwrap()
            .revoked_tokens,
        0
    );
    assert_eq!(
        store
            .maintain(&policy(NOW + 1_001))
            .await
            .unwrap()
            .revoked_tokens,
        1
    );
    assert!(!store.is_token_revoked("jti-1").await.unwrap());
}

fn membership(
    existing_only: &[&str],
    migration_only: &[&str],
    general: &[&str],
) -> AdmissionMembership {
    let owned = |cells: &[&str]| cells.iter().map(|cell| (*cell).to_owned()).collect();
    AdmissionMembership {
        existing_only: owned(existing_only),
        migration_only: owned(migration_only),
        general: owned(general),
    }
}

fn change(
    attempt: &str,
    expected: u64,
    read: Option<&AdmissionMembership>,
    next: AdmissionMembership,
) -> AdmissionChange {
    AdmissionChange {
        attempt_id: attempt.to_owned(),
        expected_generation: expected,
        expected_membership_sha256: read.map(admission::fingerprint),
        membership: next,
    }
}

fn refusal(error: StoreError) -> AdmissionError {
    let StoreError::Admission(refusal) = error else {
        panic!("expected an admission refusal, got {error}");
    };
    refusal
}

async fn selector_rejects_a_membership_changed_after_it_was_inspected(t: TestStore) {
    let store = t.store.as_ref();
    cells(store, &["c1", "c2", "c3"]).await;
    let inspected = store.inspect_admission(None).await.unwrap().selector;
    assert_eq!(
        (inspected.generation, &inspected.membership),
        (0, &membership(&[], &[], &["c1", "c2", "c3"]))
    );

    // Someone else changes a Cell before the operator's change arrives.
    store
        .set_cell_admission("c2", CellAdmissionState::ExistingOnly, NOW)
        .await
        .unwrap();
    let changed = membership(&["c2"], &[], &["c1", "c3"]);
    let wanted = membership(&["c1"], &["c2"], &["c3"]);
    let stale = change(
        "cutover_race_001",
        0,
        Some(&inspected.membership),
        wanted.clone(),
    );
    assert_eq!(
        refusal(store.apply_admission(&stale, NOW).await.unwrap_err()),
        AdmissionError::MembershipMismatch
    );
    let blind = change("cutover_race_001", 0, None, wanted);
    assert_eq!(
        refusal(store.apply_admission(&blind, NOW).await.unwrap_err()),
        AdmissionError::FingerprintRequired
    );
    let after = store
        .inspect_admission(Some("cutover_race_001"))
        .await
        .unwrap();
    assert_eq!(
        (after.selector.generation, &after.selector.membership),
        (0, &changed)
    );
    assert_eq!(after.intent, None);
}

async fn selector_allows_one_concurrent_change_and_never_reopens_retired_cells(t: TestStore) {
    let store = t.store.clone();
    cells(store.as_ref(), &["c1", "c2", "c3"]).await;
    let base = membership(&[], &[], &["c1", "c2", "c3"]);
    let initial = membership(&["c1"], &["c2"], &["c3"]);
    let first = store
        .apply_admission(&change("cutover_006", 0, Some(&base), initial.clone()), NOW)
        .await
        .unwrap();
    assert!(first.changed);
    assert_eq!(
        (
            first.selector.generation,
            first.selector.attempt_id.as_deref()
        ),
        (1, Some("cutover_006"))
    );
    // The same attempt again reports what it already did.
    let replay = store
        .apply_admission(&change("cutover_006", 0, Some(&base), initial), NOW)
        .await
        .unwrap();
    assert_eq!((replay.changed, replay.selector.generation), (false, 1));
    assert_eq!(
        refusal(
            store
                .set_cell_admission("c1", CellAdmissionState::General, NOW)
                .await
                .unwrap_err()
        ),
        AdmissionError::BoundaryActive
    );

    let next = membership(&["c1"], &[], &["c2", "c3"]);
    let racers = ["promote_001", "promote_002"].map(|attempt| {
        let (store, change) = (store.clone(), change(attempt, 1, None, next.clone()));
        tokio::spawn(async move { store.apply_admission(&change, NOW).await })
    });
    let results: Vec<_> = futures_util::future::join_all(racers)
        .await
        .into_iter()
        .map(Result::unwrap)
        .collect();
    assert_eq!(results.iter().filter(|result| result.is_ok()).count(), 1);
    let loser = results.into_iter().find_map(Result::err).unwrap();
    assert_eq!(refusal(loser), AdmissionError::GenerationMismatch);
    assert_eq!(
        store
            .inspect_admission(None)
            .await
            .unwrap()
            .selector
            .generation,
        2
    );

    let reopen = change(
        "reenable_001",
        2,
        None,
        membership(&[], &[], &["c1", "c2", "c3"]),
    );
    assert_eq!(
        refusal(store.apply_admission(&reopen, NOW).await.unwrap_err()),
        AdmissionError::LegacyReenable
    );
    let states: Vec<CellAdmissionState> = store
        .list_cells()
        .await
        .unwrap()
        .iter()
        .map(|cell| cell.admission)
        .collect();
    assert_eq!(
        states,
        [
            CellAdmissionState::ExistingOnly,
            CellAdmissionState::General,
            CellAdmissionState::General
        ]
    );
    let winner = store
        .inspect_admission(None)
        .await
        .unwrap()
        .selector
        .attempt_id
        .unwrap();
    let lost = if winner == "promote_001" {
        "promote_002"
    } else {
        "promote_001"
    };
    assert_eq!(
        store
            .inspect_admission(Some(&winner))
            .await
            .unwrap()
            .intent
            .unwrap()
            .state,
        IntentState::Committed
    );
    assert_eq!(
        store
            .inspect_admission(Some(lost))
            .await
            .unwrap()
            .intent
            .unwrap()
            .state,
        IntentState::Diverged
    );
}

async fn selector_adds_exact_migration_only_cells_after_the_boundary(t: TestStore) {
    let store = t.store.as_ref();
    cells(store, &["c1", "c2", "c3"]).await;
    let new_cells = ["c5".to_owned(), "c4".to_owned()];
    // Before operators take control, Cells simply register themselves.
    let early = store
        .add_migration_cells("add_cells_000", 0, &new_cells, NOW)
        .await
        .unwrap_err();
    assert_eq!(refusal(early), AdmissionError::BoundaryRequired);
    let base = membership(&[], &[], &["c1", "c2", "c3"]);
    store
        .apply_admission(
            &change(
                "cutover_008",
                0,
                Some(&base),
                membership(&["c1"], &["c2"], &["c3"]),
            ),
            NOW,
        )
        .await
        .unwrap();

    let added = store
        .add_migration_cells("add_cells_001", 1, &new_cells, NOW)
        .await
        .unwrap();
    assert!(added.changed);
    assert_eq!(added.selector.generation, 2);
    assert_eq!(added.selector.attempt_id.as_deref(), Some("add_cells_001"));
    assert_eq!(
        added.selector.membership,
        membership(&["c1"], &["c2", "c4", "c5"], &["c3"])
    );
    let retry = store
        .add_migration_cells("add_cells_001", 1, &new_cells, NOW)
        .await
        .unwrap();
    assert_eq!((retry.changed, retry.selector.generation), (false, 2));
    assert_eq!(
        store
            .inspect_admission(Some("add_cells_001"))
            .await
            .unwrap()
            .intent
            .unwrap()
            .state,
        IntentState::Committed
    );
    let placeholder = store.get_cell("c4").await.unwrap().unwrap();
    assert_eq!(placeholder.admission, CellAdmissionState::MigrationOnly);
    assert!(!placeholder.is_healthy(0));

    // The added Cell reports and is served; one nobody added is refused.
    let mut c4 = FakeCell::new("c4");
    c4.beat(store, NOW + 1).await;
    let live = store.get_cell("c4").await.unwrap().unwrap();
    assert!(live.is_healthy(HEALTHY_AFTER));
    assert_eq!(
        (live.admission, live.advertise_url.as_str()),
        (CellAdmissionState::MigrationOnly, "ws://c4.test:9000")
    );
    let stranger = store
        .heartbeat(&FakeCell::new("c9").heartbeat(NOW + 2, true))
        .await
        .unwrap_err();
    assert!(matches!(stranger, StoreError::CellNotAdmitted(cell) if cell == "c9"));
    assert_eq!(store.get_cell("c9").await.unwrap(), None);
}

async fn a_dead_existing_only_cell_keeps_its_assignment(t: TestStore) {
    let store = t.store.as_ref();
    let mut cells = cells(store, &["c1", "c2", "c3"]).await;
    // Every Cell is equally empty, so pin the placement by retiring the others first.
    store
        .set_cell_admission("c2", CellAdmissionState::ExistingOnly, NOW)
        .await
        .unwrap();
    store
        .set_cell_admission("c3", CellAdmissionState::ExistingOnly, NOW)
        .await
        .unwrap();
    assert_eq!(
        placed(&assign(store, "dead-source", false, NOW).await).0,
        "c1"
    );
    cells[0].join("dead-source", Some(1), 1);
    cells[0].beat(store, NOW + 1).await;
    let read = store
        .inspect_admission(None)
        .await
        .unwrap()
        .selector
        .membership;
    store
        .apply_admission(
            &change(
                "cutover_003",
                0,
                Some(&read),
                membership(&["c1"], &["c2"], &["c3"]),
            ),
            NOW,
        )
        .await
        .unwrap();

    // c1 stops reporting; nobody has fenced it, so its host is not handed to anyone.
    let later = NOW + 45_001;
    cells[1].beat(store, later).await;
    cells[2].beat(store, later).await;
    let mut maintenance = policy(later);
    maintenance.healthy_after_ms = later;
    let report = store.maintain(&maintenance).await.unwrap();
    assert_eq!((report.routes, report.seats), (0, 0));
    assert_eq!(
        store.resolve_route("dead-source", later).await.unwrap(),
        ResolveOutcome::CellUnavailable
    );
    let route = store.list_routes().await.unwrap().remove(0);
    assert_eq!((route.cell_id.as_str(), route.epoch), ("c1", 1));
}

async fn a_cell_that_heartbeats_again_keeps_its_routes(t: TestStore) {
    let store = t.store.as_ref();
    let mut cells = cells(store, &["cell-1", "cell-2"]).await;
    let (home, _, _) = placed(&assign(store, "host-1", false, NOW).await);
    let home_index = cells.iter().position(|cell| cell.id == home).unwrap();
    cells[home_index].join("host-1", Some(1), 1);
    cells[home_index].beat(store, NOW + 1).await;

    // Silent for most of the retention window, then back just before it runs out.
    let almost = NOW + 590_000;
    cells[home_index].beat(store, almost).await;
    let mut maintenance = policy(NOW + 601_000);
    maintenance.healthy_after_ms = NOW + 600_000;
    let report = store.maintain(&maintenance).await.unwrap();
    assert_eq!((report.routes, report.seats), (0, 0));
    assert!(matches!(
        store.resolve_route("host-1", almost).await.unwrap(),
        ResolveOutcome::Placed(_)
    ));

    // Only once the whole window passes without a heartbeat is it given up.
    let gone = policy(almost + 600_001);
    assert_eq!(store.maintain(&gone).await.unwrap().routes, 1);
}

async fn maintenance_purges_by_retention_and_forgets_the_cursor_of_dead_cells(t: TestStore) {
    let store = t.store.as_ref();
    let mut cell = FakeCell::new("cell-1");
    cell.join("host-1", None, 1);
    cell.beat(store, NOW).await;
    store
        .insert_lease(&splice_lease("old", "host-1", "cell-1", 1, NOW, 1_000))
        .await
        .unwrap();
    store
        .insert_lease(&splice_lease("live", "host-1", "cell-1", 1, NOW, 9_000_000))
        .await
        .unwrap();

    let first = store.maintain(&policy(NOW + 70_000)).await.unwrap();
    assert!(first.ran);
    assert_eq!((first.leases, first.routes, first.seats), (1, 0, 0));
    assert!(store.get_lease("live").await.unwrap().is_some());

    let later = NOW + 700_000;
    let second = store.maintain(&policy(later)).await.unwrap();
    assert_eq!((second.routes, second.seats), (1, 1));
    assert!(
        store
            .get_cell("cell-1")
            .await
            .unwrap()
            .unwrap()
            .endpoints
            .is_empty()
    );

    // The Cell was only partitioned. Its unchanged page no longer matches what the
    // Director holds, so it is asked for a snapshot and its host is routable again.
    let back = store
        .heartbeat(&cell.heartbeat(later + 1, false))
        .await
        .unwrap();
    assert!(back.seat_resync_required);
    cell.beat(store, later + 2).await;
    let ResolveOutcome::Placed(placement) = store.resolve_route("host-1", later).await.unwrap()
    else {
        panic!("a returning Cell's host resolves again");
    };
    assert_eq!(placement.epoch, 2);
}
