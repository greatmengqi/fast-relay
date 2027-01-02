//! Server configuration types.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::str::FromStr;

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

/// Runtime configuration for all three serving roles.
#[derive(Debug, Clone)]
pub struct ServerConfig {
    /// Role to run.
    pub role: Role,
    /// Listen address (port `0` picks an ephemeral port).
    pub listen_addr: SocketAddr,
    /// Directory holding the local SQLite database and optional signing key.
    pub data_dir: PathBuf,
    /// Database URL: `postgres://`/`postgresql://` selects PostgreSQL, `sqlite://`
    /// selects a SQLite file, and unset defaults to `<data_dir>/director.db`.
    pub database_url: Option<String>,
    /// Maximum PostgreSQL connection pool size (validated to 4..=256).
    pub database_max_connections: u32,
    /// PostgreSQL pool acquire timeout in milliseconds.
    pub database_acquire_timeout_ms: u64,
    /// Optional path to a shared PKCS#8 PEM signing key for stateless Directors.
    pub signing_key_path: Option<PathBuf>,
    /// Optional inline PEM signing key (for example from an environment variable).
    pub signing_key_pem: Option<String>,
    /// Optional historical verification key PEM paths for key rotation.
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
    pub tls_cert_path: Option<PathBuf>,
    /// Optional PEM private key path enabling native TLS (HTTPS + WSS).
    pub tls_key_path: Option<PathBuf>,
    /// Whether pre-auth IP and global rate limiting is enabled.
    pub rate_limit_enabled: bool,
    /// Sustained global requests per second allowed across all clients.
    pub rate_limit_global_per_second: u32,
    /// Global burst capacity.
    pub rate_limit_global_burst: u32,
    /// Sustained requests per second allowed per client IP.
    pub rate_limit_per_ip_per_second: u32,
    /// Per-client-IP burst capacity.
    pub rate_limit_per_ip_burst: u32,
    /// Reverse proxy IPs/CIDRs trusted to supply `X-Forwarded-For`.
    pub trusted_proxies: Vec<String>,
    /// Maximum accepted HTTP request body size in bytes.
    pub max_request_body_bytes: usize,
    /// Per-request HTTP timeout in milliseconds.
    pub request_timeout_ms: u64,
    /// Idle timeout for host Control WebSocket sessions in milliseconds.
    pub control_idle_timeout_ms: u64,
    /// Default drain grace deadline in milliseconds when a drain request omits one.
    pub drain_default_deadline_ms: u64,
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
            database_max_connections: 32,
            database_acquire_timeout_ms: 10_000,
            signing_key_path: None,
            signing_key_pem: None,
            verify_key_paths: Vec::new(),
            verify_keys_pem: None,
            jwks_max_stale_ms: 30 * 60 * 1_000,
            jwks_fetch_retry_after_ms: 30 * 1_000,
            jwks_refresh_interval_ms: 60 * 1_000,
            cell_id: "cell-local".to_owned(),
            director_url: None,
            advertise_url: None,
            internal_url: None,
            internal_secret: String::new(),
            admin_secret: None,
            heartbeat_interval_ms: 500,
            cell_timeout_ms: 5_000,
            lease_ttl_secs: 30,
            max_splices_per_endpoint: 4,
            cell_capacity: 1024,
            host_timeout_ms: 5_000,
            tls_cert_path: None,
            tls_key_path: None,
            rate_limit_enabled: true,
            rate_limit_global_per_second: 10_000,
            rate_limit_global_burst: 20_000,
            rate_limit_per_ip_per_second: 500,
            rate_limit_per_ip_burst: 1_000,
            trusted_proxies: Vec::new(),
            max_request_body_bytes: 1024 * 1024,
            request_timeout_ms: 30_000,
            control_idle_timeout_ms: 75_000,
            drain_default_deadline_ms: 30_000,
        }
    }
}

impl ServerConfig {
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

    /// Sets the default drain grace deadline in milliseconds.
    #[must_use]
    pub const fn with_drain_default_deadline_ms(mut self, deadline_ms: u64) -> Self {
        self.drain_default_deadline_ms = deadline_ms;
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
        global_per_second: u32,
        global_burst: u32,
        per_ip_per_second: u32,
        per_ip_burst: u32,
    ) -> Self {
        self.rate_limit_global_per_second = global_per_second;
        self.rate_limit_global_burst = global_burst;
        self.rate_limit_per_ip_per_second = per_ip_per_second;
        self.rate_limit_per_ip_burst = per_ip_burst;
        self
    }

    /// Configures only the per-IP rate limit, keeping the global limit.
    #[must_use]
    pub const fn with_per_ip_rate_limit(mut self, per_second: u32, burst: u32) -> Self {
        self.rate_limit_per_ip_per_second = per_second;
        self.rate_limit_per_ip_burst = burst;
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
