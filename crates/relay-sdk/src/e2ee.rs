//! End-to-end encryption for spliced streams using Noise XX.
//!
//! Each splice performs a `Noise_XX_25519_ChaChaPoly_SHA256` handshake. The
//! protocol version, framing mode (`raw` / `mux_v1`) and splice id are bound
//! into both the Noise prologue and every handshake payload. The host
//! authenticates with a long-term X25519 identity (`HostIdentity`); dialers may
//! pin its public key (`HostIdentityPin`) to detect a machine-in-the-middle.
//! Transport records use `snow::TransportState` for chunks up to 32 KiB; the
//! Cell only ever sees ciphertext frames.

use std::path::Path;
use std::sync::{Arc, Mutex};

use relay_proto::e2ee::{
    E2EE_VERSION, HandshakeFrame, HandshakeMode, NOISE_CIPHERSUITE, X25519_PUBLIC_KEY_BYTES,
    handshake_payload, handshake_prologue,
};
use relay_proto::protocol::{AEAD_TAG_BYTES, MAX_PLAINTEXT_CHUNK_BYTES, MAX_SPLICE_FRAME_BYTES};
use zeroize::Zeroize;

use crate::error::SdkError;

const MAX_HANDSHAKE_MESSAGE_BYTES: usize = 4096;
const MAX_HANDSHAKE_PAYLOAD_BYTES: usize = 1024;
const IDENTITY_FILE_VERSION: &str = "v1";

/// Direction of a splice participant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum E2eeRole {
    /// Client / dialer side.
    Dialer,
    /// Host / exposed service side.
    Host,
}

fn noise_params() -> Result<snow::params::NoiseParams, SdkError> {
    NOISE_CIPHERSUITE
        .parse::<snow::params::NoiseParams>()
        .map_err(|err| SdkError::Crypto(format!("invalid noise parameters: {err}")))
}

fn map_handshake_error(err: snow::Error) -> SdkError {
    SdkError::Handshake(format!("noise handshake failed: {err}"))
}

fn map_crypto_error(err: snow::Error) -> SdkError {
    SdkError::Crypto(format!("noise transport failed: {err}"))
}

/// Long-term X25519 host identity used for Noise XX authentication.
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
    /// Generates a fresh static host identity from the OS CSPRNG.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] when key generation fails.
    pub fn generate() -> Result<Self, SdkError> {
        let params = noise_params()?;
        let keypair = snow::Builder::new(params)
            .generate_keypair()
            .map_err(map_crypto_error)?;
        Self::from_raw(&keypair.private, &keypair.public)
    }

    /// Builds an identity from hex-encoded secret and public key bytes.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] when either value is not 32 valid hex bytes.
    pub fn from_hex_parts(secret_hex: &str, public_hex: &str) -> Result<Self, SdkError> {
        let secret = decode_key(secret_hex)?;
        let public = decode_key(public_hex)?;
        Ok(Self { secret, public })
    }

    /// Loads a persisted identity file, or generates and stores a new one.
    ///
    /// # Errors
    /// Returns [`SdkError::Io`] or [`SdkError::Crypto`] when the file cannot be
    /// read, parsed or persisted.
    pub fn load_or_create(path: impl AsRef<Path>) -> Result<Self, SdkError> {
        let path = path.as_ref();
        if path.exists() {
            let contents = std::fs::read_to_string(path)?;
            return Self::from_file_contents(&contents);
        }
        let identity = Self::generate()?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, identity.to_file_contents())?;
        restrict_permissions(path)?;
        Ok(identity)
    }

    /// Returns the 32-byte public key bytes.
    #[must_use]
    pub const fn public_key_bytes(&self) -> [u8; X25519_PUBLIC_KEY_BYTES] {
        self.public
    }

    /// Returns the lowercase hex-encoded public key.
    #[must_use]
    pub fn public_key_hex(&self) -> String {
        relay_proto::hex::encode(&self.public)
    }

    fn secret_bytes(&self) -> &[u8; X25519_PUBLIC_KEY_BYTES] {
        &self.secret
    }

    fn from_raw(secret: &[u8], public: &[u8]) -> Result<Self, SdkError> {
        let secret: [u8; X25519_PUBLIC_KEY_BYTES] = secret.try_into().map_err(|_| {
            SdkError::Crypto(format!(
                "host identity secret must be {X25519_PUBLIC_KEY_BYTES} bytes"
            ))
        })?;
        let public: [u8; X25519_PUBLIC_KEY_BYTES] = public.try_into().map_err(|_| {
            SdkError::Crypto(format!(
                "host identity public key must be {X25519_PUBLIC_KEY_BYTES} bytes"
            ))
        })?;
        Ok(Self { secret, public })
    }

    fn to_file_contents(&self) -> String {
        format!(
            "{IDENTITY_FILE_VERSION}\n{}\n{}\n",
            relay_proto::hex::encode(&self.secret),
            self.public_key_hex()
        )
    }

    fn from_file_contents(contents: &str) -> Result<Self, SdkError> {
        let mut parts = contents.split_whitespace();
        let version = parts.next();
        let secret_hex = parts.next();
        let public_hex = parts.next();
        let trailing = parts.next();
        match (version, secret_hex, public_hex, trailing) {
            (Some(version), Some(secret), Some(public), None)
                if version == IDENTITY_FILE_VERSION =>
            {
                Self::from_hex_parts(secret, public)
            }
            _ => Err(SdkError::Crypto(
                "invalid host identity file format".to_owned(),
            )),
        }
    }
}

