//! Cell side of the host key-possession proof.
//!
//! The Cell starts a Noise `NK` exchange against the static key a host
//! announced, with the challenge transcript as prologue. Only the holder of
//! that key, looking at the same transcript, can produce a second message the
//! Cell accepts. The Cell keeps nothing but an ephemeral key for the duration.

use relay_proto::host_proof::{HOST_PROOF_NONCE_BYTES, HostProofTranscript};
use relay_proto::{HOST_PROOF_NOISE_PATTERN, hex};

/// Noise messages here carry no payload: an ephemeral key and a tag.
const MAX_PROOF_MESSAGE_BYTES: usize = 128;

/// A challenge awaiting the host's answer.
pub(crate) struct HostChallenge {
    state: snow::HandshakeState,
    /// Identifier the host echoes back.
    pub challenge_id: String,
    /// Nonce bound into the transcript.
    pub nonce: [u8; HOST_PROOF_NONCE_BYTES],
    /// Hex Noise message 1.
    pub message: String,
}

/// The fields of a challenge the Cell chooses or already knows.
pub(crate) struct ChallengeContext<'a> {
    pub cell_origin: &'a str,
    pub cell_id: &'a str,
    pub issued_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    pub subject: &'a str,
    pub endpoint_id: &'a str,
    pub host_public_key: [u8; 32],
    pub route_epoch: Option<u64>,
    pub previous_generation: Option<u64>,
}

impl HostChallenge {
    /// Builds a fresh challenge. Returns `None` only if the Noise library refuses the key.
    pub(crate) fn issue(context: &ChallengeContext<'_>) -> Option<Self> {
        let challenge_id = relay_proto::ids::random_id("chal");
        let nonce = relay_proto::ids::random_bytes();
        let transcript = HostProofTranscript {
            cell_origin: context.cell_origin,
            cell_id: context.cell_id,
            challenge_nonce: nonce,
            challenge_id: &challenge_id,
            issued_at_unix_ms: context.issued_at_unix_ms,
            expires_at_unix_ms: context.expires_at_unix_ms,
            subject: context.subject,
            endpoint_id: context.endpoint_id,
            host_public_key: context.host_public_key,
            route_epoch: context.route_epoch,
            previous_generation: context.previous_generation,
        }
        .encode();
        let mut state = snow::Builder::new(HOST_PROOF_NOISE_PATTERN.parse().ok()?)
            .remote_public_key(&context.host_public_key)
            .ok()?
            .prologue(&transcript)
            .ok()?
            .build_initiator()
            .ok()?;
        let mut buffer = [0_u8; MAX_PROOF_MESSAGE_BYTES];
        let written = state.write_message(&[], &mut buffer).ok()?;
        let message = hex::encode(buffer.get(..written)?);
        Some(Self {
            state,
            challenge_id,
            nonce,
            message,
        })
    }

    /// Whether `answer` (hex Noise message 2) proves possession of the host key.
    pub(crate) fn verify(mut self, challenge_id: &str, answer: &str) -> bool {
        if challenge_id != self.challenge_id || answer.len() > 2 * MAX_PROOF_MESSAGE_BYTES {
            return false;
        }
        let Ok(answer) = hex::decode(answer) else {
            return false;
        };
        let mut payload = [0_u8; MAX_PROOF_MESSAGE_BYTES];
        self.state.read_message(&answer, &mut payload).is_ok()
    }
}
