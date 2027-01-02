//! A Cell's own record of which hosts hold a seat, and the pages of it that
//! travel to the Director inside heartbeats.

use std::collections::{BTreeMap, VecDeque};

use relay_proto::{
    MAX_SEAT_FEED_ENTRIES, SeatChange, SeatChangeKind, SeatFeed, SeatState, SeatView,
};

/// Unsent changes kept before the log gives up on deltas and sends a snapshot.
const MAX_PENDING_CHANGES: usize = 10 * MAX_SEAT_FEED_ENTRIES;

/// What a sent page covered, so its acknowledgement can be applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PageToken {
    seq: u64,
}

#[derive(Debug)]
pub(crate) struct SeatLog {
    incarnation: String,
    seq: u64,
    seats: BTreeMap<String, SeatView>,
    pending: VecDeque<SeatChange>,
    snapshot_due: bool,
}

impl SeatLog {
    pub(crate) fn new(incarnation: String) -> Self {
        Self {
            incarnation,
            seq: 0,
            seats: BTreeMap::new(),
            pending: VecDeque::new(),
            snapshot_due: true,
        }
    }

    fn record(&mut self, kind: SeatChangeKind, seat: SeatView, close_code: Option<u16>) {
        self.seq += 1;
        self.pending.push_back(SeatChange {
            seq: self.seq,
            kind,
            seat,
            close_code,
        });
        if self.pending.len() > MAX_PENDING_CHANGES {
            // The Director has been away too long for deltas; a snapshot says it all.
            self.pending.clear();
            self.snapshot_due = true;
        }
    }

    /// A host took the seat of `seat.endpoint_id`, replacing any previous holder.
    pub(crate) fn join(&mut self, seat: SeatView) {
        self.seats.insert(seat.endpoint_id.clone(), seat.clone());
        self.record(SeatChangeKind::Join, seat, None);
    }

    /// The Control connection of `generation` ended. A newer seat is left alone.
    pub(crate) fn leave(&mut self, endpoint_id: &str, generation: u64, close_code: Option<u16>) {
        if self
            .seats
            .get(endpoint_id)
            .is_some_and(|seat| seat.generation == generation)
            && let Some(seat) = self.seats.remove(endpoint_id)
        {
            self.record(SeatChangeKind::Leave, seat, close_code);
        }
    }

    /// The seat of `generation` changed state.
    pub(crate) fn set_state(&mut self, endpoint_id: &str, generation: u64, state: SeatState) {
        let Some(seat) = self
            .seats
            .get_mut(endpoint_id)
            .filter(|seat| seat.generation == generation)
        else {
            return;
        };
        if seat.state == state {
            return;
        }
        seat.state = state;
        let (seat, kind) = (
            seat.clone(),
            match state {
                SeatState::Active => SeatChangeKind::Active,
                SeatState::DrainOnly => SeatChangeKind::DrainOnly,
            },
        );
        self.record(kind, seat, None);
    }

    /// Builds the page for the next heartbeat.
    pub(crate) fn page(&mut self) -> (SeatFeed, PageToken) {
        if self.snapshot_due {
            return self.snapshot_page();
        }
        let changes: Vec<SeatChange> = self
            .pending
            .iter()
            .take(MAX_SEAT_FEED_ENTRIES)
            .cloned()
            .collect();
        let first_pending = self
            .pending
            .front()
            .map_or(self.seq, |change| change.seq.saturating_sub(1));
        let seq = changes.last().map_or(first_pending, |change| change.seq);
        (
            SeatFeed {
                incarnation: self.incarnation.clone(),
                seq,
                full: None,
                changes,
            },
            PageToken { seq },
        )
    }

    /// A snapshot carries at most one page of seats. The rest follow as joins in
    /// later pages, so a Cell with any number of hosts can always resynchronize.
    fn snapshot_page(&mut self) -> (SeatFeed, PageToken) {
        self.pending.clear();
        let seq = self.seq;
        let mut seats = self.seats.values().cloned();
        let full: Vec<SeatView> = seats.by_ref().take(MAX_SEAT_FEED_ENTRIES).collect();
        for seat in seats.collect::<Vec<_>>() {
            self.record(SeatChangeKind::Join, seat, None);
        }
        (
            SeatFeed {
                incarnation: self.incarnation.clone(),
                seq,
                full: Some(full),
                changes: Vec::new(),
            },
            PageToken { seq },
        )
    }

    /// The Director answered the heartbeat that carried `token`.
    pub(crate) fn acknowledge(&mut self, token: PageToken, resync_required: bool) {
        if resync_required {
            self.snapshot_due = true;
            return;
        }
        self.snapshot_due = false;
        while self
            .pending
            .front()
            .is_some_and(|change| change.seq <= token.seq)
        {
            self.pending.pop_front();
        }
    }
}

#[cfg(test)]
#[path = "test/seat_log.rs"]
mod tests;
