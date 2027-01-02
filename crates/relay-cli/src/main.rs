//! `fast-relay` command line interface.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, Parser, Subcommand, ValueEnum};
use relay_core::{Role, ServerConfig, TokenAuthority, start_server};
use relay_proto::{
    AdminStatusResponse, DrainRequest, DrainResponse, RevokeRequest, RevokeResponse, TokenScope,
    validate_cell_id, validate_endpoint_id, validate_resource_id,
};
use relay_sdk::{
    ClientConfig, ClientDialer, HostAgent, HostConfig, HostIdentity, HostIdentityPin, MuxConfig,
    MuxTunnel, bridge_mux_stream_tcp, bridge_secure_tcp, init_crypto_provider,
};
use serde::Serialize;
use serde::de::DeserializeOwned;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tracing_subscriber::EnvFilter;

const DEFAULT_DATA_DIR: &str = ".fast-relay";
const DEFAULT_REVOKE_REASON: &str = "operator_requested";

#[derive(Debug, Parser)]
#[command(
    name = "fast-relay",
    version,
    about = "Zero-inbound, E2EE blind relay: Director + Cell control/data plane and SDK CLI"
)]
struct Cli {
    /// Director base HTTP URL (used by `status`, `revoke`, `cell drain` and `dial`).
    #[arg(long, global = true, env = "FAST_RELAY_DIRECTOR")]
    director: Option<String>,
    /// Admin capability token for `status`, `revoke` and `cell drain`.
    #[arg(long, global = true, env = "FAST_RELAY_ADMIN_TOKEN")]
    admin_token: Option<String>,
    /// Directory holding the local database, signing key and host identity.
    #[arg(long, global = true, env = "FAST_RELAY_DATA_DIR")]
    data_dir: Option<PathBuf>,
    /// Log format for serving/SDK commands.
    #[arg(
        long,
        global = true,
        env = "FAST_RELAY_LOG_FORMAT",
        default_value = "text"
    )]
    log_format: String,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
#[allow(clippy::large_enum_variant)]
enum Command {
    /// Run a combined, director or cell server.
    Serve(ServeArgs),
    /// Inspect and validate unified server configuration.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Fetch Director status (`GET /v1/admin/status`).
    Status,
    /// Revoke an endpoint or a specific lease.
    Revoke(RevokeArgs),
    /// Cell operations.
    Cell {
        #[command(subcommand)]
        command: CellCommand,
    },
    /// Capability token operations.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Expose a local TCP target through a Cell (zero inbound on the host).
    Expose(ExposeArgs),
    /// Listen locally and forward each TCP connection to a remote endpoint.
    Dial(DialArgs),
    /// Export TypeScript bindings for all Director protocol types.
    GenerateTs(GenerateTsArgs),
}

#[derive(Debug, Args)]
struct GenerateTsArgs {
    /// Directory that receives the generated `.ts` files and `index.ts`.
    #[arg(long)]
    out: PathBuf,
}

#[derive(Debug, Args)]
struct ConfigValidateArgs {
    /// TOML configuration file to load, overlay with FAST_RELAY_* env vars and validate.
    #[arg(long)]
    config: PathBuf,
}

#[derive(Debug, Subcommand)]
enum ConfigCommand {
    /// Validate a configuration file using the same checks as server startup.
    Validate(ConfigValidateArgs),
    /// Print the complete reference configuration template.
    Example,
}

