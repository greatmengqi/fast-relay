//! Local device profiles, paired-device redemption and automatic rolling
//! resume credential management.
//!
//! Profile files never contain short-lived JWTs. They store the device's
//! current rolling resume key and, once it has rotated, the key that was
//! presented to obtain it, so a lost or duplicated refresh reply cannot lock
//! the device out.

use std::fmt;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};
use std::time::Duration;

use relay_proto::{
    DeviceRole, PairRedeemRequest, PairRedeemResponse, PairRefreshRequest, PairRefreshResponse,
    ProtoError, normalize_host_pubkey, now_unix_ms, validate_endpoint_id, validate_http_url,
    validate_resource_id,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Mutex, Notify};
use tokio_util::sync::CancellationToken;

use crate::client::{checked, http_client};
use crate::e2ee::HostIdentityPin;
use crate::error::SdkError;

/// Default profile directory under `$HOME`.
pub const PROFILE_DIR: &str = ".fast-relay/profiles";
/// Maximum accepted profile name length.
const MAX_PROFILE_NAME_LEN: usize = 64;
/// Maximum accepted resume secret length.
const MAX_RESUME_SECRET_LEN: usize = 512;
/// First delay before a failed background refresh is tried again.
const BACKGROUND_RETRY_BASE: Duration = Duration::from_millis(500);
/// Longest delay between failed background refresh attempts.
const BACKGROUND_RETRY_MAX: Duration = Duration::from_secs(30);
/// A cached JWT this close to expiry is refreshed on demand instead of reused.
const TOKEN_REFRESH_MARGIN_MS: u64 = 500;

/// One rolling resume key and its version.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ResumeKey {
    /// Plaintext rolling resume secret.
    pub secret: String,
    /// Version assigned by the Director.
    pub ver: u64,
}

impl fmt::Debug for ResumeKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResumeKey")
            .field("secret", &"<redacted>")
            .field("ver", &self.ver)
            .finish()
    }
}

fn validate_secret(kind: &str, value: &str) -> Result<(), SdkError> {
    if value.is_empty() || value.len() > MAX_RESUME_SECRET_LEN {
        return Err(SdkError::Config(format!(
            "profile {kind} length must be between 1 and {MAX_RESUME_SECRET_LEN}"
        )));
    }
    if value
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(SdkError::Config(format!(
            "profile {kind} must not contain whitespace or control characters"
        )));
    }
    Ok(())
}

impl ResumeKey {
    fn validate(&self, kind: &str) -> Result<(), SdkError> {
        validate_secret(kind, &self.secret)?;
        if self.ver == 0 {
            return Err(SdkError::Config(format!(
                "profile {kind} version must be positive"
            )));
        }
        Ok(())
    }
}

/// A paired device profile persisted on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceProfile {
    /// Director base URL the device talks to.
    pub director_url: String,
    /// Paired device identifier.
    pub device_id: String,
    /// Device role.
    pub role: DeviceRole,
    /// Endpoint the device is paired to.
    pub endpoint: String,
    /// Pinned host public key.
    pub pinned_host_pubkey: String,
    /// Operator-supplied label, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// Current rolling resume key.
    pub resume: ResumeKey,
    /// Key presented to obtain `resume`, retained for recovery.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback: Option<ResumeKey>,
}

impl DeviceProfile {
    /// Validates every field and the dual-slot ordering.
    ///
    /// # Errors
    /// Returns [`SdkError::Config`] or [`SdkError::Proto`] when a field is unusable.
    pub fn validate(&self) -> Result<(), SdkError> {
        validate_http_url(&self.director_url)?;
        validate_resource_id("device_id", &self.device_id)?;
        validate_endpoint_id(&self.endpoint)?;
        normalize_host_pubkey(&self.pinned_host_pubkey)
            .map_err(|error| SdkError::Config(format!("profile pinned_host_pubkey: {error}")))?;
        if let Some(label) = &self.label
            && (label.is_empty() || label.chars().any(char::is_control))
        {
            return Err(SdkError::Config(
                "profile label must be non-empty without control characters".into(),
            ));
        }
        self.resume.validate("resume")?;
        if let Some(fallback) = &self.fallback {
            fallback.validate("fallback")?;
            if fallback.ver >= self.resume.ver {
                return Err(SdkError::Config(
                    "profile fallback version must be lower than resume version".into(),
                ));
            }
        }
        Ok(())
    }
}

