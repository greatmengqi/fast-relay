//! Pure planning of a Cell's seat feed.
//!
//! The store loads a Cell's cursor and the seats a page may touch, asks this
//! module what the page means, and writes the resulting plan. Keeping the rules
//! here means both backends apply exactly the same ones.

use std::collections::{BTreeMap, BTreeSet};

use relay_proto::{SeatChange, SeatChangeKind, SeatFeed, SeatView};

/// Cells stamp `joined_at` with their own clocks; a later join must clear this
/// margin before it outranks a seat on another Cell.
pub const SEAT_OUTRANK_SKEW_MS: u64 = 1_000;

/// How far the Director has applied a Cell's seat log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SeatCursor {
    /// Cell process the log belongs to.
    pub incarnation: String,
    /// Last applied change.
    pub seq: u64,
}

/// What a page asks the store to do before any seat is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PageKind<'a> {
    /// Nothing new since the cursor.
    Unchanged,
    /// The page cannot be applied (unknown incarnation or a gap): ask for a snapshot.
    Resync,
    /// A full snapshot replaces every seat of the Cell.
    Full(&'a [SeatView]),
    /// Contiguous changes after the cursor.
    Delta(&'a [SeatChange]),
}

impl<'a> PageKind<'a> {
    /// Classifies a page against the stored cursor.
    #[must_use]
    pub fn classify(cursor: Option<&SeatCursor>, feed: &'a SeatFeed) -> Self {
        if let Some(full) = &feed.full {
            return Self::Full(full);
        }
        let Some(cursor) = cursor.filter(|cursor| cursor.incarnation == feed.incarnation) else {
            return Self::Resync;
        };
        let first_fresh = feed
            .changes
            .partition_point(|change| change.seq <= cursor.seq);
        let fresh = feed.changes.get(first_fresh..).unwrap_or_default();
        let contiguous = fresh
            .iter()
            .zip(cursor.seq.saturating_add(1)..)
            .all(|(change, expected)| change.seq == expected);
        let last = fresh.last().map_or(cursor.seq, |change| change.seq);
        match (fresh.is_empty(), contiguous && last == feed.seq) {
            (true, true) => Self::Unchanged,
            (false, true) => Self::Delta(fresh),
            (_, false) => Self::Resync,
        }
    }

    /// Endpoints whose seats the plan needs; `None` means every seat of the Cell.
    #[must_use]
    pub fn touched(&self) -> Option<BTreeSet<&'a str>> {
        match self {
            Self::Unchanged | Self::Resync => Some(BTreeSet::new()),
            Self::Full(_) => None,
            Self::Delta(changes) => Some(
                changes
                    .iter()
                    .map(|change| change.seat.endpoint_id.as_str())
                    .collect(),
            ),
        }
    }
}

/// Why a seat is being removed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeatRemoval {
    /// The Cell reported the Control connection ended.
    Left {
        /// Close code of the Control connection, when the Cell saw one.
        close_code: Option<u16>,
    },
    /// A snapshot no longer contains the seat, so no close code was seen.
    Resync,
}

/// Writes that apply one page.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SeatPlan {
    /// Seats to insert or overwrite.
    pub upserts: Vec<SeatView>,
    /// Seats to delete, with the reason.
    pub removals: Vec<(SeatView, SeatRemoval)>,
    /// Seats a host took in this page (a subset of `upserts`).
    pub joined: Vec<SeatView>,
}

