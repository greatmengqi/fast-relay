//! ES256 capability tokens, JWKS publication and JWKS-based verification.
//!
//! The Director owns an ES256 signing key persisted in `<data_dir>/signing-key.pem`
//! and publishes the corresponding public key as a JWK set on `/v1/jwks.json`.
//! Standalone Cells fetch that JWK set and verify tokens offline; lease
//! revocation is checked against the Director at splice time.

use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use jsonwebtoken::jwk::{
    AlgorithmParameters, CommonParameters, EllipticCurve, EllipticCurveKeyParameters,
    EllipticCurveKeyType, Jwk, JwkSet, KeyAlgorithm, PublicKeyUse,
};
use jsonwebtoken::{
    Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, decode_header, encode,
};
use relay_proto::{CapabilityClaims, TOKEN_ISSUER, TokenScope, hex, ids::random_id, now_unix_ms};
use ring::rand::SystemRandom;
use ring::signature::{ECDSA_P256_SHA256_FIXED_SIGNING, EcdsaKeyPair, KeyPair};
use sha2::{Digest, Sha256};
use tokio::sync::RwLock;

use crate::error::CoreError;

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
    decoding: DecodingKey,
    jwks: JwkSet,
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
        Ok(Self::from_der(document.as_ref())?)
    }

    /// Loads a P-256 PKCS#8 private key from PEM text.
    ///
    /// # Errors
    /// Returns [`AuthError::Crypto`] when the PEM or key is invalid.
    pub fn from_pem(pem: &str) -> Result<Self, AuthError> {
        let der = pem_decode(pem)?;
        Self::from_der(&der)
    }

    fn from_der(der: &[u8]) -> Result<Self, AuthError> {
        let rng = SystemRandom::new();
        let key_pair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, der, &rng)
            .map_err(|err| AuthError::Crypto(format!("invalid P-256 PKCS#8 key: {err}")))?;
        let public = key_pair.public_key().as_ref();
        if public.len() != 65 || public[0] != 0x04 {
            return Err(AuthError::Crypto("unexpected public key encoding".into()));
        }
        let x = URL_SAFE_NO_PAD.encode(&public[1..33]);
        let y = URL_SAFE_NO_PAD.encode(&public[33..65]);
        let digest = Sha256::digest(public);
        let kid = format!("fr-{}", hex::encode(&digest[..8]));
        let decoding = DecodingKey::from_ec_components(&x, &y)
            .map_err(|err| AuthError::Crypto(err.to_string()))?;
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
        Ok(Self {
            kid,
            encoding: EncodingKey::from_ec_der(der),
            decoding,
            jwks: JwkSet { keys: vec![jwk] },
        })
    }

    /// Returns the public JWK set for `/v1/jwks.json`.
    #[must_use]
    pub fn jwks(&self) -> &JwkSet {
        &self.jwks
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
        };
        let token = self.sign_claims(&claims)?;
        Ok((token, claims))
    }

    /// Verifies a token against the local public key and claim validation rules.
    ///
    /// # Errors
    /// Returns [`AuthError::InvalidToken`] when the token is malformed, expired,
    /// signed by another key or carries the wrong algorithm/issuer.
    pub fn verify(&self, token: &str) -> Result<CapabilityClaims, AuthError> {
        let header =
            decode_header(token).map_err(|err| AuthError::InvalidToken(err.to_string()))?;
        ensure_es256(&header.alg)?;
        if let Some(kid) = &header.kid
            && kid != &self.kid
        {
            return Err(AuthError::InvalidToken(format!("unknown kid {kid}")));
        }
        decode_and_validate(token, &self.decoding)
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
    let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o600));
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

struct CachedJwk {
    kid: Option<String>,
    key: DecodingKey,
}

/// Fetches and caches the Director's public JWK set for offline token verification.
pub struct JwksVerifier {
    jwks_url: String,
    http: reqwest::Client,
    cache: RwLock<Option<Arc<CachedJwk>>>,
}

impl JwksVerifier {
    /// Creates a verifier pointing at `<director_url>/v1/jwks.json`.
    #[must_use]
    pub fn new(director_url: &str, http: reqwest::Client) -> Self {
        let base = director_url.trim_end_matches('/');
        Self {
            jwks_url: format!("{base}/v1/jwks.json"),
            http,
            cache: RwLock::new(None),
        }
    }

    /// Verifies a token using the cached JWK (refetching on cache miss).
    ///
    /// # Errors
    /// Returns [`AuthError::InvalidToken`], [`AuthError::JwksUnavailable`] or
    /// check-related auth errors.
    pub async fn verify(&self, token: &str) -> Result<CapabilityClaims, AuthError> {
        let header =
            decode_header(token).map_err(|err| AuthError::InvalidToken(err.to_string()))?;
        ensure_es256(&header.alg)?;
        let key = self.resolve_key(header.kid.as_deref()).await?;
        decode_and_validate(token, &key.key)
    }