#[derive(Debug, Args)]
#[allow(clippy::struct_field_names)]
struct ServeArgs {
    /// Server role: combined, director or cell.
    #[arg(long, value_parser = parse_role)]
    role: Option<Role>,
    /// Listen address, e.g. 127.0.0.1:9000.
    #[arg(long = "listen-addr", alias = "listen")]
    listen_addr: Option<String>,
    /// Cell identifier (cell and combined roles).
    #[arg(long)]
    cell_id: Option<String>,
    /// Director base HTTP URL (required for the cell role).
    #[arg(long)]
    director_url: Option<String>,
    /// Database URL (`postgres://...` or `sqlite://...`).
    #[arg(long)]
    database_url: Option<String>,
    /// Maximum PostgreSQL connection pool size (4..=256).
    #[arg(long)]
    database_max_connections: Option<u32>,
    /// PostgreSQL pool acquire timeout in milliseconds.
    #[arg(long)]
    database_acquire_timeout_ms: Option<u64>,
    /// PEM file containing the shared ES256 signing key.
    #[arg(long)]
    signing_key_path: Option<PathBuf>,
    /// Inline PEM ES256 signing key (prefer FAST_RELAY_SIGNING_KEY_PEM in production).
    #[arg(long, hide_env_values = true)]
    signing_key_pem: Option<String>,
    /// Additional historical verification key PEM files for smooth rotation.
    #[arg(long = "verify-key-paths", alias = "verify-key-path")]
    verify_key_paths: Vec<PathBuf>,
    /// Inline PEM blocks of additional verification keys.
    #[arg(long, hide_env_values = true)]
    verify_keys_pem: Option<String>,
    /// Maximum stale-if-error window for cached remote JWKS (milliseconds).
    #[arg(long)]
    jwks_max_stale_ms: Option<u64>,
    /// Cooldown between failed remote JWKS refreshes (milliseconds).
    #[arg(long)]
    jwks_fetch_retry_after_ms: Option<u64>,
    /// Periodic remote JWKS refresh interval (milliseconds).
    #[arg(long)]
    jwks_refresh_interval_ms: Option<u64>,
    /// Dialer-facing Cell WebSocket base URL override.
    #[arg(long)]
    advertise_url: Option<String>,
    /// Director-to-Cell internal HTTP base URL override.
    #[arg(long)]
    internal_url: Option<String>,
    /// Shared secret for Director <-> Cell internal calls.
    #[arg(long)]
    internal_secret: Option<String>,
    /// Optional admin secret accepted via the x-fast-relay-admin-secret header.
    #[arg(long)]
    admin_secret: Option<String>,
    /// Lease TTL in seconds.
    #[arg(long = "lease-ttl-secs", alias = "lease-ttl")]
    lease_ttl_secs: Option<u64>,
    /// Director Cell heartbeat timeout in milliseconds.
    #[arg(long)]
    cell_timeout_ms: Option<u64>,
    /// Cell heartbeat interval in milliseconds.
    #[arg(long)]
    heartbeat_interval_ms: Option<u64>,
    /// Maximum concurrent inbound splices per endpoint.
    #[arg(long)]
    max_splices_per_endpoint: Option<usize>,
    /// How long the Cell waits for the host to join an OpenSplice.
    #[arg(long)]
    host_timeout_ms: Option<u64>,
    /// Advertised Cell splice capacity.
    #[arg(long)]
    cell_capacity: Option<u32>,
    /// PEM certificate chain path enabling HTTPS and WSS.
    #[arg(long = "tls-cert-path", alias = "tls-cert")]
    tls_cert_path: Option<PathBuf>,
    /// PEM private key path enabling HTTPS and WSS.
    #[arg(long = "tls-key-path", alias = "tls-key")]
    tls_key_path: Option<PathBuf>,
    /// Control WebSocket idle timeout in milliseconds.
    #[arg(long)]
    control_idle_timeout_ms: Option<u64>,
    /// Heartbeat interval advertised to hosts in HelloAck (milliseconds).
    #[arg(long)]
    control_heartbeat_interval_ms: Option<u64>,
    /// Timeout for the first Control WebSocket frame (milliseconds).
    #[arg(long)]
    cell_hello_timeout_ms: Option<u64>,
    /// Bounded peer-frame drain timeout after a splice close (milliseconds).
    #[arg(long)]
    cell_close_drain_timeout_ms: Option<u64>,
    /// Maximum HTTP request body size in bytes.
    #[arg(long)]
    max_request_body_bytes: Option<usize>,
    /// Per-request HTTP timeout in milliseconds.
    #[arg(long)]
    request_timeout_ms: Option<u64>,
    /// Enable or disable pre-auth rate limiting.
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    rate_limit_enabled: Option<bool>,
    /// Global requests per second limit.
    #[arg(
        long = "rate-limit-global-per-sec",
        alias = "rate-limit-global-per-second"
    )]
    rate_limit_global_per_sec: Option<u32>,
    /// Global burst limit.
    #[arg(long)]
    rate_limit_global_burst: Option<u32>,
    /// Per-IP requests per second limit.
    #[arg(
        long = "rate-limit-ip-per-sec",
        aliases = ["rate-limit-per-ip-per-second", "rate-limit-per-ip-per-sec"]
    )]
    rate_limit_ip_per_sec: Option<u32>,
    /// Per-IP burst limit.
    #[arg(long = "rate-limit-ip-burst", alias = "rate-limit-per-ip-burst")]
    rate_limit_ip_burst: Option<u32>,
    /// Reverse proxy IP or CIDR trusted to supply X-Forwarded-For (repeatable).
    #[arg(
        long = "trusted-proxies",
        alias = "trusted-proxy",
        value_delimiter = ','
    )]
    trusted_proxies: Vec<String>,
    /// Shared /readyz store-probe cache TTL in milliseconds.
    #[arg(long)]
    readyz_cache_ttl_ms: Option<u64>,
    /// Minimum interval between repeated readiness failure warnings (milliseconds).
    #[arg(long)]
    readyz_warn_interval_ms: Option<u64>,
    /// Default drain grace deadline in milliseconds when omitted.
    #[arg(long)]
    drain_default_deadline_ms: Option<u64>,
    /// Upper bound applied to requested drain deadlines in milliseconds.
    #[arg(long)]
    drain_max_deadline_ms: Option<u64>,
    /// TTL in seconds of /v1/assign host-control tokens.
    #[arg(long)]
    host_assign_token_ttl_secs: Option<u64>,
    /// Retention window for revoked/expired lease rows in milliseconds.
    #[arg(long)]
    revoked_lease_retention_ms: Option<u64>,
    /// Interval between WAL truncation checkpoints in milliseconds.
    #[arg(long)]
    wal_truncate_interval_ms: Option<u64>,
    /// Maximum attempts for Director-to-Cell revoke/drain pushes.
    #[arg(long)]
    cell_push_max_attempts: Option<u32>,
    /// Base backoff between Director-to-Cell push attempts in milliseconds.
    #[arg(long)]
    cell_push_retry_backoff_ms: Option<u64>,
    /// Grace period for background tasks during graceful shutdown (milliseconds).
    #[arg(long)]
    shutdown_grace_ms: Option<u64>,
    /// Timeout for internal HTTP clients (milliseconds).
    #[arg(long)]
    internal_http_timeout_ms: Option<u64>,
    /// Idle timeout for pooled internal HTTP connections (milliseconds).
    #[arg(long)]
    internal_http_pool_idle_timeout_ms: Option<u64>,
    /// Maximum idle internal HTTP connections per host.
    #[arg(long)]
    internal_http_pool_max_idle_per_host: Option<usize>,
    /// Optional TOML config file (CLI flags override file and env values).
    #[arg(long)]
    config: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct RevokeArgs {
    /// Revoke all leases and in-flight splices for this endpoint.
    #[arg(long)]
    endpoint: Option<String>,
    /// Revoke a single lease and its in-flight splice.
    #[arg(long)]
    lease: Option<String>,
    /// Human readable revocation reason.
    #[arg(long, default_value = DEFAULT_REVOKE_REASON)]
    reason: String,
}

