//! JSON wire types shared between Director, Cell, SDK and CLI.
//!
//! All control-plane HTTP payloads and WebSocket control messages are defined
//! here so that serialization is covered by a single set of round-trip tests.

use crate::{ProtoError, validate_cell_id, validate_endpoint_id, validate_resource_id};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Protocol version advertised by clients, hosts and cells.
pub const PROTOCOL_VERSION: u8 = 1;
/// Default TTL (seconds) of a short-lived splice lease issued by `/v1/resolve`.
pub const DEFAULT_LEASE_TTL_SECS: u64 = 30;
/// Maximum plaintext chunk carried inside one encrypted E2EE record.
pub const MAX_PLAINTEXT_CHUNK_BYTES: usize = 32 * 1024;
/// Size of the ChaCha20-Poly1305 authentication tag in bytes.
pub const AEAD_TAG_BYTES: usize = 16;
/// Maximum size of one encrypted splice frame (ciphertext + tag).
pub const MAX_SPLICE_FRAME_BYTES: usize = MAX_PLAINTEXT_CHUNK_BYTES + AEAD_TAG_BYTES;
/// Maximum size of a JSON control message.
pub const MAX_CONTROL_FRAME_BYTES: usize = 64 * 1024;

/// WebSocket close codes used by fast-relay.
pub mod close_codes {
    /// The splice was terminated because its lease or endpoint was revoked.
    pub const REVOKED: u16 = 4001;
    /// The Cell is draining and refuses new splices.
    pub const DRAINING: u16 = 4002;
    /// The per-endpoint splices quota was exceeded.
    pub const QUOTA_EXCEEDED: u16 = 4003;
    /// A newer Control connection superseded an older one for the same endpoint.
    pub const SUPERSEDED: u16 = 4009;
    /// The presented token was missing, malformed, expired or revoked.
    pub const UNAUTHORIZED: u16 = 4401;
    /// The token scope or endpoint binding does not allow the operation.
    pub const FORBIDDEN: u16 = 4403;
    /// No host Control connection is registered for the requested endpoint.
    pub const ENDPOINT_OFFLINE: u16 = 4404;
    /// The host did not connect back in time to complete the splice.
    pub const HOST_TIMEOUT: u16 = 4408;
    /// Protocol violation (bad handshake, oversized frame, invalid message).
    pub const PROTOCOL_ERROR: u16 = 4400;
}

/// Strict request body for `POST /v1/resolve`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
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
    /// Cell chosen by the Director.
    pub cell_id: String,
    /// WebSocket base URL of the chosen Cell (e.g. `ws://127.0.0.1:9101`).
    pub cell_url: String,
    /// Lease identifier bound to the signed lease token.
    pub lease_id: String,
    /// Short-TTL ES256 lease token accepted by the Cell's splice endpoint.
    pub lease_token: String,
    /// Lease expiry in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
    /// Routing epoch for the endpoint (increments when the route moves).
    #[ts(type = "number")]
    pub epoch: u64,
}

/// Host assignment request (`POST /v1/assign`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct AssignRequest {
    /// Endpoint the host wants to expose.
    pub endpoint_id: String,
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
    /// Endpoint assigned to the host.
    pub endpoint_id: String,
    /// Healthiest, least-loaded non-draining Cell chosen by the Director.
    pub cell_id: String,
    /// WebSocket base URL of the assigned Cell.
    pub cell_ws_url: String,
    /// Routing epoch assigned to this host registration.
    #[ts(type = "number")]
    pub route_epoch: u64,
    /// Expiry of the assigned HostControl ticket in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
    /// Short-lived HostControl capability token bound to endpoint, cell and route epoch.
    pub token: String,
}

/// A lease grant created by the Director.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LeaseGrant {
    /// Unique lease id (also the token `jti`).
    pub lease_id: String,
    /// Endpoint authorized by this lease.
    pub endpoint_id: String,
    /// Cell that must receive the splice.
    pub cell_id: String,
    /// Original client subject from the capability token.
    pub subject: String,
    /// Routing epoch at issue time.
    #[ts(type = "number")]
    pub epoch: u64,
    /// Issue time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub issued_at_unix_ms: u64,
    /// Expiry time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
}

/// Cell → Director heartbeat payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HeartbeatRequest {
    /// Protocol version.
    pub protocol_version: u8,
    /// Cell identifier.
    pub cell_id: String,
    /// URL dialers use to reach the Cell data plane (e.g. `ws://host:port`).
    pub advertise_url: String,
    /// URL the Director uses for internal pushes (e.g. `http://host:port`).
    pub internal_url: String,
    /// Maximum concurrent splices across all endpoints on this Cell.
    pub capacity: u32,
    /// Currently active splices on this Cell.
    pub active_splices: u32,
    /// Endpoints currently registered via Control connections on this Cell.
    pub endpoints: Vec<String>,
    /// Whether the Cell is draining.
    pub draining: bool,
    /// Monotonic Cell process incarnation generated on each startup.
    #[serde(default)]
    pub cell_incarnation: String,
    /// Whether the Cell is ready to accept new work (JWKS warm and not draining).
    #[serde(default = "default_true")]
    pub ready: bool,
    /// Lease ids currently held by live or pending splices on this Cell.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_lease_ids: Vec<String>,
}

