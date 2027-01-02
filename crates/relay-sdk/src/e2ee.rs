//! End-to-end encryption for spliced streams using Noise XX.
//!
//! Each splice runs `Noise_XX_25519_ChaChaPoly_SHA256`. The protocol version,
//! the framing mode and the splice id are bound into the Noise prologue and
//! into every handshake payload. The host authenticates with a long-term
//! X25519 identity; a dialer that pins its public key detects any machine in
//! the middle, including the relay. Records carry at most 32 KiB of plaintext,
//! and a Cell only ever sees ciphertext.

use std::io::Write as _;
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use relay_proto::e2ee::{
    E2EE_VERSION, HandshakeFrame, HandshakeMode, NOISE_CIPHERSUITE, X25519_PUBLIC_KEY_BYTES,
    handshake_payload, handshake_prologue,
};
use relay_proto::hex;
use relay_proto::protocol::{AEAD_TAG_BYTES, MAX_PLAINTEXT_CHUNK_BYTES, MAX_SPLICE_FRAME_BYTES};
use zeroize::Zeroize;

use crate::error::SdkError;

const MAX_HANDSHAKE_MESSAGE_BYTES: usize = 4096;
const MAX_HANDSHAKE_PAYLOAD_BYTES: usize = 1024;
const IDENTITY_FILE_VERSION: &str = "v1";

fn noise_params() -> Result<snow::params::NoiseParams, SdkError> {
    NOISE_CIPHERSUITE
        .parse()
        .map_err(|error| SdkError::Crypto(format!("invalid noise parameters: {error}")))
}

fn handshake_error(error: snow::Error) -> SdkError {
    SdkError::Handshake(format!("noise handshake failed: {error}"))
}

fn decode_key(encoded: &str) -> Result<[u8; X25519_PUBLIC_KEY_BYTES], SdkError> {
    hex::decode_array(encoded)
        .map_err(|error| SdkError::Crypto(format!("invalid identity key: {error}")))
}

/// Long-term X25519 host identity used for Noise authentication.
#[derive(Clone)]
pub struct HostIdentity {
    secret: [u8; X25519_PUBLIC_KEY_BYTES],
    public: [u8; X25519_PUBLIC_KEY_BYTES],
}

impl std::fmt::Debug for HostIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostIdentity")
            .field("public", &self.public_key_hex())
            .finish_non_exhaustive()
    }
}

impl Drop for HostIdentity {
    fn drop(&mut self) {
        self.secret.zeroize();
    }
}

impl HostIdentity {
    /// Generates a fresh identity from the OS random source.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] when key generation fails.
    pub fn generate() -> Result<Self, SdkError> {
        let keypair = snow::Builder::new(noise_params()?)
            .generate_keypair()
            .map_err(|error| SdkError::Crypto(format!("key generation failed: {error}")))?;
        let wrong_size = || SdkError::Crypto("generated key has an unexpected size".into());
        Ok(Self {
            secret: keypair
                .private
                .as_slice()
                .try_into()
                .map_err(|_| wrong_size())?,
            public: keypair
                .public
                .as_slice()
                .try_into()
                .map_err(|_| wrong_size())?,
        })
    }

    /// Builds an identity from hex-encoded secret and public keys.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] when either value is not 32 hex-encoded bytes.
    pub fn from_hex_parts(secret_hex: &str, public_hex: &str) -> Result<Self, SdkError> {
        Ok(Self {
            secret: decode_key(secret_hex)?,
            public: decode_key(public_hex)?,
        })
    }

