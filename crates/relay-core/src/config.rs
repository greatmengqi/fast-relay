//! Unified server configuration: TOML file, environment and CLI overlays.
//!
//! Resolution order is `CLI > FAST_RELAY_* environment > TOML file > defaults`.
//! Builders construct a [`ServerConfig`], then [`ServerConfig::validate`] checks
//! every operational parameter at startup before the server opens keys, storage
//! or sockets. Invalid and out-of-range values return [`crate::CoreError::Config`]
//! instead of being silently clamped.

use std::fmt::Display;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::str::FromStr;

use serde::Deserialize;
use serde::de::DeserializeOwned;

use crate::error::CoreError;

/// Default maximum PostgreSQL pool size.
pub const DEFAULT_DATABASE_MAX_CONNECTIONS: u32 = 32;
/// Default PostgreSQL pool acquire timeout in milliseconds.
pub const DEFAULT_DATABASE_ACQUIRE_TIMEOUT_MS: u64 = 10_000;
/// Default `/readyz` store-probe cache TTL in milliseconds.
pub const DEFAULT_READYZ_CACHE_TTL_MS: u64 = 500;
/// Default Cell heartbeat interval in milliseconds.
pub const DEFAULT_HEARTBEAT_INTERVAL_MS: u64 = 500;
/// Default Cell heartbeat timeout in milliseconds.
pub const DEFAULT_CELL_TIMEOUT_MS: u64 = 5_000;
/// Default lease TTL in seconds.
pub const DEFAULT_LEASE_TTL_SECS: u64 = 30;
/// Default Cell splice capacity.
pub const DEFAULT_CELL_CAPACITY: u32 = 1_024;
/// Default per-endpoint inbound splice quota.
pub const DEFAULT_MAX_SPLICES_PER_ENDPOINT: usize = 4;
/// Default drain grace deadline in milliseconds.
pub const DEFAULT_DRAIN_DEFAULT_DEADLINE_MS: u64 = 30_000;
/// Default upper bound for drain deadlines (24 hours).
pub const DEFAULT_DRAIN_MAX_DEADLINE_MS: u64 = 24 * 60 * 60 * 1_000;
/// Default global requests-per-second limit.
pub const DEFAULT_RATE_LIMIT_GLOBAL_PER_SEC: u32 = 10_000;
/// Default global burst capacity.
pub const DEFAULT_RATE_LIMIT_GLOBAL_BURST: u32 = 20_000;
/// Default per-IP requests-per-second limit.
pub const DEFAULT_RATE_LIMIT_IP_PER_SEC: u32 = 500;
/// Default per-IP burst capacity.
pub const DEFAULT_RATE_LIMIT_IP_BURST: u32 = 1_000;
/// Default periodic JWKS refresh interval in milliseconds.
pub const DEFAULT_JWKS_REFRESH_INTERVAL_MS: u64 = 60 * 1_000;
/// Default cooldown between failed JWKS refreshes in milliseconds.
pub const DEFAULT_JWKS_FETCH_RETRY_AFTER_MS: u64 = 30 * 1_000;
/// Default stale-if-error window for cached JWKS in milliseconds.
pub const DEFAULT_JWKS_MAX_STALE_MS: u64 = 30 * 60 * 1_000;
/// Maximum accepted drain deadline in milliseconds (7 days).
pub const MAX_DRAIN_MAX_DEADLINE_MS: u64 = 7 * 24 * 60 * 60 * 1_000;

/// Reference configuration template shipped with the repository.
pub const CONFIG_EXAMPLE_TOML: &str = include_str!("../../../config.example.toml");

/// Role a `fast-relay serve` process plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// Single-process Director + Cell (local development / single host).
    Combined,
    /// Control plane only: heartbeats, routing, leases, admin APIs.
    Director,
    /// Data plane only: Control registration and blind splice forwarding.
    Cell,
}

impl Role {
    /// Stable lowercase role label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Combined => "combined",
            Self::Director => "director",
            Self::Cell => "cell",
        }
    }
}

impl std::fmt::Display for Role {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Role {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.to_ascii_lowercase().as_str() {
            "combined" => Ok(Self::Combined),
            "director" => Ok(Self::Director),
            "cell" => Ok(Self::Cell),
            other => Err(format!(
                "unknown role {other:?}; expected combined, director or cell"
            )),
        }
    }
}

impl<'de> Deserialize<'de> for Role {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = String::deserialize(deserializer)?;
        raw.parse().map_err(serde::de::Error::custom)
    }
}

fn deserialize_one_or_many<'de, D, T>(deserializer: D) -> Result<Vec<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: DeserializeOwned,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum OneOrMany<T> {
        One(T),
        Many(Vec<T>),
    }

    match OneOrMany::<T>::deserialize(deserializer)? {
        OneOrMany::One(value) => Ok(vec![value]),
        OneOrMany::Many(values) => Ok(values),
    }
}

fn deserialize_trusted_proxies<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let values: Vec<String> = deserialize_one_or_many(deserializer)?;
    let mut proxies = Vec::new();
    for value in values {
        for part in value.split(',') {
            proxies.push(part.trim().to_owned());
        }
    }
    Ok(proxies)
}

