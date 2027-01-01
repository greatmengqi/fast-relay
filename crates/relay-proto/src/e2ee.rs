//! End-to-end encryption handshake frame definitions.
//!
//! The crypto itself lives in `relay-sdk` (Noise XX via `snow`); this module
//! defines the JSON handshake frames exchanged on top of a spliced WebSocket
//! before the Noise transport state starts. The relay Cell only ever sees these
//! frames as opaque binary frames.

use crate::{ProtoError, hex};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Version of the E2EE handshake and record format.
pub const E2EE_VERSION: u8 = 1;
/// X25519 static/ephemeral public key length in bytes.
pub const X25519_PUBLIC_KEY_BYTES: usize = 32;
/// Noise XX cipher suite used for every splice.
pub const NOISE_CIPHERSUITE: &str = "Noise_XX_25519_ChaChaPoly_SHA256";

/// Data-plane framing mode negotiated during the E2EE handshake.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HandshakeMode {
    /// Single-stream secure stream.
    #[default]
    Raw,
    /// Multiplexed stream layer (`mux_v1`) carried inside Noise frames.
    MuxV1,
}

impl HandshakeMode {
    /// Stable byte mixed into the Noise prologue and handshake payload.
    #[must_use]
    pub const fn tag(self) -> u8 {
        match self {
            Self::Raw => 0,
            Self::MuxV1 => 1,
        }
    }

    /// Stable lowercase mode label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Raw => "raw",
            Self::MuxV1 => "mux_v1",
        }
    }
}

/// Builds the Noise XX prologue binding version, mode and splice id.
#[must_use]
pub fn handshake_prologue(splice_id: &str, mode: HandshakeMode) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + splice_id.len());
    out.extend_from_slice(b"fast-relay-noise-xx-v");
    out.push(E2EE_VERSION);
    out.push(mode.tag());
    append_len_prefixed(&mut out, splice_id);
    out
}

/// Builds the handshake payload authenticated inside every Noise XX message.
#[must_use]
pub fn handshake_payload(splice_id: &str, mode: HandshakeMode) -> Vec<u8> {
    let mut out = Vec::with_capacity(32 + splice_id.len());
    out.extend_from_slice(b"fast-relay-handshake-v");
    out.push(E2EE_VERSION);
    out.push(mode.tag());
    append_len_prefixed(&mut out, splice_id);
    out
}

fn append_len_prefixed(out: &mut Vec<u8>, value: &str) {
    let len = u16::try_from(value.len()).unwrap_or(u16::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    let truncated = value
        .as_bytes()
        .get(..usize::from(len))
        .unwrap_or(value.as_bytes());
    out.extend_from_slice(truncated);
}

/// Plaintext handshake frames exchanged over a splice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HandshakeFrame {
    /// Dialer → host: Noise XX message 1.
    ClientHello {
        /// Handshake version, must equal [`E2EE_VERSION`].
        version: u8,
        /// Splice identifier this handshake is bound to.
        splice_id: String,
        /// Hex-encoded Noise XX handshake message.
        public_key: String,
        /// Requested data-plane framing mode (missing means legacy `raw`).
        #[serde(default)]
        mode: HandshakeMode,
    },
    /// Host → dialer: Noise XX message 2.
    ServerHello {
        /// Handshake version, must equal [`E2EE_VERSION`].
        version: u8,
        /// Splice identifier this handshake is bound to.
        splice_id: String,
        /// Hex-encoded Noise XX handshake message.
        public_key: String,
        /// Selected data-plane framing mode (missing means legacy `raw`).
        #[serde(default)]
        mode: HandshakeMode,
    },
    /// Dialer → host: Noise XX message 3.
    ClientFinish {
        /// Handshake version, must equal [`E2EE_VERSION`].
        version: u8,
        /// Splice identifier this handshake is bound to.
        splice_id: String,
        /// Hex-encoded Noise XX handshake message.
        public_key: String,
        /// Selected data-plane framing mode (missing means legacy `raw`).
        #[serde(default)]
        mode: HandshakeMode,
    },
}

impl HandshakeFrame {
    /// Serializes the frame into UTF-8 JSON bytes carried in a binary WS frame.
    ///
    /// # Errors
    /// Returns [`ProtoError::Serialization`] when serialization fails.
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        Ok(serde_json::to_vec(self)?)
    }

    /// Parses a handshake frame from raw bytes.
    ///
    /// # Errors
    /// Returns [`ProtoError::Serialization`] when the payload is not a valid frame.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        Ok(serde_json::from_slice(bytes)?)
    }

    /// Returns the splice id embedded in the frame.
    #[must_use]
    pub fn splice_id(&self) -> &str {
        match self {
            Self::ClientHello { splice_id, .. }
            | Self::ServerHello { splice_id, .. }
            | Self::ClientFinish { splice_id, .. } => splice_id,
        }
    }

    /// Returns the framing mode carried by the frame.
    #[must_use]
    pub fn mode(&self) -> HandshakeMode {
        match self {
            Self::ClientHello { mode, .. }
            | Self::ServerHello { mode, .. }
            | Self::ClientFinish { mode, .. } => *mode,
        }
    }

    /// Returns the decoded Noise handshake message bytes.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidHex`] when the payload is not valid hex.
    pub fn message_bytes(&self) -> Result<Vec<u8>, ProtoError> {
        let encoded = match self {
            Self::ClientHello { public_key, .. }
            | Self::ServerHello { public_key, .. }
            | Self::ClientFinish { public_key, .. } => public_key,
        };
        hex::decode(encoded)
    }

    /// Returns the decoded 32-byte public key for message 1 frames.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidFrame`] when the key is not valid hex of 32 bytes.
    pub fn public_key_bytes(&self) -> Result<[u8; X25519_PUBLIC_KEY_BYTES], ProtoError> {
        let raw = self.message_bytes()?;
        let len = raw.len();
        raw.try_into().map_err(|_| {
            ProtoError::InvalidFrame(format!(
                "public key must be {X25519_PUBLIC_KEY_BYTES} bytes, got {len}"
            ))
        })
    }

    /// Validates version, splice binding and message encoding.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidFrame`] when any field is invalid.
    pub fn validate(&self, expected_splice_id: &str) -> Result<(), ProtoError> {
        let (version, splice_id) = match self {
            Self::ClientHello {
                version, splice_id, ..
            }
            | Self::ServerHello {
                version, splice_id, ..
            }
            | Self::ClientFinish {
                version, splice_id, ..
            } => (*version, splice_id),
        };
        if version != E2EE_VERSION {
            return Err(ProtoError::UnsupportedVersion {
                expected: E2EE_VERSION,
                got: version,
            });
        }
        if splice_id != expected_splice_id {
            return Err(ProtoError::InvalidFrame(format!(
                "handshake splice_id mismatch: expected {expected_splice_id}, got {splice_id}"
            )));
        }
        if self.message_bytes()?.is_empty() {
            return Err(ProtoError::InvalidFrame(
                "handshake message must not be empty".to_owned(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "test/e2ee.rs"]
mod tests;