    /// Loads a persisted identity, or generates one and stores it.
    ///
    /// A new file is created readable by its owner only, before any key
    /// material is written to it.
    ///
    /// # Errors
    /// Returns [`SdkError::Io`] or [`SdkError::Crypto`] when the file cannot be
    /// read, parsed or created with restricted permissions.
    pub fn load_or_create(path: impl AsRef<Path>) -> Result<Self, SdkError> {
        let path = path.as_ref();
        if path.exists() {
            return Self::from_file_contents(&std::fs::read_to_string(path)?);
        }
        let identity = Self::generate()?;
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            std::fs::create_dir_all(parent)?;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                drop(file);
                std::fs::remove_file(path)?;
                return Err(SdkError::Crypto(format!(
                    "could not restrict {} to its owner",
                    path.display()
                )));
            }
        }
        let mut contents = format!(
            "{IDENTITY_FILE_VERSION}\n{}\n{}\n",
            hex::encode(&identity.secret),
            identity.public_key_hex()
        );
        let written = file
            .write_all(contents.as_bytes())
            .and_then(|()| file.sync_all());
        contents.zeroize();
        written?;
        Ok(identity)
    }

    fn from_file_contents(contents: &str) -> Result<Self, SdkError> {
        let mut parts = contents.split_whitespace();
        match (parts.next(), parts.next(), parts.next(), parts.next()) {
            (Some(IDENTITY_FILE_VERSION), Some(secret), Some(public), None) => {
                Self::from_hex_parts(secret, public)
            }
            _ => Err(SdkError::Crypto("invalid host identity file format".into())),
        }
    }

    /// The 32-byte public key.
    #[must_use]
    pub const fn public_key_bytes(&self) -> [u8; X25519_PUBLIC_KEY_BYTES] {
        self.public
    }

    /// The lowercase hex public key.
    #[must_use]
    pub fn public_key_hex(&self) -> String {
        hex::encode(&self.public)
    }

    pub(crate) const fn secret_bytes(&self) -> &[u8; X25519_PUBLIC_KEY_BYTES] {
        &self.secret
    }
}

/// What a dialer requires of the host's static key.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HostIdentityPin {
    /// The host must prove possession of exactly this key.
    Pinned([u8; X25519_PUBLIC_KEY_BYTES]),
    /// Any host key is accepted. The relay could then impersonate the host.
    #[default]
    Unpinned,
}

impl HostIdentityPin {
    /// Parses a 64-character hex public key into a pin.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] when the text is not 32 hex-encoded bytes.
    pub fn from_hex(encoded: &str) -> Result<Self, SdkError> {
        decode_key(encoded.trim()).map(Self::Pinned)
    }

    fn verify(&self, actual: &[u8]) -> Result<(), SdkError> {
        match self {
            Self::Unpinned => Ok(()),
            Self::Pinned(expected) if expected.as_slice() == actual => Ok(()),
            Self::Pinned(expected) => Err(SdkError::HostKeyMismatch {
                expected: hex::encode(expected),
                actual: hex::encode(actual),
            }),
        }
    }
}

fn write_message(state: &mut snow::HandshakeState, payload: &[u8]) -> Result<String, SdkError> {
    let mut out = vec![0_u8; MAX_HANDSHAKE_MESSAGE_BYTES];
    let len = state
        .write_message(payload, &mut out)
        .map_err(handshake_error)?;
    out.truncate(len);
    Ok(hex::encode(&out))
}

fn read_message(
    state: &mut snow::HandshakeState,
    frame: &HandshakeFrame,
    bound: &[u8],
) -> Result<(), SdkError> {
    let message = frame
        .message_bytes()
        .map_err(|error| SdkError::Handshake(format!("invalid handshake message: {error}")))?;
    if message.len() > MAX_SPLICE_FRAME_BYTES {
        return Err(SdkError::Handshake(
            "handshake message exceeds the frame limit".into(),
        ));
    }
    let mut payload = vec![0_u8; MAX_HANDSHAKE_PAYLOAD_BYTES];
    let len = state
        .read_message(&message, &mut payload)
        .map_err(handshake_error)?;
    if payload.get(..len) == Some(bound) {
        Ok(())
    } else {
        Err(SdkError::Handshake(
            "handshake payload does not match the splice it arrived on".into(),
        ))
    }
}

fn check_frame(
    frame: &HandshakeFrame,
    splice_id: &str,
    mode: HandshakeMode,
) -> Result<(), SdkError> {
    frame
        .validate(splice_id)
        .map_err(|error| SdkError::Handshake(error.to_string()))?;
    if frame.mode() == mode {
        Ok(())
    } else {
        Err(SdkError::Handshake(format!(
            "handshake mode {:?} does not match {mode:?}",
            frame.mode()
        )))
    }
}

/// Initiator side of the splice handshake.
pub struct DialerHandshake {
    state: snow::HandshakeState,
    splice_id: String,
    mode: HandshakeMode,
    bound: Vec<u8>,
}

