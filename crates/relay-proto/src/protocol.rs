//! JSON wire types shared between Director, Cell, SDK and CLI.

use crate::seat::{SeatFeed, SeatState};
use crate::ticket::ConnTicket;
use crate::{ProtoError, validate_cell_id, validate_endpoint_id, validate_resource_id};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Protocol version advertised by hosts and Cells.
pub const PROTOCOL_VERSION: u8 = 2;
/// Maximum plaintext chunk carried inside one encrypted E2EE record.
pub const MAX_PLAINTEXT_CHUNK_BYTES: usize = 32 * 1024;
/// Size of the ChaCha20-Poly1305 authentication tag in bytes.
pub const AEAD_TAG_BYTES: usize = 16;
/// Maximum size of one encrypted splice frame (ciphertext + tag).
pub const MAX_SPLICE_FRAME_BYTES: usize = MAX_PLAINTEXT_CHUNK_BYTES + AEAD_TAG_BYTES;
/// Maximum size of a JSON control message.
pub const MAX_CONTROL_FRAME_BYTES: usize = 64 * 1024;
/// Upper bound on seats or seat changes carried by one heartbeat.
pub const MAX_SEAT_FEED_ENTRIES: usize = 2_000;
/// Upper bound on active leases carried by one heartbeat.
pub const MAX_HEARTBEAT_ACTIVE_LEASES: usize = 2_000;

/// WebSocket close codes used by fast-relay.
pub mod close_codes {
    /// The splice was terminated because its lease or endpoint was revoked.
    pub const REVOKED: u16 = 4001;
    /// The Cell is draining and refuses new work.
    pub const DRAINING: u16 = 4002;
    /// The per-endpoint splice quota was exceeded.
    pub const QUOTA_EXCEEDED: u16 = 4003;
    /// A newer Control connection superseded an older one for the same endpoint.
    pub const SUPERSEDED: u16 = 4009;
    /// Protocol violation (bad handshake, oversized frame, invalid message).
    pub const PROTOCOL_ERROR: u16 = 4400;
    /// The presented credential was missing, malformed, expired or revoked.
    pub const UNAUTHORIZED: u16 = 4401;
    /// The credential does not allow the operation.
    pub const FORBIDDEN: u16 = 4403;
    /// No host Control connection is registered for the requested endpoint.
    pub const ENDPOINT_OFFLINE: u16 = 4404;
    /// The peer did not arrive, or stopped answering, in time.
    pub const HOST_TIMEOUT: u16 = 4408;
    /// The route epoch or Cell no longer matches the Director's placement.
    pub const EPOCH_STALE: u16 = 4409;
    /// A queue limit was hit, a link wedged, or the relay is temporarily unable to serve.
    pub const LIMIT_EXCEEDED: u16 = 4429;
}

/// HTTP header names used by fast-relay.
pub mod headers {
    /// One-time splice join ticket presented by a host.
    pub const CONN_TICKET: &str = "x-fast-relay-conn-ticket";
    /// Control generation the join ticket was issued under.
    pub const CONTROL_GENERATION: &str = "x-fast-relay-control-generation";
    /// Shared secret authenticating Director and Cell internal calls.
    pub const INTERNAL_SECRET: &str = "x-fast-relay-internal";
    /// Optional operator secret accepted by admin endpoints.
    pub const ADMIN_SECRET: &str = "x-fast-relay-admin-secret";
    /// Signed front-door header added by a trusted ingress.
    pub const INGRESS: &str = "x-fast-relay-ingress";
}

/// Request body for `POST /v1/resolve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ResolveRequest {
    /// Endpoint the dialer wants to reach.
    pub endpoint_id: String,
}

impl ResolveRequest {
    /// Validates the endpoint identifier.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidIdentifier`] when the endpoint id is invalid.
    pub fn validate(&self) -> Result<(), ProtoError> {
        validate_endpoint_id(&self.endpoint_id)
    }
}

/// Successful response of `POST /v1/resolve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ResolveResponse {
    /// Endpoint that was resolved.
    pub endpoint_id: String,
    /// Cell holding the host's seat.
    pub cell_id: String,
    /// WebSocket base URL of that Cell.
    pub cell_url: String,
    /// Lease identifier bound to the signed lease token.
    pub lease_id: String,
    /// Short-TTL lease token accepted by the Cell's splice endpoint.
    pub lease_token: String,
    /// Lease expiry in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
    /// Route epoch of the endpoint.
    #[ts(type = "number")]
    pub epoch: u64,
}