fn validate_profile_name(name: &str) -> Result<(), SdkError> {
    if name.is_empty() || name.len() > MAX_PROFILE_NAME_LEN {
        return Err(SdkError::Config(format!(
            "profile name must be between 1 and {MAX_PROFILE_NAME_LEN} characters"
        )));
    }
    if name == "." || name == ".." || name.starts_with('.') {
        return Err(SdkError::Config(
            "profile name must not be . or .. or start with a dot".into(),
        ));
    }
    if !name
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        return Err(SdkError::Config(
            "profile name only accepts [A-Za-z0-9._-]".into(),
        ));
    }
    Ok(())
}

/// Directory holding named device profiles.
#[derive(Debug, Clone)]
pub struct ProfileStore {
    root: PathBuf,
}

impl ProfileStore {
    /// Store under `$HOME/.fast-relay/profiles`.
    ///
    /// # Errors
    /// Returns [`SdkError::Config`] when `HOME` is not set.
    pub fn user_default() -> Result<Self, SdkError> {
        let home = std::env::var_os("HOME")
            .filter(|value| !value.is_empty())
            .ok_or_else(|| SdkError::Config("HOME must be set to locate profiles".into()))?;
        Ok(Self::at(PathBuf::from(home).join(PROFILE_DIR)))
    }

    /// Store rooted at `root`.
    #[must_use]
    pub fn at(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Root directory of this store.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    fn path(&self, name: &str) -> Result<PathBuf, SdkError> {
        validate_profile_name(name)?;
        Ok(self.root.join(format!("{name}.json")))
    }

    /// Loads and validates a named profile.
    ///
    /// # Errors
    /// Returns [`SdkError`] when the file is missing, unreadable, malformed or invalid.
    pub fn load(&self, name: &str) -> Result<DeviceProfile, SdkError> {
        let path = self.path(name)?;
        let contents = std::fs::read_to_string(&path).map_err(|error| {
            SdkError::Io(std::io::Error::new(
                error.kind(),
                format!("cannot read profile {}: {error}", path.display()),
            ))
        })?;
        let profile: DeviceProfile = serde_json::from_str(&contents)
            .map_err(|error| SdkError::Config(format!("profile {name:?} is invalid: {error}")))?;
        profile.validate()?;
        Ok(profile)
    }

    /// Atomically writes a named profile with owner-only permissions.
    ///
    /// # Errors
    /// Returns [`SdkError`] when validation or the atomic write fails.
    pub fn save(&self, name: &str, profile: &DeviceProfile) -> Result<(), SdkError> {
        profile.validate()?;
        let path = self.path(name)?;
        std::fs::create_dir_all(&self.root)?;
        restrict_directory(&self.root)?;
        let mut json = serde_json::to_vec_pretty(profile)?;
        json.push(b'\n');
        let temp = self.root.join(format!(
            ".{name}.{}.tmp",
            relay_proto::ids::random_id("profile")
        ));
        let written = write_private_file(&temp, &json)
            .and_then(|()| std::fs::rename(&temp, &path).map_err(SdkError::Io));
        if written.is_err()
            && let Err(error) = std::fs::remove_file(&temp)
        {
            tracing::debug!(error = %error, "could not remove temporary profile file");
        }
        written
    }
}

fn restrict_directory(root: &Path) -> Result<(), SdkError> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(root, std::fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = root;
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> Result<(), SdkError> {
    use std::io::Write as _;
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
        if file.metadata()?.permissions().mode() & 0o777 != 0o600 {
            return Err(SdkError::Config(format!(
                "could not restrict {} to its owner",
                path.display()
            )));
        }
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}

/// Pair a device by redeeming a one-time invite code.
///
/// # Errors
/// Returns [`SdkError`] when the code is refused or the Director cannot be reached.
pub async fn redeem_pairing_invite(
    director_url: &str,
    code: &str,
    host_pubkey: Option<&str>,
    timeout: Duration,
    ca_cert_pem: Option<&[u8]>,
) -> Result<(DeviceProfile, PairRedeemResponse), SdkError> {
    validate_http_url(director_url)?;
    let request = PairRedeemRequest {
        code: code.to_owned(),
        host_pubkey: host_pubkey.map(str::to_owned),
    };
    request.validate()?;
    let http = http_client(timeout, ca_cert_pem)?;
    let response = http
        .post(format!(
            "{}/v1/pair/redeem",
            director_url.trim_end_matches('/')
        ))
        .json(&request)
        .send()
        .await?;
    let answer: PairRedeemResponse = checked(response).await?.json().await?;
    let profile = profile_from_redeem(director_url, &answer)?;
    Ok((profile, answer))
}

fn profile_from_redeem(
    director_url: &str,
    answer: &PairRedeemResponse,
) -> Result<DeviceProfile, SdkError> {
    let pinned_host_pubkey = answer
        .pinned_host_pubkey
        .clone()
        .ok_or_else(|| SdkError::Config("redeemed device has no pinned host public key".into()))?;
    let profile = DeviceProfile {
        director_url: director_url.trim_end_matches('/').to_owned(),
        device_id: answer.device_id.clone(),
        role: answer.role,
        endpoint: answer.endpoint_id.clone(),
        pinned_host_pubkey,
        label: answer.label.clone(),
        resume: ResumeKey {
            secret: answer.resume.clone(),
            ver: answer.resume_ver,
        },
        fallback: None,
    };
    profile.validate()?;
    Ok(profile)
}

#[derive(Debug, Clone)]
struct ProfileIdentity {
    director_url: String,
    device_id: String,
    role: DeviceRole,
    endpoint: String,
    pinned_host_pubkey: String,
    host_pin: HostIdentityPin,
}

#[derive(Debug, Clone)]
struct CachedToken {
    token: String,
    expires_at_unix_ms: u64,
    refresh_at_ms: u64,
}

struct SessionState {
    profile: DeviceProfile,
    refused: bool,
    cached: Option<CachedToken>,
}

/// An open profile with an in-memory JWT cache and background rolling renewal.
pub struct ProfileSession {
    store: ProfileStore,
    name: String,
    identity: ProfileIdentity,
    http: reqwest::Client,
    state: Mutex<SessionState>,
    refresh_gate: Mutex<()>,
    wake: Arc<Notify>,
    cancel: CancellationToken,
}

impl fmt::Debug for ProfileSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProfileSession")
            .field("name", &self.name)
            .field("device_id", &self.identity.device_id)
            .field("role", &self.identity.role)
            .field("endpoint", &self.identity.endpoint)
            .finish_non_exhaustive()
    }
}