#[derive(Debug, Subcommand)]
enum CellCommand {
    /// Mark a Cell draining and optionally kick in-flight splices after a deadline.
    Drain(CellDrainArgs),
    /// Return a draining Cell to service.
    Undrain(CellUndrainArgs),
}

#[derive(Debug, Args)]
struct CellUndrainArgs {
    /// Cell identifier to return to service.
    cell_id: String,
}

#[derive(Debug, Args)]
struct CellDrainArgs {
    /// Cell identifier to drain.
    cell_id: String,
    /// Optional grace deadline in milliseconds before remaining splices are closed.
    #[arg(long)]
    deadline_ms: Option<u64>,
}

#[derive(Debug, Subcommand)]
enum TokenCommand {
    /// Mint a new ES256 capability token from the local signing key.
    Issue(TokenIssueArgs),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum CliTokenScope {
    Client,
    Host,
    Admin,
}

impl CliTokenScope {
    const fn as_token_scope(self) -> TokenScope {
        match self {
            Self::Client => TokenScope::ClientConnect,
            Self::Host => TokenScope::HostControl,
            Self::Admin => TokenScope::Admin,
        }
    }
}

#[derive(Debug, Args)]
struct TokenIssueArgs {
    /// Capability scope: client, host or admin.
    #[arg(long, value_enum)]
    scope: CliTokenScope,
    /// Endpoint the token is bound to (required for client and host scopes).
    #[arg(long)]
    endpoint: Option<String>,
    /// Token subject (client id, host id or operator id).
    #[arg(long, default_value = "operator")]
    subject: String,
    /// Token TTL in seconds.
    #[arg(long, default_value_t = 3600)]
    ttl: u64,
    /// PEM file containing the signing key (defaults to <data-dir>/signing-key.pem).
    #[arg(long, env = "FAST_RELAY_SIGNING_KEY_PATH")]
    signing_key_path: Option<PathBuf>,
    /// Additional historical verification key PEM files to publish.
    #[arg(long = "verify-key-path")]
    verify_key_path: Vec<PathBuf>,
}

#[derive(Debug, Serialize)]
struct IssuedToken {
    token: String,
    scope: &'static str,
    subject: String,
    endpoint: Option<String>,
    expires_at_unix_ms: u64,
}

#[derive(Debug, Args)]
struct ExposeArgs {
    /// Endpoint identifier to expose.
    #[arg(long)]
    endpoint: String,
    /// Local TCP target, e.g. 127.0.0.1:8080.
    #[arg(long)]
    target: String,
    /// Cell WebSocket base URL (direct compatibility mode), e.g. ws://127.0.0.1:9000.
    #[arg(long)]
    cell: Option<String>,
    /// Director/LB base HTTP URL for automatic Cell assignment (HA mode).
    #[arg(long)]
    director_url: Option<String>,
    /// Host capability token (host_control scope bound to --endpoint).
    #[arg(long, env = "FAST_RELAY_HOST_TOKEN")]
    token: String,
    /// Maximum concurrent logical streams accepted per mux splice.
    #[arg(long, default_value_t = 128)]
    max_streams: usize,
    /// Optional path storing the persistent host Noise static identity.
    #[arg(long, env = "FAST_RELAY_IDENTITY_KEY")]
    identity_key: Option<PathBuf>,
    /// Optional custom trust root CA (PEM) for WSS connections.
    #[arg(long, env = "FAST_RELAY_CA_CERT")]
    ca_cert: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
enum DialMode {
    /// Multiplex all local connections over one E2EE splice (default).
    Mux,
    /// Open one raw E2EE splice per local connection (legacy behavior).
    Raw,
}

#[derive(Debug, Args)]
struct DialArgs {
    /// Remote endpoint identifier to dial.
    #[arg(long)]
    endpoint: String,
    /// Local TCP listen address, e.g. 127.0.0.1:7000.
    #[arg(long)]
    listen: String,
    /// Client capability token (client_connect scope bound to --endpoint).
    #[arg(long, env = "FAST_RELAY_CLIENT_TOKEN")]
    token: String,
    /// Framing mode: mux (default) shares one splice; raw dials per connection.
    #[arg(long, value_enum, default_value_t = DialMode::Mux)]
    mode: DialMode,
    /// Maximum concurrent logical streams per mux splice.
    #[arg(long, default_value_t = 128)]
    max_streams: usize,
    /// Pin the expected host Noise public key as 64 hex characters.
    #[arg(long, env = "FAST_RELAY_HOST_PUBKEY")]
    host_pubkey: Option<String>,
    /// Optional custom trust root CA (PEM) for HTTPS and WSS.
    #[arg(long, env = "FAST_RELAY_CA_CERT")]
    ca_cert: Option<PathBuf>,
}

fn parse_role(value: &str) -> Result<Role, String> {
    value.parse()
}

fn parse_addr(value: &str) -> Result<SocketAddr> {
    value
        .parse()
        .with_context(|| format!("invalid socket address {value:?}"))
}

fn init_tracing(format: &str) -> Result<()> {
    let filter = if std::env::var_os("RUST_LOG").is_none() {
        EnvFilter::new("info")
    } else {
        match EnvFilter::try_from_default_env() {
            Ok(filter) => filter,
            Err(err) => {
                eprintln!("warning: invalid RUST_LOG filter ({err}); defaulting to info");
                EnvFilter::new("info")
            }
        }
    };
    if format.eq_ignore_ascii_case("json") {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .json()
            .try_init()
            .map_err(|err| anyhow!("failed to initialize tracing: {err}"))?;
    } else {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .with_writer(std::io::stderr)
            .try_init()
            .map_err(|err| anyhow!("failed to initialize tracing: {err}"))?;
    }
    Ok(())
}

fn resolve_data_dir(global: Option<PathBuf>) -> PathBuf {
    global.unwrap_or_else(|| PathBuf::from(DEFAULT_DATA_DIR))
}

fn require_director(director: Option<String>) -> Result<String> {
    let Some(director) = director.filter(|value| !value.trim().is_empty()) else {
        bail!("--director or FAST_RELAY_DIRECTOR is required");
    };
    Ok(director.trim_end_matches('/').to_owned())
}

fn require_admin_token(token: Option<String>) -> Result<String> {
    let Some(token) = token.filter(|value| !value.trim().is_empty()) else {
        bail!("--admin-token or FAST_RELAY_ADMIN_TOKEN is required");
    };
    Ok(token)
}

fn load_config_file_with_env(path: &Path) -> Result<ServerConfig> {
    let mut config = ServerConfig::from_toml_file(path)?;
    config.apply_env()?;
    Ok(config)
}

fn build_server_config(args: &ServeArgs, global_data_dir: Option<&Path>) -> Result<ServerConfig> {
    let mut config = match &args.config {
        Some(path) => load_config_file_with_env(path)?,
        None => {
            let mut config = ServerConfig::default();
            config.apply_env()?;
            config
        }
    };
    apply_cli_core(&mut config, args, global_data_dir)?;
    apply_cli_keys(&mut config, args);
    apply_cli_lifecycle(&mut config, args);
    apply_cli_http(&mut config, args);
    config.validate()?;
    Ok(config)
}

fn apply_cli_core(
    config: &mut ServerConfig,
    args: &ServeArgs,
    global_data_dir: Option<&Path>,
) -> Result<()> {
    if let Some(role) = args.role {
        config.role = role;
    }
    if let Some(listen_addr) = &args.listen_addr {
        config.listen_addr = parse_addr(listen_addr)?;
    }
    if let Some(data_dir) = global_data_dir {
        config.data_dir = data_dir.to_path_buf();
    }
    if let Some(cell_id) = &args.cell_id {
        config.cell_id.clone_from(cell_id);
    }
    if let Some(director_url) = &args.director_url {
        config.director_url = Some(director_url.clone());
    }
    if let Some(advertise_url) = &args.advertise_url {
        config.advertise_url = Some(advertise_url.clone());
    }
    if let Some(internal_url) = &args.internal_url {
        config.internal_url = Some(internal_url.clone());
    }
    if let Some(internal_secret) = &args.internal_secret {
        config.internal_secret.clone_from(internal_secret);
    }
    if let Some(admin_secret) = &args.admin_secret {
        config.admin_secret = Some(admin_secret.clone());
    }
    if let Some(database_url) = &args.database_url {
        config.database_url = Some(database_url.clone());
    }
    if let Some(value) = args.database_max_connections {
        config.database_max_connections = value;
    }
    if let Some(value) = args.database_acquire_timeout_ms {
        config.database_acquire_timeout_ms = value;
    }
    if let Some(tls_cert_path) = &args.tls_cert_path {
        config.tls_cert_path = Some(tls_cert_path.clone());
    }
    if let Some(tls_key_path) = &args.tls_key_path {
        config.tls_key_path = Some(tls_key_path.clone());
    }
    Ok(())
}

fn apply_cli_keys(config: &mut ServerConfig, args: &ServeArgs) {
    if let Some(path) = &args.signing_key_path {
        config.signing_key_path = Some(path.clone());
    }
    if let Some(pem) = &args.signing_key_pem {
        config.signing_key_pem = Some(pem.clone());
    }
    if !args.verify_key_paths.is_empty() {
        config.verify_key_paths.clone_from(&args.verify_key_paths);
    }
    if let Some(pem) = &args.verify_keys_pem {
        config.verify_keys_pem = Some(pem.clone());
    }
    if let Some(value) = args.jwks_max_stale_ms {
        config.jwks_max_stale_ms = value;
    }
    if let Some(value) = args.jwks_fetch_retry_after_ms {
        config.jwks_fetch_retry_after_ms = value;
    }
    if let Some(value) = args.jwks_refresh_interval_ms {
        config.jwks_refresh_interval_ms = value;
    }
}

fn apply_cli_lifecycle(config: &mut ServerConfig, args: &ServeArgs) {
    if let Some(value) = args.lease_ttl_secs {
        config.lease_ttl_secs = value;
    }
    if let Some(value) = args.cell_timeout_ms {
        config.cell_timeout_ms = value;
    }
    if let Some(value) = args.heartbeat_interval_ms {
        config.heartbeat_interval_ms = value;
    }
    if let Some(value) = args.max_splices_per_endpoint {
        config.max_splices_per_endpoint = value;
    }
    if let Some(value) = args.host_timeout_ms {
        config.host_timeout_ms = value;
    }
    if let Some(value) = args.cell_capacity {
        config.cell_capacity = value;
    }
    if let Some(value) = args.control_idle_timeout_ms {
        config.control_idle_timeout_ms = value;
    }
    if let Some(value) = args.control_heartbeat_interval_ms {
        config.control_heartbeat_interval_ms = value;
    }
    if let Some(value) = args.cell_hello_timeout_ms {
        config.cell_hello_timeout_ms = value;
    }
    if let Some(value) = args.cell_close_drain_timeout_ms {
        config.cell_close_drain_timeout_ms = value;
    }
    if let Some(value) = args.readyz_cache_ttl_ms {
        config.readyz_cache_ttl_ms = value;
    }
    if let Some(value) = args.readyz_warn_interval_ms {
        config.readyz_warn_interval_ms = value;
    }
    if let Some(value) = args.drain_default_deadline_ms {
        config.drain_default_deadline_ms = value;
    }
    if let Some(value) = args.drain_max_deadline_ms {
        config.drain_max_deadline_ms = value;
    }
    if let Some(value) = args.host_assign_token_ttl_secs {
        config.host_assign_token_ttl_secs = value;
    }
    if let Some(value) = args.revoked_lease_retention_ms {
        config.revoked_lease_retention_ms = value;
    }
    if let Some(value) = args.wal_truncate_interval_ms {
        config.wal_truncate_interval_ms = value;
    }
    if let Some(value) = args.cell_push_max_attempts {
        config.cell_push_max_attempts = value;
    }
    if let Some(value) = args.cell_push_retry_backoff_ms {
        config.cell_push_retry_backoff_ms = value;
    }
}

fn apply_cli_http(config: &mut ServerConfig, args: &ServeArgs) {
    if let Some(value) = args.max_request_body_bytes {
        config.max_request_body_bytes = value;
    }
    if let Some(value) = args.request_timeout_ms {
        config.request_timeout_ms = value;
    }
    if let Some(value) = args.rate_limit_enabled {
        config.rate_limit_enabled = value;
    }
    if let Some(value) = args.rate_limit_global_per_sec {
        config.rate_limit_global_per_sec = value;
    }
    if let Some(value) = args.rate_limit_global_burst {
        config.rate_limit_global_burst = value;
    }
    if let Some(value) = args.rate_limit_ip_per_sec {
        config.rate_limit_ip_per_sec = value;
    }
    if let Some(value) = args.rate_limit_ip_burst {
        config.rate_limit_ip_burst = value;
    }
    if !args.trusted_proxies.is_empty() {
        config.trusted_proxies.clone_from(&args.trusted_proxies);
    }
    if let Some(value) = args.shutdown_grace_ms {
        config.shutdown_grace_ms = value;
    }
    if let Some(value) = args.internal_http_timeout_ms {
        config.internal_http_timeout_ms = value;
    }
    if let Some(value) = args.internal_http_pool_idle_timeout_ms {
        config.internal_http_pool_idle_timeout_ms = value;
    }
    if let Some(value) = args.internal_http_pool_max_idle_per_host {
        config.internal_http_pool_max_idle_per_host = value;
    }
}

fn run_config_validate(path: &Path) -> Result<()> {
    let config = load_config_file_with_env(path)?;
    config.validate()?;
    println!(
        "configuration valid: role={} listen={} file={}",
        config.role,
        config.listen_addr,
        path.display()
    );
    Ok(())
}

fn run_config_example() -> Result<()> {
    print!("{}", relay_core::config::CONFIG_EXAMPLE_TOML);
    use std::io::Write as _;
    std::io::stdout().flush().context("flush config example")?;
    Ok(())
}

async fn run_serve(config: ServerConfig) -> Result<()> {
    let role = config.role;
    let data_dir = config.data_dir.clone();
    let server = start_server(config).await?;
    tracing::info!(
        role = %role,
        listen = %server.addr,
        http_url = %server.http_url,
        ws_url = %server.ws_url,
        data_dir = %data_dir.display(),
        "fast-relay server started"
    );
    tokio::signal::ctrl_c()
        .await
        .context("wait for shutdown signal")?;
    tracing::info!("shutdown signal received");
    server.shutdown().await;
    Ok(())
}

async fn admin_get<R: DeserializeOwned>(director: &str, token: &str, path: &str) -> Result<R> {
    let url = format!("{director}{path}");
    let response = reqwest::Client::new()
        .get(&url)
        .bearer_auth(token)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .with_context(|| format!("read response body from {url}"))?;
    if !status.is_success() {
        bail!("director returned {status}: {body}");
    }
    serde_json::from_str(&body).with_context(|| format!("invalid response from {url}: {body}"))
}

async fn admin_post<B: Serialize, R: DeserializeOwned>(
    director: &str,
    token: &str,
    path: &str,
    body: &B,
) -> Result<R> {
    let url = format!("{director}{path}");
    let response = reqwest::Client::new()
        .post(&url)
        .bearer_auth(token)
        .json(body)
        .send()
        .await
        .with_context(|| format!("POST {url}"))?;
    let status = response.status();
    let text = response
        .text()
        .await
        .with_context(|| format!("read response body from {url}"))?;
    if !status.is_success() {
        bail!("director returned {status}: {text}");
    }
    serde_json::from_str(&text).with_context(|| format!("invalid response from {url}: {text}"))
}

async fn run_status(director: String, admin_token: String) -> Result<()> {
    let status: AdminStatusResponse =
        admin_get(&director, &admin_token, "/v1/admin/status").await?;
    println!("{}", serde_json::to_string_pretty(&status)?);
    Ok(())
}

async fn run_revoke(director: String, admin_token: String, args: RevokeArgs) -> Result<()> {
    if args.endpoint.is_none() && args.lease.is_none() {
        bail!("revoke requires --endpoint <id> or --lease <id>");
    }
    if let Some(endpoint) = &args.endpoint {
        validate_endpoint_id(endpoint).context("invalid --endpoint")?;
    }
    if let Some(lease) = &args.lease {
        validate_resource_id("lease_id", lease).context("invalid --lease")?;
    }
    let request = RevokeRequest {
        endpoint_id: args.endpoint,
        lease_id: args.lease,
        reason: args.reason,
    };
    let response: RevokeResponse =
        admin_post(&director, &admin_token, "/v1/admin/revoke", &request).await?;
    println!("{}", serde_json::to_string_pretty(&response)?);
    Ok(())
}

async fn run_cell_drain(director: String, admin_token: String, args: CellDrainArgs) -> Result<()> {
    validate_cell_id(&args.cell_id).context("invalid cell id")?;
    let request = DrainRequest {
        deadline_ms: args.deadline_ms,
    };
    let path = format!("/v1/admin/cells/{}/drain", args.cell_id);
    let response: DrainResponse = admin_post(&director, &admin_token, &path, &request).await?;
    println!("{}", serde_json::to_string_pretty(&response)?);
    Ok(())
}

async fn run_cell_undrain(
    director: String,
    admin_token: String,
    args: CellUndrainArgs,
) -> Result<()> {
    validate_cell_id(&args.cell_id).context("invalid cell id")?;
    let path = format!("/v1/admin/cells/{}/undrain", args.cell_id);
    let response: DrainResponse =
        admin_post(&director, &admin_token, &path, &serde_json::json!({})).await?;
    println!("{}", serde_json::to_string_pretty(&response)?);
    Ok(())
}

fn run_token_issue(data_dir: &Path, args: TokenIssueArgs) -> Result<()> {
    let scope = args.scope.as_token_scope();
    let endpoint = match scope {
        TokenScope::ClientConnect | TokenScope::HostControl => {
            let Some(endpoint) = args.endpoint else {
                bail!("--endpoint is required for the client and host scopes");
            };
            validate_endpoint_id(&endpoint).context("invalid --endpoint")?;
            Some(endpoint)
        }
        TokenScope::Admin => {
            if let Some(endpoint) = &args.endpoint {
                validate_endpoint_id(endpoint).context("invalid --endpoint")?;
            }
            args.endpoint
        }
        TokenScope::LeaseSplice => bail!("lease tokens are issued by the Director's /v1/resolve"),
    };
    validate_resource_id("subject", &args.subject).context("invalid --subject")?;
    let env_signing = std::env::var("FAST_RELAY_SIGNING_KEY_PEM").ok();
    let env_verify = std::env::var("FAST_RELAY_VERIFY_KEYS_PEM").ok();
    let authority = TokenAuthority::load_configured(
        data_dir,
        args.signing_key_path.as_deref(),
        env_signing.as_deref(),
        &args.verify_key_path,
        env_verify.as_deref(),
    )?;
    let (token, claims) =
        authority.issue_token(scope, &args.subject, endpoint.as_deref(), args.ttl)?;
    let issued = IssuedToken {
        token,
        scope: scope.as_str(),
        subject: args.subject,
        endpoint,
        expires_at_unix_ms: claims.exp.saturating_mul(1000),
    };
    println!("{}", serde_json::to_string_pretty(&issued)?);
    Ok(())
}

fn read_ca_cert(path: Option<&Path>) -> Result<Option<Vec<u8>>> {
    let Some(path) = path else {
        return Ok(None);
    };
    let pem =
        std::fs::read(path).with_context(|| format!("read CA certificate {}", path.display()))?;
    Ok(Some(pem))
}

async fn run_expose(args: ExposeArgs, director: Option<String>, data_dir: PathBuf) -> Result<()> {
    validate_endpoint_id(&args.endpoint).context("invalid --endpoint")?;
    if args.max_streams == 0 {
        bail!("--max-streams must be greater than zero");
    }
    let identity_path = args
        .identity_key
        .unwrap_or_else(|| data_dir.join("host-identity.key"));
    if let Some(parent) = identity_path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("create identity directory {}", parent.display()))?;
    }
    let identity = HostIdentity::load_or_create(&identity_path)?;
    let director_url = args
        .director_url
        .or(director.filter(|value| !value.trim().is_empty()));
    let mut config = match (director_url, args.cell) {
        (Some(director_url), _) => {
            HostConfig::new_ha(director_url, args.token, args.endpoint, args.target)
        }
        (None, Some(cell_ws_url)) => {
            HostConfig::new(cell_ws_url, args.token, args.endpoint, args.target)
        }
        (None, None) => bail!("--cell or --director/FAST_RELAY_DIRECTOR is required"),
    }
    .with_max_concurrent_streams(args.max_streams)
    .with_identity(identity);
    if let Some(pem) = read_ca_cert(args.ca_cert.as_deref())? {
        config = config.with_ca_cert_pem(pem);
    }
    let handle = HostAgent::start(config).await?;
    println!("{}", handle.public_key_hex());
    {
        use std::io::Write as _;
        std::io::stdout().flush().context("flush host public key")?;
    }
    tracing::info!(
        cell_id = %handle.cell_id(),
        endpoint = %handle.endpoint_id(),
        "host endpoint exposed; press Ctrl-C to stop"
    );
    tokio::signal::ctrl_c()
        .await
        .context("wait for shutdown signal")?;
    handle.shutdown().await;
    Ok(())
}

