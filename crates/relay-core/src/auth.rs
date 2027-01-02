//! ES256 capability tokens, JWKS publication and JWKS-based verification.
//!
//! The Director owns an ES256 signing key persisted in `<data_dir>/signing-key.pem`
//! and publishes the corresponding public key as a JWK set on `/v1/jwks.json`.
//! Standalone Cells fetch that JWK set and verify tokens offline; lease
//! revocation is checked against the Director at splice time.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jsonwebtoken::jwk::{
    AlgorithmParameters, CommonParameters, EllipticCurve, EllipticCurveKeyParameters,
    EllipticCurveKeyType, Jwk, JwkSet, KeyAlgorithm, PublicKeyUse,
};
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, decode_header, encode,
};
use relay_proto::{
    CapabilityClaims, JwkView, JwksView, TOKEN_ISSUER, TokenScope, hex, ids::random_id, now_unix_ms,
};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use sha2::{Digest, Sha256};
use tokio::sync::Mutex as AsyncMutex;

use crate::error::CoreError;
use crate::metrics::Metrics;

/// Header carrying the shared Director ↔ Cell internal secret.
pub const INTERNAL_SECRET_HEADER: &str = "x-fast-relay-internal";
/// Header carrying an optional operator admin secret.
pub const ADMIN_SECRET_HEADER: &str = "x-fast-relay-admin-secret";

/// Errors produced while minting or verifying capability tokens.
#[derive(Debug, thiserror::Error)]
pub enum AuthError {
    /// Signature, format, issuer or expiry validation failed.
    #[error("invalid token: {0}")]
    InvalidToken(String),
    /// The token scope does not grant the attempted operation.
    #[error("wrong token scope: expected {:?}, got {:?}", expected, got)]
    WrongScope {
        /// Required scope.
        expected: TokenScope,
        /// Scope carried by the token.
        got: TokenScope,
    },
    /// The token is not bound to an endpoint.
    #[error("token is not bound to an endpoint")]
    MissingEndpoint,
    /// The token is bound to a different endpoint.
    #[error("token is bound to endpoint {got}, not {expected}")]
    EndpointMismatch {
        /// Endpoint requested by the caller.
        expected: String,
        /// Endpoint embedded in the token.
        got: String,
    },
    /// The token is bound to a different Cell.
    #[error("token is bound to cell {got}, not {expected}")]
    CellMismatch {
        /// Cell handling the request.
        expected: String,
        /// Cell embedded in the token.
        got: String,
    },
    /// The Director JWKS endpoint could not be fetched.
    #[error("jwks unavailable: {0}")]
    JwksUnavailable(String),
    /// Key generation, parsing or signing failed.
    #[error("crypto error: {0}")]
    Crypto(String),
}

/// Local ES256 signing authority (Director / combined / CLI token issuer).
pub struct TokenAuthority {
    kid: String,
    encoding: EncodingKey,
    verify_keys: BTreeMap<String, DecodingKey>,
    jwks: JwkSet,
    public_jwks: JwksView,
}

struct ParsedKey {
    kid: String,
    decoding: DecodingKey,
    encoding: Option<EncodingKey>,
    jwk: Jwk,
    view: JwkView,
}

fn parse_private_key_pem(pem: &str) -> Result<ParsedKey, AuthError> {
    let der = pem_decode(pem)?;
    parse_private_key_der(&der).map(|mut key| {
        key.encoding = Some(EncodingKey::from_ec_der(&der));
        key
    })
}

fn parse_private_key_der(der: &[u8]) -> Result<ParsedKey, AuthError> {
    let rng = SystemRandom::new();
    let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der, &rng)
        .map_err(|err| AuthError::Crypto(format!("invalid P-256 PKCS#8 key: {err}")))?;
    key_from_public_point(key_pair.public_key().as_ref(), None)
}