impl Drop for ProfileSession {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl ProfileSession {
    /// Opens a named profile and starts its background renewal task.
    ///
    /// # Errors
    /// Returns [`SdkError`] when the profile cannot be loaded, validated or its HTTP client built.
    pub fn open(
        store: ProfileStore,
        name: impl Into<String>,
        timeout: Duration,
        ca_cert_pem: Option<&[u8]>,
    ) -> Result<Arc<Self>, SdkError> {
        let name = name.into();
        let profile = store.load(&name)?;
        let host_pin = HostIdentityPin::from_hex(&profile.pinned_host_pubkey)
            .map_err(|error| SdkError::Config(format!("profile pinned_host_pubkey: {error}")))?;
        let http = http_client(timeout, ca_cert_pem)?;
        let identity = ProfileIdentity {
            director_url: profile.director_url.clone(),
            device_id: profile.device_id.clone(),
            role: profile.role,
            endpoint: profile.endpoint.clone(),
            pinned_host_pubkey: profile.pinned_host_pubkey.clone(),
            host_pin,
        };
        let cancel = CancellationToken::new();
        let wake = Arc::new(Notify::new());
        let session = Arc::new(Self {
            store,
            name,
            identity,
            http,
            state: Mutex::new(SessionState {
                profile,
                refused: false,
                cached: None,
            }),
            refresh_gate: Mutex::new(()),
            wake: Arc::clone(&wake),
            cancel: cancel.clone(),
        });
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(run_background(Arc::downgrade(&session), wake, cancel));
        }
        Ok(session)
    }

    /// Director base URL of this profile.
    #[must_use]
    pub fn director_url(&self) -> &str {
        &self.identity.director_url
    }