/// Request body for `POST /v1/assign`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AssignRequest {
    /// Endpoint the host wants to expose.
    pub endpoint_id: String,
    /// `true` when the host lost its Control connection and needs a live Cell;
    /// `false` for a periodic ticket renewal that must not move a seated host.
    #[serde(default)]
    pub reconnect: bool,
}

impl AssignRequest {
    /// Validates the endpoint identifier.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidIdentifier`] when the endpoint id is invalid.
    pub fn validate(&self) -> Result<(), ProtoError> {
        validate_endpoint_id(&self.endpoint_id)
    }
}

/// Successful response of `POST /v1/assign`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AssignResponse {
    /// Endpoint that was placed.
    pub endpoint_id: String,
    /// Cell the host must connect to.
    pub cell_id: String,
    /// WebSocket base URL of that Cell.
    pub cell_ws_url: String,
    /// Route epoch of the placement.
    #[ts(type = "number")]
    pub route_epoch: u64,
    /// Cell-bound control ticket (`host_assigned` scope).
    pub token: String,
    /// Ticket expiry in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
}

/// What a lease authorizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LeaseKind {
    /// One dialer splice.
    Splice,
    /// A host's Cell-bound control ticket.
    HostAssign,
}

impl LeaseKind {
    /// Stable textual representation, also used as the storage encoding.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Splice => "splice",
            Self::HostAssign => "host_assign",
        }
    }

    /// Parses the storage encoding.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "splice" => Some(Self::Splice),
            "host_assign" => Some(Self::HostAssign),
            _ => None,
        }
    }
}

/// A lease recorded by the Director.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LeaseGrant {
    /// Unique lease id.
    pub lease_id: String,
    /// What the lease authorizes.
    pub kind: LeaseKind,
    /// Endpoint authorized by this lease.
    pub endpoint_id: String,
    /// Cell the lease is bound to.
    pub cell_id: String,
    /// Subject of the credential the lease was issued to.
    pub subject: String,
    /// Route epoch at issue time.
    #[ts(type = "number")]
    pub epoch: u64,
    /// Issue time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub issued_at_unix_ms: u64,
    /// Expiry time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
}

/// Which hosts a Cell may be given.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum CellAdmissionState {
    /// Any host may be placed here.
    General,
    /// Keeps the hosts it has; receives no others.
    ExistingOnly,
    /// Receives only hosts that are moving off another Cell.
    MigrationOnly,
}

impl CellAdmissionState {
    /// Stable textual representation, also used as the storage encoding.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::General => "general",
            Self::ExistingOnly => "existing_only",
            Self::MigrationOnly => "migration_only",
        }
    }

    /// Parses the storage encoding.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "general" => Some(Self::General),
            "existing_only" => Some(Self::ExistingOnly),
            "migration_only" => Some(Self::MigrationOnly),
            _ => None,
        }
    }
}

/// Every known Cell, partitioned by admission state.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AdmissionMembership {
    /// Cells that keep their hosts and receive no others.
    #[serde(default)]
    pub existing_only: Vec<String>,
    /// Cells that receive only migrating hosts.
    #[serde(default)]
    pub migration_only: Vec<String>,
    /// Cells open to any host.
    #[serde(default)]
    pub general: Vec<String>,
}

/// The admission selector as stored by the Director.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AdmissionSelectorView {
    /// Number of committed selector changes; `0` until an operator applies one.
    #[ts(type = "number")]
    pub generation: u64,
    /// Attempt that produced this generation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt_id: Option<String>,
    /// SHA-256 (hex) of the membership below, to send back as
    /// `expected_membership_sha256` with a change decided from it.
    pub membership_sha256: String,
    /// Current membership.
    pub membership: AdmissionMembership,
}

/// Request body of `POST /v1/admin/admission`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct ApplyAdmissionRequest {
    /// Idempotency key of this change (8..=128 chars of `[A-Za-z0-9_-]`).
    pub attempt_id: String,
    /// Generation the caller read before deciding.
    #[ts(type = "number")]
    pub expected_generation: u64,
    /// SHA-256 (hex) of the membership the caller read; required at generation 0.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_membership_sha256: Option<String>,
    /// Complete membership to install.
    pub membership: AdmissionMembership,
}

