//! JWT capability claims shared by the Director, Cells and SDK.
//!
//! Every token is ES256-signed and scoped to exactly one capability. The scope is
//! a sum type: what a credential is bound to (endpoint, Cell, route epoch, lease)
//! travels inside its variant, so a Cell-bound ticket can never be mistaken for a
//! long-lived host credential by checking an optional field.

use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Issuer claim value embedded in every token minted by fast-relay.
pub const TOKEN_ISSUER: &str = "fast-relay";
/// Upper bound on the decoded claims of one token.
const MAX_CLAIMS_BYTES: usize = 4 * 1024;

/// The capability granted by a token, with everything it is bound to.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TokenScope {
    /// Dialer side: may ask the Director to resolve one endpoint into a lease.
    ClientConnect {
        /// Endpoint the dialer may reach.
        endpoint: String,
    },
    /// Long-lived, `jti`-revocable host credential. The only scope accepted by
    /// `POST /v1/assign`.
    HostBase {
        /// Endpoint the host may expose.
        endpoint: String,
    },
    /// Short-lived Cell-bound control ticket issued by `POST /v1/assign`.
    HostAssigned {
        /// Endpoint the host exposes.
        endpoint: String,
        /// The only Cell that accepts this ticket.
        cell_id: String,
        /// Route epoch the ticket was issued for.
        #[ts(type = "number")]
        route_epoch: u64,
    },
    /// Short-lived lease issued by `POST /v1/resolve` for one Cell splice.
    DialerLease {
        /// Lease identifier recorded by the Director.
        lease_id: String,
        /// Endpoint the lease authorizes.
        endpoint: String,
        /// The only Cell that accepts this lease.
        cell_id: String,
        /// Route epoch at issue time.
        #[ts(type = "number")]
        route_epoch: u64,
    },
    /// Operator capability for admin endpoints.
    Admin,
}

/// Data-free discriminant of [`TokenScope`], used in errors, logs and CLI flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScopeKind {
    /// See [`TokenScope::ClientConnect`].
    ClientConnect,
    /// See [`TokenScope::HostBase`].
    HostBase,
    /// See [`TokenScope::HostAssigned`].
    HostAssigned,
    /// See [`TokenScope::DialerLease`].
    DialerLease,
    /// See [`TokenScope::Admin`].
    Admin,
}

impl ScopeKind {
    /// Stable textual representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::ClientConnect => "client_connect",
            Self::HostBase => "host_base",
            Self::HostAssigned => "host_assigned",
            Self::DialerLease => "dialer_lease",
            Self::Admin => "admin",
        }
    }
}

impl std::fmt::Display for ScopeKind {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl TokenScope {
    /// Discriminant of this scope.
    #[must_use]
    pub const fn kind(&self) -> ScopeKind {
        match self {
            Self::ClientConnect { .. } => ScopeKind::ClientConnect,
            Self::HostBase { .. } => ScopeKind::HostBase,
            Self::HostAssigned { .. } => ScopeKind::HostAssigned,
            Self::DialerLease { .. } => ScopeKind::DialerLease,
            Self::Admin => ScopeKind::Admin,
        }
    }

    /// Endpoint this scope is bound to (`None` only for [`TokenScope::Admin`]).
    #[must_use]
    pub fn endpoint(&self) -> Option<&str> {
        match self {
            Self::ClientConnect { endpoint }
            | Self::HostBase { endpoint }
            | Self::HostAssigned { endpoint, .. }
            | Self::DialerLease { endpoint, .. } => Some(endpoint),
            Self::Admin => None,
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
    /// Unique token identifier (revocation handle for host-base tokens).
    pub jti: String,
    /// Capability granted by this token.
    pub scope: TokenScope,
}

impl CapabilityClaims {
    /// Returns `true` when the token is expired at `now_unix_ms`.
    #[must_use]
    pub const fn is_expired_at(&self, now_unix_ms: u64) -> bool {
        now_unix_ms / 1_000 >= self.exp
    }

    /// Expiry in milliseconds since the Unix epoch.
    #[must_use]
    pub const fn expires_at_unix_ms(&self) -> u64 {
        self.exp.saturating_mul(1_000)
    }

    /// Reads the claims of a token **without checking its signature**.
    ///
    /// For the holder of a token only: it learns what its own credential says
    /// (subject, scope, expiry). It proves nothing about the token and must
    /// never be used to authorize anything.
    #[must_use]
    pub fn peek_unverified(token: &str) -> Option<Self> {
        let mut parts = token.split('.');
        let (_header, payload, _signature) = (parts.next()?, parts.next()?, parts.next()?);
        if parts.next().is_some() {
            return None;
        }
        let payload = crate::decode_base64url_bounded(Some(payload), MAX_CLAIMS_BYTES)?;
        serde_json::from_slice(&payload).ok()
    }
}

#[cfg(test)]
#[path = "test/claims.rs"]
mod tests;
