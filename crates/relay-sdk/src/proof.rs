//! Host side of the Control-plane key-possession proof.
//!
//! The Cell opens a Noise `NK` exchange against the key the host announced.
//! The host answers only a challenge that names the origin it dialled, arrives
//! inside its validity window, and matches everything the host itself knows
//! about the connection, because all of that is the Noise prologue.

use relay_proto::host_proof::{HOST_PROOF_NONCE_BYTES, HostProofTranscript};
use relay_proto::{HOST_PROOF_NOISE_PATTERN, hex};

use crate::e2ee::HostIdentity;

/// Clock difference tolerated between host and Cell.
const MAX_CLOCK_SKEW_MS: u64 = 30_000;
const MAX_PROOF_MESSAGE_BYTES: usize = 128;

/// Why a host will not answer a challenge. The text is sent as the close
/// reason, and the Cell counts it from a fixed set.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChallengeRefusal {
    OriginMismatch,
    ClockSkew,
    Malformed,
}

impl ChallengeRefusal {
    pub(crate) const fn reason(self) -> &'static str {
        match self {
            Self::OriginMismatch => "invalid host challenge: origin_mismatch",
            Self::ClockSkew => "invalid host challenge: clock_skew",
            Self::Malformed => "invalid host challenge: malformed",
        }
    }
}

/// A challenge as received, next to what the host knows on its own.
pub(crate) struct Challenge<'a> {
    pub dialled_origin: &'a str,
    pub claimed_origin: &'a str,
    pub cell_id: &'a str,
    pub challenge_id: &'a str,
    pub nonce_hex: &'a str,
    pub issued_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    pub message_hex: &'a str,
    pub subject: &'a str,
    pub endpoint_id: &'a str,
    pub route_epoch: Option<u64>,
    pub previous_generation: Option<u64>,
}

/// Produces the answer (hex Noise message 2) to a challenge.
pub(crate) fn answer(
    identity: &HostIdentity,
    challenge: &Challenge<'_>,
    now_unix_ms: u64,
) -> Result<String, ChallengeRefusal> {
    if challenge.claimed_origin.trim_end_matches('/')
        != challenge.dialled_origin.trim_end_matches('/')
    {
        return Err(ChallengeRefusal::OriginMismatch);
    }
    if challenge.expires_at_unix_ms < challenge.issued_at_unix_ms {
        return Err(ChallengeRefusal::Malformed);
    }
    let not_yet_valid = challenge.issued_at_unix_ms > now_unix_ms.saturating_add(MAX_CLOCK_SKEW_MS);
    let expired = challenge
        .expires_at_unix_ms
        .saturating_add(MAX_CLOCK_SKEW_MS)
        < now_unix_ms;
    if not_yet_valid || expired {
        return Err(ChallengeRefusal::ClockSkew);
    }
    let nonce: [u8; HOST_PROOF_NONCE_BYTES] =
        hex::decode_array(challenge.nonce_hex).map_err(|_| ChallengeRefusal::Malformed)?;
    let message = hex::decode(challenge.message_hex).map_err(|_| ChallengeRefusal::Malformed)?;
    // The origin the host itself dialled goes into the transcript, so a relay
    // forwarding another Cell's challenge cannot obtain a usable answer.
    let transcript = HostProofTranscript {
        cell_origin: challenge.dialled_origin.trim_end_matches('/'),
        cell_id: challenge.cell_id,
        challenge_nonce: nonce,
        challenge_id: challenge.challenge_id,
        issued_at_unix_ms: challenge.issued_at_unix_ms,
        expires_at_unix_ms: challenge.expires_at_unix_ms,
        subject: challenge.subject,
        endpoint_id: challenge.endpoint_id,
        host_public_key: identity.public_key_bytes(),
        route_epoch: challenge.route_epoch,
        previous_generation: challenge.previous_generation,
    }
    .encode();
    let mut state = snow::Builder::new(
        HOST_PROOF_NOISE_PATTERN
            .parse()
            .map_err(|_| ChallengeRefusal::Malformed)?,
    )
    .local_private_key(identity.secret_bytes())
    .map_err(|_| ChallengeRefusal::Malformed)?
    .prologue(&transcript)
    .map_err(|_| ChallengeRefusal::Malformed)?
    .build_responder()
    .map_err(|_| ChallengeRefusal::Malformed)?;
    let mut buffer = [0_u8; MAX_PROOF_MESSAGE_BYTES];
    state
        .read_message(&message, &mut buffer)
        .map_err(|_| ChallengeRefusal::Malformed)?;
    let written = state
        .write_message(&[], &mut buffer)
        .map_err(|_| ChallengeRefusal::Malformed)?;
    buffer
        .get(..written)
        .map(hex::encode)
        .ok_or(ChallengeRefusal::Malformed)
}

#[cfg(test)]
#[path = "test/proof.rs"]
mod tests;