fn parse_verify_key_pem(pem: &str) -> Result<ParsedKey, AuthError> {
    let der = pem_decode(pem)?;
    if let Ok(private_key) = parse_private_key_der(&der) {
        return Ok(private_key);
    }
    let Some(point) = extract_uncompressed_point(&der) else {
        return Err(AuthError::Crypto(
            "verify key must be a P-256 PKCS#8 private key or SPKI public key PEM".into(),
        ));
    };
    key_from_public_point(point, None)
}

fn extract_uncompressed_point(der: &[u8]) -> Option<&[u8]> {
    if der.len() >= 65 && der.get(der.len() - 65) == Some(&0x04) {
        der.get(der.len() - 65..)
    } else {
        None
    }
}

fn key_from_public_point(
    public: &[u8],
    encoding: Option<EncodingKey>,
) -> Result<ParsedKey, AuthError> {
    if public.len() != 65 || public.first() != Some(&0x04) {
        return Err(AuthError::Crypto("unexpected public key encoding".into()));
    }
    let Some(rest) = public.strip_prefix(&[0x04]) else {
        return Err(AuthError::Crypto("unexpected public key encoding".into()));
    };
    let Some((x_bytes, y_bytes)) = rest.split_at_checked(32) else {
        return Err(AuthError::Crypto("unexpected public key encoding".into()));
    };
    if y_bytes.len() != 32 {
        return Err(AuthError::Crypto("unexpected public key encoding".into()));
    }
    let x = URL_SAFE_NO_PAD.encode(x_bytes);
    let y = URL_SAFE_NO_PAD.encode(y_bytes);
    let digest = Sha256::digest(public);
    let kid_bytes: Vec<u8> = digest.iter().take(8).copied().collect();
    let kid = format!("fr-{}", hex::encode(&kid_bytes));
    let decoding = DecodingKey::from_ec_components(&x, &y)
        .map_err(|err| AuthError::Crypto(err.to_string()))?;
    let view = JwkView {
        kty: "EC".to_owned(),
        crv: "P-256".to_owned(),
        x: x.clone(),
        y: y.clone(),
        public_key_use: "sig".to_owned(),
        alg: "ES256".to_owned(),
        kid: kid.clone(),
    };
    let jwk = Jwk {
        common: CommonParameters {
            public_key_use: Some(PublicKeyUse::Signature),
            key_operations: None,
            key_algorithm: Some(KeyAlgorithm::ES256),
            key_id: Some(kid.clone()),
            x509_url: None,
            x509_chain: None,
            x509_sha1_fingerprint: None,
            x509_sha256_fingerprint: None,
        },
        algorithm: AlgorithmParameters::EllipticCurve(EllipticCurveKeyParameters {
            key_type: EllipticCurveKeyType::EC,
            curve: EllipticCurve::P256,
            x,
            y,
        }),
    };
    Ok(ParsedKey {
        kid,
        decoding,
        encoding,
        jwk,
        view,
    })
}

pub(crate) fn split_pem_blocks(text: &str) -> Vec<String> {
    let mut blocks = Vec::new();
    let mut current = String::new();
    let mut inside = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("-----BEGIN ") {
            current.clear();
            inside = true;
            current.push_str(trimmed);
            current.push('\n');
        } else if inside {
            current.push_str(trimmed);
            current.push('\n');
            if trimmed.starts_with("-----END ") {
                blocks.push(std::mem::take(&mut current));
                inside = false;
            }
        }
    }
    if blocks.is_empty() && !text.trim().is_empty() {
        blocks.push(text.to_owned());
    }
    blocks
}

impl TokenAuthority {
    /// Loads `<data_dir>/signing-key.pem` or generates a fresh P-256 key if absent.
    ///
    /// # Errors
    /// Returns [`CoreError`] when the directory or key file cannot be read/written
    /// or the key material is invalid.
    pub fn load_or_generate(data_dir: &Path) -> Result<Self, CoreError> {
        fs::create_dir_all(data_dir)?;
        let path = data_dir.join("signing-key.pem");
        if path.exists() {
            let pem = fs::read_to_string(&path)?;
            return Ok(Self::from_pem(&pem)?);
        }
        let rng = SystemRandom::new();
        let document = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .map_err(|err| AuthError::Crypto(err.to_string()))?;
        let pem = pem_encode("PRIVATE KEY", document.as_ref());
        fs::write(&path, &pem)?;
        restrict_permissions(&path);
        Ok(Self::from_pem(&pem)?)
    }

