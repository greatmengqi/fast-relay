//! End-to-end encryption handshake frames.
//!
//! The crypto lives in `relay-sdk` (Noise XX via `snow`). This module defines the
//! JSON frames exchanged over a spliced WebSocket before the Noise transport
//! starts, and the transcript bytes that bind a handshake to one splice. A Cell
//! only ever sees these frames as opaque binary frames.

use crate::{ProtoError, hex};
use serde::{Deserialize, Serialize};
use ts_rs::TS;

/// Version of the E2EE handshake and record format.
pub const E2EE_VERSION: u8 = 1;
/// X25519 static/ephemeral public key length in bytes.
pub const X25519_PUBLIC_KEY_BYTES: usize = 32;
/// Noise cipher suite used for every splice.
pub const NOISE_CIPHERSUITE: &str = "Noise_XX_25519_ChaChaPoly_SHA256";

/// Data-plane framing mode negotiated during the E2EE handshake.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HandshakeMode {
    /// One secure byte stream per splice.
    #[default]
    Raw,
    /// Multiplexed streams (`mux_v1`) carried inside Noise records.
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

/// Noise XX prologue binding version, mode and splice id.
#[must_use]
pub fn handshake_prologue(splice_id: &str, mode: HandshakeMode) -> Vec<u8> {
    transcript(b"fast-relay-noise-xx-v", splice_id, mode)
}

/// Payload authenticated inside every Noise XX message.
#[must_use]
pub fn handshake_payload(splice_id: &str, mode: HandshakeMode) -> Vec<u8> {
    transcript(b"fast-relay-handshake-v", splice_id, mode)
}

fn transcript(domain: &[u8], splice_id: &str, mode: HandshakeMode) -> Vec<u8> {
    // Splice ids are validated to at most 128 bytes before they reach a handshake.
    let len = u16::try_from(splice_id.len()).unwrap_or(u16::MAX);
    let id = splice_id.as_bytes();
    let mut out = Vec::with_capacity(domain.len() + 4 + id.len());
    out.extend_from_slice(domain);
    out.push(E2EE_VERSION);
    out.push(mode.tag());
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(id.get(..usize::from(len)).unwrap_or(id));
    out
}

/// Plaintext handshake frames exchanged over a splice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HandshakeFrame {
    /// Dialer → host: Noise XX message 1.
    ClientHello {
        /// Handshake version, must equal [`E2EE_VERSION`].
        version: u8,
        /// Splice this handshake is bound to.
        splice_id: String,
        /// Hex-encoded Noise handshake message.
        public_key: String,
        /// Requested framing mode (absent means `raw`).
        #[serde(default)]
        mode: HandshakeMode,
    },
    /// Host → dialer: Noise XX message 2.
    ServerHello {
        /// Handshake version, must equal [`E2EE_VERSION`].
        version: u8,
        /// Splice this handshake is bound to.
        splice_id: String,
        /// Hex-encoded Noise handshake message.
        public_key: String,
        /// Selected framing mode (absent means `raw`).
        #[serde(default)]
        mode: HandshakeMode,
    },
    /// Dialer → host: Noise XX message 3.
    ClientFinish {
        /// Handshake version, must equal [`E2EE_VERSION`].
        version: u8,
        /// Splice this handshake is bound to.
        splice_id: String,
        /// Hex-encoded Noise handshake message.
        public_key: String,
        /// Selected framing mode (absent means `raw`).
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

    fn parts(&self) -> (u8, &str, &str, HandshakeMode) {
        match self {
            Self::ClientHello {
                version,
                splice_id,
                public_key,
                mode,
            }
            | Self::ServerHello {
                version,
                splice_id,
                public_key,
                mode,
            }
            | Self::ClientFinish {
                version,
                splice_id,
                public_key,
                mode,
            } => (*version, splice_id, public_key, *mode),
        }
    }

    /// Splice id embedded in the frame.
    #[must_use]
    pub fn splice_id(&self) -> &str {
        self.parts().1
    }

    /// Framing mode carried by the frame.
    #[must_use]
    pub fn mode(&self) -> HandshakeMode {
        self.parts().3
    }

    /// Decoded Noise handshake message bytes.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidHex`] when the payload is not valid hex.
    pub fn message_bytes(&self) -> Result<Vec<u8>, ProtoError> {
        hex::decode(self.parts().2)
    }

    /// Validates version, splice binding and message encoding.
    ///
    /// # Errors
    /// Returns a [`ProtoError`] when any field is invalid.
    pub fn validate(&self, expected_splice_id: &str) -> Result<(), ProtoError> {
        let (version, splice_id, _, _) = self.parts();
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
                "handshake message must not be empty".into(),
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "test/e2ee.rs"]
mod tests;
