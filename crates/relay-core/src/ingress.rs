//! Signed front-door header.
//!
//! A stateless ingress that terminates TLS in front of fast-relay re-originates
//! each request and adds
//!
//! ```text
//! x-fast-relay-ingress: v1 <name> <origin> <client-ip> <unix-seconds> <hmac-sha256 base64url>
//! ```
//!
//! The MAC covers everything before it, under a secret shared with the relay.
//! The relay trusts the fields only when the MAC verifies inside the skew
//! window; otherwise it behaves exactly as if the header were absent.

use std::net::IpAddr;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use ring::hmac;

/// Largest accepted difference between the ingress clock and ours.
pub const MAX_SKEW_SECS: u64 = 120;
/// Secrets shorter than this are a misconfiguration, not a key.
pub const SECRET_MIN_LENGTH: usize = 32;

/// What a verified ingress header asserts.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IngressClaim {
    /// Label of the ingress (`[a-z0-9-]{1,32}`).
    pub name: String,
    /// Origin the client dialled.
    pub origin: String,
    /// Client address as the ingress saw it.
    pub client_ip: IpAddr,
}

fn valid_name(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn valid_origin(origin: &str) -> bool {
    ["https://", "http://"].iter().any(|scheme| {
        origin
            .strip_prefix(scheme)
            .is_some_and(|host| !host.is_empty() && !host.contains(['/', '?', '#', '@', ' ']))
    })
}

/// Signs a claim as of `now_unix_ms`.
#[must_use]
pub fn sign_ingress_header(secret: &str, claim: &IngressClaim, now_unix_ms: u64) -> String {
    let signed = format!(
        "v1 {} {} {} {}",
        claim.name,
        claim.origin,
        claim.client_ip,
        now_unix_ms / 1_000
    );
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    let mac = hmac::sign(&key, signed.as_bytes());
    format!("{signed} {}", URL_SAFE_NO_PAD.encode(mac.as_ref()))
}

/// Verifies a header against every accepted secret (current first, then any being rotated out).
#[must_use]
pub fn verify_ingress_header(
    value: Option<&str>,
    secrets: &[String],
    now_unix_ms: u64,
) -> Option<IngressClaim> {
    let value = value?;
    let parts: Vec<&str> = value.split(' ').collect();
    let &[version, name, origin, client_ip, seconds, mac] = parts.as_slice() else {
        return None;
    };
    if version != "v1" || !valid_name(name) || !valid_origin(origin) {
        return None;
    }
    let client_ip: IpAddr = client_ip.parse().ok()?;
    if seconds.is_empty() || seconds.len() > 12 || !seconds.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let signed_at: u64 = seconds.parse().ok()?;
    if signed_at.abs_diff(now_unix_ms / 1_000) > MAX_SKEW_SECS {
        return None;
    }
    let mac = relay_proto::decode_base64url_bounded(Some(mac), 32).filter(|mac| mac.len() == 32)?;
    let signed = value.rsplit_once(' ')?.0;
    secrets
        .iter()
        .any(|secret| {
            let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
            hmac::verify(&key, signed.as_bytes(), &mac).is_ok()
        })
        .then(|| IngressClaim {
            name: name.to_owned(),
            origin: origin.to_owned(),
            client_ip,
        })
}

#[cfg(test)]
#[path = "test/ingress.rs"]
mod tests;
