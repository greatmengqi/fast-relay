//! Wire types for one-time pairing invites, rolling resume credentials and
//! paired-device administration.

use crate::{ProtoError, hex, validate_endpoint_id, validate_resource_id};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Maximum accepted length of an invite code or rolling resume secret.
pub const MAX_PAIR_SECRET_LEN: usize = 512;
/// Maximum accepted length of an operator-supplied device label.
pub const MAX_PAIR_LABEL_LEN: usize = 128;

/// Role a paired device plays for its endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviceRole {
    /// Exposes the endpoint to Cells.
    Host,
    /// Dials the endpoint through the Director.
    Client,
}

impl DeviceRole {
    /// Stable textual representation, also used as the storage encoding.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Host => "host",
            Self::Client => "client",
        }
    }

    /// Parses the storage encoding.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "host" => Some(Self::Host),
            "client" => Some(Self::Client),
            _ => None,
        }
    }
}

/// Validates a 32-byte Ed25519 public key in hex and returns its lowercase form.
///
/// # Errors
/// Returns [`ProtoError::InvalidHex`] when the value is not 64 hex digits.
pub fn normalize_host_pubkey(value: &str) -> Result<String, ProtoError> {
    let bytes = hex::decode_array::<32>(value)?;
    Ok(hex::encode(&bytes))
}

fn validate_secret(kind: &str, value: &str) -> Result<(), ProtoError> {
    if value.is_empty() || value.len() > MAX_PAIR_SECRET_LEN {
        return Err(ProtoError::InvalidRequest(format!(
            "{kind} length must be between 1 and {MAX_PAIR_SECRET_LEN}"
        )));
    }
    if value
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(ProtoError::InvalidRequest(format!(
            "{kind} must not contain whitespace or control characters"
        )));
    }
    Ok(())
}

fn validate_label(label: &Option<String>) -> Result<(), ProtoError> {
    let Some(label) = label else {
        return Ok(());
    };
    if label.is_empty() || label.len() > MAX_PAIR_LABEL_LEN {
        return Err(ProtoError::InvalidRequest(format!(
            "label length must be between 1 and {MAX_PAIR_LABEL_LEN}"
        )));
    }
    if label.chars().any(char::is_control) {
        return Err(ProtoError::InvalidRequest(
            "label must not contain control characters".into(),
        ));
    }
    Ok(())
}

fn validate_optional_pubkey(pubkey: &Option<String>) -> Result<(), ProtoError> {
    if let Some(pubkey) = pubkey {
        normalize_host_pubkey(pubkey)?;
    }
    Ok(())
}

/// Request body of `POST /v1/pair/redeem`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct PairRedeemRequest {
    /// One-time invite code shown when the invite was created.
    pub code: String,
    /// Host public key supplied by a Host redeeming its own invite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub host_pubkey: Option<String>,
}

impl PairRedeemRequest {
    /// Validates the invite code and optional host public key.
    ///
    /// # Errors
    /// Returns a [`ProtoError`] describing the first invalid field.
    pub fn validate(&self) -> Result<(), ProtoError> {
        validate_secret("code", &self.code)?;
        validate_optional_pubkey(&self.host_pubkey)
    }
}

/// Response body of `POST /v1/pair/redeem`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairRedeemResponse {
    /// Identifier of the newly paired device.
    pub device_id: String,
    /// Role the device was paired for.
    pub role: DeviceRole,
    /// Endpoint the device is paired to.
    pub endpoint_id: String,
    /// Host public key pinned for the endpoint, when one is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_host_pubkey: Option<String>,
    /// Operator-supplied device label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Short-lived capability JWT for the device's role.
    pub token: String,
    /// Token expiry in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
    /// Initial rolling resume secret.
    pub resume: String,
    /// Version of the initial rolling resume secret.
    #[ts(type = "number")]
    pub resume_ver: u64,
}

/// Request body of `POST /v1/pair/refresh`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct PairRefreshRequest {
    /// Device whose short-lived token should be renewed.
    pub device_id: String,
    /// Current or grace rolling resume secret held by the device.
    pub resume: String,
}

impl PairRefreshRequest {
    /// Validates the device id and resume secret.
    ///
    /// # Errors
    /// Returns a [`ProtoError`] describing the first invalid field.
    pub fn validate(&self) -> Result<(), ProtoError> {
        validate_resource_id("device_id", &self.device_id)?;
        validate_secret("resume", &self.resume)
    }
}

/// Response body of `POST /v1/pair/refresh`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairRefreshResponse {
    /// Fresh short-lived capability JWT.
    pub token: String,
    /// Token expiry in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
    /// Replacement rolling resume secret, present only when the Director rotated or recovered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<String>,
    /// Version of the replacement rolling resume secret.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub resume_ver: Option<u64>,
}

/// Request body of `POST /v1/admin/pair/invites`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct AdminCreatePairInviteRequest {
    /// Role the invite pairs.
    pub role: DeviceRole,
    /// Endpoint the paired device belongs to.
    pub endpoint_id: String,
    /// Host public key to pin for a Client invite. Absent: use the endpoint's
    /// current host pin. Must be absent for a Host invite.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_host_pubkey: Option<String>,
    /// Optional operator-supplied label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Optional invite lifetime in seconds. Absent: the Director's configured default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub ttl_secs: Option<u64>,
}