/// Request body of `POST /v1/admin/admission/cells`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AddMigrationCellsRequest {
    /// Idempotency key of this change.
    pub attempt_id: String,
    /// Generation the caller read before deciding.
    #[ts(type = "number")]
    pub expected_generation: u64,
    /// New Cell ids to admit as `migration_only`.
    pub cell_ids: Vec<String>,
}

/// Response of the admission endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AdmissionResponse {
    /// `false` when this attempt had already been committed.
    pub changed: bool,
    /// Selector after the call.
    pub selector: AdmissionSelectorView,
}

/// A splice a Cell is currently carrying, reported for revocation reconciliation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ActiveLease {
    /// Lease the splice was admitted under.
    pub lease_id: String,
    /// Endpoint of the splice.
    pub endpoint_id: String,
    /// Issue time of the lease, as the Director reported it at admission.
    #[ts(type = "number")]
    pub issued_at_unix_ms: u64,
}

/// Cell → Director heartbeat payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HeartbeatRequest {
    /// Protocol version.
    pub protocol_version: u8,
    /// Cell identifier.
    pub cell_id: String,
    /// URL dialers and hosts use to reach the Cell data plane.
    pub advertise_url: String,
    /// URL the Director uses for internal pushes.
    pub internal_url: String,
    /// Maximum concurrent splices on this Cell (non-zero).
    pub capacity: u32,
    /// Maximum hosts this Cell accepts (non-zero).
    pub max_hosts: u32,
    /// Currently active splices on this Cell.
    pub active_splices: u32,
    /// Whether the Cell can verify credentials and serve traffic.
    pub ready: bool,
    /// Page of the Cell's seat feed.
    pub seats: SeatFeed,
    /// A bounded window of the splices the Cell is carrying.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_leases: Vec<ActiveLease>,
}

impl HeartbeatRequest {
    /// Validates identifiers, bounds and capacities.
    ///
    /// # Errors
    /// Returns a [`ProtoError`] describing the first invalid field.
    pub fn validate(&self) -> Result<(), ProtoError> {
        if self.protocol_version != PROTOCOL_VERSION {
            return Err(ProtoError::UnsupportedVersion {
                expected: PROTOCOL_VERSION,
                got: self.protocol_version,
            });
        }
        validate_cell_id(&self.cell_id)?;
        validate_ws_url(&self.advertise_url)?;
        validate_http_url(&self.internal_url)?;
        if self.capacity == 0 || self.max_hosts == 0 {
            return Err(ProtoError::InvalidRequest(
                "capacity and max_hosts must be non-zero".into(),
            ));
        }
        validate_resource_id("cell_incarnation", &self.seats.incarnation)?;
        let seats = self.seats.full.as_ref().map_or(0, Vec::len);
        if seats > MAX_SEAT_FEED_ENTRIES || self.seats.changes.len() > MAX_SEAT_FEED_ENTRIES {
            return Err(ProtoError::InvalidRequest(format!(
                "seat feed page exceeds {MAX_SEAT_FEED_ENTRIES} entries"
            )));
        }
        if self.active_leases.len() > MAX_HEARTBEAT_ACTIVE_LEASES {
            return Err(ProtoError::InvalidRequest(format!(
                "active_leases exceeds {MAX_HEARTBEAT_ACTIVE_LEASES} entries"
            )));
        }
        let seat_endpoints = self
            .seats
            .full
            .iter()
            .flatten()
            .map(|seat| &seat.endpoint_id)
            .chain(
                self.seats
                    .changes
                    .iter()
                    .map(|change| &change.seat.endpoint_id),
            );
        for endpoint in seat_endpoints {
            validate_endpoint_id(endpoint)?;
        }
        for lease in &self.active_leases {
            validate_resource_id("lease_id", &lease.lease_id)?;
            validate_endpoint_id(&lease.endpoint_id)?;
        }
        Ok(())
    }
}

/// A seat the Director no longer recognizes as the endpoint's placement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct FencedSeat {
    /// Endpoint whose seat is stale.
    pub endpoint_id: String,
    /// Generation of the stale seat on the reporting Cell.
    #[ts(type = "number")]
    pub generation: u64,
}

