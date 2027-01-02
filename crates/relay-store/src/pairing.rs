//! Pairing invites, endpoint host pins and paired devices with rolling resume keys.
//!
//! Plaintext invite codes and resume secrets enter the store only to be hashed
//! with SHA-256; every condition that decides a pairing or refresh rule sits in
//! the statement that writes, as modelled by
//! `spec/tla/DevicePairingAndRollingResume.tla`.

use relay_proto::DeviceRole;
use sha2::{Digest as _, Sha256};

/// Lowercase hex SHA-256 of a plaintext invite code or resume secret.
#[must_use]
pub fn hash_secret(secret: &str) -> String {
    let digest = Sha256::digest(secret.as_bytes());
    relay_proto::hex::encode(&digest)
}

/// Refusal reasons specific to device pairing and resume credentials.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PairingError {
    /// The invite code is unknown, expired or already redeemed.
    #[error("pairing invite is unavailable")]
    InviteUnavailable,
    /// The endpoint is already pinned to a different host public key.
    #[error("endpoint is pinned to a different host public key")]
    HostPubkeyConflict,
    /// The client invite's pin does not match the endpoint's current host pin.
    #[error("host public key does not match the endpoint pin")]
    HostPubkeyMismatch,
    /// The request is malformed for the invite's role.
    #[error("invalid pairing request: {0}")]
    InvalidRequest(String),
    /// The device is unknown, revoked, or presented a retired or expired key.
    #[error("device credential is not accepted")]
    Unauthorized,
}

/// An invite to create. `code` is hashed before it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingInviteInput {
    /// Stable invite identifier.
    pub invite_id: String,
    /// One-time plaintext code.
    pub code: String,
    /// Role the invite pairs.
    pub role: DeviceRole,
    /// Endpoint the paired device belongs to.
    pub endpoint_id: String,
    /// Host public key fixed at creation, for Client invites.
    pub pinned_pubkey: Option<String>,
    /// Optional label applied to the paired device.
    pub label: Option<String>,
    /// Creation time in milliseconds since the Unix epoch.
    pub now_ms: u64,
    /// Lifetime of the invite.
    pub ttl_ms: u64,
}

/// A stored pairing invite. The plaintext code is never stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairingInviteRecord {
    /// SHA-256 hex of the one-time code.
    pub code_hash: String,
    /// Stable invite identifier.
    pub invite_id: String,
    /// Role the invite pairs.
    pub role: DeviceRole,
    /// Endpoint the paired device belongs to.
    pub endpoint_id: String,
    /// Host public key fixed at creation, for Client invites.
    pub pinned_pubkey: Option<String>,
    /// Optional label applied to the paired device.
    pub label: Option<String>,
    /// Creation time in milliseconds since the Unix epoch.
    pub created_at_ms: u64,
    /// Expiry time in milliseconds since the Unix epoch.
    pub expires_at_ms: u64,
    /// Redemption time in milliseconds since the Unix epoch, when used.
    pub used_at_ms: Option<u64>,
}

/// Redeem request as the store applies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RedeemInput {
    /// One-time plaintext invite code.
    pub code: String,
    /// Device identifier to create.
    pub device_id: String,
    /// Host public key supplied by a Host; a Client may repeat the pinned key.
    pub host_pubkey: Option<String>,
    /// Initial rolling resume secret.
    pub resume_secret: String,
    /// Redemption time in milliseconds since the Unix epoch.
    pub now_ms: u64,
    /// Lifetime of the initial resume credential.
    pub resume_ttl_ms: u64,
}

/// Refresh request as the store applies it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshInput {
    /// Device asking for a fresh token.
    pub device_id: String,
    /// Secret presented by the device.
    pub presented_secret: String,
    /// Fresh secret to install when rotation or recovery happens.
    pub candidate_secret: String,
    /// Refresh time in milliseconds since the Unix epoch.
    pub now_ms: u64,
    /// Minimum time between scheduled rotations.
    pub rotation_interval_ms: u64,
    /// Lifetime of the key moved into the grace slot.
    pub grace_window_ms: u64,
    /// Lifetime of a newly installed current key.
    pub resume_ttl_ms: u64,
}

/// A paired device with hashed rolling keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PairedDeviceRecord {
    /// Device identifier.
    pub device_id: String,
    /// Device role.
    pub role: DeviceRole,
    /// Endpoint the device belongs to.
    pub endpoint_id: String,
    /// Operator-supplied label.
    pub label: Option<String>,
    /// Host public key pinned for the endpoint.
    pub pinned_host_pubkey: Option<String>,
    /// Version of the current rolling resume key.
    pub current_ver: u64,
    /// SHA-256 hex of the current rolling resume key.
    pub current_key_hash: String,
    /// Expiry of the current rolling resume key.
    pub current_exp_ms: u64,
    /// Version of the grace rolling resume key (`0` when none).
    pub grace_ver: u64,
    /// SHA-256 hex of the grace rolling resume key.
    pub grace_key_hash: Option<String>,
    /// Expiry of the grace rolling resume key (`0` when none).
    pub grace_exp_ms: u64,
    /// Time of the last rotation.
    pub last_rotated_at_ms: u64,
    /// Pairing time.
    pub created_at_ms: u64,
    /// Last successful refresh, redemption or rotation.
    pub last_seen_at_ms: u64,
    /// Revocation time, when revoked.
    pub revoked_at_ms: Option<u64>,
}

/// What one refresh did to the device row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshKind {
    /// The current key stayed in place; only a JWT is minted.
    TokenOnly,
    /// A scheduled rotation moved the current key to grace and installed a new current key.
    Rotated,
    /// The grace key was accepted and a new current key was installed.
    Recovered,
}

/// Result of one refresh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefreshOutcome {
    /// Device row after the refresh.
    pub device: PairedDeviceRecord,
    /// Which rule applied.
    pub kind: RefreshKind,
    /// Version of the replacement resume secret, present when `kind` is not `TokenOnly`.
    pub resume_ver: Option<u64>,
}