fn decode_key(encoded: &str) -> Result<[u8; X25519_PUBLIC_KEY_BYTES], SdkError> {
    let raw = relay_proto::hex::decode(encoded)
        .map_err(|err| SdkError::Crypto(format!("invalid identity hex: {err}")))?;
    let len = raw.len();
    raw.try_into().map_err(|_| {
        SdkError::Crypto(format!(
            "identity key must be {X25519_PUBLIC_KEY_BYTES} bytes, got {len}"
        ))
    })
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) -> Result<(), SdkError> {
    use std::os::unix::fs::PermissionsExt;
    let mut permissions = std::fs::metadata(path)?.permissions();
    permissions.set_mode(0o600);
    std::fs::set_permissions(path, permissions)?;
    Ok(())
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) -> Result<(), SdkError> {
    Ok(())
}

/// Expected host static identity pin for dialers.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum HostIdentityPin {
    /// Require the host to prove possession of this exact public key.
    Pinned([u8; X25519_PUBLIC_KEY_BYTES]),
    /// Development/test compatibility mode that accepts any host key.
    #[default]
    Unpinned,
}

impl HostIdentityPin {
    /// Parses a 64-character hex public key into a pinned identity.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] when the hex is malformed or not 32 bytes.
    pub fn from_hex(encoded: &str) -> Result<Self, SdkError> {
        Ok(Self::Pinned(decode_key(encoded)?))
    }

    fn verify(&self, actual: &[u8]) -> Result<(), SdkError> {
        let Self::Pinned(expected) = self else {
            return Ok(());
        };
        let actual: [u8; X25519_PUBLIC_KEY_BYTES] =
            actual.try_into().map_err(|_| SdkError::HostKeyMismatch {
                expected: relay_proto::hex::encode(expected),
                actual: relay_proto::hex::encode(actual),
            })?;
        if &actual != expected {
            return Err(SdkError::HostKeyMismatch {
                expected: relay_proto::hex::encode(expected),
                actual: relay_proto::hex::encode(&actual),
            });
        }
        Ok(())
    }
}

fn write_handshake_message(
    state: &mut snow::HandshakeState,
    payload: &[u8],
) -> Result<Vec<u8>, SdkError> {
    let mut out = vec![0_u8; MAX_HANDSHAKE_MESSAGE_BYTES];
    let len = state
        .write_message(payload, &mut out)
        .map_err(map_handshake_error)?;
    out.truncate(len);
    Ok(out)
}

fn read_handshake_message(
    state: &mut snow::HandshakeState,
    message: &[u8],
    expected_payload: &[u8],
) -> Result<(), SdkError> {
    if message.len() > MAX_SPLICE_FRAME_BYTES {
        return Err(SdkError::Handshake(format!(
            "noise handshake message of {} bytes exceeds frame limit",
            message.len()
        )));
    }
    let mut payload = vec![0_u8; MAX_HANDSHAKE_PAYLOAD_BYTES];
    let len = state
        .read_message(message, &mut payload)
        .map_err(map_handshake_error)?;
    if payload.get(..len) != Some(expected_payload) {
        return Err(SdkError::Handshake(
            "noise handshake payload does not match bound session metadata".to_owned(),
        ));
    }
    Ok(())
}

fn decode_frame_message(frame: &HandshakeFrame) -> Result<Vec<u8>, SdkError> {
    frame
        .message_bytes()
        .map_err(|err| SdkError::Handshake(format!("invalid handshake message: {err}")))
}

fn validate_frame_meta(
    frame: &HandshakeFrame,
    splice_id: &str,
    mode: HandshakeMode,
) -> Result<(), SdkError> {
    frame
        .validate(splice_id)
        .map_err(|err| SdkError::Handshake(err.to_string()))?;
    if frame.mode() != mode {
        return Err(SdkError::Handshake(format!(
            "handshake mode {:?} does not match negotiated mode {mode:?}",
            frame.mode()
        )));
    }
    Ok(())
}

