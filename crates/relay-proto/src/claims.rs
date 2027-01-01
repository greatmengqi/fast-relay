//! JWT capability claims shared by the Director, Cells and SDK.
//!
//! All tokens are ES256-signed by the Director (or by an operator holding the same
//! signing key) and carry a short expiry. Each token is scoped to exactly one
//! capability; a token issued for one scope or one endpoint is never valid for
//! another (unidirectional permission model).

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Issuer claim value embedded in every token minted by fast-relay.
pub const TOKEN_ISSUER: &str = "fast-relay";

/// The capability granted by a token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TokenScope {
    /// Dialer/access side: may ask the Director to resolve an endpoint and obtain a lease.
    ClientConnect,
    /// Host/controlled side: may register a Control connection for exactly one endpoint.
    HostControl,
    /// Short-lived lease issued by `/v1/resolve`; only valid for a single Cell splice.
    LeaseSplice,
    /// Operator capability for admin endpoints (status, drain, revoke).
    Admin,
}

impl TokenScope {
    /// Stable textual representation used in errors and logs.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClientConnect => "client_connect",
            Self::HostControl => "host_control",
            Self::LeaseSplice => "lease_splice",
            Self::Admin => "admin",
        }
    }
}

/// Claims embedded in every fast-relay capability token.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct CapabilityClaims {
    /// Token issuer (always [`TOKEN_ISSUER`]).
    pub iss: String,
    /// Subject: client id, host id, original subject for leases, or operator id.
    pub sub: String,
    /// Issued-at timestamp (seconds since Unix epoch).
    #[ts(type = "number")]
    pub iat: u64,
    /// Expiry timestamp (seconds since Unix epoch).
    #[ts(type = "number")]
    pub exp: u64,
    /// Unique token / lease identifier.
    pub jti: String,
    /// Capability granted by this token.
    pub scope: TokenScope,
    /// Endpoint this token is bound to (required for client, host and lease scopes).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub endpoint: Option<String>,
    /// Cell this token is bound to (set on lease tokens).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cell_id: Option<String>,
    /// Routing epoch this lease was issued under (set on lease tokens).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub route_epoch: Option<u64>,
}

impl CapabilityClaims {
    /// Returns `true` when the token is expired at `now_unix_ms`.
    #[must_use]
    pub const fn is_expired_at(&self, now_unix_ms: u64) -> bool {
        now_unix_ms / 1_000 >= self.exp
    }
}
