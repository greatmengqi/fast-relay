//! Records exchanged between the store and the control plane.

use std::num::NonZeroU32;

use relay_proto::{
    ActiveLease, AdmissionMembership, AdmissionSelectorView, CellAdmissionState, FencedSeat,
    LeaseGrant, LeaseVerdict, SeatFeed, SeatState,
};

/// A Cell as the Director knows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellRecord {
    /// Cell identifier.
    pub cell_id: String,
    /// Dialer- and host-facing WebSocket base URL.
    pub advertise_url: String,
    /// Director-to-Cell internal HTTP base URL.
    pub internal_url: String,
    /// Maximum concurrent splices.
    pub capacity: u32,
    /// Maximum hosts.
    pub max_hosts: u32,
    /// Last reported active splice count.
    pub active_splices: u32,
    /// Identifier of the Cell process that last reported.
    pub incarnation: String,
    /// Number of Cell process incarnations seen.
    pub incarnations_seen: u64,
    /// Whether the Cell reported itself ready.
    pub ready: bool,
    /// Whether an operator drained the Cell.
    pub draining: bool,
    /// When remaining splices are closed, if the drain has a deadline.
    pub drain_deadline_ms: Option<u64>,
    /// Number of drain and undrain decisions recorded for the Cell.
    pub drain_generation: u64,
    /// Which hosts the Cell may be given.
    pub admission: CellAdmissionState,
    /// Time of the last heartbeat (`0` for a Cell that never reported).
    pub last_heartbeat_ms: u64,
    /// Hosts currently placed on the Cell.
    pub assigned_routes: u32,
    /// Endpoints seated on the Cell.
    pub endpoints: Vec<String>,
}

impl CellRecord {
    /// Whether the Cell reported ready at or after `healthy_after_ms`.
    #[must_use]
    pub fn is_healthy(&self, healthy_after_ms: u64) -> bool {
        self.ready && self.last_heartbeat_ms > 0 && self.last_heartbeat_ms >= healthy_after_ms
    }
}

/// An endpoint's placement, with what is known about its seat.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteRecord {
    /// Endpoint identifier.
    pub endpoint_id: String,
    /// Cell the endpoint is placed on.
    pub cell_id: String,
    /// Route epoch.
    pub epoch: u64,
    /// State of the host's seat on that Cell, when one is reported.
    pub seat_state: Option<SeatState>,
    /// Hex static key the seated host proved it owns.
    pub host_public_key: Option<String>,
}

/// A lease with its revocation state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeaseRecord {
    /// The lease as issued.
    pub grant: LeaseGrant,
    /// When it was revoked, if it was.
    pub revoked_at_ms: Option<u64>,
}

/// One heartbeat as the store applies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CellHeartbeat {
    /// Cell identifier.
    pub cell_id: String,
    /// Dialer- and host-facing WebSocket base URL.
    pub advertise_url: String,
    /// Director-to-Cell internal HTTP base URL.
    pub internal_url: String,
    /// Maximum concurrent splices.
    pub capacity: NonZeroU32,
    /// Maximum hosts.
    pub max_hosts: NonZeroU32,
    /// Active splice count.
    pub active_splices: u32,
    /// Whether the Cell can serve.
    pub ready: bool,
    /// Page of the Cell's seat feed.
    pub seats: SeatFeed,
    /// Window of splices to reconcile against revocations.
    pub active_leases: Vec<ActiveLease>,
    /// Director clock.
    pub now_ms: u64,
}

/// What a heartbeat changed and what the Cell must act on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeartbeatOutcome {
    /// Whether the Cell is draining.
    pub draining: bool,
    /// Drain deadline, if any.
    pub drain_deadline_ms: Option<u64>,
    /// Which drain decision the two fields above are. It only grows, so a Cell
    /// can ignore an answer that was overtaken by a later decision.
    pub drain_generation: u64,
    /// The seat page could not be applied; the Cell must send a full snapshot.
    pub seat_resync_required: bool,
    /// Reported splices that are revoked.
    pub revoked_lease_ids: Vec<String>,
    /// Seats a newer placement outranks.
    pub fenced_seats: Vec<FencedSeat>,
}

/// Where an endpoint can be reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    /// Endpoint identifier.
    pub endpoint_id: String,
    /// Cell holding the endpoint.
    pub cell_id: String,
    /// WebSocket base URL of that Cell.
    pub cell_url: String,
    /// Route epoch.
    pub epoch: u64,
}