/// Initiator-side Noise XX handshake state machine.
pub struct DialerHandshake {
    state: snow::HandshakeState,
    splice_id: String,
    mode: HandshakeMode,
    expected_payload: Vec<u8>,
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
    /// Starts Noise XX and produces the first `ClientHello` frame to send.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] when Noise parameters or key generation fail.
    pub fn start(splice_id: &str, mode: HandshakeMode) -> Result<(Self, HandshakeFrame), SdkError> {
        let params = noise_params()?;
        let keypair = snow::Builder::new(params.clone())
            .generate_keypair()
            .map_err(map_crypto_error)?;
        let prologue = handshake_prologue(splice_id, mode);
        let expected_payload = handshake_payload(splice_id, mode);
        let builder = snow::Builder::new(params)
            .local_private_key(&keypair.private)
            .map_err(map_handshake_error)?
            .prologue(&prologue)
            .map_err(map_handshake_error)?;
        let mut state = builder.build_initiator().map_err(map_handshake_error)?;
        let message = write_handshake_message(&mut state, &expected_payload)?;
        let frame = HandshakeFrame::ClientHello {
            version: E2EE_VERSION,
            splice_id: splice_id.to_owned(),
            public_key: relay_proto::hex::encode(&message),
            mode,
        };
        Ok((
            Self {
                state,
                splice_id: splice_id.to_owned(),
                mode,
                expected_payload,
            },
            frame,
        ))
    }

    /// Processes the host's `ServerHello`, checks the host identity pin and
    /// produces the final `ClientFinish` frame to send.
    ///
    /// # Errors
    /// Returns [`SdkError::HostKeyMismatch`] when the host static key does not
    /// match the configured pin, or [`SdkError::Handshake`] on malformed frames.
    pub fn handle_server_hello(
        mut self,
        frame: &HandshakeFrame,
        pin: &HostIdentityPin,
    ) -> Result<(Self, HandshakeFrame), SdkError> {
        if !matches!(frame, HandshakeFrame::ServerHello { .. }) {
            return Err(SdkError::Handshake(
                "expected ServerHello from host".to_owned(),
            ));
        }
        validate_frame_meta(frame, &self.splice_id, self.mode)?;
        let message = decode_frame_message(frame)?;
        read_handshake_message(&mut self.state, &message, &self.expected_payload)?;
        let remote = self.state.get_remote_static().ok_or_else(|| {
            SdkError::Handshake("host static key missing from ServerHello".to_owned())
        })?;
        pin.verify(remote)?;
        let finish_message = write_handshake_message(&mut self.state, &self.expected_payload)?;
        let finish = HandshakeFrame::ClientFinish {
            version: E2EE_VERSION,
            splice_id: self.splice_id.clone(),
            public_key: relay_proto::hex::encode(&finish_message),
            mode: self.mode,
        };
        Ok((self, finish))
    }

    /// Finalizes the handshake into transport mode.
    ///
    /// # Errors
    /// Returns [`SdkError::Handshake`] when Noise XX has not completed.
    pub fn into_session(self) -> Result<E2eeSession, SdkError> {
        let state = self
            .state
            .into_transport_mode()
            .map_err(map_handshake_error)?;
        Ok(E2eeSession::new(state, self.splice_id, self.mode))
    }
}

/// Responder-side Noise XX handshake state machine.
pub struct HostHandshake {
    state: snow::HandshakeState,
    splice_id: String,
    mode: HandshakeMode,
    expected_payload: Vec<u8>,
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
    /// Processes `ClientHello`, authenticates with `identity` and produces the
    /// `ServerHello` frame to send.
    ///
    /// # Errors
    /// Returns [`SdkError::Handshake`] on malformed frames and
    /// [`SdkError::Crypto`] on Noise failures.
    pub fn start(
        identity: &HostIdentity,
        client_hello: &HandshakeFrame,
        expected_splice_id: &str,
    ) -> Result<(Self, HandshakeFrame), SdkError> {
        if !matches!(client_hello, HandshakeFrame::ClientHello { .. }) {
            return Err(SdkError::Handshake(
                "expected ClientHello from dialer".to_owned(),
            ));
        }
        let mode = client_hello.mode();
        validate_frame_meta(client_hello, expected_splice_id, mode)?;
        let message = decode_frame_message(client_hello)?;
        let params = noise_params()?;
        let prologue = handshake_prologue(expected_splice_id, mode);
        let expected_payload = handshake_payload(expected_splice_id, mode);
        let builder = snow::Builder::new(params)
            .local_private_key(identity.secret_bytes())
            .map_err(map_handshake_error)?
            .prologue(&prologue)
            .map_err(map_handshake_error)?;
        let mut state = builder.build_responder().map_err(map_handshake_error)?;
        read_handshake_message(&mut state, &message, &expected_payload)?;
        let reply_message = write_handshake_message(&mut state, &expected_payload)?;
        let reply = HandshakeFrame::ServerHello {
            version: E2EE_VERSION,
            splice_id: expected_splice_id.to_owned(),
            public_key: relay_proto::hex::encode(&reply_message),
            mode,
        };
        Ok((
            Self {
                state,
                splice_id: expected_splice_id.to_owned(),
                mode,
                expected_payload,
            },
            reply,
        ))
    }

