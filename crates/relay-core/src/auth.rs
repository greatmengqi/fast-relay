//! ES256 capability tokens: key files, issuing, local verification and the
//! Cell-side verifier that follows the Director's published key set.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation};
use relay_proto::{CapabilityClaims, JwkView, JwksView, ScopeKind, TOKEN_ISSUER, TokenScope};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair as _};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{PrivatePkcs8KeyDer, SubjectPublicKeyInfoDer};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::error::CoreError;

/// File name of the signing key generated inside the data directory.
pub const GENERATED_KEY_FILE: &str = "signing-key.pem";
/// Uncompressed P-256 point: `0x04 ‖ X ‖ Y`.
const P256_POINT_BYTES: usize = 65;

/// Why a token was not accepted.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AuthError {
    /// No credential was presented.
    #[error("a bearer token is required")]
    Missing,
    /// The token is not a well-formed fast-relay token.
    #[error("malformed token: {0}")]
    Malformed(String),
    /// The signature does not verify.
    #[error("invalid token signature")]
    InvalidSignature,
    /// The token expired.
    #[error("token expired")]
    Expired,
    /// The token was issued by someone else.
    #[error("unexpected token issuer")]
    WrongIssuer,
    /// The issuer published its keys and this token's key is not among them.
    #[error("token signed by an unknown key")]
    UnknownKey,
    /// No usable key set could be obtained; the token was not judged.
    #[error("verification keys are unavailable")]
    KeysUnavailable,
    /// The token's scope does not allow the operation.
    #[error("token scope {actual} is not allowed here; expected {expected}")]
    WrongScope {
        /// Scope the operation needs.
        expected: &'static str,
        /// Scope the token carries.
        actual: ScopeKind,
    },
    /// The token is bound to another endpoint.
    #[error("token is bound to another endpoint")]
    EndpointMismatch,
    /// The token is bound to another Cell.
    #[error("token is bound to another cell")]
    WrongCell,
    /// The token was revoked.
    #[error("token revoked")]
    Revoked,
    /// Key material could not be used.
    #[error("key error: {0}")]
    Key(String),
}

/// One public verification key.
#[derive(Clone)]
pub(crate) struct VerifyKey {
    jwk: JwkView,
    decoding: DecodingKey,
}

impl VerifyKey {
    fn from_point(point: &[u8]) -> Result<Self, AuthError> {
        let (&[tag], coordinates) = point.split_at_checked(1).ok_or_else(bad_point)? else {
            return Err(bad_point());
        };
        let (x, y) = coordinates.split_at_checked(32).ok_or_else(bad_point)?;
        if tag != 0x04 || y.len() != 32 {
            return Err(bad_point());
        }
        let kid = URL_SAFE_NO_PAD
            .encode(Sha256::digest(point))
            .chars()
            .take(16)
            .collect();
        Self::from_jwk(JwkView {
            kty: "EC".into(),
            crv: "P-256".into(),
            x: URL_SAFE_NO_PAD.encode(x),
            y: URL_SAFE_NO_PAD.encode(y),
            public_key_use: "sig".into(),
            alg: "ES256".into(),
            kid,
        })
    }

    fn from_jwk(jwk: JwkView) -> Result<Self, AuthError> {
        if jwk.kty != "EC" || jwk.crv != "P-256" || jwk.alg != "ES256" || jwk.kid.is_empty() {
            return Err(AuthError::Key("only ES256 P-256 keys are supported".into()));
        }
        let decoding = DecodingKey::from_ec_components(&jwk.x, &jwk.y)
            .map_err(|error| AuthError::Key(format!("invalid public key: {error}")))?;
        Ok(Self { jwk, decoding })
    }
}

fn bad_point() -> AuthError {
    AuthError::Key("public key is not an uncompressed P-256 point".into())
}