/// Director → Cell heartbeat acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HeartbeatResponse {
    /// Always `true` on success.
    pub ok: bool,
    /// Director's authoritative draining flag for the Cell.
    pub draining: bool,
    /// When remaining splices are closed, if the drain has a deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub drain_deadline_unix_ms: Option<u64>,
    /// Which drain decision `draining` and the deadline are. A Cell ignores an
    /// answer whose generation is below one it already applied.
    #[ts(type = "number")]
    pub drain_generation: u64,
    /// Director wall clock in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub server_time_unix_ms: u64,
    /// The Director could not apply the seat page; send a full snapshot next.
    #[serde(default)]
    pub seat_resync_required: bool,
    /// Reported splices whose lease or endpoint has been revoked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revoked_lease_ids: Vec<String>,
    /// Reported seats that a newer placement elsewhere outranks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fenced_seats: Vec<FencedSeat>,
}

/// Cell view exposed by `/v1/admin/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CellView {
    /// Cell identifier.
    pub cell_id: String,
    /// Dialer-facing WebSocket base URL.
    pub advertise_url: String,
    /// Director-to-Cell internal HTTP base URL.
    pub internal_url: String,
    /// Advertised splice capacity.
    pub capacity: u32,
    /// Last reported active splice count.
    pub active_splices: u32,
    /// Number of Cell process incarnations seen.
    #[ts(type = "number")]
    pub epoch: u64,
    /// Whether an operator requested a drain.
    pub draining: bool,
    /// Whether the last heartbeat is within the configured timeout window.
    pub healthy: bool,
    /// Last heartbeat time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub last_heartbeat_unix_ms: u64,
    /// Endpoints seated on this Cell.
    pub endpoints: Vec<String>,
    /// Whether the Cell reported itself ready.
    pub ready: bool,
    /// Which hosts the Cell may be given.
    pub admission_state: CellAdmissionState,
    /// Hosts currently placed on the Cell.
    pub assigned_routes: u32,
    /// Maximum hosts the Cell accepts.
    pub max_hosts: u32,
    /// When remaining splices are closed, if the Cell drains with a deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub drain_deadline_unix_ms: Option<u64>,
    /// Number of drain and undrain decisions recorded for the Cell.
    #[ts(type = "number")]
    pub drain_generation: u64,
}

/// Endpoint → Cell route exposed by `/v1/admin/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RouteView {
    /// Endpoint identifier.
    pub endpoint_id: String,
    /// Cell the endpoint is placed on.
    pub cell_id: String,
    /// Route epoch; increments whenever the placement changes.
    #[ts(type = "number")]
    pub epoch: u64,
    /// State of the host's seat, when the Cell reports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seat_state: Option<SeatState>,
    /// Hex static public key the seated host proved it owns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_public_key: Option<String>,
}

/// Active lease summary exposed by `/v1/admin/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LeaseView {
    /// Unique lease id.
    pub lease_id: String,
    /// What the lease authorizes.
    pub kind: LeaseKind,
    /// Endpoint authorized by the lease.
    pub endpoint_id: String,
    /// Cell the lease is bound to.
    pub cell_id: String,
    /// Subject the lease was issued to.
    pub subject: String,
    /// Route epoch at issue time.
    #[ts(type = "number")]
    pub epoch: u64,
    /// Issue time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub issued_at_unix_ms: u64,
    /// Expiry time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
}

/// Response body of `GET /v1/admin/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AdminStatusResponse {
    /// Server role (`combined`, `director`, `cell`).
    pub role: String,
    /// Server version.
    pub version: String,
    /// Server wall clock in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub server_time_unix_ms: u64,
    /// Known Cells.
    pub cells: Vec<CellView>,
    /// Endpoint routes.
    pub routes: Vec<RouteView>,
    /// Unexpired, unrevoked splice leases.
    #[ts(type = "number")]
    pub active_leases: u64,
    /// Unexpired, unrevoked host control tickets.
    #[ts(type = "number")]
    pub active_host_tickets: u64,
    /// Revocations currently retained.
    #[ts(type = "number")]
    pub revocations_total: u64,
    /// Active lease details for operator consoles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leases: Vec<LeaseView>,
    /// Admission selector.
    pub admission: AdmissionSelectorView,
}

