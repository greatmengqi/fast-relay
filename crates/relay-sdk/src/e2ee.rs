//! End-to-end encryption for spliced streams.
//!
//! Each splice performs an ephemeral X25519 handshake carried in plaintext
//! [`HandshakeFrame`]s, derives two independent ChaCha20-Poly1305 record keys
//! (one per direction) with HKDF-SHA256 and then encrypts every splice frame.
//! The Cell only ever sees ciphertext frames.
//!
//! Note: this MVP does not authenticate the host's long-term identity. The
//! handshake provides confidentiality and forward secrecy against a passive
//! observer and binds records to the splice id, but a malicious Cell could
//! still machine-in-the-middle the X25519 exchange; see the README security
//! boundary section.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{ChaCha20Poly1305, Nonce};
use hmac::{Hmac, Mac};
use relay_proto::e2ee::{E2EE_VERSION, HandshakeFrame, HandshakeMode, X25519_PUBLIC_KEY_BYTES};
use relay_proto::protocol::{AEAD_TAG_BYTES, MAX_PLAINTEXT_CHUNK_BYTES, MAX_SPLICE_FRAME_BYTES};
use sha2::{Digest, Sha256};
use x25519_dalek::{PublicKey, StaticSecret};
use zeroize::Zeroize;

use crate::error::SdkError;

type HmacSha256 = Hmac<Sha256>;

const SALT_LABEL: &[u8] = b"fast-relay-v1";
const INFO_CLIENT_TO_HOST: &[u8] = b"fast-relay-v1 client-to-host key";
const INFO_HOST_TO_CLIENT: &[u8] = b"fast-relay-v1 host-to-client key";
const AAD_CLIENT_TO_HOST: &[u8] = b"fast-relay-v1 c2h ";
const AAD_HOST_TO_CLIENT: &[u8] = b"fast-relay-v1 h2c ";

/// Direction of a splice participant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum E2eeRole {
    /// Client / dialer side.
    Dialer,
    /// Host / exposed service side.
    Host,
}

/// Ephemeral X25519 key pair used for one handshake.
pub struct EphemeralKey {
    secret: StaticSecret,
    public: PublicKey,
}

impl std::fmt::Debug for EphemeralKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EphemeralKey")
            .field("public", &relay_proto::hex::encode(self.public.as_bytes()))
            .finish_non_exhaustive()
    }
}

impl EphemeralKey {
    /// Generates a fresh ephemeral key pair from the OS CSPRNG.
    #[must_use]
    pub fn generate() -> Self {
        let secret = StaticSecret::random_from_rng(rand_core::OsRng);
        let public = PublicKey::from(&secret);
        Self { secret, public }
    }

    /// Returns the hex-encoded 32-byte public key.
    #[must_use]
    pub fn public_hex(&self) -> String {
        relay_proto::hex::encode(self.public.as_bytes())
    }

    /// Builds the dialer's `ClientHello` frame using the legacy raw mode.
    #[must_use]
    pub fn client_hello(&self, splice_id: &str) -> HandshakeFrame {
        self.client_hello_with_mode(splice_id, HandshakeMode::Raw)
    }

    /// Builds the dialer's `ClientHello` frame requesting `mode`.
    #[must_use]
    pub fn client_hello_with_mode(&self, splice_id: &str, mode: HandshakeMode) -> HandshakeFrame {
        HandshakeFrame::ClientHello {
            version: E2EE_VERSION,
            splice_id: splice_id.to_owned(),
            public_key: self.public_hex(),
            mode,
        }
    }

    /// Consumes the key and derives the dialer-side session from a `ServerHello`.
    ///
    /// # Errors
    /// Returns [`SdkError::Handshake`] when the frame is not a valid
    /// `ServerHello` matching `expected_splice_id`, or [`SdkError::Crypto`]
    /// when the peer public key is a low-order point.
    pub fn derive_dialer(
        self,
        server_hello: &HandshakeFrame,
        expected_splice_id: &str,
    ) -> Result<E2eeSession, SdkError> {
        let HandshakeFrame::ServerHello {
            version,
            splice_id,
            public_key,
            mode,
        } = server_hello
        else {
            return Err(SdkError::Handshake(
                "expected ServerHello from host".to_owned(),
            ));
        };
        validate_hello(*version, splice_id, expected_splice_id)?;
        let host_public = parse_public_key(public_key)?;
        let client_public = *self.public.as_bytes();
        let host_public_bytes = *host_public.as_bytes();
        derive_session(
            self.secret,
            &host_public,
            client_public,
            host_public_bytes,
            expected_splice_id,
            *mode,
            E2eeRole::Dialer,
        )
    }