/// Plans a full snapshot against the Cell's stored seats.
#[must_use]
pub fn plan_snapshot(current: &[SeatView], full: &[SeatView]) -> SeatPlan {
    let known: BTreeMap<&str, &SeatView> = current
        .iter()
        .map(|seat| (seat.endpoint_id.as_str(), seat))
        .collect();
    let reported: BTreeSet<&str> = full.iter().map(|seat| seat.endpoint_id.as_str()).collect();
    let mut plan = SeatPlan::default();
    for seat in full {
        match known.get(seat.endpoint_id.as_str()) {
            Some(existing) if *existing == seat => {}
            Some(existing) => {
                if seat.generation > existing.generation {
                    plan.joined.push(seat.clone());
                }
                plan.upserts.push(seat.clone());
            }
            None => {
                plan.joined.push(seat.clone());
                plan.upserts.push(seat.clone());
            }
        }
    }
    plan.removals = current
        .iter()
        .filter(|seat| !reported.contains(seat.endpoint_id.as_str()))
        .map(|seat| (seat.clone(), SeatRemoval::Resync))
        .collect();
    plan
}

/// Plans contiguous changes against the seats they touch.
///
/// A change applies only at or above the generation of the seat it targets, so
/// a late report about an older Control connection never disturbs a newer one.
#[must_use]
pub fn plan_changes(current: &[SeatView], changes: &[SeatChange]) -> SeatPlan {
    let before: BTreeMap<&str, &SeatView> = current
        .iter()
        .map(|seat| (seat.endpoint_id.as_str(), seat))
        .collect();
    let mut seats: BTreeMap<String, SeatView> = current
        .iter()
        .map(|seat| (seat.endpoint_id.clone(), seat.clone()))
        .collect();
    let mut left: BTreeMap<String, (SeatView, SeatRemoval)> = BTreeMap::new();
    let mut joined: BTreeSet<String> = BTreeSet::new();

    for change in changes {
        let endpoint = &change.seat.endpoint_id;
        let known_generation = seats.get(endpoint).map(|seat| seat.generation);
        let at_or_above = known_generation.is_none_or(|known| change.seat.generation >= known);
        match change.kind {
            SeatChangeKind::Join if at_or_above => {
                left.remove(endpoint);
                joined.insert(endpoint.clone());
                seats.insert(endpoint.clone(), change.seat.clone());
            }
            SeatChangeKind::Leave if at_or_above => {
                if let Some(seat) = seats.remove(endpoint) {
                    joined.remove(endpoint);
                    left.insert(
                        endpoint.clone(),
                        (
                            seat,
                            SeatRemoval::Left {
                                close_code: change.close_code,
                            },
                        ),
                    );
                }
            }
            SeatChangeKind::DrainOnly | SeatChangeKind::Active if at_or_above => {
                if let Some(seat) = seats.get_mut(endpoint) {
                    seat.state = change.seat.state;
                    seat.generation = change.seat.generation;
                }
            }
            SeatChangeKind::Join
            | SeatChangeKind::Leave
            | SeatChangeKind::DrainOnly
            | SeatChangeKind::Active => {}
        }
    }

    SeatPlan {
        joined: seats
            .values()
            .filter(|seat| joined.contains(&seat.endpoint_id))
            .cloned()
            .collect(),
        upserts: seats
            .into_values()
            .filter(|seat| {
                before
                    .get(seat.endpoint_id.as_str())
                    .is_none_or(|old| *old != seat)
            })
            .collect(),
        removals: left
            .into_values()
            .filter(|(seat, _)| before.contains_key(seat.endpoint_id.as_str()))
            .collect(),
    }
}

/// Whether `newer` supersedes `older`, a seat of the same endpoint on another Cell.
///
/// Route epochs are issued by the Director, so between two assigned seats the
/// higher epoch wins outright. A directly attached seat has no epoch; there the
/// later join wins once it clears the clock-skew margin.
#[must_use]
pub fn seat_outranks(newer: &SeatView, older: &SeatView) -> bool {
    match (newer.route_epoch, older.route_epoch) {
        (Some(newer_epoch), Some(older_epoch)) => newer_epoch > older_epoch,
        (Some(_), None) | (None, Some(_)) | (None, None) => {
            newer.joined_at_unix_ms > older.joined_at_unix_ms.saturating_add(SEAT_OUTRANK_SKEW_MS)
        }
    }
}

#[cfg(test)]
#[path = "test/seat.rs"]
mod tests;