/// Bounds of an operator-supplied pairing invite lifetime.
pub const MIN_PAIR_INVITE_TTL_SECS: u64 = 1;
/// Upper bound of an operator-supplied pairing invite lifetime (24 hours).
pub const MAX_PAIR_INVITE_TTL_SECS: u64 = 86_400;

impl AdminCreatePairInviteRequest {
    /// Validates identifiers, role-specific pin rules, the label and the TTL.
    ///
    /// # Errors
    /// Returns a [`ProtoError`] describing the first invalid field.
    pub fn validate(&self) -> Result<(), ProtoError> {
        validate_endpoint_id(&self.endpoint_id)?;
        validate_optional_pubkey(&self.pinned_host_pubkey)?;
        validate_label(&self.label)?;
        if let Some(ttl_secs) = self.ttl_secs
            && !(MIN_PAIR_INVITE_TTL_SECS..=MAX_PAIR_INVITE_TTL_SECS).contains(&ttl_secs)
        {
            return Err(ProtoError::InvalidRequest(format!(
                "ttl_secs must be between {MIN_PAIR_INVITE_TTL_SECS} and {MAX_PAIR_INVITE_TTL_SECS}"
            )));
        }
        if self.role == DeviceRole::Host && self.pinned_host_pubkey.is_some() {
            return Err(ProtoError::InvalidRequest(
                "a host invite pins the key supplied at redemption".into(),
            ));
        }
        Ok(())
    }
}

/// Request body of `POST /v1/pair/invites`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(deny_unknown_fields)]
pub struct HostCreatePairInviteRequest {
    /// Endpoint the host is authenticated for and the invite targets.
    pub endpoint_id: String,
    /// Optional label for the paired client.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

impl HostCreatePairInviteRequest {
    /// Validates the endpoint id and label.
    ///
    /// # Errors
    /// Returns a [`ProtoError`] describing the first invalid field.
    pub fn validate(&self) -> Result<(), ProtoError> {
        validate_endpoint_id(&self.endpoint_id)?;
        validate_label(&self.label)
    }
}

/// Successful creation of a pairing invite, including the one-time plaintext code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairInviteCreatedResponse {
    /// Stable invite identifier for listing.
    pub invite_id: String,
    /// One-time invite code. Never shown again.
    pub code: String,
    /// Role the invite pairs.
    pub role: DeviceRole,
    /// Endpoint the invite targets.
    pub endpoint_id: String,
    /// Host public key pinned by the invite, when fixed at creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_host_pubkey: Option<String>,
    /// Optional label applied to the paired device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Creation time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub created_at_unix_ms: u64,
    /// Expiry time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
}

/// Lifecycle state of a pairing invite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum PairInviteState {
    /// Unused and not yet expired.
    Pending,
    /// Already redeemed.
    Used,
    /// Unused but past its expiry.
    Expired,
}

/// A pairing invite without its plaintext code or hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairInviteView {
    /// Stable invite identifier.
    pub invite_id: String,
    /// Role the invite pairs.
    pub role: DeviceRole,
    /// Endpoint the invite targets.
    pub endpoint_id: String,
    /// Host public key pinned by the invite, when fixed at creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_host_pubkey: Option<String>,
    /// Optional device label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Creation time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub created_at_unix_ms: u64,
    /// Expiry time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub expires_at_unix_ms: u64,
    /// Redemption time in milliseconds since the Unix epoch, when used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub used_at_unix_ms: Option<u64>,
    /// Current lifecycle state.
    pub state: PairInviteState,
}

/// Response body of `GET /v1/admin/pair/invites`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PairInviteListResponse {
    /// Known invites, newest first.
    pub invites: Vec<PairInviteView>,
}

/// A paired device without key material.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceView {
    /// Device identifier.
    pub device_id: String,
    /// Device role.
    pub role: DeviceRole,
    /// Endpoint the device is paired to.
    pub endpoint_id: String,
    /// Operator-supplied label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Host public key pinned for the endpoint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_host_pubkey: Option<String>,
    /// Version of the current rolling resume key.
    #[ts(type = "number")]
    pub current_ver: u64,
    /// Expiry of the current rolling resume key in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub current_exp_unix_ms: u64,
    /// Version of the grace rolling resume key, `0` when none is held.
    #[ts(type = "number")]
    pub grace_ver: u64,
    /// Expiry of the grace rolling resume key, when one is held.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub grace_exp_unix_ms: Option<u64>,
    /// Time of the last rotation in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub last_rotated_at_unix_ms: u64,
    /// Pairing time in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub created_at_unix_ms: u64,
    /// Last successful refresh or rotation in milliseconds since the Unix epoch.
    #[ts(type = "number")]
    pub last_seen_at_unix_ms: u64,
    /// Revocation time in milliseconds since the Unix epoch, when revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(type = "number | null")]
    pub revoked_at_unix_ms: Option<u64>,
}

/// Response body of `GET /v1/admin/devices`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceListResponse {
    /// Known paired devices, newest first.
    pub devices: Vec<DeviceView>,
}

/// Response body of `POST /v1/admin/devices/{device_id}/revoke`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceRevokeResponse {
    /// Device the request targeted.
    pub device_id: String,
    /// `false` when the device had already been revoked.
    pub revoked: bool,
}

#[cfg(test)]
#[path = "test/pairing.rs"]
mod tests;