    /// Loads signing material from explicit configuration, falling back to the
    /// data directory generated key for single-node development deployments.
    ///
    /// # Errors
    /// Returns [`CoreError`] when files cannot be read or PEM material is invalid.
    pub fn load_configured(
        data_dir: &Path,
        signing_key_path: Option<&Path>,
        signing_key_pem: Option<&str>,
        verify_key_paths: &[PathBuf],
        verify_keys_pem: Option<&str>,
    ) -> Result<Self, CoreError> {
        let primary_pem = match (signing_key_pem, signing_key_path) {
            (Some(pem), _) if !pem.trim().is_empty() => pem.to_owned(),
            (_, Some(path)) => fs::read_to_string(path).map_err(|err| {
                CoreError::Config(format!(
                    "failed to read signing key {}: {err}",
                    path.display()
                ))
            })?,
            _ => String::new(),
        };
        let mut extras = Vec::new();
        for path in verify_key_paths {
            let text = fs::read_to_string(path).map_err(|err| {
                CoreError::Config(format!(
                    "failed to read verify key {}: {err}",
                    path.display()
                ))
            })?;
            extras.extend(split_pem_blocks(&text));
        }
        if let Some(pem) = verify_keys_pem {
            extras.extend(split_pem_blocks(pem));
        }
        if primary_pem.trim().is_empty() {
            let authority = Self::load_or_generate(data_dir)?;
            return authority.with_verify_pems(&extras).map_err(CoreError::from);
        }
        let authority = Self::from_pems(&primary_pem, &extras)?;
        Ok(authority)
    }

    /// Loads a P-256 PKCS#8 private key from PEM text.
    ///
    /// # Errors
    /// Returns [`AuthError::Crypto`] when the PEM or key is invalid.
    pub fn from_pem(pem: &str) -> Result<Self, AuthError> {
        Self::from_pems(pem, &[])
    }

    /// Loads a primary signing key plus additional historical verification keys.
    ///
    /// # Errors
    /// Returns [`AuthError::Crypto`] when any PEM block is invalid.
    pub fn from_pems(primary_pem: &str, verify_pems: &[String]) -> Result<Self, AuthError> {
        let primary = parse_private_key_pem(primary_pem)?;
        Self::from_parsed(primary)?.with_verify_pems(verify_pems)
    }

    fn from_parsed(primary: ParsedKey) -> Result<Self, AuthError> {
        let encoding = primary
            .encoding
            .ok_or_else(|| AuthError::Crypto("signing key is missing private material".into()))?;
        let kid = primary.kid;
        let mut verify_keys = BTreeMap::new();
        verify_keys.insert(kid.clone(), primary.decoding);
        Ok(Self {
            kid,
            encoding,
            verify_keys,
            jwks: JwkSet {
                keys: vec![primary.jwk],
            },
            public_jwks: JwksView {
                keys: vec![primary.view],
            },
        })
    }

    /// Adds additional verification-only public/private keys to the JWKS and
    /// local verifier without changing the active signing key.
    ///
    /// # Errors
    /// Returns [`AuthError::Crypto`] when a verification key cannot be parsed.
    pub fn with_verify_pems(mut self, verify_pems: &[String]) -> Result<Self, AuthError> {
        for pem in verify_pems {
            if pem.trim().is_empty() {
                continue;
            }
            let parsed = parse_verify_key_pem(pem)?;
            if self.verify_keys.contains_key(&parsed.kid) {
                continue;
            }
            self.verify_keys.insert(parsed.kid, parsed.decoding);
            self.jwks.keys.push(parsed.jwk);
            self.public_jwks.keys.push(parsed.view);
        }
        Ok(self)
    }