/// Verifies `token` against `keys` and returns its claims.
fn verify_with(keys: &[VerifyKey], token: &str) -> Result<CapabilityClaims, AuthError> {
    let kid = token_kid(token)?;
    let key = keys
        .iter()
        .find(|key| key.jwk.kid == kid)
        .ok_or(AuthError::UnknownKey)?;
    let mut validation = Validation::new(Algorithm::ES256);
    validation.leeway = 0;
    validation.set_issuer(&[TOKEN_ISSUER]);
    validation.set_required_spec_claims(&["exp", "iss"]);
    let claims = jsonwebtoken::decode::<CapabilityClaims>(token, &key.decoding, &validation)
        .map(|data| data.claims)
        .map_err(|error| {
            use jsonwebtoken::errors::ErrorKind;
            // Three kinds have an answer of their own; every other kind is a token that is not well formed.
            let kind = error.kind();
            if matches!(kind, ErrorKind::ExpiredSignature) {
                AuthError::Expired
            } else if matches!(kind, ErrorKind::InvalidSignature) {
                AuthError::InvalidSignature
            } else if matches!(kind, ErrorKind::InvalidIssuer) {
                AuthError::WrongIssuer
            } else {
                AuthError::Malformed(error.to_string())
            }
        })?;
    // The library still accepts a token during the second it expires; every
    // other part of the relay treats that second as expired.
    if claims.is_expired_at(relay_proto::now_unix_ms()) {
        return Err(AuthError::Expired);
    }
    Ok(claims)
}

fn token_kid(token: &str) -> Result<String, AuthError> {
    let header = jsonwebtoken::decode_header(token)
        .map_err(|error| AuthError::Malformed(error.to_string()))?;
    if header.alg != Algorithm::ES256 {
        return Err(AuthError::Malformed("unsupported algorithm".into()));
    }
    header
        .kid
        .ok_or_else(|| AuthError::Malformed("missing key id".into()))
}

/// Signs tokens and verifies them against the signing key plus any keys still accepted.
pub struct TokenAuthority {
    encoding: EncodingKey,
    keys: Vec<VerifyKey>,
}

impl std::fmt::Debug for TokenAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TokenAuthority")
            .field("kid", &self.kid())
            .finish_non_exhaustive()
    }
}

/// Generates a fresh ES256 private key as a PKCS#8 PEM document.
///
/// # Errors
/// Returns [`AuthError::Key`] when the system random source fails.
pub fn generate_signing_key_pem() -> Result<String, AuthError> {
    let document =
        EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &SystemRandom::new())
            .map_err(|_| AuthError::Key("failed to generate a signing key".into()))?;
    Ok(pem::encode(&pem::Pem::new(
        "PRIVATE KEY",
        document.as_ref(),
    )))
}

/// Writes a private key so that it never exists with wider permissions than its owner.
///
/// # Errors
/// Returns [`CoreError`] when the file exists, cannot be written, or its
/// permissions cannot be restricted.
pub fn write_private_file(path: &Path, contents: &str) -> Result<(), CoreError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        std::fs::create_dir_all(parent)?;
    }
    let mut staged = path.as_os_str().to_owned();
    staged.push(format!(".{}.tmp", relay_proto::ids::random_id("key")));
    let staged = PathBuf::from(staged);
    let written = (|| -> Result<(), CoreError> {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&staged)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if file.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(CoreError::Config(format!(
                    "could not restrict {} to its owner",
                    path.display()
                )));
            }
        }
        // `hard_link` fails if the target exists, so a concurrent writer never replaces a key.
        std::fs::hard_link(&staged, path)?;
        Ok(())
    })();
    if let Err(error) = std::fs::remove_file(&staged)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(path = %staged.display(), error = %error, "failed to remove staged key file");
    }
    written
}

fn read_key_file(path: &Path) -> Result<String, CoreError> {
    let contents = std::fs::read_to_string(path).map_err(|error| {
        CoreError::Config(format!("cannot read key file {}: {error}", path.display()))
    })?;
    if contents.trim().is_empty() {
        return Err(CoreError::Config(format!(
            "key file {} is empty; refusing to generate a replacement",
            path.display()
        )));
    }
    Ok(contents)
}

fn public_point_of(pem: &str, path: &Path) -> Result<Vec<u8>, CoreError> {
    let invalid = |what: &str| CoreError::Config(format!("key file {}: {what}", path.display()));
    if let Ok(private) = PrivatePkcs8KeyDer::from_pem_slice(pem.as_bytes()) {
        let pair = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            private.secret_pkcs8_der(),
            &SystemRandom::new(),
        )
        .map_err(|_| invalid("not an ES256 PKCS#8 private key"))?;
        return Ok(pair.public_key().as_ref().to_vec());
    }
    let public = SubjectPublicKeyInfoDer::from_pem_slice(pem.as_bytes())
        .map_err(|_| invalid("neither a PKCS#8 private key nor a public key in PEM"))?;
    public
        .as_ref()
        .len()
        .checked_sub(P256_POINT_BYTES)
        .and_then(|start| public.as_ref().get(start..))
        .map(<[u8]>::to_vec)
        .ok_or_else(|| invalid("not a P-256 public key"))
}