    /// Consumes the key and derives the host-side session from a `ClientHello`.
    ///
    /// # Errors
    /// Returns [`SdkError::Handshake`] when the frame is not a valid
    /// `ClientHello` matching `expected_splice_id`, or [`SdkError::Crypto`]
    /// when the peer public key is a low-order point.
    pub fn derive_host(
        self,
        client_hello: &HandshakeFrame,
        expected_splice_id: &str,
    ) -> Result<E2eeSession, SdkError> {
        let HandshakeFrame::ClientHello {
            version,
            splice_id,
            public_key,
            mode,
        } = client_hello
        else {
            return Err(SdkError::Handshake(
                "expected ClientHello from dialer".to_owned(),
            ));
        };
        validate_hello(*version, splice_id, expected_splice_id)?;
        let client_public = parse_public_key(public_key)?;
        let host_public = self.public;
        let client_public_bytes = *client_public.as_bytes();
        let host_public_bytes = *host_public.as_bytes();
        derive_session(
            self.secret,
            &client_public,
            client_public_bytes,
            host_public_bytes,
            expected_splice_id,
            *mode,
            E2eeRole::Host,
        )
    }
}

fn validate_hello(version: u8, splice_id: &str, expected_splice_id: &str) -> Result<(), SdkError> {
    if version != E2EE_VERSION {
        return Err(SdkError::Handshake(format!(
            "unsupported e2ee version {version}, expected {E2EE_VERSION}"
        )));
    }
    if splice_id != expected_splice_id {
        return Err(SdkError::Handshake(format!(
            "handshake splice id {splice_id:?} does not match expected {expected_splice_id:?}"
        )));
    }
    Ok(())
}

fn parse_public_key(encoded: &str) -> Result<PublicKey, SdkError> {
    let raw = relay_proto::hex::decode(encoded)
        .map_err(|err| SdkError::Handshake(format!("invalid public key encoding: {err}")))?;
    let bytes: [u8; X25519_PUBLIC_KEY_BYTES] = raw.try_into().map_err(|_| {
        SdkError::Handshake(format!(
            "public key must be {X25519_PUBLIC_KEY_BYTES} bytes"
        ))
    })?;
    Ok(PublicKey::from(bytes))
}

fn hmac_sha256(key: &[u8], data: &[u8]) -> Result<[u8; 32], SdkError> {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key)
        .map_err(|err| SdkError::Crypto(format!("hmac key rejected: {err}")))?;
    mac.update(data);
    let output = mac.finalize().into_bytes();
    let mut key = [0_u8; 32];
    key.copy_from_slice(&output);
    Ok(key)
}

fn hkdf_expand_32(prk: &[u8; 32], info: &[u8]) -> Result<[u8; 32], SdkError> {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(prk)
        .map_err(|err| SdkError::Crypto(format!("hkdf key rejected: {err}")))?;
    mac.update(info);
    mac.update(&[0x01]);
    let output = mac.finalize().into_bytes();
    let mut key = [0_u8; 32];
    key.copy_from_slice(&output);
    Ok(key)
}

fn derive_session(
    secret: StaticSecret,
    peer_public: &PublicKey,
    client_public: [u8; 32],
    host_public: [u8; 32],
    splice_id: &str,
    mode: HandshakeMode,
    role: E2eeRole,
) -> Result<E2eeSession, SdkError> {
    let shared = secret.diffie_hellman(peer_public);
    if !shared.was_contributory() {
        return Err(SdkError::Crypto(
            "x25519 shared secret is non-contributory (low-order public key)".to_owned(),
        ));
    }
    let mut salt_input = Vec::with_capacity(SALT_LABEL.len() + 65 + splice_id.len());
    salt_input.extend_from_slice(SALT_LABEL);
    salt_input.extend_from_slice(&client_public);
    salt_input.extend_from_slice(&host_public);
    salt_input.extend_from_slice(splice_id.as_bytes());
    salt_input.push(mode.tag());
    let salt = Sha256::digest(&salt_input);
    let prk = hmac_sha256(&salt, shared.as_bytes())?;
    let client_to_host = hkdf_expand_32(&prk, INFO_CLIENT_TO_HOST)?;
    let host_to_client = hkdf_expand_32(&prk, INFO_HOST_TO_CLIENT)?;

    let mut aad_c2h = AAD_CLIENT_TO_HOST.to_vec();
    aad_c2h.extend_from_slice(splice_id.as_bytes());
    let mut aad_h2c = AAD_HOST_TO_CLIENT.to_vec();
    aad_h2c.extend_from_slice(splice_id.as_bytes());

    let (send, recv) = match role {
        E2eeRole::Dialer => (
            RecordSender::new(client_to_host, aad_c2h),
            RecordReceiver::new(host_to_client, aad_h2c),
        ),
        E2eeRole::Host => (
            RecordSender::new(host_to_client, aad_h2c),
            RecordReceiver::new(client_to_host, aad_c2h),
        ),
    };
    Ok(E2eeSession {
        send,
        recv,
        splice_id: splice_id.to_owned(),
        mode,
    })
}

fn build_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0_u8; 12];
    nonce[4..].copy_from_slice(&counter.to_le_bytes());
    nonce
}

/// Sending half of the record layer: seals plaintext chunks with a counter nonce.
pub struct RecordSender {
    key: [u8; 32],
    counter: u64,
    aad: Vec<u8>,
}