    /// Device identifier.
    #[must_use]
    pub fn device_id(&self) -> &str {
        &self.identity.device_id
    }

    /// Device role.
    #[must_use]
    pub const fn role(&self) -> DeviceRole {
        self.identity.role
    }

    /// Endpoint the device is paired to.
    #[must_use]
    pub fn endpoint(&self) -> &str {
        &self.identity.endpoint
    }

    /// Host public key pinned for the endpoint.
    #[must_use]
    pub fn pinned_host_pubkey(&self) -> &str {
        &self.identity.pinned_host_pubkey
    }

    /// Pin a dialer must use for this profile's host.
    #[must_use]
    pub fn host_pin(&self) -> HostIdentityPin {
        self.identity.host_pin.clone()
    }

    /// Name of the profile file on disk.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Whether the profile is for `role` and `endpoint` at `director_url`.
    ///
    /// # Errors
    /// Returns [`SdkError::Config`] when any of the three differs.
    pub fn ensure_matches(
        &self,
        role: DeviceRole,
        endpoint: &str,
        director_url: &str,
    ) -> Result<(), SdkError> {
        if self.identity.role != role {
            return Err(SdkError::Config(format!(
                "profile {:?} is for role {}, not {}",
                self.name,
                self.identity.role.as_str(),
                role.as_str()
            )));
        }
        if self.identity.endpoint != endpoint {
            return Err(SdkError::Config(format!(
                "profile {:?} is for endpoint {:?}, not {:?}",
                self.name, self.identity.endpoint, endpoint
            )));
        }
        if !same_director_url(&self.identity.director_url, director_url) {
            return Err(SdkError::Config(format!(
                "profile {:?} talks to {:?}, not {:?}",
                self.name, self.identity.director_url, director_url
            )));
        }
        Ok(())
    }

    /// Returns a currently valid JWT, refreshing it when needed.
    ///
    /// # Errors
    /// Returns [`SdkError`] when the Director refuses the refresh or is unreachable.
    pub async fn current_token(&self) -> Result<String, SdkError> {
        let now_ms = now_unix_ms();
        {
            let state = self.state.lock().await;
            if let Some(cached) = &state.cached
                && cached.expires_at_unix_ms > now_ms.saturating_add(TOKEN_REFRESH_MARGIN_MS)
            {
                return Ok(cached.token.clone());
            }
        }
        self.refresh_now().await
    }

    /// Refreshes the short-lived JWT and rolls the resume key when due.
    ///
    /// # Errors
    /// Returns [`SdkError`] when the Director refuses the resume credential or the
    /// updated profile cannot be written.
    pub async fn refresh_now(&self) -> Result<String, SdkError> {
        let _gate = self.refresh_gate.lock().await;
        let (profile, refused) = {
            let state = self.state.lock().await;
            (state.profile.clone(), state.refused)
        };
        let mut presented = if refused {
            profile
                .fallback
                .clone()
                .unwrap_or_else(|| profile.resume.clone())
        } else {
            profile.resume.clone()
        };
        let mut response = self
            .request_refresh(&profile.device_id, &presented.secret)
            .await;
        let retry_fallback = match &response {
            Err(error) if error.http_status() == Some(401) && !refused => profile.fallback.clone(),
            _ => None,
        };
        if let Some(fallback) = retry_fallback {
            self.state.lock().await.refused = true;
            presented = fallback;
            response = self
                .request_refresh(&profile.device_id, &presented.secret)
                .await;
        }
        let response = response?;
        self.apply_refresh(&profile, &presented, response).await
    }

    async fn request_refresh(
        &self,
        device_id: &str,
        secret: &str,
    ) -> Result<PairRefreshResponse, SdkError> {
        let request = PairRefreshRequest {
            device_id: device_id.to_owned(),
            resume: secret.to_owned(),
        };
        request.validate()?;
        let response = self
            .http
            .post(format!(
                "{}/v1/pair/refresh",
                self.identity.director_url.trim_end_matches('/')
            ))
            .json(&request)
            .send()
            .await?;
        Ok(checked(response).await?.json().await?)
    }