    /// Returns the public JWK set for `/v1/jwks.json`.
    #[must_use]
    pub fn jwks(&self) -> &JwkSet {
        &self.jwks
    }

    /// Returns the TypeScript-exported public JWK document for `/v1/jwks.json`.
    #[must_use]
    pub fn public_jwks(&self) -> &JwksView {
        &self.public_jwks
    }

    /// Key id embedded in token headers and JWKs.
    #[must_use]
    pub fn kid(&self) -> &str {
        &self.kid
    }

    /// Signs arbitrary claims as an ES256 JWT.
    ///
    /// # Errors
    /// Returns [`AuthError::Crypto`] when signing fails.
    pub fn sign_claims(&self, claims: &CapabilityClaims) -> Result<String, AuthError> {
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(self.kid.clone());
        encode(&header, claims, &self.encoding).map_err(|err| AuthError::Crypto(err.to_string()))
    }

    /// Mints a new short-lived capability token.
    ///
    /// # Errors
    /// Returns [`AuthError::Crypto`] when signing fails.
    pub fn issue_token(
        &self,
        scope: TokenScope,
        subject: &str,
        endpoint: Option<&str>,
        ttl_secs: u64,
    ) -> Result<(String, CapabilityClaims), AuthError> {
        let now_secs = now_unix_ms() / 1000;
        let claims = CapabilityClaims {
            iss: TOKEN_ISSUER.to_owned(),
            sub: subject.to_owned(),
            iat: now_secs,
            exp: now_secs.saturating_add(ttl_secs),
            jti: random_id("tok"),
            scope,
            endpoint: endpoint.map(str::to_owned),
            cell_id: None,
            route_epoch: None,
        };
        let token = self.sign_claims(&claims)?;
        Ok((token, claims))
    }

    /// Verifies a token against the active or historical public keys.
    ///
    /// # Errors
    /// Returns [`AuthError::InvalidToken`] when the token is malformed, expired,
    /// signed by another key or carries the wrong algorithm/issuer.
    pub fn verify(&self, token: &str) -> Result<CapabilityClaims, AuthError> {
        let header =
            decode_header(token).map_err(|err| AuthError::InvalidToken(err.to_string()))?;
        ensure_es256(&header.alg)?;
        let decoding = match header.kid.as_deref() {
            Some(kid) => self
                .verify_keys
                .get(kid)
                .ok_or_else(|| AuthError::InvalidToken(format!("unknown kid {kid}")))?,
            None => self
                .verify_keys
                .get(&self.kid)
                .ok_or_else(|| AuthError::InvalidToken("missing primary key".into()))?,
        };
        decode_and_validate(token, decoding)
    }
}

fn ensure_es256(alg: &Algorithm) -> Result<(), AuthError> {
    if *alg == Algorithm::ES256 {
        Ok(())
    } else {
        Err(AuthError::InvalidToken(format!(
            "unsupported algorithm: {alg:?}"
        )))
    }
}

fn token_validation() -> Validation {
    let mut validation = Validation::new(Algorithm::ES256);
    validation.leeway = 0;
    validation.validate_aud = false;
    validation.set_issuer(&[TOKEN_ISSUER]);
    validation.set_required_spec_claims(&["exp", "iss", "sub", "jti"]);
    validation
}

fn decode_and_validate(token: &str, key: &DecodingKey) -> Result<CapabilityClaims, AuthError> {
    let data = decode::<CapabilityClaims>(token, key, &token_validation())
        .map_err(|err| AuthError::InvalidToken(err.to_string()))?;
    if data.claims.iss != TOKEN_ISSUER {
        return Err(AuthError::InvalidToken("unexpected issuer".into()));
    }
    Ok(data.claims)
}

fn pem_encode(label: &str, der: &[u8]) -> String {
    let encoded = STANDARD.encode(der);
    let mut out = format!("-----BEGIN {label}-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        out.push_str(&String::from_utf8_lossy(chunk));
        out.push('\n');
    }
    out.push_str(&format!("-----END {label}-----\n"));
    out
}