/// Admin revoke request (`POST /v1/admin/revoke`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RevokeRequest {
    /// Revoke every lease and in-flight splice belonging to this endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    /// Revoke a single lease and its in-flight splice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    /// Human readable reason recorded in the revocation log.
    #[serde(default = "default_reason")]
    pub reason: String,
}

fn default_reason() -> String {
    "operator_requested".to_owned()
}

impl RevokeRequest {
    /// Validates that at least one target is provided and identifiers are well formed.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidRequest`] or [`ProtoError::InvalidIdentifier`].
    pub fn validate(&self) -> Result<(), ProtoError> {
        validate_revoke_target(self.endpoint_id.as_deref(), self.lease_id.as_deref())
    }
}

fn validate_revoke_target(endpoint: Option<&str>, lease: Option<&str>) -> Result<(), ProtoError> {
    if endpoint.is_none() && lease.is_none() {
        return Err(ProtoError::InvalidRequest(
            "either endpoint_id or lease_id is required".into(),
        ));
    }
    endpoint.map_or(Ok(()), validate_endpoint_id)?;
    lease.map_or(Ok(()), |lease| validate_resource_id("lease_id", lease))
}

/// Response body of `POST /v1/admin/revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RevokeResponse {
    /// Whether any lease was marked revoked or any splice was closed.
    pub revoked: bool,
    /// Number of leases marked revoked in the store.
    #[ts(type = "number")]
    pub revoked_leases: u64,
    /// Number of Cells that confirmed the push.
    pub notified_cells: u32,
    /// Number of in-flight splices closed by Cells.
    #[ts(type = "number")]
    pub kicked_splices: u64,
    /// Cells that did not confirm in time; their next heartbeat closes the splices.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unconfirmed_cells: Vec<String>,
}

/// Request body of `POST /v1/admin/tokens/revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct TokenRevokeRequest {
    /// `jti` of the host-base token to revoke.
    pub jti: String,
    /// Expiry of that token (seconds since the Unix epoch); the revocation is kept until then.
    #[ts(type = "number")]
    pub expires_at_unix_secs: u64,
    /// Human readable reason.
    #[serde(default = "default_reason")]
    pub reason: String,
}

/// Response body of `POST /v1/admin/tokens/revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TokenRevokeResponse {
    /// `false` when the token had already been revoked.
    pub revoked: bool,
}

/// Admin drain request (`POST /v1/admin/cells/{id}/drain`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct DrainRequest {
    /// Milliseconds after which remaining splices are closed. Absent: the
    /// Director's configured default, which may be "never".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub grace_ms: Option<u64>,
}

/// Response body of the admin drain and undrain endpoints.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DrainResponse {
    /// Cell identifier.
    pub cell_id: String,
    /// Whether the Cell is now draining.
    pub draining: bool,
    /// Whether the Cell confirmed the internal push.
    pub notified_cell: bool,
    /// When remaining splices are closed, if the drain has a deadline.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub drain_deadline_unix_ms: Option<u64>,
    /// Splices the Cell last reported as active.
    pub active_splices: u32,
    /// Unexpired, unrevoked splice leases bound to the Cell.
    #[ts(type = "number")]
    pub active_leases: u64,
    /// Which drain decision this answer records.
    #[ts(type = "number")]
    pub drain_generation: u64,
}

/// Why a lease was or was not accepted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum LeaseVerdict {
    /// The lease exists, is unrevoked, unexpired and matches the request.
    Valid,
    /// No such lease, or it is not a lease of the requested kind.
    Unknown,
    /// The lease expired.
    Expired,
    /// The lease or its endpoint was revoked.
    Revoked,
    /// The lease names another endpoint.
    EndpointMismatch,
    /// The endpoint is not placed on the asking Cell.
    NotHere,
    /// The route moved since the lease was issued.
    EpochStale,
}

impl LeaseVerdict {
    /// Stable machine-readable code.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Valid => "valid",
            Self::Unknown => "lease_unknown",
            Self::Expired => "lease_expired",
            Self::Revoked => "lease_revoked",
            Self::EndpointMismatch => "endpoint_mismatch",
            Self::NotHere => "not_here",
            Self::EpochStale => "epoch_stale",
        }
    }
}