async fn run_dial(director: String, args: DialArgs) -> Result<()> {
    validate_endpoint_id(&args.endpoint).context("invalid --endpoint")?;
    if args.max_streams == 0 {
        bail!("--max-streams must be greater than zero");
    }
    let listen = parse_addr(&args.listen)?;
    let mut client_config = ClientConfig::new(director, args.token, args.endpoint.clone());
    if let Some(hex) = args.host_pubkey {
        let pin = HostIdentityPin::from_hex(&hex).context("invalid --host-pubkey")?;
        client_config = client_config.with_host_identity_pin(pin);
    }
    if let Some(pem) = read_ca_cert(args.ca_cert.as_deref())? {
        client_config = client_config.with_ca_cert_pem(pem);
    }
    let client = ClientDialer::new(client_config)?;
    let tunnel = match args.mode {
        DialMode::Mux => Some(std::sync::Arc::new(MuxTunnel::new(
            client.clone(),
            MuxConfig::default().with_max_concurrent_streams(args.max_streams),
        ))),
        DialMode::Raw => None,
    };
    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("bind {listen}"))?;
    let local_addr = listener.local_addr().context("local listen address")?;
    tracing::info!(
        listen = %local_addr,
        endpoint = %args.endpoint,
        mode = ?args.mode,
        max_streams = args.max_streams,
        "dialer listening; press Ctrl-C to stop"
    );
    let cancel = CancellationToken::new();
    let tracker = TaskTracker::new();
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            result = &mut shutdown => {
                result.context("wait for shutdown signal")?;
                tracing::info!("shutdown signal received");
                break;
            }
            () = cancel.cancelled() => break,
            accepted = listener.accept() => {
                let (tcp, peer) = accepted.context("accept local TCP connection")?;
                let task_cancel = cancel.clone();
                match &tunnel {
                    Some(tunnel) => {
                        let tunnel = std::sync::Arc::clone(tunnel);
                        tracker.spawn(async move {
                            let work = async move {
                                let stream = match tunnel.open_stream().await {
                                    Ok(stream) => stream,
                                    Err(err) => {
                                        tracing::warn!(peer = %peer, error = %err, "mux open stream failed");
                                        return;
                                    }
                                };
                                if let Err(err) = bridge_mux_stream_tcp(stream, tcp).await {
                                    tracing::debug!(peer = %peer, error = %err, "mux dial bridge ended");
                                }
                            };
                            tokio::select! {
                                () = task_cancel.cancelled() => {}
                                () = work => {}
                            }
                        });
                    }
                    None => {
                        let client = client.clone();
                        tracker.spawn(async move {
                            let work = async move {
                                let resolved = match client.resolve().await {
                                    Ok(resolved) => resolved,
                                    Err(err) => {
                                        tracing::warn!(peer = %peer, error = %err, "resolve failed");
                                        return;
                                    }
                                };
                                let stream = match client.connect_resolved(&resolved).await {
                                    Ok(stream) => stream,
                                    Err(err) => {
                                        tracing::warn!(
                                            peer = %peer,
                                            cell_id = %resolved.cell_id,
                                            error = %err,
                                            "splice connect failed"
                                        );
                                        return;
                                    }
                                };
                                if let Err(err) = bridge_secure_tcp(stream, tcp).await {
                                    tracing::debug!(peer = %peer, error = %err, "dial bridge ended");
                                }
                            };
                            tokio::select! {
                                () = task_cancel.cancelled() => {}
                                () = work => {}
                            }
                        });
                    }
                }
            }
        }
    }
    cancel.cancel();
    tracker.close();
    if tokio::time::timeout(std::time::Duration::from_secs(5), tracker.wait())
        .await
        .is_err()
    {
        tracing::warn!("dialer shutdown timed out waiting for connection tasks");
    }
    if let Some(tunnel) = tunnel {
        tunnel.close().await;
    }
    Ok(())
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();
    init_crypto_provider();
    init_tracing(&cli.log_format)?;
    let director = cli.director.clone();
    let admin_token = cli.admin_token.clone();
    let global_data_dir = cli.data_dir.clone();
    match cli.command {
        Command::Serve(args) => {
            let config = build_server_config(&args, global_data_dir.as_deref())?;
            run_serve(config).await
        }
        Command::Config { command } => match command {
            ConfigCommand::Validate(args) => run_config_validate(&args.config),
            ConfigCommand::Example => run_config_example(),
        },
        Command::Status => {
            run_status(
                require_director(director)?,
                require_admin_token(admin_token)?,
            )
            .await
        }
        Command::Revoke(args) => {
            run_revoke(
                require_director(director)?,
                require_admin_token(admin_token)?,
                args,
            )
            .await
        }
        Command::Cell { command } => match command {
            CellCommand::Drain(args) => {
                run_cell_drain(
                    require_director(director)?,
                    require_admin_token(admin_token)?,
                    args,
                )
                .await
            }
            CellCommand::Undrain(args) => {
                run_cell_undrain(
                    require_director(director)?,
                    require_admin_token(admin_token)?,
                    args,
                )
                .await
            }
        },
        Command::Token { command } => match command {
            TokenCommand::Issue(args) => {
                let data_dir = resolve_data_dir(global_data_dir);
                run_token_issue(&data_dir, args)
            }
        },
        Command::Expose(args) => {
            let data_dir = resolve_data_dir(global_data_dir);
            run_expose(args, director, data_dir).await
        }
        Command::Dial(args) => run_dial(require_director(director)?, args).await,
        Command::GenerateTs(args) => {
            relay_proto::export_typescript(&args.out)
                .with_context(|| format!("export TypeScript bindings to {}", args.out.display()))?;
            println!("generated TypeScript bindings in {}", args.out.display());
            Ok(())
        }
    }
}