    async fn apply_refresh(
        &self,
        profile: &DeviceProfile,
        presented: &ResumeKey,
        response: PairRefreshResponse,
    ) -> Result<String, SdkError> {
        let rotation = match (response.resume, response.resume_ver) {
            (None, None) => None,
            (Some(secret), Some(ver)) => Some(ResumeKey { secret, ver }),
            _ => {
                return Err(SdkError::Proto(ProtoError::InvalidRequest(
                    "refresh response carries only one of resume and resume_ver".into(),
                )));
            }
        };
        let candidate = match rotation {
            Some(key) if key.ver > profile.resume.ver => {
                let mut updated = profile.clone();
                updated.resume = key;
                updated.fallback = Some(presented.clone());
                updated.validate()?;
                Some(updated)
            }
            _ => None,
        };
        let cached = cached_token(&response.token, response.expires_at_unix_ms);
        let saved = if let Some(updated) = candidate {
            let saved = self.store.save(&self.name, &updated);
            let mut state = self.state.lock().await;
            state.profile = updated;
            state.refused = false;
            state.cached = Some(cached);
            drop(state);
            self.wake.notify_one();
            saved
        } else {
            let mut state = self.state.lock().await;
            state.cached = Some(cached);
            drop(state);
            self.wake.notify_one();
            Ok(())
        };
        saved?;
        Ok(response.token)
    }
}

fn same_director_url(left: &str, right: &str) -> bool {
    left.trim_end_matches('/') == right.trim_end_matches('/')
}

fn cached_token(token: &str, expires_at_unix_ms: u64) -> CachedToken {
    let now_ms = now_unix_ms();
    let remaining = expires_at_unix_ms.saturating_sub(now_ms);
    CachedToken {
        token: token.to_owned(),
        expires_at_unix_ms,
        refresh_at_ms: now_ms.saturating_add(remaining.saturating_mul(2) / 3),
    }
}

async fn run_background(weak: Weak<ProfileSession>, wake: Arc<Notify>, cancel: CancellationToken) {
    let mut backoff = BACKGROUND_RETRY_BASE;
    loop {
        let Some(session) = weak.upgrade() else {
            return;
        };
        let wait = {
            let state = session.state.lock().await;
            state.cached.as_ref().map(|cached| {
                Duration::from_millis(cached.refresh_at_ms.saturating_sub(now_unix_ms()))
            })
        };
        drop(session);
        let due = match wait {
            Some(delay) if !delay.is_zero() => tokio::select! {
                () = cancel.cancelled() => return,
                () = wake.notified() => false,
                () = tokio::time::sleep(delay) => true,
            },
            Some(_) => true,
            None => tokio::select! {
                () = cancel.cancelled() => return,
                () = wake.notified() => false,
            },
        };
        if !due {
            continue;
        }
        let Some(session) = weak.upgrade() else {
            return;
        };
        let result = session.refresh_now().await;
        drop(session);
        match result {
            Ok(_) => backoff = BACKGROUND_RETRY_BASE,
            Err(error) if matches!(error.http_status(), Some(401 | 403)) => {
                tracing::warn!(error = %error, "profile refresh credential refused; background renewal stopped");
                return;
            }
            Err(error) => {
                tracing::warn!(error = %error, "background profile refresh failed; trying again");
                tokio::select! {
                    () = cancel.cancelled() => return,
                    () = tokio::time::sleep(backoff) => {}
                }
                backoff = (backoff * 2).min(BACKGROUND_RETRY_MAX);
            }
        }
    }
}

/// Calls `call` with a profile's JWT, refreshing and retrying once on HTTP 401;
/// without a profile it passes `static_token` straight through.
///
/// # Errors
/// Returns the profile refresh failure or the call's failure.
pub async fn with_profile_token<T, F, Fut>(
    profile: Option<&Arc<ProfileSession>>,
    static_token: &str,
    call: F,
) -> Result<T, SdkError>
where
    F: Fn(String) -> Fut,
    Fut: Future<Output = Result<T, SdkError>>,
{
    let Some(profile) = profile else {
        return call(static_token.to_owned()).await;
    };
    let token = profile.current_token().await?;
    match call(token).await {
        Ok(value) => Ok(value),
        Err(error) if error.http_status() == Some(401) => {
            let refreshed = profile.refresh_now().await?;
            call(refreshed).await
        }
        Err(error) => Err(error),
    }
}