fn pem_decode(pem: &str) -> Result<Vec<u8>, AuthError> {
    let mut body = String::new();
    let mut in_body = false;
    for line in pem.lines() {
        let line = line.trim();
        if line.starts_with("-----BEGIN ") {
            in_body = true;
            continue;
        }
        if line.starts_with("-----END ") {
            break;
        }
        if in_body {
            body.push_str(line);
        }
    }
    if body.is_empty() {
        return Err(AuthError::Crypto("empty or malformed PEM".into()));
    }
    STANDARD
        .decode(body.as_bytes())
        .map_err(|err| AuthError::Crypto(format!("invalid PEM base64: {err}")))
}

#[cfg(unix)]
fn restrict_permissions(path: &Path) {
    use std::os::unix::fs::PermissionsExt;
    if let Err(err) = fs::set_permissions(path, fs::Permissions::from_mode(0o600)) {
        tracing::warn!(
            error = %err,
            path = %path.display(),
            "failed to restrict signing key permissions"
        );
    }
}

#[cfg(not(unix))]
fn restrict_permissions(_path: &Path) {}

/// Ensures the token scope matches the required capability.
///
/// # Errors
/// Returns [`AuthError::WrongScope`] on mismatch.
pub fn require_scope(claims: &CapabilityClaims, expected: TokenScope) -> Result<(), AuthError> {
    if claims.scope != expected {
        return Err(AuthError::WrongScope {
            expected,
            got: claims.scope,
        });
    }
    Ok(())
}

/// Ensures the token is bound to the requested endpoint.
///
/// # Errors
/// Returns [`AuthError::MissingEndpoint`] or [`AuthError::EndpointMismatch`].
pub fn require_endpoint(claims: &CapabilityClaims, expected: &str) -> Result<(), AuthError> {
    let Some(got) = claims.endpoint.as_deref() else {
        return Err(AuthError::MissingEndpoint);
    };
    if got != expected {
        return Err(AuthError::EndpointMismatch {
            expected: expected.to_owned(),
            got: got.to_owned(),
        });
    }
    Ok(())
}

/// Ensures the token cell binding (if present) matches the serving Cell.
///
/// # Errors
/// Returns [`AuthError::CellMismatch`] on mismatch.
pub fn require_cell(claims: &CapabilityClaims, expected: &str) -> Result<(), AuthError> {
    if let Some(got) = claims.cell_id.as_deref()
        && got != expected
    {
        return Err(AuthError::CellMismatch {
            expected: expected.to_owned(),
            got: got.to_owned(),
        });
    }
    Ok(())
}

/// Constant-time byte comparison for shared secrets.
#[must_use]
pub fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0_u8;
    for (a, b) in left.iter().zip(right.iter()) {
        diff |= a ^ b;
    }
    diff == 0
}

/// Default stale-if-error grace window for cached JWKS verification.
pub const DEFAULT_JWKS_MAX_STALE: Duration =
    Duration::from_millis(crate::config::DEFAULT_JWKS_MAX_STALE_MS);
/// Default cooldown between failed JWKS refresh attempts.
pub const DEFAULT_JWKS_FETCH_RETRY_AFTER: Duration =
    Duration::from_millis(crate::config::DEFAULT_JWKS_FETCH_RETRY_AFTER_MS);
/// Default periodic JWKS refresh interval.
pub const DEFAULT_JWKS_REFRESH_INTERVAL: Duration =
    Duration::from_millis(crate::config::DEFAULT_JWKS_REFRESH_INTERVAL_MS);

#[derive(Default)]
struct CachedJwks {
    keys: HashMap<String, Arc<DecodingKey>>,
    first_kid: Option<String>,
    last_success: Option<Instant>,
    retry_after_until: Option<Instant>,
    unknown_kid_refresh_at: Option<Instant>,
}

