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
    /// Directory holding the SQLite database and the ES256 signing key.
    pub data_dir: PathBuf,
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
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            role: Role::Combined,
            listen_addr: "127.0.0.1:9000"
                .parse()
                .unwrap_or_else(|_| SocketAddr::from(([127, 0, 0, 1], 9000))),
            data_dir: PathBuf::from(".fast-relay"),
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
}
