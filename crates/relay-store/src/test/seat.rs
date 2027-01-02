#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;
use relay_proto::SeatState;

use super::*;

const INCARNATION: &str = "11111111-1111-4111-8111-111111111111";

fn seat(endpoint: &str, generation: u64) -> SeatView {
    SeatView {
        endpoint_id: endpoint.to_owned(),
        route_epoch: Some(3),
        generation,
        state: SeatState::Active,
        joined_at_unix_ms: 1,
        host_public_key: "00".repeat(32),
    }
}

fn change(seq: u64, kind: SeatChangeKind, endpoint: &str, generation: u64) -> SeatChange {
    let state = match kind {
        SeatChangeKind::DrainOnly => SeatState::DrainOnly,
        SeatChangeKind::Join | SeatChangeKind::Leave | SeatChangeKind::Active => SeatState::Active,
    };
    SeatChange {
        seq,
        kind,
        seat: SeatView {
            state,
            ..seat(endpoint, generation)
        },
        close_code: (kind == SeatChangeKind::Leave).then_some(4408),
    }
}

fn snapshot(incarnation: &str, seq: u64, seats: Vec<SeatView>) -> SeatFeed {
    SeatFeed {
        incarnation: incarnation.to_owned(),
        seq,
        full: Some(seats),
        changes: Vec::new(),
    }
}

fn delta(seq: u64, changes: Vec<SeatChange>) -> SeatFeed {
    SeatFeed {
        incarnation: INCARNATION.to_owned(),
        seq,
        full: None,
        changes,
    }
}

fn cursor(seq: u64) -> SeatCursor {
    SeatCursor {
        incarnation: INCARNATION.to_owned(),
        seq,
    }
}

/// A Cell's seats as the Director holds them, advanced one page at a time.
#[derive(Default)]
struct Directory {
    cursor: Option<SeatCursor>,
    seats: Vec<SeatView>,
    left: Vec<(SeatView, SeatRemoval)>,
    resyncs: u32,
}

impl Directory {
    fn apply(&mut self, feed: &SeatFeed) {
        let plan = match PageKind::classify(self.cursor.as_ref(), feed) {
            PageKind::Unchanged => return,
            PageKind::Resync => {
                self.resyncs += 1;
                return;
            }
            PageKind::Full(full) => plan_snapshot(&self.seats, full),
            PageKind::Delta(changes) => plan_changes(&self.seats, changes),
        };
        let gone: Vec<&str> = plan
            .removals
            .iter()
            .map(|(seat, _)| seat.endpoint_id.as_str())
            .collect();
        self.seats.retain(|seat| {
            !gone.contains(&seat.endpoint_id.as_str())
                && !plan
                    .upserts
                    .iter()
                    .any(|upsert| upsert.endpoint_id == seat.endpoint_id)
        });
        self.seats.extend(plan.upserts.iter().cloned());
        self.seats.sort_by(|a, b| a.endpoint_id.cmp(&b.endpoint_id));
        self.left.extend(plan.removals);
        self.cursor = Some(SeatCursor {
            incarnation: feed.incarnation.clone(),
            seq: feed.seq,
        });
    }

    fn seat(&self, endpoint: &str) -> Option<&SeatView> {
        self.seats.iter().find(|seat| seat.endpoint_id == endpoint)
    }
}

#[test]
fn resyncs_from_a_full_snapshot_when_the_cell_restarts_with_a_new_incarnation() {
    let mut directory = Directory::default();
    directory.apply(&snapshot(
        INCARNATION,
        2,
        vec![seat("host-1", 1), seat("host-2", 1)],
    ));
    directory.apply(&snapshot("restarted", 1, vec![seat("host-2", 1)]));
    assert_eq!(directory.seat("host-1"), None);
    assert_eq!(directory.left, [(seat("host-1", 1), SeatRemoval::Resync)]);
    assert_eq!(
        directory.cursor,
        Some(SeatCursor {
            incarnation: "restarted".into(),
            seq: 1
        })
    );

    // Changes from an incarnation the Director has not seen cannot be applied.
    let unknown = SeatFeed {
        incarnation: "again".into(),
        ..delta(2, vec![change(2, SeatChangeKind::Join, "host-3", 1)])
    };
    assert_eq!(
        PageKind::classify(directory.cursor.as_ref(), &unknown),
        PageKind::Resync
    );
    assert_eq!(
        PageKind::classify(None, &delta(0, vec![])),
        PageKind::Resync
    );
}