const fn default_true() -> bool {
    true
}

impl HeartbeatRequest {
    /// Validates identifiers contained in the heartbeat.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidIdentifier`] when any id is invalid.
    pub fn validate(&self) -> Result<(), ProtoError> {
        if self.protocol_version != PROTOCOL_VERSION {
            return Err(ProtoError::UnsupportedVersion {
                expected: PROTOCOL_VERSION,
                got: self.protocol_version,
            });
        }
        validate_cell_id(&self.cell_id)?;
        for endpoint in &self.endpoints {
            validate_endpoint_id(endpoint)?;
        }
        Ok(())
    }
}

/// Director → Cell heartbeat acknowledgement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HeartbeatResponse {
    /// Always `true` on success.
    pub ok: bool,
    /// Director's authoritative draining flag for the Cell.
    pub draining: bool,
    /// Director wall clock in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub server_time_unix_ms: u64,
    /// Authoritative absolute drain deadline in milliseconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub drain_deadline_ms: Option<u64>,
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
    /// Advertised total capacity.
    pub capacity: u32,
    /// Last reported active splice count.
    pub active_splices: u32,
    /// Cell epoch (increments on every registration/heartbeat cycle restart).
    #[ts(type = "number")]
    pub epoch: u64,
    /// Whether admin requested a drain.
    pub draining: bool,
    /// Whether the last heartbeat is within the configured timeout window.
    pub healthy: bool,
    /// Last heartbeat time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub last_heartbeat_unix_ms: u64,
    /// Endpoints registered on this Cell.
    pub endpoints: Vec<String>,
    /// Latest Cell incarnation reported via heartbeat.
    #[serde(default)]
    pub cell_incarnation: String,
    /// Latest readiness reported via heartbeat.
    #[serde(default = "default_true")]
    pub ready: bool,
    /// Persisted absolute drain deadline in milliseconds since the Unix epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub drain_deadline_ms: Option<u64>,
    /// Lease ids currently active on the Cell, as last reported by heartbeat.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_lease_ids: Vec<String>,
}

/// Endpoint → Cell route exposed by `/v1/admin/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RouteView {
    /// Endpoint identifier.
    pub endpoint_id: String,
    /// Current primary Cell.
    pub cell_id: String,
    /// Routing epoch; increments when the primary Cell changes.
    #[ts(type = "number")]
    pub epoch: u64,
}

/// Active lease summary exposed by `/v1/admin/status` for operator consoles.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LeaseView {
    /// Unique lease id (token `jti`).
    pub lease_id: String,
    /// Endpoint authorized by the lease.
    pub endpoint_id: String,
    /// Cell that must receive the splice.
    pub cell_id: String,
    /// Original client subject.
    pub subject: String,
    /// Routing epoch at issue time.
    #[ts(type = "number")]
    pub epoch: u64,
    /// Issue time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub issued_at_unix_ms: u64,
    /// Expiry time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
    /// Number of active splices currently holding this lease on its Cell, when reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub active_splices: Option<u32>,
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
    /// Active leases known to the Director.
    #[ts(type = "number")]
    pub active_leases: u64,
    /// Total revocations recorded.
    #[ts(type = "number")]
    pub revocations_total: u64,
    /// Active lease details for operator consoles.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub leases: Vec<LeaseView>,
}

/// Admin revoke request (`POST /v1/admin/revoke`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RevokeRequest {
    /// Revoke every lease and in-flight splice belonging to this endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    /// Revoke a single lease / in-flight splice.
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
        if self.endpoint_id.is_none() && self.lease_id.is_none() {
            return Err(ProtoError::InvalidRequest(
                "either endpoint_id or lease_id is required".into(),
            ));
        }
        if let Some(endpoint_id) = &self.endpoint_id {
            validate_endpoint_id(endpoint_id)?;
        }
        if let Some(lease_id) = &self.lease_id {
            validate_resource_id("lease_id", lease_id)?;
        }
        Ok(())
    }
}

/// Response body of `POST /v1/admin/revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RevokeResponse {
    /// Whether any lease was unambiguously affected or pushed.
    pub revoked: bool,
    /// Number of leases marked revoked in the store.
    #[ts(type = "number")]
    pub revoked_leases: u64,
    /// Number of Cells successfully notified.
    pub notified_cells: u32,
    /// Number of in-flight splices kicked by Cells.
    #[ts(type = "number")]
    pub kicked_splices: u64,
}