fn select_cached_key(cache: &CachedJwks, kid: Option<&str>) -> Option<Arc<DecodingKey>> {
    match kid {
        Some(kid) => cache.keys.get(kid).cloned(),
        None => cache
            .first_kid
            .as_ref()
            .and_then(|first| cache.keys.get(first).cloned()),
    }
}

/// Fetches and caches the Director's public JWK set for offline token verification.
///
/// The full key map is cached by `kid`. Successful JWKS responses that omit a
/// requested `kid` fail closed immediately; only network/5xx fetch failures may
/// fall back to cached keys inside the bounded `max_stale` window.
pub struct JwksVerifier {
    jwks_url: String,
    http: reqwest::Client,
    refresh_interval: Duration,
    max_stale: Duration,
    fetch_retry_after: Duration,
    cache: AsyncMutex<CachedJwks>,
    fetch_lock: AsyncMutex<()>,
    last_warn: std::sync::Mutex<Option<Instant>>,
    metrics: Option<Arc<Metrics>>,
}

impl JwksVerifier {
    /// Creates a verifier pointing at `<director_url>/v1/jwks.json`.
    #[must_use]
    pub fn new(director_url: &str, http: reqwest::Client) -> Self {
        let base = director_url.trim_end_matches('/');
        Self {
            jwks_url: format!("{base}/v1/jwks.json"),
            http,
            refresh_interval: DEFAULT_JWKS_REFRESH_INTERVAL,
            max_stale: DEFAULT_JWKS_MAX_STALE,
            fetch_retry_after: DEFAULT_JWKS_FETCH_RETRY_AFTER,
            cache: AsyncMutex::new(CachedJwks::default()),
            fetch_lock: AsyncMutex::new(()),
            last_warn: std::sync::Mutex::new(None),
            metrics: None,
        }
    }

    /// Attaches a metrics registry for refresh failure counters.
    #[must_use]
    pub fn with_metrics(mut self, metrics: Arc<Metrics>) -> Self {
        self.metrics = Some(metrics);
        self
    }

    /// Sets how long cached keys remain usable while refreshes fail.
    #[must_use]
    pub const fn with_max_stale(mut self, max_stale: Duration) -> Self {
        self.max_stale = max_stale;
        self
    }

    /// Sets the cooldown between failed refresh attempts.
    #[must_use]
    pub const fn with_fetch_retry_after(mut self, retry_after: Duration) -> Self {
        self.fetch_retry_after = retry_after;
        self
    }

    /// Sets the periodic refresh interval for cached keys.
    #[must_use]
    pub const fn with_refresh_interval(mut self, refresh_interval: Duration) -> Self {
        self.refresh_interval = refresh_interval;
        self
    }

    fn refresh_due_threshold(&self) -> Duration {
        self.refresh_interval.min(self.max_stale / 2)
    }

    fn refresh_due(&self, now: Instant, last_success: Option<Instant>) -> bool {
        last_success
            .is_none_or(|instant| now.duration_since(instant) >= self.refresh_due_threshold())
    }

    /// Refreshes JWKS when the cache is empty or a periodic/rotation refresh is due.
    pub async fn warm_up(&self) {
        let now = Instant::now();
        if !self.should_refresh(now).await {
            return;
        }
        let _fetch_guard = self.fetch_lock.lock().await;
        let now = Instant::now();
        if !self.should_refresh(now).await {
            return;
        }
        self.refresh_locked(now).await;
    }

    async fn should_refresh(&self, now: Instant) -> bool {
        let guard = self.cache.lock().await;
        if guard.retry_after_until.is_some_and(|until| until > now) {
            return false;
        }
        guard.keys.is_empty() || self.refresh_due(now, guard.last_success)
    }

    async fn refresh_locked(&self, now: Instant) {
        match self.fetch_keyset().await {
            Ok(cache) => {
                self.store_success(cache, now).await;
            }
            Err(err) => {
                let mut guard = self.cache.lock().await;
                guard.retry_after_until = Some(now + self.fetch_retry_after);
                drop(guard);
                self.report_failure(now, &err, false);
            }
        }
    }