/// Runtime configuration for all three serving roles.
#[derive(Debug, Clone, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    /// Role to run.
    pub role: Role,
    /// Listen address (port `0` picks an ephemeral port).
    #[serde(alias = "listen")]
    pub listen_addr: SocketAddr,
    /// Directory holding the local SQLite database and optional signing key.
    pub data_dir: PathBuf,
    /// Database URL: `postgres://`/`postgresql://` selects PostgreSQL, `sqlite://`
    /// selects a SQLite file, and unset defaults to `<data_dir>/director.db`.
    pub database_url: Option<String>,
    /// Maximum PostgreSQL connection pool size (validated to `4..=256`).
    pub database_max_connections: u32,
    /// PostgreSQL pool acquire timeout in milliseconds.
    pub database_acquire_timeout_ms: u64,
    /// Optional path to a shared PKCS#8 PEM signing key for stateless Directors.
    pub signing_key_path: Option<PathBuf>,
    /// Optional inline PEM signing key (for example from an environment variable).
    pub signing_key_pem: Option<String>,
    /// Optional historical verification key PEM paths for key rotation.
    #[serde(
        alias = "verify_key_path",
        deserialize_with = "deserialize_one_or_many"
    )]
    pub verify_key_paths: Vec<PathBuf>,
    /// Optional inline concatenated verification key PEMs for key rotation.
    pub verify_keys_pem: Option<String>,
    /// Maximum stale-if-error window for cached JWKS keys in milliseconds.
    pub jwks_max_stale_ms: u64,
    /// Cooldown between failed JWKS refresh attempts in milliseconds.
    pub jwks_fetch_retry_after_ms: u64,
    /// Periodic JWKS refresh interval in milliseconds.
    pub jwks_refresh_interval_ms: u64,
    /// Cell identifier (ignored by a pure Director).
    pub cell_id: String,
    /// Director base HTTP URL. Required for `Role::Cell`, unused otherwise.
    pub director_url: Option<String>,
    /// Override for the dialer-facing Cell WebSocket base URL.
    pub advertise_url: Option<String>,
    /// Override for the Director-to-Cell internal HTTP base URL.
    pub internal_url: Option<String>,
    /// Shared secret authenticating Director ↔ Cell internal calls.
    /// Empty means "generate a random one" (combined only).
    pub internal_secret: String,
    /// Optional admin secret accepted via `x-fast-relay-admin-secret`.
    pub admin_secret: Option<String>,
    /// Cell heartbeat interval in milliseconds.
    pub heartbeat_interval_ms: u64,
    /// A Cell is removed from routing when its last heartbeat is older than this.
    pub cell_timeout_ms: u64,
    /// TTL in seconds of leases issued by `/v1/resolve`.
    pub lease_ttl_secs: u64,
    /// Maximum concurrent inbound splices per endpoint.
    pub max_splices_per_endpoint: usize,
    /// Cell-advertised total splice capacity.
    pub cell_capacity: u32,
    /// How long the Cell waits for the host to dial back after `OpenSplice`.
    pub host_timeout_ms: u64,
    /// Optional PEM certificate chain path enabling native TLS (HTTPS + WSS).
    #[serde(alias = "tls_cert")]
    pub tls_cert_path: Option<PathBuf>,
    /// Optional PEM private key path enabling native TLS (HTTPS + WSS).
    #[serde(alias = "tls_key")]
    pub tls_key_path: Option<PathBuf>,
    /// Whether pre-auth IP and global rate limiting is enabled.
    pub rate_limit_enabled: bool,
    /// Sustained global requests per second allowed across all clients.
    #[serde(alias = "rate_limit_global_per_second")]
    pub rate_limit_global_per_sec: u32,
    /// Global burst capacity.
    pub rate_limit_global_burst: u32,
    /// Sustained requests per second allowed per client IP.
    #[serde(
        alias = "rate_limit_per_ip_per_second",
        alias = "rate_limit_per_ip_per_sec"
    )]
    pub rate_limit_ip_per_sec: u32,
    /// Per-client-IP burst capacity.
    #[serde(alias = "rate_limit_per_ip_burst")]
    pub rate_limit_ip_burst: u32,
    /// Reverse proxy IPs/CIDRs trusted to supply `X-Forwarded-For`.
    #[serde(
        alias = "trusted_proxy",
        deserialize_with = "deserialize_trusted_proxies"
    )]
    pub trusted_proxies: Vec<String>,
    /// Maximum accepted HTTP request body size in bytes.
    pub max_request_body_bytes: usize,
    /// Per-request HTTP timeout in milliseconds.
    pub request_timeout_ms: u64,
    /// Idle timeout for host Control WebSocket sessions in milliseconds.
    pub control_idle_timeout_ms: u64,
    /// Heartbeat interval advertised to hosts in `ControlMessage::HelloAck`.
    pub control_heartbeat_interval_ms: u64,
    /// Timeout for the first Control WebSocket frame (`Hello`) after upgrade.
    pub cell_hello_timeout_ms: u64,
    /// Bounded drain of peer frames after sending a splice close frame.
    pub cell_close_drain_timeout_ms: u64,
    /// Default drain grace deadline in milliseconds when a drain request omits one.
    pub drain_default_deadline_ms: u64,
    /// Upper bound applied to requested drain deadlines in milliseconds.
    pub drain_max_deadline_ms: u64,
    /// Shared `/readyz` store-probe cache TTL in milliseconds.
    pub readyz_cache_ttl_ms: u64,
    /// Minimum interval between repeated readiness failure warnings.
    pub readyz_warn_interval_ms: u64,
    /// TTL in seconds of `/v1/assign` host-control tokens.
    pub host_assign_token_ttl_secs: u64,
    /// Retention window for revoked/expired lease rows in cleanup cycles.
    pub revoked_lease_retention_ms: u64,
    /// Interval between WAL truncation checkpoints.
    pub wal_truncate_interval_ms: u64,
    /// Maximum attempts for Director-to-Cell revoke/drain pushes.
    pub cell_push_max_attempts: u32,
    /// Base backoff between Director-to-Cell push attempts in milliseconds.
    pub cell_push_retry_backoff_ms: u64,
    /// Grace period for background tasks during graceful server shutdown.
    pub shutdown_grace_ms: u64,
    /// Timeout for internal HTTP clients (Director/Cell/JWKS requests).
    pub internal_http_timeout_ms: u64,
    /// Idle timeout for pooled internal HTTP connections in milliseconds.
    pub internal_http_pool_idle_timeout_ms: u64,
    /// Maximum idle internal HTTP connections per host.
    pub internal_http_pool_max_idle_per_host: usize,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            role: Role::Combined,
            listen_addr: "127.0.0.1:9000"
                .parse()
                .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 9000))),
            data_dir: PathBuf::from(".fast-relay"),
            database_url: None,
            database_max_connections: DEFAULT_DATABASE_MAX_CONNECTIONS,
            database_acquire_timeout_ms: DEFAULT_DATABASE_ACQUIRE_TIMEOUT_MS,
            signing_key_path: None,
            signing_key_pem: None,
            verify_key_paths: Vec::new(),
            verify_keys_pem: None,
            jwks_max_stale_ms: DEFAULT_JWKS_MAX_STALE_MS,
            jwks_fetch_retry_after_ms: DEFAULT_JWKS_FETCH_RETRY_AFTER_MS,
            jwks_refresh_interval_ms: DEFAULT_JWKS_REFRESH_INTERVAL_MS,
            cell_id: "cell-local".to_owned(),
            director_url: None,
            advertise_url: None,
            internal_url: None,
            internal_secret: String::new(),
            admin_secret: None,
            heartbeat_interval_ms: DEFAULT_HEARTBEAT_INTERVAL_MS,
            cell_timeout_ms: DEFAULT_CELL_TIMEOUT_MS,
            lease_ttl_secs: DEFAULT_LEASE_TTL_SECS,
            max_splices_per_endpoint: DEFAULT_MAX_SPLICES_PER_ENDPOINT,
            cell_capacity: DEFAULT_CELL_CAPACITY,
            host_timeout_ms: 5_000,
            tls_cert_path: None,
            tls_key_path: None,
            rate_limit_enabled: true,
            rate_limit_global_per_sec: DEFAULT_RATE_LIMIT_GLOBAL_PER_SEC,
            rate_limit_global_burst: DEFAULT_RATE_LIMIT_GLOBAL_BURST,
            rate_limit_ip_per_sec: DEFAULT_RATE_LIMIT_IP_PER_SEC,
            rate_limit_ip_burst: DEFAULT_RATE_LIMIT_IP_BURST,
            trusted_proxies: Vec::new(),
            max_request_body_bytes: 1_048_576,
            request_timeout_ms: 30_000,
            control_idle_timeout_ms: 75_000,
            control_heartbeat_interval_ms: 10_000,
            cell_hello_timeout_ms: 5_000,
            cell_close_drain_timeout_ms: 200,
            drain_default_deadline_ms: DEFAULT_DRAIN_DEFAULT_DEADLINE_MS,
            drain_max_deadline_ms: DEFAULT_DRAIN_MAX_DEADLINE_MS,
            readyz_cache_ttl_ms: DEFAULT_READYZ_CACHE_TTL_MS,
            readyz_warn_interval_ms: 5_000,
            host_assign_token_ttl_secs: 3_600,
            revoked_lease_retention_ms: 60_000,
            wal_truncate_interval_ms: 30_000,
            cell_push_max_attempts: 3,
            cell_push_retry_backoff_ms: 50,
            shutdown_grace_ms: 5_000,
            internal_http_timeout_ms: 5_000,
            internal_http_pool_idle_timeout_ms: 15_000,
            internal_http_pool_max_idle_per_host: 32,
        }
    }
}

