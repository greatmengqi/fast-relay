#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;

use super::*;

fn seat(endpoint: &str, generation: u64) -> SeatView {
    SeatView {
        endpoint_id: endpoint.to_owned(),
        route_epoch: Some(1),
        generation,
        state: SeatState::Active,
        joined_at_unix_ms: 1_000 + generation,
        host_public_key: "00".repeat(32),
    }
}

fn log() -> SeatLog {
    SeatLog::new("incarnation-1".to_owned())
}

fn kinds(feed: &SeatFeed) -> Vec<(SeatChangeKind, String, u64)> {
    feed.changes
        .iter()
        .map(|change| {
            (
                change.kind,
                change.seat.endpoint_id.clone(),
                change.seat.generation,
            )
        })
        .collect()
}

/// Sends a page and has the Director accept it.
fn delivered(log: &mut SeatLog) -> SeatFeed {
    let (feed, token) = log.page();
    log.acknowledge(token, false);
    feed
}

#[test]
fn the_first_page_is_a_snapshot_and_later_pages_carry_only_what_changed() {
    let mut log = log();
    log.join(seat("ep-a", 1));
    log.join(seat("ep-b", 2));
    let first = delivered(&mut log);
    assert_eq!(first.incarnation, "incarnation-1");
    assert_eq!(
        first.full.as_ref().map(|seats| seats
            .iter()
            .map(|seat| seat.endpoint_id.as_str())
            .collect::<Vec<_>>()),
        Some(vec!["ep-a", "ep-b"])
    );
    assert!(first.changes.is_empty());
    assert_eq!(first.seq, 2);

    let idle = delivered(&mut log);
    assert_eq!((idle.full, idle.changes.len(), idle.seq), (None, 0, 2));

    log.join(seat("ep-c", 3));
    log.set_state("ep-a", 1, SeatState::DrainOnly);
    log.leave("ep-b", 2, Some(4009));
    let page = delivered(&mut log);
    assert_eq!(page.full, None);
    assert_eq!(
        kinds(&page),
        [
            (SeatChangeKind::Join, "ep-c".to_owned(), 3),
            (SeatChangeKind::DrainOnly, "ep-a".to_owned(), 1),
            (SeatChangeKind::Leave, "ep-b".to_owned(), 2)
        ]
    );
    assert_eq!(
        page.changes
            .iter()
            .map(|change| change.seq)
            .collect::<Vec<_>>(),
        [3, 4, 5]
    );
    assert_eq!(page.changes[2].close_code, Some(4009));
    assert_eq!(page.seq, 5);
}

#[test]
fn a_page_that_was_not_acknowledged_is_sent_again_with_what_happened_since() {
    let mut log = log();
    delivered(&mut log);
    log.join(seat("ep-a", 1));
    let (lost, _token) = log.page();
    assert_eq!(kinds(&lost), [(SeatChangeKind::Join, "ep-a".to_owned(), 1)]);

    log.join(seat("ep-b", 2));
    let again = delivered(&mut log);
    assert_eq!(
        kinds(&again),
        [
            (SeatChangeKind::Join, "ep-a".to_owned(), 1),
            (SeatChangeKind::Join, "ep-b".to_owned(), 2)
        ]
    );
    assert!(delivered(&mut log).changes.is_empty());
}

#[test]
fn an_older_connection_ending_or_changing_state_never_touches_the_seat_that_replaced_it() {
    let mut log = log();
    delivered(&mut log);
    log.join(seat("ep-a", 1));
    log.join(seat("ep-a", 2));
    log.leave("ep-a", 1, Some(4009));
    log.set_state("ep-a", 1, SeatState::DrainOnly);
    let page = delivered(&mut log);
    assert_eq!(
        kinds(&page),
        [
            (SeatChangeKind::Join, "ep-a".to_owned(), 1),
            (SeatChangeKind::Join, "ep-a".to_owned(), 2)
        ]
    );

    // The seat is still there in the next snapshot, at its newer generation and still active.
    let (_, token) = log.page();
    log.acknowledge(token, true);
    let (snapshot, _) = log.page();
    let seats = snapshot.full.unwrap();
    assert_eq!(
        (seats.len(), seats[0].generation, seats[0].state),
        (1, 2, SeatState::Active)
    );
}

