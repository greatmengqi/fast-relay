//! Seat feed: how a Cell tells the Director which hosts hold a Control seat.
//!
//! A feed is either a full snapshot or the changes after a cursor. The cursor is
//! the pair (`incarnation`, `seq`): a Cell restart starts a new incarnation, and
//! a gap in `seq` means changes were lost, so the receiver asks for a snapshot.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Whether a seat may start new relay work.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SeatState {
    /// The host is authorized and may receive new splices.
    Active,
    /// Authorization lapsed or the Cell is draining: existing splices continue,
    /// no new ones start.
    DrainOnly,
}

impl SeatState {
    /// Stable textual representation, also used as the storage encoding.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::DrainOnly => "drain_only",
        }
    }

    /// Parses the storage encoding.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "active" => Some(Self::Active),
            "drain_only" => Some(Self::DrainOnly),
            _ => None,
        }
    }
}

/// One seated host as a Cell reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SeatView {
    /// Endpoint the host exposes.
    pub endpoint_id: String,
    /// Route epoch of an assigned host; `None` for a directly attached one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub route_epoch: Option<u64>,
    /// Cell-local generation of the Control connection holding the seat.
    #[ts(type = "number")]
    pub generation: u64,
    /// Current seat state.
    pub state: SeatState,
    /// When the seat was taken, by the Cell's clock.
    #[ts(type = "number")]
    pub joined_at_unix_ms: u64,
    /// Hex static public key the host proved it owns.
    pub host_public_key: String,
}

/// What happened to a seat.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SeatChangeKind {
    /// A host took the seat.
    Join,
    /// The host's Control connection ended.
    Leave,
    /// The seat stopped accepting new work.
    DrainOnly,
    /// A drain-only seat became active again.
    Active,
}

/// One entry of a Cell's seat change log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SeatChange {
    /// Position in the Cell's change log (contiguous within an incarnation).
    #[ts(type = "number")]
    pub seq: u64,
    /// What happened.
    pub kind: SeatChangeKind,
    /// Seat after the change (for `leave`: the seat that ended).
    pub seat: SeatView,
    /// WebSocket close code of the Control connection, on `leave`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub close_code: Option<u16>,
}

/// A page of a Cell's seat feed, carried inside every heartbeat.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SeatFeed {
    /// Identifier of the Cell process; a restart changes it.
    pub incarnation: String,
    /// Sequence number of the latest change covered by this page.
    #[ts(type = "number")]
    pub seq: u64,
    /// Full snapshot of every seat. When present, `changes` is ignored.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full: Option<Vec<SeatView>>,
    /// Changes after the cursor the Director last acknowledged.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<SeatChange>,
}