impl ServerConfig {
    /// Parses a TOML configuration document over built-in defaults.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] for TOML syntax errors or unknown keys.
    pub fn from_toml_str(raw: &str) -> Result<Self, CoreError> {
        toml::from_str(raw)
            .map_err(|err| CoreError::Config(format!("invalid TOML configuration: {err}")))
    }

    /// Reads and parses a TOML configuration file over built-in defaults.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] when the file cannot be read or parsed.
    pub fn from_toml_file(path: &Path) -> Result<Self, CoreError> {
        let raw = std::fs::read_to_string(path).map_err(|err| {
            CoreError::Config(format!(
                "failed to read config file {}: {err}",
                path.display()
            ))
        })?;
        Self::from_toml_str(&raw)
    }

    /// Applies every supported `FAST_RELAY_*` environment variable over the
    /// current configuration. Call this after TOML loading and before CLI flags.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] when a variable is not UTF-8 or cannot be
    /// parsed into its target field type.
    pub fn apply_env(&mut self) -> Result<(), CoreError> {
        self.apply_env_with(|name| match std::env::var(name) {
            Ok(value) => Ok(Some(value)),
            Err(std::env::VarError::NotPresent) => Ok(None),
            Err(std::env::VarError::NotUnicode(_)) => Err(CoreError::Config(format!(
                "environment variable {name} is not valid UTF-8"
            ))),
        })
    }

    fn apply_env_with<F>(&mut self, lookup: F) -> Result<(), CoreError>
    where
        F: Fn(&str) -> Result<Option<String>, CoreError>,
    {
        self.apply_env_core(&lookup)?;
        self.apply_env_database(&lookup)?;
        self.apply_env_keys_and_jwks(&lookup)?;
        self.apply_env_lifecycle(&lookup)?;
        self.apply_env_rate_limits(&lookup)?;
        self.apply_env_http_and_reaper(&lookup)
    }