#[test]
fn a_state_is_reported_when_it_changes_and_only_then() {
    let mut log = log();
    log.join(seat("ep-a", 1));
    delivered(&mut log);
    log.set_state("ep-a", 1, SeatState::Active);
    assert!(delivered(&mut log).changes.is_empty());
    log.set_state("ep-a", 1, SeatState::DrainOnly);
    log.set_state("ep-a", 1, SeatState::DrainOnly);
    log.set_state("ep-a", 1, SeatState::Active);
    let page = delivered(&mut log);
    assert_eq!(
        page.changes
            .iter()
            .map(|change| change.kind)
            .collect::<Vec<_>>(),
        [SeatChangeKind::DrainOnly, SeatChangeKind::Active]
    );
    assert_eq!(page.changes[1].seat.state, SeatState::Active);
    log.set_state("ep-unknown", 1, SeatState::DrainOnly);
    log.leave("ep-unknown", 1, None);
    assert!(delivered(&mut log).changes.is_empty());
}

#[test]
fn a_director_that_asks_to_resynchronize_gets_a_snapshot_of_the_seats_as_they_are_now() {
    let mut log = log();
    log.join(seat("ep-a", 1));
    delivered(&mut log);
    log.join(seat("ep-b", 2));
    log.leave("ep-a", 1, None);
    let (_, token) = log.page();
    log.acknowledge(token, true);

    let snapshot = delivered(&mut log);
    let seats = snapshot.full.unwrap();
    assert_eq!(
        seats
            .iter()
            .map(|seat| seat.endpoint_id.as_str())
            .collect::<Vec<_>>(),
        ["ep-b"]
    );
    assert!(snapshot.changes.is_empty());
    assert_eq!(snapshot.seq, 3);
    assert_eq!(delivered(&mut log).full, None);
}

#[test]
fn more_seats_than_fit_one_page_follow_the_snapshot_as_joins() {
    let mut log = log();
    let total = MAX_SEAT_FEED_ENTRIES + 750;
    for index in 0..total {
        log.join(seat(
            &format!("ep-{index:05}"),
            u64::try_from(index).unwrap() + 1,
        ));
    }
    let snapshot = delivered(&mut log);
    let mut seen: Vec<String> = snapshot
        .full
        .unwrap()
        .into_iter()
        .map(|seat| seat.endpoint_id)
        .collect();
    assert_eq!(seen.len(), MAX_SEAT_FEED_ENTRIES);
    let rest = delivered(&mut log);
    assert!(
        rest.full.is_none()
            && rest
                .changes
                .iter()
                .all(|change| change.kind == SeatChangeKind::Join)
    );
    // The continuation carries on from the snapshot without a gap in the sequence.
    assert_eq!(
        rest.changes.first().map(|change| change.seq),
        Some(snapshot.seq + 1)
    );
    seen.extend(
        rest.changes
            .into_iter()
            .map(|change| change.seat.endpoint_id),
    );
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), total);
    assert!(delivered(&mut log).changes.is_empty());
}

#[test]
fn changes_are_paged_and_a_backlog_too_long_for_deltas_becomes_a_snapshot() {
    let mut log = log();
    delivered(&mut log);
    for index in 0..MAX_SEAT_FEED_ENTRIES + 10 {
        log.join(seat(
            &format!("ep-{index:05}"),
            u64::try_from(index).unwrap() + 1,
        ));
    }
    let first = delivered(&mut log);
    assert_eq!(first.changes.len(), MAX_SEAT_FEED_ENTRIES);
    let second = delivered(&mut log);
    assert_eq!(second.changes.len(), 10);
    assert_eq!(
        second.changes.first().map(|change| change.seq),
        first.changes.last().map(|change| change.seq + 1)
    );

    // The Director is away: changes pile up past what deltas are kept for.
    for round in 0..MAX_PENDING_CHANGES + 1 {
        log.set_state(
            "ep-00000",
            1,
            if round % 2 == 0 {
                SeatState::DrainOnly
            } else {
                SeatState::Active
            },
        );
    }
    let (page, _) = log.page();
    assert!(
        page.full.is_some(),
        "an unbounded backlog of changes was kept"
    );
    assert_eq!(page.full.unwrap().len(), MAX_SEAT_FEED_ENTRIES);
}