/// Answer to "where is this endpoint right now".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResolveOutcome {
    /// The host is seated on a healthy Cell.
    Placed(Placement),
    /// The endpoint has never been placed.
    Unknown,
    /// The endpoint is placed but its host holds no active seat.
    HostOffline,
    /// The endpoint's Cell is unhealthy or draining.
    CellUnavailable,
}

/// Request to place a host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssignInput {
    /// Endpoint to place.
    pub endpoint_id: String,
    /// Subject of the host credential.
    pub subject: String,
    /// The host lost its Control connection and needs a live Cell.
    pub reconnect: bool,
    /// Identifier for the ticket's lease record.
    pub lease_id: String,
    /// Lifetime of the ticket.
    pub ticket_ttl_ms: u64,
    /// Director clock.
    pub now_ms: u64,
    /// Heartbeats older than this make a Cell unhealthy.
    pub healthy_after_ms: u64,
}

/// Result of placing a host.
// WHY: one value exists per assign request; boxing the placement would add an allocation to save a move.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssignOutcome {
    /// The host has a Cell.
    Assigned {
        /// Where to connect.
        placement: Placement,
        /// Lease recorded for the control ticket.
        lease: LeaseGrant,
        /// `true` when the route epoch advanced.
        moved: bool,
    },
    /// No healthy Cell admits this host.
    NoCellAvailable,
    /// Every admissible Cell is full.
    CapacityExhausted,
}

/// Drain state change requested by an operator.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrainChange {
    /// Stop admitting work; close what remains at the deadline, if one is given.
    Drain {
        /// Absolute deadline.
        deadline_ms: Option<u64>,
    },
    /// Resume normal admission.
    Undrain,
}

/// Verdict on a lease, with its issue time when valid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaseCheck {
    /// Outcome.
    pub verdict: LeaseVerdict,
    /// Issue time of a valid lease.
    pub issued_at_ms: Option<u64>,
}

/// Retention settings for periodic maintenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MaintenancePolicy {
    /// Director clock.
    pub now_ms: u64,
    /// Heartbeats older than this make a Cell unhealthy.
    pub healthy_after_ms: u64,
    /// How long an unhealthy Cell keeps its seats and routes.
    pub dead_cell_retention_ms: u64,
    /// How long revocation records are kept, and with them the lease rows a
    /// retained revocation is judged against.
    pub revocation_retention_ms: u64,
}

/// What one maintenance pass removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MaintenanceReport {
    /// `false` when another Director was already running maintenance.
    pub ran: bool,
    /// Leases removed: expired and no longer needed to judge a retained revocation.
    pub leases: u64,
    /// Revocation records removed.
    pub revocations: u64,
    /// Revoked-token records removed.
    pub revoked_tokens: u64,
    /// Routes of long-dead Cells removed.
    pub routes: u64,
    /// Seats of long-dead Cells removed.
    pub seats: u64,
}

/// A selector change request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionChange {
    /// Idempotency key.
    pub attempt_id: String,
    /// Generation the caller read.
    pub expected_generation: u64,
    /// SHA-256 (hex) of the membership the caller read.
    pub expected_membership_sha256: Option<String>,
    /// Complete membership to install.
    pub membership: AdmissionMembership,
}

/// State of a recorded selector attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntentState {
    /// The selector still shows what the attempt read.
    Unchanged,
    /// The attempt's membership is in force.
    Committed,
    /// Something else changed the selector since.
    Diverged,
}

/// A recorded selector attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionIntent {
    /// Idempotency key.
    pub attempt_id: String,
    /// Generation the attempt read.
    pub expected_generation: u64,
    /// Membership the attempt read.
    pub previous_membership: AdmissionMembership,
    /// Membership the attempt installs.
    pub membership: AdmissionMembership,
    /// Where the attempt stands.
    pub state: IntentState,
}

/// Selector plus, optionally, one attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionInspection {
    /// Current selector.
    pub selector: AdmissionSelectorView,
    /// The inspected attempt, if it was recorded.
    pub intent: Option<AdmissionIntent>,
}

/// Result of a selector change.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionApplied {
    /// `false` when the attempt had already been committed.
    pub changed: bool,
    /// Selector after the call.
    pub selector: AdmissionSelectorView,
}