impl std::fmt::Debug for RecordSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordSender")
            .field("counter", &self.counter)
            .finish_non_exhaustive()
    }
}

impl Drop for RecordSender {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl RecordSender {
    fn new(key: [u8; 32], aad: Vec<u8>) -> Self {
        Self {
            key,
            counter: 0,
            aad,
        }
    }

    /// Encrypts one chunk into a single splice record.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] when the chunk is too large/non-positive or
    /// the nonce space is exhausted.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, SdkError> {
        if plaintext.len() > MAX_PLAINTEXT_CHUNK_BYTES {
            return Err(SdkError::Crypto(format!(
                "plaintext chunk of {} bytes exceeds the {MAX_PLAINTEXT_CHUNK_BYTES} byte limit",
                plaintext.len()
            )));
        }
        if plaintext.is_empty() {
            return Err(SdkError::Crypto(
                "refusing to seal an empty plaintext chunk".to_owned(),
            ));
        }
        let cipher = ChaCha20Poly1305::new_from_slice(&self.key)
            .map_err(|err| SdkError::Crypto(format!("cipher init failed: {err}")))?;
        let nonce_bytes = build_nonce(self.counter);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ciphertext = cipher
            .encrypt(
                nonce,
                Payload {
                    msg: plaintext,
                    aad: &self.aad,
                },
            )
            .map_err(|_| SdkError::Crypto("record encryption failed".to_owned()))?;
        if ciphertext.len() > MAX_SPLICE_FRAME_BYTES {
            return Err(SdkError::Crypto(format!(
                "sealed record of {} bytes exceeds the {MAX_SPLICE_FRAME_BYTES} byte frame limit",
                ciphertext.len()
            )));
        }
        self.counter = self
            .counter
            .checked_add(1)
            .ok_or_else(|| SdkError::Crypto("record nonce counter overflow".to_owned()))?;
        Ok(ciphertext)
    }
}

/// Receiving half of the record layer: opens ciphertext records in order.
pub struct RecordReceiver {
    key: [u8; 32],
    counter: u64,
    aad: Vec<u8>,
}

impl std::fmt::Debug for RecordReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordReceiver")
            .field("counter", &self.counter)
            .finish_non_exhaustive()
    }
}

impl Drop for RecordReceiver {
    fn drop(&mut self) {
        self.key.zeroize();
    }
}

impl RecordReceiver {
    fn new(key: [u8; 32], aad: Vec<u8>) -> Self {
        Self {
            key,
            counter: 0,
            aad,
        }
    }

    /// Decrypts one splice record and advances the receive counter.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] when the record is malformed, tampered,
    /// replayed out of order or exceeds the frame limit.
    pub fn open(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, SdkError> {
        if ciphertext.len() > MAX_SPLICE_FRAME_BYTES {
            return Err(SdkError::Crypto(format!(
                "record of {} bytes exceeds the {MAX_SPLICE_FRAME_BYTES} byte frame limit",
                ciphertext.len()
            )));
        }
        if ciphertext.len() < AEAD_TAG_BYTES {
            return Err(SdkError::Crypto(
                "record is shorter than the AEAD tag".to_owned(),
            ));
        }
        let cipher = ChaCha20Poly1305::new_from_slice(&self.key)
            .map_err(|err| SdkError::Crypto(format!("cipher init failed: {err}")))?;
        let nonce_bytes = build_nonce(self.counter);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let plaintext = cipher
            .decrypt(
                nonce,
                Payload {
                    msg: ciphertext,
                    aad: &self.aad,
                },
            )
            .map_err(|_| SdkError::Crypto("record authentication failed".to_owned()))?;
        self.counter = self
            .counter
            .checked_add(1)
            .ok_or_else(|| SdkError::Crypto("record nonce counter overflow".to_owned()))?;
        Ok(plaintext)
    }
}

/// Bidirectional record-layer session bound to one splice id.
#[derive(Debug)]
pub struct E2eeSession {
    send: RecordSender,
    recv: RecordReceiver,
    splice_id: String,
    mode: HandshakeMode,
}

impl E2eeSession {
    /// Splice id this session is bound to.
    #[must_use]
    pub fn splice_id(&self) -> &str {
        &self.splice_id
    }

    /// Framing mode bound into the handshake transcript.
    #[must_use]
    pub fn mode(&self) -> HandshakeMode {
        self.mode
    }

    /// Seals one plaintext chunk into a single record.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] on sealing failures.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, SdkError> {
        self.send.seal(plaintext)
    }

    /// Opens one ciphertext record.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] on authentication or format failures.
    pub fn open(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, SdkError> {
        self.recv.open(ciphertext)
    }

    /// Consumes the session into independent send and receive halves.
    #[must_use]
    pub fn into_halves(self) -> (RecordSender, RecordReceiver) {
        (self.send, self.recv)
    }
}

#[cfg(test)]
#[path = "test/e2ee.rs"]
mod tests;