    fn apply_env_core<F>(&mut self, lookup: &F) -> Result<(), CoreError>
    where
        F: Fn(&str) -> Result<Option<String>, CoreError>,
    {
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_ROLE"])? {
            self.role = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) =
            env_first(lookup, &["FAST_RELAY_LISTEN_ADDR", "FAST_RELAY_LISTEN"])?
        {
            self.listen_addr = parse_number(&name, &raw)?;
        }
        if let Some((_, raw)) = env_first(lookup, &["FAST_RELAY_DATA_DIR"])? {
            self.data_dir = PathBuf::from(raw);
        }
        if let Some((_, raw)) = env_first(lookup, &["FAST_RELAY_CELL_ID"])? {
            self.cell_id = raw;
        }
        if let Some((_, raw)) = env_first(lookup, &["FAST_RELAY_DIRECTOR_URL"])? {
            self.director_url = optional_env_string(raw);
        }
        if let Some((_, raw)) = env_first(lookup, &["FAST_RELAY_ADVERTISE_URL"])? {
            self.advertise_url = optional_env_string(raw);
        }
        if let Some((_, raw)) = env_first(lookup, &["FAST_RELAY_INTERNAL_URL"])? {
            self.internal_url = optional_env_string(raw);
        }
        if let Some((_, raw)) = env_first(lookup, &["FAST_RELAY_INTERNAL_SECRET"])? {
            self.internal_secret = raw;
        }
        if let Some((_, raw)) = env_first(lookup, &["FAST_RELAY_ADMIN_SECRET"])? {
            self.admin_secret = optional_env_string(raw);
        }
        if let Some((_, raw)) =
            env_first(lookup, &["FAST_RELAY_TLS_CERT_PATH", "FAST_RELAY_TLS_CERT"])?
        {
            self.tls_cert_path = optional_env_path(raw);
        }
        if let Some((_, raw)) =
            env_first(lookup, &["FAST_RELAY_TLS_KEY_PATH", "FAST_RELAY_TLS_KEY"])?
        {
            self.tls_key_path = optional_env_path(raw);
        }
        Ok(())
    }

    fn apply_env_database<F>(&mut self, lookup: &F) -> Result<(), CoreError>
    where
        F: Fn(&str) -> Result<Option<String>, CoreError>,
    {
        if let Some((_, raw)) = env_first(lookup, &["FAST_RELAY_DATABASE_URL"])? {
            self.database_url = optional_env_string(raw);
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_DATABASE_MAX_CONNECTIONS"])? {
            self.database_max_connections = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_DATABASE_ACQUIRE_TIMEOUT_MS"])? {
            self.database_acquire_timeout_ms = parse_number(&name, &raw)?;
        }
        Ok(())
    }

    fn apply_env_keys_and_jwks<F>(&mut self, lookup: &F) -> Result<(), CoreError>
    where
        F: Fn(&str) -> Result<Option<String>, CoreError>,
    {
        if let Some((_, raw)) = env_first(lookup, &["FAST_RELAY_SIGNING_KEY_PATH"])? {
            self.signing_key_path = optional_env_path(raw);
        }
        if let Some((_, raw)) = env_first(lookup, &["FAST_RELAY_SIGNING_KEY_PEM"])? {
            self.signing_key_pem = optional_env_pem(raw);
        }
        if let Some((name, raw)) = env_first(
            lookup,
            &["FAST_RELAY_VERIFY_KEY_PATHS", "FAST_RELAY_VERIFY_KEY_PATH"],
        )? {
            self.verify_key_paths = parse_env_path_list(&name, &raw)?;
        }
        if let Some((_, raw)) = env_first(lookup, &["FAST_RELAY_VERIFY_KEYS_PEM"])? {
            self.verify_keys_pem = optional_env_pem(raw);
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_JWKS_REFRESH_INTERVAL_MS"])? {
            self.jwks_refresh_interval_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_JWKS_FETCH_RETRY_AFTER_MS"])? {
            self.jwks_fetch_retry_after_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_JWKS_MAX_STALE_MS"])? {
            self.jwks_max_stale_ms = parse_number(&name, &raw)?;
        }
        Ok(())
    }

    fn apply_env_lifecycle<F>(&mut self, lookup: &F) -> Result<(), CoreError>
    where
        F: Fn(&str) -> Result<Option<String>, CoreError>,
    {
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_READYZ_CACHE_TTL_MS"])? {
            self.readyz_cache_ttl_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_HEARTBEAT_INTERVAL_MS"])? {
            self.heartbeat_interval_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_CELL_TIMEOUT_MS"])? {
            self.cell_timeout_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_DRAIN_DEFAULT_DEADLINE_MS"])? {
            self.drain_default_deadline_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_DRAIN_MAX_DEADLINE_MS"])? {
            self.drain_max_deadline_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(
            lookup,
            &["FAST_RELAY_LEASE_TTL_SECS", "FAST_RELAY_LEASE_TTL"],
        )? {
            self.lease_ttl_secs = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_MAX_SPLICES_PER_ENDPOINT"])? {
            self.max_splices_per_endpoint = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_CELL_CAPACITY"])? {
            self.cell_capacity = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_HOST_TIMEOUT_MS"])? {
            self.host_timeout_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_CONTROL_IDLE_TIMEOUT_MS"])? {
            self.control_idle_timeout_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_CONTROL_HEARTBEAT_INTERVAL_MS"])?
        {
            self.control_heartbeat_interval_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_CELL_HELLO_TIMEOUT_MS"])? {
            self.cell_hello_timeout_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_CELL_CLOSE_DRAIN_TIMEOUT_MS"])? {
            self.cell_close_drain_timeout_ms = parse_number(&name, &raw)?;
        }
        Ok(())
    }

    fn apply_env_rate_limits<F>(&mut self, lookup: &F) -> Result<(), CoreError>
    where
        F: Fn(&str) -> Result<Option<String>, CoreError>,
    {
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_RATE_LIMIT_ENABLED"])? {
            self.rate_limit_enabled = parse_bool(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(
            lookup,
            &[
                "FAST_RELAY_RATE_LIMIT_GLOBAL_PER_SEC",
                "FAST_RELAY_RATE_LIMIT_GLOBAL_PER_SECOND",
            ],
        )? {
            self.rate_limit_global_per_sec = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_RATE_LIMIT_GLOBAL_BURST"])? {
            self.rate_limit_global_burst = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(
            lookup,
            &[
                "FAST_RELAY_RATE_LIMIT_IP_PER_SEC",
                "FAST_RELAY_RATE_LIMIT_PER_IP_PER_SECOND",
                "FAST_RELAY_RATE_LIMIT_PER_IP_PER_SEC",
            ],
        )? {
            self.rate_limit_ip_per_sec = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(
            lookup,
            &[
                "FAST_RELAY_RATE_LIMIT_IP_BURST",
                "FAST_RELAY_RATE_LIMIT_PER_IP_BURST",
            ],
        )? {
            self.rate_limit_ip_burst = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(
            lookup,
            &["FAST_RELAY_TRUSTED_PROXIES", "FAST_RELAY_TRUSTED_PROXY"],
        )? {
            self.trusted_proxies = parse_env_list(&name, &raw)?;
        }
        Ok(())
    }

    fn apply_env_http_and_reaper<F>(&mut self, lookup: &F) -> Result<(), CoreError>
    where
        F: Fn(&str) -> Result<Option<String>, CoreError>,
    {
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_MAX_REQUEST_BODY_BYTES"])? {
            self.max_request_body_bytes = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_REQUEST_TIMEOUT_MS"])? {
            self.request_timeout_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_READYZ_WARN_INTERVAL_MS"])? {
            self.readyz_warn_interval_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_HOST_ASSIGN_TOKEN_TTL_SECS"])? {
            self.host_assign_token_ttl_secs = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_REVOKED_LEASE_RETENTION_MS"])? {
            self.revoked_lease_retention_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_WAL_TRUNCATE_INTERVAL_MS"])? {
            self.wal_truncate_interval_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_CELL_PUSH_MAX_ATTEMPTS"])? {
            self.cell_push_max_attempts = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_CELL_PUSH_RETRY_BACKOFF_MS"])? {
            self.cell_push_retry_backoff_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_SHUTDOWN_GRACE_MS"])? {
            self.shutdown_grace_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) = env_first(lookup, &["FAST_RELAY_INTERNAL_HTTP_TIMEOUT_MS"])? {
            self.internal_http_timeout_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) =
            env_first(lookup, &["FAST_RELAY_INTERNAL_HTTP_POOL_IDLE_TIMEOUT_MS"])?
        {
            self.internal_http_pool_idle_timeout_ms = parse_number(&name, &raw)?;
        }
        if let Some((name, raw)) =
            env_first(lookup, &["FAST_RELAY_INTERNAL_HTTP_POOL_MAX_IDLE_PER_HOST"])?
        {
            self.internal_http_pool_max_idle_per_host = parse_number(&name, &raw)?;
        }
        Ok(())
    }

    /// Validates every configuration value before startup opens any resource.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] with a descriptive message for the first
    /// invalid or out-of-range value.
    pub fn validate(&self) -> Result<(), CoreError> {
        self.validate_role_and_endpoints()?;
        self.validate_database()?;
        self.validate_keys_and_jwks()?;
        self.validate_rate_limits()?;
        self.validate_lifecycle()?;
        self.validate_limits()?;
        self.validate_http_and_reaper()
    }

    fn validate_role_and_endpoints(&self) -> Result<(), CoreError> {
        if self.data_dir.as_os_str().is_empty() {
            return Err(CoreError::Config("data_dir must not be empty".to_owned()));
        }
        let cell_id = self.cell_id.as_str();
        if self.role == Role::Cell && cell_id.trim().is_empty() {
            return Err(CoreError::Config(
                "cell role requires a non-empty cell_id".to_owned(),
            ));
        }
        if !cell_id.trim().is_empty() {
            relay_proto::validate_cell_id(cell_id)
                .map_err(|err| CoreError::Config(format!("invalid cell_id {cell_id:?}: {err}")))?;
        }
        if matches!(self.role, Role::Director | Role::Cell)
            && self.internal_secret.trim().is_empty()
        {
            return Err(CoreError::Config(format!(
                "{} role requires a non-empty internal_secret",
                self.role
            )));
        }
        if let Some(secret) = &self.admin_secret
            && secret.trim().is_empty()
        {
            return Err(CoreError::Config(
                "admin_secret must not be empty when configured".to_owned(),
            ));
        }
        match &self.director_url {
            Some(url) => {
                validate_url("director_url", url, &["http", "https"])?;
            }
            None if self.role == Role::Cell => {
                return Err(CoreError::Config(
                    "cell role requires director_url".to_owned(),
                ));
            }
            None => {}
        }
        if let Some(url) = &self.advertise_url {
            validate_url("advertise_url", url, &["http", "https", "ws", "wss"])?;
        }
        if let Some(url) = &self.internal_url {
            validate_url("internal_url", url, &["http", "https", "ws", "wss"])?;
        }
        match (&self.tls_cert_path, &self.tls_key_path) {
            (Some(cert), Some(key)) => {
                validate_path("tls_cert_path", cert)?;
                validate_path("tls_key_path", key)?;
            }
            (None, None) => {}
            _ => {
                return Err(CoreError::Config(
                    "tls_cert_path and tls_key_path must be configured together".to_owned(),
                ));
            }
        }
        Ok(())
    }

    fn validate_database(&self) -> Result<(), CoreError> {
        ensure_range_u32(
            "database_max_connections",
            self.database_max_connections,
            4,
            256,
        )?;
        ensure_range_u64(
            "database_acquire_timeout_ms",
            self.database_acquire_timeout_ms,
            1,
            600_000,
        )?;
        let postgres = match self.database_url.as_deref() {
            Some(raw) => {
                let url = raw.trim();
                if url.is_empty() {
                    return Err(CoreError::Config(
                        "database_url must not be empty when configured".to_owned(),
                    ));
                }
                if let Some(rest) = url
                    .strip_prefix("postgres://")
                    .or_else(|| url.strip_prefix("postgresql://"))
                {
                    if rest.trim().is_empty() {
                        return Err(CoreError::Config(
                            "database_url must include a PostgreSQL target".to_owned(),
                        ));
                    }
                    let parsed = reqwest::Url::parse(url).map_err(|err| {
                        CoreError::Config(format!("database_url is not a valid URL: {err}"))
                    })?;
                    if parsed.host_str().is_none() {
                        return Err(CoreError::Config(
                            "database_url must include a PostgreSQL host".to_owned(),
                        ));
                    }
                    true
                } else if let Some(target) = url.strip_prefix("sqlite://") {
                    if target.trim().is_empty() {
                        return Err(CoreError::Config(
                            "sqlite database url must include a file path".to_owned(),
                        ));
                    }
                    false
                } else {
                    return Err(CoreError::Config(format!(
                        "database_url must start with postgres://, postgresql:// or sqlite://; got {url:?}"
                    )));
                }
            }
            None => false,
        };
        if postgres && !matches!(self.role, Role::Cell) && !self.has_explicit_signing_key() {
            return Err(CoreError::Config(
                "postgresql store requires an explicit signing key via signing_key_path or signing_key_pem (FAST_RELAY_SIGNING_KEY_PATH / FAST_RELAY_SIGNING_KEY_PEM)".to_owned(),
            ));
        }
        Ok(())
    }

    fn has_explicit_signing_key(&self) -> bool {
        self.signing_key_path
            .as_ref()
            .is_some_and(|path| !path.as_os_str().is_empty())
            || self
                .signing_key_pem
                .as_deref()
                .is_some_and(|pem| !pem.trim().is_empty())
    }

    fn validate_keys_and_jwks(&self) -> Result<(), CoreError> {
        if let Some(path) = &self.signing_key_path {
            validate_path("signing_key_path", path)?;
        }
        if let Some(pem) = &self.signing_key_pem
            && pem.trim().is_empty()
        {
            return Err(CoreError::Config(
                "signing_key_pem must not be empty when configured".to_owned(),
            ));
        }
        for path in &self.verify_key_paths {
            validate_path("verify_key_paths", path)?;
        }
        if let Some(pem) = &self.verify_keys_pem
            && pem.trim().is_empty()
        {
            return Err(CoreError::Config(
                "verify_keys_pem must not be empty when configured".to_owned(),
            ));
        }
        ensure_range_u64(
            "jwks_refresh_interval_ms",
            self.jwks_refresh_interval_ms,
            1,
            86_400_000,
        )?;
        ensure_range_u64(
            "jwks_fetch_retry_after_ms",
            self.jwks_fetch_retry_after_ms,
            1,
            86_400_000,
        )?;
        ensure_range_u64("jwks_max_stale_ms", self.jwks_max_stale_ms, 1, 86_400_000)?;
        if self.jwks_fetch_retry_after_ms > self.jwks_max_stale_ms {
            return Err(CoreError::Config(format!(
                "jwks_fetch_retry_after_ms ({}) must not exceed jwks_max_stale_ms ({})",
                self.jwks_fetch_retry_after_ms, self.jwks_max_stale_ms
            )));
        }
        Ok(())
    }

    fn validate_rate_limits(&self) -> Result<(), CoreError> {
        ensure_range_u32(
            "rate_limit_global_per_sec",
            self.rate_limit_global_per_sec,
            1,
            1_000_000,
        )?;
        ensure_range_u32(
            "rate_limit_global_burst",
            self.rate_limit_global_burst,
            1,
            10_000_000,
        )?;
        ensure_range_u32(
            "rate_limit_ip_per_sec",
            self.rate_limit_ip_per_sec,
            1,
            1_000_000,
        )?;
        ensure_range_u32(
            "rate_limit_ip_burst",
            self.rate_limit_ip_burst,
            1,
            10_000_000,
        )?;
        crate::rate_limit::validate_trusted_proxies(&self.trusted_proxies)
    }

    fn validate_lifecycle(&self) -> Result<(), CoreError> {
        ensure_range_u64("readyz_cache_ttl_ms", self.readyz_cache_ttl_ms, 1, 60_000)?;
        ensure_range_u64(
            "readyz_warn_interval_ms",
            self.readyz_warn_interval_ms,
            1,
            600_000,
        )?;
        ensure_range_u64(
            "heartbeat_interval_ms",
            self.heartbeat_interval_ms,
            1,
            60_000,
        )?;
        ensure_range_u64("cell_timeout_ms", self.cell_timeout_ms, 3, 600_000)?;
        if self.heartbeat_interval_ms >= self.cell_timeout_ms {
            return Err(CoreError::Config(format!(
                "heartbeat_interval_ms ({}) must be less than cell_timeout_ms ({})",
                self.heartbeat_interval_ms, self.cell_timeout_ms
            )));
        }
        ensure_range_u64(
            "drain_default_deadline_ms",
            self.drain_default_deadline_ms,
            0,
            MAX_DRAIN_MAX_DEADLINE_MS,
        )?;
        ensure_range_u64(
            "drain_max_deadline_ms",
            self.drain_max_deadline_ms,
            1,
            MAX_DRAIN_MAX_DEADLINE_MS,
        )?;
        if self.drain_default_deadline_ms > self.drain_max_deadline_ms {
            return Err(CoreError::Config(format!(
                "drain_default_deadline_ms ({}) must not exceed drain_max_deadline_ms ({})",
                self.drain_default_deadline_ms, self.drain_max_deadline_ms
            )));
        }
        ensure_range_u64("lease_ttl_secs", self.lease_ttl_secs, 1, 604_800)?;
        ensure_range_u32("cell_capacity", self.cell_capacity, 1, 1_000_000)?;
        ensure_range_usize(
            "max_splices_per_endpoint",
            self.max_splices_per_endpoint,
            1,
            1_000_000,
        )?;
        let capacity = u64::from(self.cell_capacity);
        let limit = u64::try_from(self.max_splices_per_endpoint).map_err(|_| {
            CoreError::Config("max_splices_per_endpoint does not fit host size".to_owned())
        })?;
        if limit > capacity {
            return Err(CoreError::Config(format!(
                "max_splices_per_endpoint ({limit}) must not exceed cell_capacity ({capacity})"
            )));
        }
        ensure_range_u64("host_timeout_ms", self.host_timeout_ms, 1, 600_000)?;
        ensure_range_u64(
            "control_idle_timeout_ms",
            self.control_idle_timeout_ms,
            2,
            86_400_000,
        )?;
        ensure_range_u64(
            "control_heartbeat_interval_ms",
            self.control_heartbeat_interval_ms,
            1,
            86_400_000,
        )?;
        ensure_range_u64(
            "cell_hello_timeout_ms",
            self.cell_hello_timeout_ms,
            1,
            300_000,
        )?;
        ensure_range_u64(
            "cell_close_drain_timeout_ms",
            self.cell_close_drain_timeout_ms,
            1,
            60_000,
        )
    }

    fn validate_limits(&self) -> Result<(), CoreError> {
        ensure_range_usize(
            "max_request_body_bytes",
            self.max_request_body_bytes,
            1,
            1_073_741_824,
        )?;
        ensure_range_u64("request_timeout_ms", self.request_timeout_ms, 1, 3_600_000)?;
        Ok(())
    }

    fn validate_http_and_reaper(&self) -> Result<(), CoreError> {
        ensure_range_u64(
            "host_assign_token_ttl_secs",
            self.host_assign_token_ttl_secs,
            1,
            604_800,
        )?;
        ensure_range_u64(
            "revoked_lease_retention_ms",
            self.revoked_lease_retention_ms,
            1,
            604_800_000,
        )?;
        ensure_range_u64(
            "wal_truncate_interval_ms",
            self.wal_truncate_interval_ms,
            1,
            3_600_000,
        )?;
        ensure_range_u32("cell_push_max_attempts", self.cell_push_max_attempts, 1, 10)?;
        ensure_range_u64(
            "cell_push_retry_backoff_ms",
            self.cell_push_retry_backoff_ms,
            1,
            60_000,
        )?;
        ensure_range_u64("shutdown_grace_ms", self.shutdown_grace_ms, 1, 300_000)?;
        ensure_range_u64(
            "internal_http_timeout_ms",
            self.internal_http_timeout_ms,
            1,
            300_000,
        )?;
        ensure_range_u64(
            "internal_http_pool_idle_timeout_ms",
            self.internal_http_pool_idle_timeout_ms,
            1,
            3_600_000,
        )?;
        ensure_range_usize(
            "internal_http_pool_max_idle_per_host",
            self.internal_http_pool_max_idle_per_host,
            1,
            1_024,
        )
    }

    /// Sets the role.
    #[must_use]
    pub const fn with_role(mut self, role: Role) -> Self {
        self.role = role;
        self
    }

    /// Sets the listen address.
    #[must_use]
    pub const fn with_listen_addr(mut self, listen_addr: SocketAddr) -> Self {
        self.listen_addr = listen_addr;
        self
    }

    /// Sets the data directory.
    #[must_use]
    pub fn with_data_dir(mut self, data_dir: impl Into<PathBuf>) -> Self {
        self.data_dir = data_dir.into();
        self
    }

    /// Sets the database URL.
    #[must_use]
    pub fn with_database_url(mut self, url: impl Into<String>) -> Self {
        self.database_url = Some(url.into());
        self
    }

    /// Sets PostgreSQL connection pool size and acquire timeout.
    #[must_use]
    pub const fn with_database_pool(
        mut self,
        max_connections: u32,
        acquire_timeout_ms: u64,
    ) -> Self {
        self.database_max_connections = max_connections;
        self.database_acquire_timeout_ms = acquire_timeout_ms;
        self
    }

    /// Sets the trusted reverse proxy IPs or CIDRs used for client IP extraction.
    #[must_use]
    pub fn with_trusted_proxies(mut self, trusted_proxies: Vec<String>) -> Self {
        self.trusted_proxies = trusted_proxies;
        self
    }

    /// Sets the `/readyz` cache TTL in milliseconds.
    #[must_use]
    pub const fn with_readyz_cache_ttl_ms(mut self, ttl_ms: u64) -> Self {
        self.readyz_cache_ttl_ms = ttl_ms;
        self
    }

    /// Sets the default drain grace deadline in milliseconds.
    #[must_use]
    pub const fn with_drain_default_deadline_ms(mut self, deadline_ms: u64) -> Self {
        self.drain_default_deadline_ms = deadline_ms;
        self
    }

    /// Sets the maximum drain grace deadline in milliseconds.
    #[must_use]
    pub const fn with_drain_max_deadline_ms(mut self, deadline_ms: u64) -> Self {
        self.drain_max_deadline_ms = deadline_ms;
        self
    }

    /// Sets the shared signing key path.
    #[must_use]
    pub fn with_signing_key_path(mut self, path: impl Into<PathBuf>) -> Self {
        self.signing_key_path = Some(path.into());
        self
    }

    /// Sets the inline signing key PEM.
    #[must_use]
    pub fn with_signing_key_pem(mut self, pem: impl Into<String>) -> Self {
        self.signing_key_pem = Some(pem.into());
        self
    }

    /// Sets historical verification key paths for rotation.
    #[must_use]
    pub fn with_verify_key_paths(mut self, paths: Vec<PathBuf>) -> Self {
        self.verify_key_paths = paths;
        self
    }

    /// Sets inline historical verification key PEMs for rotation.
    #[must_use]
    pub fn with_verify_keys_pem(mut self, pem: impl Into<String>) -> Self {
        self.verify_keys_pem = Some(pem.into());
        self
    }

    /// Sets the maximum stale-if-error window for cached JWKS keys.
    #[must_use]
    pub const fn with_jwks_max_stale_ms(mut self, ms: u64) -> Self {
        self.jwks_max_stale_ms = ms;
        self
    }

    /// Sets the cooldown between failed JWKS refresh attempts.
    #[must_use]
    pub const fn with_jwks_fetch_retry_after_ms(mut self, ms: u64) -> Self {
        self.jwks_fetch_retry_after_ms = ms;
        self
    }

    /// Sets the periodic JWKS refresh interval.
    #[must_use]
    pub const fn with_jwks_refresh_interval_ms(mut self, ms: u64) -> Self {
        self.jwks_refresh_interval_ms = ms;
        self
    }

    /// Sets the cell id.
    #[must_use]
    pub fn with_cell_id(mut self, cell_id: impl Into<String>) -> Self {
        self.cell_id = cell_id.into();
        self
    }

    /// Sets the Director base URL.
    #[must_use]
    pub fn with_director_url(mut self, url: impl Into<String>) -> Self {
        self.director_url = Some(url.into());
        self
    }

    /// Sets the shared internal secret.
    #[must_use]
    pub fn with_internal_secret(mut self, secret: impl Into<String>) -> Self {
        self.internal_secret = secret.into();
        self
    }

    /// Sets the per-endpoint splice quota.
    #[must_use]
    pub const fn with_max_splices_per_endpoint(mut self, max: usize) -> Self {
        self.max_splices_per_endpoint = max;
        self
    }

    /// Sets the Cell heartbeat interval.
    #[must_use]
    pub const fn with_heartbeat_interval_ms(mut self, interval_ms: u64) -> Self {
        self.heartbeat_interval_ms = interval_ms;
        self
    }

    /// Sets the Cell timeout used by the Director.
    #[must_use]
    pub const fn with_cell_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.cell_timeout_ms = timeout_ms;
        self
    }

    /// Enables TLS using the given PEM certificate chain and private key paths.
    #[must_use]
    pub fn with_tls(mut self, cert_path: impl Into<PathBuf>, key_path: impl Into<PathBuf>) -> Self {
        self.tls_cert_path = Some(cert_path.into());
        self.tls_key_path = Some(key_path.into());
        self
    }

    /// Enables or disables pre-auth rate limiting.
    #[must_use]
    pub const fn with_rate_limit_enabled(mut self, enabled: bool) -> Self {
        self.rate_limit_enabled = enabled;
        self
    }

    /// Configures global and per-IP token-bucket rate limits.
    #[must_use]
    pub const fn with_rate_limits(
        mut self,
        global_per_sec: u32,
        global_burst: u32,
        ip_per_sec: u32,
        ip_burst: u32,
    ) -> Self {
        self.rate_limit_global_per_sec = global_per_sec;
        self.rate_limit_global_burst = global_burst;
        self.rate_limit_ip_per_sec = ip_per_sec;
        self.rate_limit_ip_burst = ip_burst;
        self
    }

    /// Configures only the per-IP rate limit, keeping the global limit.
    #[must_use]
    pub const fn with_per_ip_rate_limit(mut self, per_second: u32, burst: u32) -> Self {
        self.rate_limit_ip_per_sec = per_second;
        self.rate_limit_ip_burst = burst;
        self
    }

    /// Sets the maximum HTTP request body size in bytes.
    #[must_use]
    pub const fn with_max_request_body_bytes(mut self, bytes: usize) -> Self {
        self.max_request_body_bytes = bytes;
        self
    }

    /// Sets the per-request HTTP timeout in milliseconds.
    #[must_use]
    pub const fn with_request_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.request_timeout_ms = timeout_ms;
        self
    }

    /// Sets the Control WebSocket idle timeout in milliseconds.
    #[must_use]
    pub const fn with_control_idle_timeout_ms(mut self, timeout_ms: u64) -> Self {
        self.control_idle_timeout_ms = timeout_ms;
        self
    }
}

type EnvLookup<'a> = &'a dyn Fn(&str) -> Result<Option<String>, CoreError>;

fn env_first(lookup: EnvLookup<'_>, names: &[&str]) -> Result<Option<(String, String)>, CoreError> {
    for name in names {
        if let Some(value) = lookup(name)? {
            return Ok(Some(((*name).to_owned(), value)));
        }
    }
    Ok(None)
}

fn parse_number<T>(name: &str, raw: &str) -> Result<T, CoreError>
where
    T: FromStr,
    T::Err: Display,
{
    raw.trim()
        .parse::<T>()
        .map_err(|err| CoreError::Config(format!("{name}: invalid value {raw:?}: {err}")))
}

fn parse_bool(name: &str, raw: &str) -> Result<bool, CoreError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(CoreError::Config(format!(
            "{name}: invalid boolean {raw:?}; expected true or false"
        ))),
    }
}