#[test]
fn asks_for_a_full_snapshot_after_a_gap_in_the_change_sequence() {
    let mut directory = Directory::default();
    directory.apply(&snapshot(INCARNATION, 2, vec![seat("host-1", 1)]));
    directory.apply(&delta(
        9,
        vec![change(9, SeatChangeKind::Join, "host-9", 1)],
    ));
    assert_eq!(directory.resyncs, 1);
    assert_eq!(directory.seat("host-9"), None);
    assert!(directory.seat("host-1").is_some());
    assert_eq!(directory.cursor, Some(cursor(2)));

    // A page that claims more than its changes cover hides a gap too.
    let short = delta(5, vec![change(3, SeatChangeKind::Join, "host-3", 1)]);
    assert_eq!(
        PageKind::classify(Some(&cursor(2)), &short),
        PageKind::Resync
    );
    assert_eq!(
        PageKind::classify(Some(&cursor(2)), &delta(4, vec![])),
        PageKind::Resync
    );
    assert_eq!(
        PageKind::classify(Some(&cursor(2)), &delta(2, vec![])),
        PageKind::Unchanged
    );
}

#[test]
fn a_page_resent_after_a_lost_acknowledgement_is_applied_once() {
    let mut directory = Directory::default();
    directory.apply(&snapshot(INCARNATION, 1, vec![seat("host-1", 1)]));
    let page = delta(
        3,
        vec![
            change(2, SeatChangeKind::Leave, "host-1", 1),
            change(3, SeatChangeKind::Join, "host-2", 1),
        ],
    );
    directory.apply(&page);
    assert_eq!(
        PageKind::classify(directory.cursor.as_ref(), &page),
        PageKind::Unchanged
    );
    let overlapping = delta(
        4,
        vec![
            change(3, SeatChangeKind::Join, "host-2", 1),
            change(4, SeatChangeKind::Join, "host-4", 1),
        ],
    );
    assert_eq!(
        PageKind::classify(directory.cursor.as_ref(), &overlapping),
        PageKind::Delta(&overlapping.changes[1..])
    );
}

#[test]
fn returns_a_drain_only_seat_to_active_and_ignores_active_for_an_older_generation() {
    let mut directory = Directory::default();
    directory.apply(&snapshot(INCARNATION, 1, vec![seat("host-1", 2)]));
    directory.apply(&delta(
        4,
        vec![
            change(2, SeatChangeKind::DrainOnly, "host-1", 2),
            change(3, SeatChangeKind::Active, "host-1", 2),
            change(4, SeatChangeKind::Active, "host-9", 1),
        ],
    ));
    assert_eq!(
        directory.seat("host-1").map(|seat| seat.state),
        Some(SeatState::Active)
    );
    assert_eq!(directory.seat("host-9"), None);
    directory.apply(&delta(
        6,
        vec![
            change(5, SeatChangeKind::DrainOnly, "host-1", 2),
            change(6, SeatChangeKind::Active, "host-1", 1),
        ],
    ));
    assert_eq!(
        directory.seat("host-1").map(|seat| seat.state),
        Some(SeatState::DrainOnly)
    );
}