    /// Returns whether cached public keys are usable right now.
    pub async fn is_ready(&self) -> bool {
        let now = Instant::now();
        let guard = self.cache.lock().await;
        !guard.keys.is_empty()
            && guard
                .last_success
                .is_some_and(|instant| now.duration_since(instant) <= self.max_stale)
    }

    /// Verifies a token using cached JWKs, refreshing on expiry/unknown kid.
    ///
    /// # Errors
    /// Returns [`AuthError::InvalidToken`], [`AuthError::JwksUnavailable`] or
    /// check-related auth errors.
    pub async fn verify(&self, token: &str) -> Result<CapabilityClaims, AuthError> {
        let header =
            decode_header(token).map_err(|err| AuthError::InvalidToken(err.to_string()))?;
        ensure_es256(&header.alg)?;
        let key = self.resolve_key(header.kid.as_deref()).await?;
        decode_and_validate(token, &key)
    }

    async fn early_decision(
        &self,
        kid: Option<&str>,
        now: Instant,
    ) -> Option<Result<Arc<DecodingKey>, AuthError>> {
        let guard = self.cache.lock().await;
        let key = select_cached_key(&guard, kid);
        if guard.retry_after_until.is_some_and(|until| until > now) {
            return Some(self.stale_or_unavailable(
                key,
                guard.last_success,
                now,
                "jwks refresh cooldown active".to_owned(),
            ));
        }
        if let Some(key) = key {
            if !self.refresh_due(now, guard.last_success) {
                return Some(Ok(key));
            }
            return None;
        }
        if !guard.keys.is_empty()
            && guard
                .unknown_kid_refresh_at
                .is_some_and(|at| now.duration_since(at) < self.fetch_retry_after)
        {
            let target = kid.unwrap_or("<default>");
            return Some(Err(AuthError::InvalidToken(format!(
                "unknown kid {target}"
            ))));
        }
        None
    }

    async fn resolve_key(&self, kid: Option<&str>) -> Result<Arc<DecodingKey>, AuthError> {
        let now = Instant::now();
        if let Some(result) = self.early_decision(kid, now).await {
            return result;
        }
        let _fetch_guard = self.fetch_lock.lock().await;
        let now = Instant::now();
        if let Some(result) = self.early_decision(kid, now).await {
            return result;
        }
        let (cached_key, last_success, unknown_kid) = {
            let mut guard = self.cache.lock().await;
            let cached_key = select_cached_key(&guard, kid);
            let unknown_kid = cached_key.is_none() && !guard.keys.is_empty();
            if unknown_kid {
                guard.unknown_kid_refresh_at = Some(now);
            }
            (cached_key, guard.last_success, unknown_kid)
        };
        let _ = unknown_kid;
        match self.fetch_keyset().await {
            Ok(cache) => {
                let (selected, first_kid) = self.store_success(cache, now).await;
                match kid {
                    Some(target) => selected
                        .get(target)
                        .cloned()
                        .ok_or_else(|| AuthError::InvalidToken(format!("unknown kid {target}"))),
                    None => first_kid
                        .as_deref()
                        .and_then(|first| selected.get(first).cloned())
                        .ok_or_else(|| AuthError::InvalidToken("empty JWK set".into())),
                }
            }
            Err(err) => {
                let mut guard = self.cache.lock().await;
                guard.retry_after_until = Some(now + self.fetch_retry_after);
                drop(guard);
                self.stale_or_unavailable(cached_key, last_success, now, err)
            }
        }
    }

    fn stale_or_unavailable(
        &self,
        cached_key: Option<Arc<DecodingKey>>,
        last_success: Option<Instant>,
        now: Instant,
        error: String,
    ) -> Result<Arc<DecodingKey>, AuthError> {
        if let Some(key) = cached_key {
            let within_window =
                last_success.is_some_and(|instant| now.duration_since(instant) <= self.max_stale);
            if within_window {
                self.report_failure(now, &error, true);
                return Ok(key);
            }
            self.report_failure(now, &error, false);
            return Err(AuthError::JwksUnavailable(format!(
                "cached JWKS exceeded max stale window: {error}"
            )));
        }
        self.report_failure(now, &error, false);
        Err(AuthError::JwksUnavailable(error))
    }