/// Admin drain request (`POST /v1/admin/cells/{id}/drain`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DrainRequest {
    /// Optional grace deadline in milliseconds after which remaining splices are closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number")]
    pub deadline_ms: Option<u64>,
}

/// Response body of `POST /v1/admin/cells/{id}/drain`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DrainResponse {
    /// Cell identifier.
    pub cell_id: String,
    /// Whether the Cell is now draining.
    pub draining: bool,
    /// Whether the Cell accepted the internal drain push.
    pub notified_cell: bool,
    /// Active splices on the Cell when drain was requested.
    #[serde(default)]
    pub active_splices: u32,
    /// Active leases known to the Director for this Cell.
    #[serde(default)]
    #[ts(type = "number")]
    pub active_leases: u64,
    /// Active leases without a matching in-flight splice on the Cell.
    #[serde(default)]
    #[ts(type = "number")]
    pub stale_leases: u64,
}

/// Director-internal lease verification request (`POST /v1/internal/leases/verify`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LeaseVerifyRequest {
    /// Lease id to verify.
    pub lease_id: String,
    /// Endpoint the splice claims to target.
    pub endpoint_id: String,
    /// Cell asking for verification.
    pub cell_id: String,
    /// Routing epoch carried by the lease token; must match the latest route epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub route_epoch: Option<u64>,
}

/// Director-internal lease verification response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct LeaseVerifyResponse {
    /// `true` only when the lease exists, is unrevoked, unexpired and matches.
    pub valid: bool,
    /// Machine readable rejection reason when `valid == false`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// Director → Cell revoke push (`POST /v1/internal/revoke`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CellRevokeRequest {
    /// Revoke/kick everything for this endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint_id: Option<String>,
    /// Revoke/kick the splice holding this lease.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_id: Option<String>,
    /// Human readable reason.
    pub reason: String,
}

impl CellRevokeRequest {
    /// Validates the push payload.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidRequest`] when neither target is set.
    pub fn validate(&self) -> Result<(), ProtoError> {
        if self.endpoint_id.is_none() && self.lease_id.is_none() {
            return Err(ProtoError::InvalidRequest(
                "either endpoint_id or lease_id is required".into(),
            ));
        }
        Ok(())
    }
}

/// Cell response to an internal revoke push.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CellRevokeResponse {
    /// Number of in-flight splices torn down by this Cell.
    #[ts(type = "number")]
    pub kicked_splices: u64,
}

/// Director → Cell drain push (`POST /v1/internal/drain`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CellDrainRequest {
    /// Optional deadline in milliseconds after which active splices are closed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number")]
    pub deadline_ms: Option<u64>,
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

/// Response body of `GET /healthz`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HealthResponse {
    /// Always `"ok"` when the process is serving.
    pub status: String,
    /// Serving role (`combined`, `director`, `cell`).
    pub role: String,
    /// Crate version.
    pub version: String,
}

/// JSON Web Key describing the Director's public ES256 signing key.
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
    /// Published public keys.
    pub keys: Vec<JwkView>,
}

/// Messages exchanged over the host → Cell Control WebSocket.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMessage {
    /// First message sent by a host after the WebSocket upgrade.
    Hello {
        /// Protocol version.
        protocol_version: u8,
        /// Endpoint the host is exposing on this Control connection.
        endpoint_id: String,
    },
    /// Cell acknowledgement of [`ControlMessage::Hello`].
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
    },
    /// Cell instructs the host to dial back and splice this lease.
    OpenSplice {
        /// Unique splice identifier generated by the Cell.
        splice_id: String,
        /// Endpoint being accessed.
        endpoint_id: String,
        /// Lease authorizing the splice.
        lease_id: String,
        /// Lease expiry in milliseconds since the Unix epoch.
        #[ts(type = "number")]
        expires_at_unix_ms: u64,
    },
    /// Cell informs the host that a lease / endpoint was revoked.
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

/// Validates a WebSocket-style URL (`ws://` or `wss://`) with a non-empty host.
///
/// # Errors
/// Returns [`ProtoError::InvalidRequest`] when the URL is not a usable WS URL.
pub fn validate_ws_url(url: &str) -> Result<(), ProtoError> {
    let rest = url
        .strip_prefix("ws://")
        .or_else(|| url.strip_prefix("wss://"))
        .ok_or_else(|| ProtoError::InvalidRequest(format!("invalid ws url: {url}")))?;
    if rest.is_empty() || rest.starts_with('/') {
        return Err(ProtoError::InvalidRequest(format!("invalid ws url: {url}")));
    }
    Ok(())
}

#[cfg(test)]
#[path = "test/protocol.rs"]
mod tests;