impl TokenAuthority {
    /// Builds an authority from a PKCS#8 PEM signing key and PEM files of extra accepted keys.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] when any key cannot be used.
    pub fn from_pem(
        signing_key_pem: &str,
        accepted: &[(PathBuf, String)],
    ) -> Result<Self, CoreError> {
        let invalid = |what: &str| CoreError::Config(format!("signing key: {what}"));
        let private = PrivatePkcs8KeyDer::from_pem_slice(signing_key_pem.as_bytes())
            .map_err(|_| invalid("not a PKCS#8 private key in PEM"))?;
        let pair = EcdsaKeyPair::from_pkcs8(
            &ECDSA_P256_SHA256_FIXED_SIGNING,
            private.secret_pkcs8_der(),
            &SystemRandom::new(),
        )
        .map_err(|_| invalid("not an ES256 key"))?;
        let mut keys = vec![VerifyKey::from_point(pair.public_key().as_ref())?];
        for (path, pem) in accepted {
            let key = VerifyKey::from_point(&public_point_of(pem, path)?)?;
            if !keys.iter().any(|known| known.jwk.kid == key.jwk.kid) {
                keys.push(key);
            }
        }
        Ok(Self {
            encoding: EncodingKey::from_ec_der(private.secret_pkcs8_der()),
            keys,
        })
    }

    /// Loads the configured signing key, or the generated one of a single node.
    ///
    /// A configured path must hold a key: a missing or empty file is an error,
    /// never a reason to mint a new key. Only when no path is configured is a
    /// key generated, once, inside `data_dir`.
    ///
    /// # Errors
    /// Returns [`CoreError`] when a key file is missing, empty, unreadable or invalid.
    pub fn load(
        signing_key_path: Option<&Path>,
        data_dir: &Path,
        verify_key_paths: &[String],
    ) -> Result<Self, CoreError> {
        let signing_pem = match signing_key_path {
            Some(path) => read_key_file(path)?,
            None => {
                let path = data_dir.join(GENERATED_KEY_FILE);
                if !path.exists() {
                    match write_private_file(&path, &generate_signing_key_pem()?) {
                        Ok(()) => tracing::info!(path = %path.display(), "generated a signing key"),
                        // Another process of the same node won the race; use its key.
                        Err(CoreError::Io(error))
                            if error.kind() == std::io::ErrorKind::AlreadyExists => {}
                        Err(error) => return Err(error),
                    }
                }
                read_key_file(&path)?
            }
        };
        let accepted = verify_key_paths
            .iter()
            .map(|path| Ok((PathBuf::from(path), read_key_file(Path::new(path))?)))
            .collect::<Result<Vec<_>, CoreError>>()?;
        Self::from_pem(&signing_pem, &accepted)
    }

    /// Key id of the signing key.
    #[must_use]
    pub fn kid(&self) -> &str {
        self.keys.first().map_or("", |key| key.jwk.kid.as_str())
    }

    /// Published key set: the signing key first, then keys still accepted.
    #[must_use]
    pub fn jwks(&self) -> JwksView {
        JwksView {
            keys: self.keys.iter().map(|key| key.jwk.clone()).collect(),
        }
    }

    /// Signs a token for `scope` that expires `ttl_secs` from now.
    ///
    /// # Errors
    /// Returns [`AuthError::Key`] when signing fails.
    pub fn issue(
        &self,
        scope: TokenScope,
        subject: &str,
        ttl_secs: u64,
    ) -> Result<(String, CapabilityClaims), AuthError> {
        let now = relay_proto::now_unix_ms() / 1_000;
        let claims = CapabilityClaims {
            iss: TOKEN_ISSUER.to_owned(),
            sub: subject.to_owned(),
            iat: now,
            exp: now.saturating_add(ttl_secs),
            jti: relay_proto::ids::random_id("tok"),
            scope,
        };
        self.sign(&claims).map(|token| (token, claims))
    }

    /// Signs exactly `claims`.
    ///
    /// # Errors
    /// Returns [`AuthError::Key`] when signing fails.
    pub fn sign(&self, claims: &CapabilityClaims) -> Result<String, AuthError> {
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(self.kid().to_owned());
        jsonwebtoken::encode(&header, claims, &self.encoding)
            .map_err(|error| AuthError::Key(format!("failed to sign token: {error}")))
    }

    /// Verifies a token against the signing key and every accepted key.
    ///
    /// # Errors
    /// Returns why the token was not accepted.
    pub fn verify(&self, token: &str) -> Result<CapabilityClaims, AuthError> {
        verify_with(&self.keys, token)
    }
}