    async fn resolve_key(&self, kid: Option<&str>) -> Result<Arc<CachedJwk>, AuthError> {
        if let Some(cached) = self.cache.read().await.clone()
            && (kid.is_none() || cached.kid.as_deref() == kid)
        {
            return Ok(cached);
        }
        let mut last_error = String::from("no attempt made");
        for attempt in 0..5_u32 {
            match self.fetch_key(kid).await {
                Ok(key) => {
                    let key = Arc::new(key);
                    *self.cache.write().await = Some(key.clone());
                    return Ok(key);
                }
                Err(err) => {
                    last_error = err;
                    if attempt < 4 {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                }
            }
        }
        Err(AuthError::JwksUnavailable(last_error))
    }

    async fn fetch_key(&self, kid: Option<&str>) -> Result<CachedJwk, String> {
        let response = self
            .http
            .get(&self.jwks_url)
            .send()
            .await
            .map_err(|err| err.to_string())?
            .error_for_status()
            .map_err(|err| err.to_string())?;
        let set: JwkSet = response.json().await.map_err(|err| err.to_string())?;
        let jwk = match kid {
            Some(kid) => set
                .find(kid)
                .or_else(|| set.keys.first())
                .ok_or_else(|| format!("no JWK for kid {kid}"))?,
            None => set.keys.first().ok_or_else(|| "empty JWK set".to_owned())?,
        };
        let key = DecodingKey::from_jwk(jwk).map_err(|err| err.to_string())?;
        Ok(CachedJwk {
            kid: jwk.common.key_id.clone(),
            key,
        })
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn test_authority() -> TokenAuthority {
        let dir = tempfile::tempdir().unwrap();
        TokenAuthority::load_or_generate(dir.path()).unwrap()
    }

    #[test]
    fn generated_key_persists_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let first = TokenAuthority::load_or_generate(dir.path()).unwrap();
        let second = TokenAuthority::load_or_generate(dir.path()).unwrap();
        assert_eq!(first.kid(), second.kid());
        assert_eq!(first.jwks(), second.jwks());
        assert_eq!(first.jwks().keys.len(), 1);
    }

    #[test]
    fn signs_and_verifies_tokens() {
        let authority = test_authority();
        let (token, claims) = authority
            .issue_token(TokenScope::ClientConnect, "client-a", Some("echo@dev"), 60)
            .unwrap();
        let decoded = authority.verify(&token).unwrap();
        assert_eq!(decoded, claims);
        require_scope(&decoded, TokenScope::ClientConnect).unwrap();
        require_endpoint(&decoded, "echo@dev").unwrap();
        assert!(require_scope(&decoded, TokenScope::Admin).is_err());
        assert!(require_endpoint(&decoded, "other@dev").is_err());
    }

    #[test]
    fn rejects_expired_and_tampered_tokens() {
        let authority = test_authority();
        let now = now_unix_ms() / 1000;
        let expired = CapabilityClaims {
            iss: TOKEN_ISSUER.into(),
            sub: "client-a".into(),
            iat: now.saturating_sub(120),
            exp: now.saturating_sub(60),
            jti: "tok_expired".into(),
            scope: TokenScope::ClientConnect,
            endpoint: Some("echo@dev".into()),
            cell_id: None,
        };
        let token = authority.sign_claims(&expired).unwrap();
        assert!(matches!(
            authority.verify(&token),
            Err(AuthError::InvalidToken(_))
        ));

        let (valid, _) = authority
            .issue_token(TokenScope::Admin, "ops", None, 60)
            .unwrap();
        let mut tampered = valid.clone();
        tampered.push('x');
        assert!(authority.verify(&tampered).is_err());

        let other = test_authority();
        let (foreign_token, _) = other
            .issue_token(TokenScope::Admin, "ops", None, 60)
            .unwrap();
        assert!(authority.verify(&foreign_token).is_err());
    }

    #[tokio::test]
    async fn jwks_verifier_caches_key() {
        let authority = test_authority();
        let jwks_json = serde_json::to_string(authority.jwks()).unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let app = axum::Router::new().route(
            "/v1/jwks.json",
            axum::routing::get(move || {
                let body = jwks_json.clone();
                async move { body }
            }),
        );
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });

        let verifier = JwksVerifier::new(
            &format!("http://{addr}"),
            reqwest::Client::builder().build().unwrap(),
        );
        let (token, claims) = authority
            .issue_token(TokenScope::HostControl, "host-a", Some("echo@dev"), 60)
            .unwrap();
        let decoded = verifier.verify(&token).await.unwrap();
        assert_eq!(decoded, claims);
        // Second verification uses the cache.
        let decoded_again = verifier.verify(&token).await.unwrap();
        assert_eq!(decoded_again, claims);
        server.abort();
    }

    #[test]
    fn constant_time_eq_works() {
        assert!(constant_time_eq(b"secret", b"secret"));
        assert!(!constant_time_eq(b"secret", b"secrex"));
        assert!(!constant_time_eq(b"secret", b"short"));
    }
}