/// Cell → Director lease check (`POST /v1/internal/leases/verify`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LeaseVerifyRequest {
    /// Lease to check.
    pub lease_id: String,
    /// Kind the caller expects.
    pub kind: LeaseKind,
    /// Endpoint the splice targets.
    pub endpoint_id: String,
    /// Cell asking.
    pub cell_id: String,
    /// Route epoch carried by the lease token.
    #[ts(type = "number")]
    pub route_epoch: u64,
}

/// Director's answer to a lease check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LeaseVerifyResponse {
    /// Outcome of the check.
    pub verdict: LeaseVerdict,
    /// Issue time of the lease, present when `verdict` is `valid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub issued_at_unix_ms: Option<u64>,
}

/// Cell → Director host credential check (`POST /v1/internal/tokens/check`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TokenCheckRequest {
    /// `jti` of a host-base token presented directly to a Cell.
    pub jti: String,
}

/// Director's answer to a host credential check.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TokenCheckResponse {
    /// Whether the token was revoked.
    pub revoked: bool,
}

/// Director → Cell revoke push (`POST /v1/internal/revoke`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CellRevokeRequest {
    /// Close everything for this endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    /// Close the splice holding this lease.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    /// Human readable reason.
    pub reason: String,
}

impl CellRevokeRequest {
    /// Validates the push payload.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidRequest`] or [`ProtoError::InvalidIdentifier`].
    pub fn validate(&self) -> Result<(), ProtoError> {
        validate_revoke_target(self.endpoint_id.as_deref(), self.lease_id.as_deref())
    }
}

/// Cell response to an internal revoke push.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CellRevokeResponse {
    /// Number of in-flight splices closed by this Cell.
    #[ts(type = "number")]
    pub kicked_splices: u64,
}

/// Director → Cell drain push (`POST /v1/internal/drain`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct CellDrainRequest {
    /// `true` drains the Cell, `false` lifts a drain.
    pub draining: bool,
    /// Absolute time after which remaining splices are closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub deadline_unix_ms: Option<u64>,
    /// Which drain decision this is. It only grows.
    #[ts(type = "number")]
    pub generation: u64,
}

/// Cell response to an internal drain push.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CellDrainResponse {
    /// Whether the Cell is now draining.
    pub draining: bool,
}

/// Common JSON error body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ErrorResponse {
    /// Stable machine-readable error code.
    pub error: String,
    /// Human readable message.
    pub message: String,
}

/// Response body of `GET /healthz` and `GET /readyz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HealthResponse {
    /// `"ok"`, or `"unavailable"` when a readiness dependency failed.
    pub status: String,
    /// Serving role (`combined`, `director`, `cell`).
    pub role: String,
    /// Crate version.
    pub version: String,
}

/// JSON Web Key describing one public ES256 verification key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JwkView {
    /// Key type (`EC`).
    pub kty: String,
    /// Named curve (`P-256`).
    pub crv: String,
    /// Base64url-encoded X coordinate.
    pub x: String,
    /// Base64url-encoded Y coordinate.
    pub y: String,
    /// Public key use (`sig`).
    #[serde(rename = "use")]
    pub public_key_use: String,
    /// Signing algorithm (`ES256`).
    pub alg: String,
    /// Key identifier referenced by JWT headers.
    pub kid: String,
}

/// Response body of `GET /v1/jwks.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct JwksView {
    /// Published public keys: the signing key first, then keys still accepted.
    pub keys: Vec<JwkView>,
}

/// How a Cell answered an in-band credential refresh.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AuthRefreshOutcome {
    /// The token was verified and now authorizes the seat.
    Accepted,
    /// No verification key could be obtained; the token was not judged.
    KeysUnavailable,
}