fn optional_env_string(raw: String) -> Option<String> {
    if raw.trim().is_empty() {
        None
    } else {
        Some(raw)
    }
}

fn optional_env_path(raw: String) -> Option<PathBuf> {
    optional_env_string(raw).map(PathBuf::from)
}

fn optional_env_pem(raw: String) -> Option<String> {
    optional_env_string(raw)
}

fn parse_env_list(name: &str, raw: &str) -> Result<Vec<String>, CoreError> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }
    raw.split(',')
        .map(|part| {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                Err(CoreError::Config(format!(
                    "{name}: comma-separated list contains an empty entry"
                )))
            } else {
                Ok(trimmed.to_owned())
            }
        })
        .collect()
}

fn parse_env_path_list(name: &str, raw: &str) -> Result<Vec<PathBuf>, CoreError> {
    parse_env_list(name, raw).map(|values| values.into_iter().map(PathBuf::from).collect())
}

fn validate_path(field: &str, path: &Path) -> Result<(), CoreError> {
    if path.as_os_str().is_empty() {
        return Err(CoreError::Config(format!(
            "{field} must not be empty when configured"
        )));
    }
    Ok(())
}

fn validate_url(field: &str, raw: &str, allowed_schemes: &[&str]) -> Result<(), CoreError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CoreError::Config(format!(
            "{field} must not be empty when configured"
        )));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|err| CoreError::Config(format!("{field} is not a valid URL: {err}")))?;
    if !allowed_schemes.contains(&parsed.scheme()) {
        return Err(CoreError::Config(format!(
            "{field} must use one of these schemes: {}",
            allowed_schemes.join(", ")
        )));
    }
    if parsed.host_str().is_none() {
        return Err(CoreError::Config(format!(
            "{field} must include a host name"
        )));
    }
    Ok(())
}

fn ensure_range_u64(field: &str, value: u64, min: u64, max: u64) -> Result<(), CoreError> {
    if !(min..=max).contains(&value) {
        return Err(CoreError::Config(format!(
            "{field} must be between {min} and {max}, got {value}"
        )));
    }
    Ok(())
}

fn ensure_range_u32(field: &str, value: u32, min: u32, max: u32) -> Result<(), CoreError> {
    if !(min..=max).contains(&value) {
        return Err(CoreError::Config(format!(
            "{field} must be between {min} and {max}, got {value}"
        )));
    }
    Ok(())
}

fn ensure_range_usize(field: &str, value: usize, min: usize, max: usize) -> Result<(), CoreError> {
    if !(min..=max).contains(&value) {
        return Err(CoreError::Config(format!(
            "{field} must be between {min} and {max}, got {value}"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "test/config.rs"]
mod tests;
