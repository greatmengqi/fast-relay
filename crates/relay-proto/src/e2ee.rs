//! End-to-end encryption handshake frame definitions.
//!
//! The crypto itself lives in `relay-sdk`; this module defines the plaintext
//! handshake frames exchanged on top of a spliced byte stream before the
//! ChaCha20-Poly1305 record layer starts. The relay Cell only ever sees these
//! frames as opaque binary frames.

use crate::{ProtoError, hex};
use serde::{Deserialize, Serialize};

/// Version of the E2EE handshake and record format.
pub const E2EE_VERSION: u8 = 1;
/// X25519 public key length in bytes.
pub const X25519_PUBLIC_KEY_BYTES: usize = 32;

/// Data-plane framing mode negotiated during the E2EE handshake.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandshakeMode {
    /// Legacy single-stream secure stream.
    #[default]
    Raw,
    /// Multiplexed stream layer (`mux_v1`) carried inside E2EE records.
    MuxV1,
}

impl HandshakeMode {
    /// Stable byte mixed into the HKDF transcript salt to bind the mode.
    #[must_use]
    pub const fn tag(self) -> u8 {
        match self {
            Self::Raw => 0,
            Self::MuxV1 => 1,
        }
    }
}

/// First plaintext frames exchanged over a splice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HandshakeFrame {
    /// Dialer → host: ephemeral X25519 public key.
    ClientHello {
        /// Handshake version, must equal [`E2EE_VERSION`].
        version: u8,
        /// Splice identifier this handshake is bound to.
        splice_id: String,
        /// Hex-encoded 32-byte X25519 public key.
        public_key: String,
        /// Requested data-plane framing mode (missing means legacy `raw`).
        #[serde(default)]
        mode: HandshakeMode,
    },
    /// Host → dialer: ephemeral X25519 public key.
    ServerHello {
        /// Handshake version, must equal [`E2EE_VERSION`].
        version: u8,
        /// Splice identifier this handshake is bound to.
        splice_id: String,
        /// Hex-encoded 32-byte X25519 public key.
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
            Self::ClientHello { splice_id, .. } | Self::ServerHello { splice_id, .. } => splice_id,
        }
    }

    /// Returns the framing mode carried by the frame.
    #[must_use]
    pub fn mode(&self) -> HandshakeMode {
        match self {
            Self::ClientHello { mode, .. } | Self::ServerHello { mode, .. } => *mode,
        }
    }

    /// Returns the decoded 32-byte public key.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidFrame`] when the key is not valid hex of the
    /// expected length.
    pub fn public_key_bytes(&self) -> Result<[u8; X25519_PUBLIC_KEY_BYTES], ProtoError> {
        let encoded = match self {
            Self::ClientHello { public_key, .. } | Self::ServerHello { public_key, .. } => {
                public_key
            }
        };
        let raw = hex::decode(encoded)?;
        let len = raw.len();
        raw.try_into().map_err(|_| {
            ProtoError::InvalidFrame(format!(
                "public key must be {X25519_PUBLIC_KEY_BYTES} bytes, got {len}"
            ))
        })
    }

    /// Validates version, splice binding and key length.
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
        self.public_key_bytes()?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "test/e2ee.rs"]
mod tests;