/// Messages exchanged over the host ↔ Cell Control WebSocket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMessage {
    /// Host → Cell: first message after the WebSocket upgrade.
    Hello {
        /// Protocol version.
        protocol_version: u8,
        /// Endpoint the host is exposing.
        endpoint_id: String,
        /// Hex static X25519 public key the host will prove it owns.
        host_public_key: String,
        /// Generation of the seat this connection replaces, if the host had one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number | null")]
        previous_generation: Option<u64>,
    },
    /// Cell → Host: key-possession challenge (Noise `NK` message 1).
    HostChallenge {
        /// Identifier of this challenge.
        challenge_id: String,
        /// Challenging Cell.
        cell_id: String,
        /// WebSocket origin the Cell expects the host to have dialled.
        cell_origin: String,
        /// Hex random nonce.
        nonce: String,
        /// Challenge issue time.
        #[ts(type = "number")]
        issued_at_unix_ms: u64,
        /// Challenge expiry.
        #[ts(type = "number")]
        expires_at_unix_ms: u64,
        /// Hex Noise message.
        message: String,
    },
    /// Host → Cell: proof (Noise `NK` message 2).
    HostChallengeAck {
        /// Challenge being answered.
        challenge_id: String,
        /// Hex Noise message.
        message: String,
    },
    /// Cell → Host: the seat is taken.
    HelloAck {
        /// Protocol version.
        protocol_version: u8,
        /// Cell identifier.
        cell_id: String,
        /// Registered endpoint.
        endpoint_id: String,
        /// Suggested keepalive ping interval.
        #[ts(type = "number")]
        heartbeat_interval_ms: u64,
        /// Generation of this seat on the Cell.
        #[ts(type = "number")]
        generation: u64,
        /// When the presented credential stops authorizing new work.
        #[ts(type = "number")]
        auth_expires_at_unix_ms: u64,
    },
    /// Cell → Host: a dialer is waiting; open the data-plane socket.
    OpenSplice {
        /// Splice identifier chosen by the dialer.
        splice_id: String,
        /// Endpoint being accessed.
        endpoint_id: String,
        /// Lease authorizing the splice.
        lease_id: String,
        /// How long the Cell waits for the host to join.
        #[ts(type = "number")]
        expires_at_unix_ms: u64,
        /// One-time ticket the host presents to join.
        #[ts(type = "string")]
        conn_ticket: ConnTicket,
        /// Seat generation the ticket was issued under.
        #[ts(type = "number")]
        generation: u64,
    },
    /// Host → Cell: replace the credential authorizing this seat.
    AuthRefresh {
        /// Fresh token for the same subject and endpoint.
        token: String,
    },
    /// Cell → Host: answer to [`ControlMessage::AuthRefresh`].
    AuthRefreshAck {
        /// What the Cell decided.
        outcome: AuthRefreshOutcome,
        /// When the seat's credential now expires.
        #[ts(type = "number")]
        auth_expires_at_unix_ms: u64,
        /// Seat state after the refresh.
        state: SeatState,
    },
    /// Cell → Host: the Cell is draining; ask the Director for another Cell.
    Drain {
        /// Time left before the Cell closes remaining splices, if bounded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(type = "number | null")]
        grace_ms: Option<u64>,
    },
    /// Cell → Host: a lease or the endpoint was revoked.
    Revoke {
        /// Revoked endpoint, if the revocation was endpoint-wide.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        endpoint_id: Option<String>,
        /// Revoked lease, if the revocation was lease-specific.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lease_id: Option<String>,
        /// Human readable reason.
        reason: String,
    },
    /// Protocol or authorization error preceding a close.
    Error {
        /// Stable error code.
        code: String,
        /// Human readable message.
        message: String,
    },
}

/// Validates a WebSocket base URL (`ws://` or `wss://`) with a non-empty host.
///
/// # Errors
/// Returns [`ProtoError::InvalidRequest`] when the URL is not a usable WS URL.
pub fn validate_ws_url(url: &str) -> Result<(), ProtoError> {
    validate_base_url(url, &["ws://", "wss://"])
}

/// Validates an HTTP base URL (`http://` or `https://`) with a non-empty host.
///
/// # Errors
/// Returns [`ProtoError::InvalidRequest`] when the URL is not a usable HTTP URL.
pub fn validate_http_url(url: &str) -> Result<(), ProtoError> {
    validate_base_url(url, &["http://", "https://"])
}

fn validate_base_url(url: &str, schemes: &[&str]) -> Result<(), ProtoError> {
    let invalid = || ProtoError::InvalidRequest(format!("invalid url: expected {schemes:?}"));
    let rest = schemes
        .iter()
        .find_map(|scheme| url.strip_prefix(scheme))
        .ok_or_else(invalid)?;
    let host = rest.split(['/', '?', '#']).next().ok_or_else(invalid)?;
    if host.is_empty() || host.contains('@') || host.chars().any(char::is_whitespace) {
        return Err(invalid());
    }
    Ok(())
}

#[cfg(test)]
#[path = "test/protocol.rs"]
mod tests;