/// Timing of the Cell-side key follower.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JwksSettings {
    /// Longest a fetched set is trusted while no newer one can be fetched.
    pub max_stale: Duration,
    /// Pause between fetches after a failure, once a set is cached.
    pub retry_cooldown: Duration,
    /// Interval of the background refresh.
    pub refresh_interval: Duration,
    /// First retry delay while no set was ever fetched.
    pub initial_backoff_min: Duration,
    /// Longest retry delay while no set was ever fetched.
    pub initial_backoff_max: Duration,
    /// Deadline of one fetch.
    pub request_timeout: Duration,
    /// A set fetched this recently is not fetched again for an unknown key id.
    pub min_refetch_interval: Duration,
}

/// Whether a key set was ever obtained. Keeping the two cases apart is what
/// lets a Cell that started before its Director retry quickly, while a Cell
/// that already holds keys backs off for the full cooldown.
#[derive(Clone)]
enum JwksState {
    Unloaded {
        retry_at: Option<Instant>,
        backoff: Duration,
    },
    Loaded {
        keys: Arc<[VerifyKey]>,
        fetched_at: Instant,
        failed_at: Option<Instant>,
    },
}

/// Verifies tokens against the key set a Director publishes at `/v1/jwks.json`.
pub struct JwksVerifier {
    url: String,
    http: reqwest::Client,
    settings: JwksSettings,
    state: Mutex<JwksState>,
    fetching: tokio::sync::Mutex<()>,
    warned_at: Mutex<Option<Instant>>,
}

impl std::fmt::Debug for JwksVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JwksVerifier")
            .field("url", &self.url)
            .finish_non_exhaustive()
    }
}

impl JwksVerifier {
    /// Creates a verifier that has not fetched anything yet.
    #[must_use]
    pub fn new(director_url: &str, http: reqwest::Client, settings: JwksSettings) -> Self {
        Self {
            url: format!("{}/v1/jwks.json", director_url.trim_end_matches('/')),
            http,
            settings,
            state: Mutex::new(JwksState::Unloaded {
                retry_at: None,
                backoff: settings.initial_backoff_min,
            }),
            fetching: tokio::sync::Mutex::new(()),
            warned_at: Mutex::new(None),
        }
    }

    fn state(&self) -> JwksState {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Whether a key set is cached and still within its trust window.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        match self.state() {
            JwksState::Unloaded { .. } => false,
            JwksState::Loaded { fetched_at, .. } => fetched_at.elapsed() <= self.settings.max_stale,
        }
    }

    /// Verifies a token, fetching keys when the cached set cannot judge it.
    ///
    /// # Errors
    /// Returns [`AuthError::KeysUnavailable`] when nothing could be decided, and
    /// the specific refusal otherwise.
    pub async fn verify(&self, token: &str) -> Result<CapabilityClaims, AuthError> {
        let kid = token_kid(token)?;
        let mut fetched_here = false;
        loop {
            let (keys, fetched_at, failed_at) = match self.state() {
                JwksState::Loaded {
                    keys,
                    fetched_at,
                    failed_at,
                } => (keys, fetched_at, failed_at),
                JwksState::Unloaded { retry_at, .. } => {
                    let due = retry_at.is_none_or(|at| Instant::now() >= at);
                    if fetched_here || !due || !self.fetch().await {
                        return Err(AuthError::KeysUnavailable);
                    }
                    fetched_here = true;
                    continue;
                }
            };
            let stale = fetched_at.elapsed() > self.settings.max_stale;
            let known = keys.iter().any(|key| key.jwk.kid == kid);
            if known && !stale {
                return verify_with(&keys, token);
            }
            let cooling = failed_at.is_some_and(|at| at.elapsed() < self.settings.retry_cooldown);
            let just_fetched = fetched_at.elapsed() < self.settings.min_refetch_interval;
            if !fetched_here && !cooling && (!just_fetched || stale) && self.fetch().await {
                fetched_here = true;
                continue;
            }
            // No fresher set could be obtained. A set the Director did serve that
            // lacks the key is an answer; a failed fetch leaves the token unjudged.
            let unjudged = stale
                || matches!(
                    self.state(),
                    JwksState::Loaded {
                        failed_at: Some(_),
                        ..
                    }
                );
            return Err(if unjudged {
                AuthError::KeysUnavailable
            } else {
                AuthError::UnknownKey
            });
        }
    }