    fn report_failure(&self, now: Instant, error: &str, stale: bool) {
        if let Some(metrics) = &self.metrics {
            metrics.record_jwks_refresh_failure();
        }
        let should_warn = {
            let mut guard = match self.last_warn.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            match *guard {
                Some(last) if now.duration_since(last) < self.fetch_retry_after => false,
                _ => {
                    *guard = Some(now);
                    true
                }
            }
        };
        match (should_warn, stale) {
            (true, true) => {
                tracing::warn!(error = %error, "using stale cached JWKS after fetch failure");
            }
            (true, false) => {
                tracing::warn!(error = %error, "jwks refresh failed");
            }
            (false, true) => {
                tracing::debug!(error = %error, "using stale cached JWKS after fetch failure");
            }
            (false, false) => {
                tracing::debug!(error = %error, "jwks refresh failed");
            }
        }
    }

    async fn store_success(
        &self,
        cache: CachedJwks,
        now: Instant,
    ) -> (HashMap<String, Arc<DecodingKey>>, Option<String>) {
        let selected = cache.keys.clone();
        let first_kid = cache.first_kid.clone();
        let mut guard = self.cache.lock().await;
        let previous_unknown_refresh = guard.unknown_kid_refresh_at;
        *guard = cache;
        guard.last_success = Some(now);
        guard.retry_after_until = None;
        guard.unknown_kid_refresh_at = previous_unknown_refresh;
        (selected, first_kid)
    }

    async fn fetch_keyset(&self) -> Result<CachedJwks, String> {
        let response = self
            .http
            .get(&self.jwks_url)
            .send()
            .await
            .map_err(|err| err.to_string())?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("jwks endpoint returned HTTP {status}"));
        }
        let set: JwkSet = response.json().await.map_err(|err| err.to_string())?;
        if set.keys.is_empty() {
            return Err("empty JWK set".to_owned());
        }
        let mut cache = CachedJwks::default();
        for jwk in &set.keys {
            let key = DecodingKey::from_jwk(jwk).map_err(|err| err.to_string())?;
            let kid = jwk.common.key_id.clone();
            if let Some(kid) = kid {
                if cache.first_kid.is_none() {
                    cache.first_kid = Some(kid.clone());
                }
                cache.keys.insert(kid, Arc::new(key));
            }
        }
        if cache.keys.is_empty() {
            return Err("JWK set has no key ids".to_owned());
        }
        Ok(cache)
    }
}

/// Token verifier used by Cells: local authority in combined mode, JWKS otherwise.
#[derive(Clone)]
pub enum TokenVerifier {
    /// Combined mode: shares the Director's signing authority directly.
    Local(Arc<TokenAuthority>),
    /// Separated mode: verifies against the Director's JWKS endpoint.
    Jwks(Arc<JwksVerifier>),
}

impl TokenVerifier {
    /// Verifies a token and returns its validated claims.
    ///
    /// # Errors
    /// Returns [`AuthError`] when signature or claim validation fails.
    pub async fn verify(&self, token: &str) -> Result<CapabilityClaims, AuthError> {
        match self {
            Self::Local(authority) => authority.verify(token),
            Self::Jwks(verifier) => verifier.verify(token).await,
        }
    }

    /// Warms the JWKS cache when the verifier is remote.
    pub async fn warm_up(&self) {
        if let Self::Jwks(verifier) = self {
            verifier.warm_up().await;
        }
    }

    /// Returns whether tokens can currently be verified.
    pub async fn is_ready(&self) -> bool {
        match self {
            Self::Local(_) => true,
            Self::Jwks(verifier) => verifier.is_ready().await,
        }
    }
}

#[cfg(test)]
#[path = "test/auth.rs"]
mod tests;
