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
    },
    /// Host → dialer: ephemeral X25519 public key.
    ServerHello {
        /// Handshake version, must equal [`E2EE_VERSION`].
        version: u8,
        /// Splice identifier this handshake is bound to.
        splice_id: String,
        /// Hex-encoded 32-byte X25519 public key.
        public_key: String,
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
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn key_hex() -> String {
        hex::encode(&[7_u8; X25519_PUBLIC_KEY_BYTES])
    }

    #[test]
    fn handshake_frames_roundtrip() {
        let client = HandshakeFrame::ClientHello {
            version: E2EE_VERSION,
            splice_id: "splice_1".into(),
            public_key: key_hex(),
        };
        let bytes = client.encode().unwrap();
        let decoded = HandshakeFrame::decode(&bytes).unwrap();
        assert_eq!(decoded, client);
        decoded.validate("splice_1").unwrap();
        assert_eq!(
            decoded.public_key_bytes().unwrap(),
            [7_u8; X25519_PUBLIC_KEY_BYTES]
        );

        let server = HandshakeFrame::ServerHello {
            version: E2EE_VERSION,
            splice_id: "splice_1".into(),
            public_key: key_hex(),
        };
        let roundtrip = HandshakeFrame::decode(&server.encode().unwrap()).unwrap();
        assert_eq!(roundtrip, server);
        assert_eq!(roundtrip.splice_id(), "splice_1");
    }

    #[test]
    fn rejects_bad_handshake_frames() {
        let wrong_version = HandshakeFrame::ClientHello {
            version: 2,
            splice_id: "splice_1".into(),
            public_key: key_hex(),
        };
        assert!(wrong_version.validate("splice_1").is_err());

        let wrong_splice = HandshakeFrame::ServerHello {
            version: E2EE_VERSION,
            splice_id: "other".into(),
            public_key: key_hex(),
        };
        assert!(wrong_splice.validate("splice_1").is_err());

        let short_key = HandshakeFrame::ClientHello {
            version: E2EE_VERSION,
            splice_id: "splice_1".into(),
            public_key: "abcd".into(),
        };
        assert!(short_key.validate("splice_1").is_err());

        let bad_hex = HandshakeFrame::ClientHello {
            version: E2EE_VERSION,
            splice_id: "splice_1".into(),
            public_key: "zzzz".into(),
        };
        assert!(bad_hex.validate("splice_1").is_err());

        assert!(HandshakeFrame::decode(b"not json").is_err());
        assert!(HandshakeFrame::decode(br#"{"type":"nope"}"#).is_err());
    }

    #[test]
    fn json_tags_are_stable() {
        let value = serde_json::to_value(HandshakeFrame::ClientHello {
            version: E2EE_VERSION,
            splice_id: "s".into(),
            public_key: key_hex(),
        })
        .unwrap();
        assert_eq!(value["type"], "client_hello");
        assert_eq!(value["version"], 1);
    }
}