    /// Fetches the key set once, sharing the request between concurrent callers.
    /// Returns whether a usable set is now cached from this or a concurrent fetch.
    async fn fetch(&self) -> bool {
        let asked_at = Instant::now();
        let _single = self.fetching.lock().await;
        if let JwksState::Loaded { fetched_at, .. } = self.state()
            && fetched_at >= asked_at
        {
            return true;
        }
        let fetched = self.request().await;
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        match fetched {
            Ok(keys) => {
                *state = JwksState::Loaded {
                    keys,
                    fetched_at: Instant::now(),
                    failed_at: None,
                };
                true
            }
            Err(reason) => {
                let (next, quiet_for) = match &*state {
                    JwksState::Unloaded { backoff, .. } => (
                        JwksState::Unloaded {
                            retry_at: Some(Instant::now() + *backoff),
                            backoff: backoff
                                .saturating_mul(2)
                                .min(self.settings.initial_backoff_max),
                        },
                        self.settings.initial_backoff_max.saturating_mul(5),
                    ),
                    JwksState::Loaded {
                        keys, fetched_at, ..
                    } => (
                        JwksState::Loaded {
                            keys: Arc::clone(keys),
                            fetched_at: *fetched_at,
                            failed_at: Some(Instant::now()),
                        },
                        self.settings.retry_cooldown,
                    ),
                };
                *state = next;
                drop(state);
                self.warn_throttled(&reason, quiet_for);
                false
            }
        }
    }

    fn warn_throttled(&self, reason: &str, quiet_for: Duration) {
        let mut warned_at = self
            .warned_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if warned_at.is_none_or(|at| at.elapsed() >= quiet_for) {
            *warned_at = Some(Instant::now());
            tracing::warn!(url = %self.url, reason, "could not fetch verification keys");
        }
    }

    /// One request. A response that is not a well-formed, non-empty ES256 key
    /// set is a failure, so it never replaces the last good set.
    async fn request(&self) -> Result<Arc<[VerifyKey]>, String> {
        let response = self
            .http
            .get(&self.url)
            .timeout(self.settings.request_timeout)
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    "timeout".to_owned()
                } else {
                    "unreachable".to_owned()
                }
            })?;
        if !response.status().is_success() {
            return Err(format!("status {}", response.status().as_u16()));
        }
        let set: JwksView = response
            .json()
            .await
            .map_err(|_| "malformed key set".to_owned())?;
        let keys = set
            .keys
            .into_iter()
            .map(VerifyKey::from_jwk)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|_| "unusable key in set".to_owned())?;
        if keys.is_empty() {
            Err("empty key set".to_owned())
        } else {
            Ok(keys.into())
        }
    }

    /// Keeps the key set fresh until `cancel` fires, so a Cell that verifies
    /// nothing for a while still follows key rotations and stays ready.
    pub async fn run_refresher(self: Arc<Self>, cancel: CancellationToken) {
        loop {
            let wait = match self.state() {
                JwksState::Unloaded { retry_at, .. } => retry_at.map_or(Duration::ZERO, |at| {
                    at.saturating_duration_since(Instant::now())
                }),
                JwksState::Loaded {
                    fetched_at,
                    failed_at,
                    ..
                } => match failed_at {
                    Some(at) => self.settings.retry_cooldown.saturating_sub(at.elapsed()),
                    None => self
                        .settings
                        .refresh_interval
                        .saturating_sub(fetched_at.elapsed()),
                },
            };
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(wait) => {}
            }
            self.fetch().await;
        }
    }
}

/// How a role verifies tokens.
#[derive(Debug, Clone)]
pub enum TokenVerifier {
    /// With the signing authority itself (director and combined roles).
    Local(Arc<TokenAuthority>),
    /// Against the Director's published keys (cell role).
    Jwks(Arc<JwksVerifier>),
}

impl TokenVerifier {
    /// Verifies a token.
    ///
    /// # Errors
    /// Returns why the token was not accepted.
    pub async fn verify(&self, token: &str) -> Result<CapabilityClaims, AuthError> {
        match self {
            Self::Local(authority) => authority.verify(token),
            Self::Jwks(verifier) => verifier.verify(token).await,
        }
    }

    /// Whether tokens can currently be judged.
    #[must_use]
    pub fn is_ready(&self) -> bool {
        match self {
            Self::Local(_) => true,
            Self::Jwks(verifier) => verifier.is_ready(),
        }
    }
}

#[cfg(test)]
#[path = "test/auth.rs"]
mod tests;