impl std::fmt::Debug for DialerHandshake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DialerHandshake")
            .field("splice_id", &self.splice_id)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl DialerHandshake {
    /// Starts the handshake and produces the `ClientHello` to send.
    ///
    /// # Errors
    /// Returns [`SdkError`] when the Noise state cannot be built.
    pub fn start(splice_id: &str, mode: HandshakeMode) -> Result<(Self, HandshakeFrame), SdkError> {
        let params = noise_params()?;
        let keypair = snow::Builder::new(params.clone())
            .generate_keypair()
            .map_err(handshake_error)?;
        let bound = handshake_payload(splice_id, mode);
        let mut state = snow::Builder::new(params)
            .local_private_key(&keypair.private)
            .map_err(handshake_error)?
            .prologue(&handshake_prologue(splice_id, mode))
            .map_err(handshake_error)?
            .build_initiator()
            .map_err(handshake_error)?;
        let hello = HandshakeFrame::ClientHello {
            version: E2EE_VERSION,
            splice_id: splice_id.to_owned(),
            public_key: write_message(&mut state, &bound)?,
            mode,
        };
        Ok((
            Self {
                state,
                splice_id: splice_id.to_owned(),
                mode,
                bound,
            },
            hello,
        ))
    }

    /// Processes `ServerHello`, checks the host key against `pin`, and produces `ClientFinish`.
    ///
    /// # Errors
    /// Returns [`SdkError::HostKeyMismatch`] when the host key is not the pinned
    /// one, or [`SdkError::Handshake`] for a malformed frame.
    pub fn handle_server_hello(
        mut self,
        frame: &HandshakeFrame,
        pin: &HostIdentityPin,
    ) -> Result<(Self, HandshakeFrame), SdkError> {
        if !matches!(frame, HandshakeFrame::ServerHello { .. }) {
            return Err(SdkError::Handshake(
                "expected ServerHello from the host".into(),
            ));
        }
        check_frame(frame, &self.splice_id, self.mode)?;
        read_message(&mut self.state, frame, &self.bound)?;
        let host_key = self
            .state
            .get_remote_static()
            .ok_or_else(|| SdkError::Handshake("ServerHello carried no host key".into()))?;
        pin.verify(host_key)?;
        let finish = HandshakeFrame::ClientFinish {
            version: E2EE_VERSION,
            splice_id: self.splice_id.clone(),
            public_key: write_message(&mut self.state, &self.bound)?,
            mode: self.mode,
        };
        Ok((self, finish))
    }

    /// Finishes the handshake.
    ///
    /// # Errors
    /// Returns [`SdkError::Handshake`] when the exchange is incomplete.
    pub fn into_session(self) -> Result<E2eeSession, SdkError> {
        let state = self.state.into_transport_mode().map_err(handshake_error)?;
        Ok(E2eeSession::new(state, self.splice_id, self.mode))
    }
}

/// Responder side of the splice handshake.
pub struct HostHandshake {
    state: snow::HandshakeState,
    splice_id: String,
    mode: HandshakeMode,
    bound: Vec<u8>,
}

impl std::fmt::Debug for HostHandshake {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostHandshake")
            .field("splice_id", &self.splice_id)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl HostHandshake {
    /// Processes `ClientHello` and produces the `ServerHello` that proves the host key.
    ///
    /// # Errors
    /// Returns [`SdkError::Handshake`] for a malformed frame.
    pub fn start(
        identity: &HostIdentity,
        hello: &HandshakeFrame,
        splice_id: &str,
    ) -> Result<(Self, HandshakeFrame), SdkError> {
        if !matches!(hello, HandshakeFrame::ClientHello { .. }) {
            return Err(SdkError::Handshake(
                "expected ClientHello from the dialer".into(),
            ));
        }
        let mode = hello.mode();
        check_frame(hello, splice_id, mode)?;
        let bound = handshake_payload(splice_id, mode);
        let mut state = snow::Builder::new(noise_params()?)
            .local_private_key(identity.secret_bytes())
            .map_err(handshake_error)?
            .prologue(&handshake_prologue(splice_id, mode))
            .map_err(handshake_error)?
            .build_responder()
            .map_err(handshake_error)?;
        read_message(&mut state, hello, &bound)?;
        let reply = HandshakeFrame::ServerHello {
            version: E2EE_VERSION,
            splice_id: splice_id.to_owned(),
            public_key: write_message(&mut state, &bound)?,
            mode,
        };
        Ok((
            Self {
                state,
                splice_id: splice_id.to_owned(),
                mode,
                bound,
            },
            reply,
        ))
    }

    /// Processes `ClientFinish` and finishes the handshake.
    ///
    /// # Errors
    /// Returns [`SdkError::Handshake`] for a malformed frame or an incomplete exchange.
    pub fn handle_client_finish(mut self, frame: &HandshakeFrame) -> Result<E2eeSession, SdkError> {
        if !matches!(frame, HandshakeFrame::ClientFinish { .. }) {
            return Err(SdkError::Handshake(
                "expected ClientFinish from the dialer".into(),
            ));
        }
        check_frame(frame, &self.splice_id, self.mode)?;
        read_message(&mut self.state, frame, &self.bound)?;
        let state = self.state.into_transport_mode().map_err(handshake_error)?;
        Ok(E2eeSession::new(state, self.splice_id, self.mode))
    }
}

type Transport = Arc<Mutex<snow::TransportState>>;

/// Sealing half of a session.
pub struct RecordSender {
    state: Transport,
}

impl std::fmt::Debug for RecordSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordSender").finish_non_exhaustive()
    }
}