    /// Processes `ClientFinish` and finalizes transport mode.
    ///
    /// # Errors
    /// Returns [`SdkError::Handshake`] on malformed frames or incomplete Noise state.
    pub fn handle_client_finish(mut self, frame: &HandshakeFrame) -> Result<E2eeSession, SdkError> {
        if !matches!(frame, HandshakeFrame::ClientFinish { .. }) {
            return Err(SdkError::Handshake(
                "expected ClientFinish from dialer".to_owned(),
            ));
        }
        validate_frame_meta(frame, &self.splice_id, self.mode)?;
        let message = decode_frame_message(frame)?;
        read_handshake_message(&mut self.state, &message, &self.expected_payload)?;
        let state = self
            .state
            .into_transport_mode()
            .map_err(map_handshake_error)?;
        Ok(E2eeSession::new(state, self.splice_id, self.mode))
    }
}

/// Sending half of the Noise transport layer.
pub struct RecordSender {
    state: Arc<Mutex<snow::TransportState>>,
}

impl std::fmt::Debug for RecordSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordSender").finish_non_exhaustive()
    }
}

impl RecordSender {
    /// Encrypts one plaintext chunk into a single splice record.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] when the chunk is too large/empty or the
    /// Noise transport fails.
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
        let mut out = vec![0_u8; plaintext.len() + AEAD_TAG_BYTES];
        let len = {
            let mut state = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            state
                .write_message(plaintext, &mut out)
                .map_err(map_crypto_error)?
        };
        out.truncate(len);
        if out.len() > MAX_SPLICE_FRAME_BYTES {
            return Err(SdkError::Crypto(format!(
                "sealed record of {} bytes exceeds the {MAX_SPLICE_FRAME_BYTES} byte frame limit",
                out.len()
            )));
        }
        Ok(out)
    }
}

/// Receiving half of the Noise transport layer.
pub struct RecordReceiver {
    state: Arc<Mutex<snow::TransportState>>,
}

impl std::fmt::Debug for RecordReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RecordReceiver").finish_non_exhaustive()
    }
}

impl RecordReceiver {
    /// Decrypts one splice record.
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
        let mut out = vec![0_u8; ciphertext.len()];
        let len = {
            let mut state = match self.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            state
                .read_message(ciphertext, &mut out)
                .map_err(|err| SdkError::Crypto(format!("record authentication failed: {err}")))?
        };
        out.truncate(len);
        Ok(out)
    }
}

/// Bidirectional Noise transport session bound to one splice id.
#[derive(Debug)]
pub struct E2eeSession {
    state: Arc<Mutex<snow::TransportState>>,
    splice_id: String,
    mode: HandshakeMode,
}

impl E2eeSession {
    fn new(state: snow::TransportState, splice_id: String, mode: HandshakeMode) -> Self {
        Self {
            state: Arc::new(Mutex::new(state)),
            splice_id,
            mode,
        }
    }

    /// Splice id this session is bound to.
    #[must_use]
    pub fn splice_id(&self) -> &str {
        &self.splice_id
    }

    /// Framing mode bound into the Noise handshake metadata.
    #[must_use]
    pub fn mode(&self) -> HandshakeMode {
        self.mode
    }

    /// Seals one plaintext chunk into a single record.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] on sealing failures.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, SdkError> {
        let mut sender = RecordSender {
            state: Arc::clone(&self.state),
        };
        sender.seal(plaintext)
    }

    /// Opens one ciphertext record.
    ///
    /// # Errors
    /// Returns [`SdkError::Crypto`] on authentication or format failures.
    pub fn open(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, SdkError> {
        let mut receiver = RecordReceiver {
            state: Arc::clone(&self.state),
        };
        receiver.open(ciphertext)
    }

    /// Consumes the session into independent send and receive halves.
    #[must_use]
    pub fn into_halves(self) -> (RecordSender, RecordReceiver) {
        (
            RecordSender {
                state: Arc::clone(&self.state),
            },
            RecordReceiver { state: self.state },
        )
    }
}

#[cfg(test)]
#[path = "test/e2ee.rs"]
mod tests;