#[test]
fn applies_a_change_only_at_or_above_the_seat_generation() {
    let mut directory = Directory::default();
    directory.apply(&snapshot(INCARNATION, 1, vec![seat("host-1", 2)]));
    directory.apply(&delta(
        3,
        vec![
            change(2, SeatChangeKind::Join, "host-1", 1),
            change(3, SeatChangeKind::DrainOnly, "host-1", 1),
        ],
    ));
    assert_eq!(directory.seat("host-1"), Some(&seat("host-1", 2)));
    directory.apply(&delta(
        5,
        vec![
            change(4, SeatChangeKind::DrainOnly, "host-9", 1),
            change(5, SeatChangeKind::Leave, "host-1", 3),
        ],
    ));
    assert_eq!(directory.seat("host-1"), None);
    assert_eq!(directory.seat("host-9"), None);
    assert_eq!(
        directory.left,
        [(
            seat("host-1", 2),
            SeatRemoval::Left {
                close_code: Some(4408)
            }
        )]
    );
}

#[test]
fn a_page_that_cannot_be_applied_leaves_every_seat_and_the_cursor_alone() {
    let mut directory = Directory::default();
    directory.apply(&snapshot(INCARNATION, 1, vec![seat("host-1", 1)]));
    for unusable in [
        delta(7, vec![change(7, SeatChangeKind::Leave, "host-1", 1)]),
        SeatFeed {
            incarnation: "other".into(),
            ..delta(2, vec![change(2, SeatChangeKind::Leave, "host-1", 1)])
        },
    ] {
        directory.apply(&unusable);
        assert_eq!(directory.seats, [seat("host-1", 1)]);
        assert_eq!(directory.cursor, Some(cursor(1)));
        assert!(directory.left.is_empty());
    }
}

#[test]
fn a_seat_that_joins_and_leaves_within_one_page_is_never_written() {
    let plan = plan_changes(
        &[],
        &[
            change(1, SeatChangeKind::Join, "host-1", 1),
            change(2, SeatChangeKind::Leave, "host-1", 1),
        ],
    );
    assert_eq!(plan, SeatPlan::default());
    let rejoined = plan_changes(
        &[seat("host-1", 1)],
        &[
            change(1, SeatChangeKind::Leave, "host-1", 1),
            change(2, SeatChangeKind::Join, "host-1", 2),
        ],
    );
    assert_eq!(rejoined.upserts, [seat("host-1", 2)]);
    assert_eq!(rejoined.joined, [seat("host-1", 2)]);
    assert!(rejoined.removals.is_empty());
}

#[test]
fn a_snapshot_reports_only_new_or_reseated_hosts_as_joined() {
    let plan = plan_snapshot(
        &[seat("host-1", 1), seat("host-2", 1)],
        &[seat("host-1", 1), seat("host-2", 2), seat("host-3", 1)],
    );
    assert_eq!(plan.upserts, [seat("host-2", 2), seat("host-3", 1)]);
    assert_eq!(plan.joined, [seat("host-2", 2), seat("host-3", 1)]);
    assert!(plan.removals.is_empty());
    assert_eq!(PageKind::Full(&[]).touched(), None);
}

#[test]
fn reports_a_seat_a_later_newer_join_elsewhere_outranks_in_either_feed_order() {
    let assigned = |epoch: u64, joined_at: u64| SeatView {
        route_epoch: Some(epoch),
        joined_at_unix_ms: joined_at,
        ..seat("host-1", 1)
    };
    let (older, newer) = (assigned(3, 10), assigned(4, 2_000));
    assert!(seat_outranks(&newer, &older));
    assert!(!seat_outranks(&older, &newer));
    // The Director issues epochs, so between assigned seats the clocks do not matter.
    assert!(seat_outranks(&assigned(4, 0), &assigned(3, 99_999)));
    assert!(!seat_outranks(&assigned(3, 99_999), &assigned(3, 0)));

    let direct = |joined_at: u64| SeatView {
        route_epoch: None,
        joined_at_unix_ms: joined_at,
        ..seat("host-1", 1)
    };
    assert!(seat_outranks(
        &direct(11 + SEAT_OUTRANK_SKEW_MS),
        &direct(10)
    ));
    assert!(!seat_outranks(
        &direct(10 + SEAT_OUTRANK_SKEW_MS),
        &direct(10)
    ));
    assert!(!seat_outranks(
        &direct(10),
        &direct(11 + SEAT_OUTRANK_SKEW_MS)
    ));
}
