//! Wire protocol, capability claims, handshake frames and shared constants for fast-relay.
//!
//! This crate is intentionally dependency-light: it only defines data types and
//! validation helpers so that the control plane (`relay-core`), the data plane SDK
//! (`relay-sdk`) and the CLI (`relay-cli`) share a single source of truth for
//! everything that crosses the wire.

pub mod claims;
pub mod e2ee;
pub mod hex;
pub mod ids;
pub mod mux;
pub mod protocol;
pub mod ts_export;

pub use claims::{CapabilityClaims, TOKEN_ISSUER, TokenScope};
pub use e2ee::{
    E2EE_VERSION, HandshakeFrame, HandshakeMode, NOISE_CIPHERSUITE, handshake_payload,
    handshake_prologue,
};
pub use ids::{validate_cell_id, validate_endpoint_id, validate_resource_id};
pub use mux::{MuxFrame, ResetCode};
pub use protocol::{
    AdminStatusResponse, AssignRequest, AssignResponse, CellDrainRequest, CellDrainResponse,
    CellRevokeRequest, CellRevokeResponse, CellView, ControlMessage, DrainRequest, DrainResponse,
    ErrorResponse, HealthResponse, HeartbeatRequest, HeartbeatResponse, JwkView, JwksView,
    LeaseGrant, LeaseVerifyRequest, LeaseVerifyResponse, LeaseView, PROTOCOL_VERSION,
    ResolveRequest, ResolveResponse, RevokeRequest, RevokeResponse, RouteView, close_codes,
};
pub use ts_export::{GENERATED_HEADER, TsExportError, export_typescript};

use std::time::{SystemTime, UNIX_EPOCH};

/// Errors produced while encoding, decoding or validating protocol payloads.
#[derive(Debug, thiserror::Error)]
pub enum ProtoError {
    /// JSON (de)serialization failed.
    #[error("serialization error: {0}")]
    Serialization(#[from] serde_json::Error),
    /// An identifier failed validation.
    #[error("invalid {kind} {value:?}: {reason}")]
    InvalidIdentifier {
        /// Kind of identifier (`endpoint_id`, `cell_id`, ...).
        kind: String,
        /// Offending value.
        value: String,
        /// Why the value was rejected.
        reason: String,
    },
    /// A handshake or data frame was malformed.
    #[error("invalid frame: {0}")]
    InvalidFrame(String),
    /// Hex decoding failed.
    #[error("invalid hex: {0}")]
    InvalidHex(String),
    /// A request payload was semantically invalid.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// A protocol version was not supported.
    #[error("unsupported protocol version: expected {expected}, got {got}")]
    UnsupportedVersion {
        /// Supported version.
        expected: u8,
        /// Received version.
        got: u8,
    },
}

/// Returns the current wall clock time in milliseconds since the Unix epoch.
///
/// A clock before the Unix epoch is clamped to `0` instead of panicking.
#[must_use]
pub fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}
