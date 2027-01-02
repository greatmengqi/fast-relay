//! Transcript a host signs (by completing a Noise `NK` exchange) to prove it
//! holds the static key it announced on a Control connection.
//!
//! The Cell is the Noise initiator and the host the responder, with this
//! transcript as the prologue. The exchange only completes when the host owns
//! the private half of `host_public_key` *and* both sides agree on every field
//! below, so a proof cannot be replayed to another Cell, endpoint, subject,
//! route epoch or challenge.

/// Noise pattern used for the Control-plane key-possession proof.
pub const HOST_PROOF_NOISE_PATTERN: &str = "Noise_NK_25519_ChaChaPoly_SHA256";
/// Domain separator that opens every transcript.
pub const HOST_PROOF_DOMAIN: &str = "fast-relay-host-proof/v1";
/// Length of the random challenge nonce.
pub const HOST_PROOF_NONCE_BYTES: usize = 24;

/// Every value bound into a host key-possession proof.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostProofTranscript<'a> {
    /// WebSocket origin of the Cell as the host dialled it.
    pub cell_origin: &'a str,
    /// Identifier of the challenging Cell.
    pub cell_id: &'a str,
    /// Random nonce chosen by the Cell.
    pub challenge_nonce: [u8; HOST_PROOF_NONCE_BYTES],
    /// Identifier of this challenge.
    pub challenge_id: &'a str,
    /// Challenge issue time (ms since the Unix epoch).
    pub issued_at_unix_ms: u64,
    /// Challenge expiry (ms since the Unix epoch).
    pub expires_at_unix_ms: u64,
    /// Subject of the credential that opened the Control connection.
    pub subject: &'a str,
    /// Endpoint the host is registering.
    pub endpoint_id: &'a str,
    /// Static X25519 public key the host claims.
    pub host_public_key: [u8; 32],
    /// Route epoch of an assigned host; `None` for a directly attached one.
    pub route_epoch: Option<u64>,
    /// Generation of the seat this connection replaces, when the host has one.
    pub previous_generation: Option<u64>,
}

impl HostProofTranscript<'_> {
    /// Serializes the transcript as a sequence of length-prefixed named fields.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(512);
        field(&mut out, "protocol", HOST_PROOF_DOMAIN.as_bytes());
        field(&mut out, "version", &[1]);
        field(&mut out, "cellOrigin", self.cell_origin.as_bytes());
        field(&mut out, "cellId", self.cell_id.as_bytes());
        field(&mut out, "challengeNonce", &self.challenge_nonce);
        field(&mut out, "challengeId", self.challenge_id.as_bytes());
        field(&mut out, "issuedAt", &self.issued_at_unix_ms.to_be_bytes());
        field(
            &mut out,
            "expiresAt",
            &self.expires_at_unix_ms.to_be_bytes(),
        );
        field(&mut out, "subject", self.subject.as_bytes());
        field(&mut out, "endpointId", self.endpoint_id.as_bytes());
        field(&mut out, "hostPublicKey", &self.host_public_key);
        optional_u64(&mut out, "routeEpoch", self.route_epoch);
        optional_u64(&mut out, "previousGeneration", self.previous_generation);
        out
    }
}

fn optional_u64(out: &mut Vec<u8>, name: &str, value: Option<u64>) {
    match value {
        Some(value) => field(out, name, &value.to_be_bytes()),
        None => field(out, name, &[]),
    }
}

fn field(out: &mut Vec<u8>, name: &str, value: &[u8]) {
    for part in [name.as_bytes(), value] {
        // Names are literals and values are bounded protocol fields, far below u32::MAX.
        let len = u32::try_from(part.len()).unwrap_or(u32::MAX);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(part);
    }
}

#[cfg(test)]
#[path = "test/host_proof.rs"]
mod tests;