impl RecordSender {
    /// Encrypts one plaintext chunk into one record.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] for an empty or oversized chunk.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, SdkError> {
        if plaintext.is_empty() || plaintext.len() > MAX_PLAINTEXT_CHUNK_BYTES {
            return Err(SdkError::Crypto(format!(
                "plaintext chunk of {} bytes must be 1..={MAX_PLAINTEXT_CHUNK_BYTES}",
                plaintext.len()
            )));
        }
        let mut out = vec![0_u8; plaintext.len() + AEAD_TAG_BYTES];
        let len = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .write_message(plaintext, &mut out)
            .map_err(|error| SdkError::Crypto(format!("sealing failed: {error}")))?;
        out.truncate(len);
        Ok(out)
    }
}

/// Opening half of a session.
pub struct RecordReceiver {
    state: Transport,
}

impl std::fmt::Debug for RecordReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordReceiver").finish_non_exhaustive()
    }
}

impl RecordReceiver {
    /// Decrypts one record.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] for a record that is malformed, tampered
    /// with, replayed or out of order.
    pub fn open(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, SdkError> {
        if !(AEAD_TAG_BYTES..=MAX_SPLICE_FRAME_BYTES).contains(&ciphertext.len()) {
            return Err(SdkError::Crypto(format!(
                "record of {} bytes is outside the frame limits",
                ciphertext.len()
            )));
        }
        let mut out = vec![0_u8; ciphertext.len()];
        let len = self
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .read_message(ciphertext, &mut out)
            .map_err(|error| SdkError::Crypto(format!("record authentication failed: {error}")))?;
        out.truncate(len);
        Ok(out)
    }
}

/// An established session bound to one splice.
#[derive(Debug)]
pub struct E2eeSession {
    sender: RecordSender,
    receiver: RecordReceiver,
    splice_id: String,
    mode: HandshakeMode,
}

impl E2eeSession {
    fn new(state: snow::TransportState, splice_id: String, mode: HandshakeMode) -> Self {
        let state = Arc::new(Mutex::new(state));
        Self {
            sender: RecordSender {
                state: Arc::clone(&state),
            },
            receiver: RecordReceiver { state },
            splice_id,
            mode,
        }
    }

    /// Splice this session is bound to.
    #[must_use]
    pub fn splice_id(&self) -> &str {
        &self.splice_id
    }

    /// Framing mode bound into the handshake.
    #[must_use]
    pub const fn mode(&self) -> HandshakeMode {
        self.mode
    }

    /// Seals one plaintext chunk.
    ///
    /// # Errors
    /// See [`RecordSender::seal`].
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, SdkError> {
        self.sender.seal(plaintext)
    }

    /// Opens one record.
    ///
    /// # Errors
    /// See [`RecordReceiver::open`].
    pub fn open(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, SdkError> {
        self.receiver.open(ciphertext)
    }

    /// Splits the session into its two halves.
    #[must_use]
    pub fn into_halves(self) -> (RecordSender, RecordReceiver) {
        (self.sender, self.receiver)
    }
}

#[cfg(test)]
#[path = "test/e2ee.rs"]
mod tests;
