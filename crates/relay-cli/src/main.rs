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
    ClientConfig, ClientDialer, HostAgent, HostConfig, MuxConfig, MuxTunnel, bridge_mux_stream_tcp,
    bridge_secure_tcp, init_crypto_provider,
};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::net::TcpListener;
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
    /// Directory holding the SQLite database and signing key.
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
enum Command {
    /// Run a combined, director or cell server.
    Serve(ServeArgs),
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
}

#[derive(Debug, Args)]
struct ServeArgs {
    /// Server role: combined, director or cell.
    #[arg(long, value_parser = parse_role)]
    role: Option<Role>,
    /// Listen address, e.g. 127.0.0.1:9000.
    #[arg(long)]
    listen: Option<String>,
    /// Cell identifier (cell and combined roles).
    #[arg(long)]
    cell_id: Option<String>,
    /// Director base HTTP URL (required for the cell role).
    #[arg(long)]
    director_url: Option<String>,
    /// Dialer-facing Cell WebSocket base URL override.
    #[arg(long)]
    advertise_url: Option<String>,
    /// Director-to-Cell internal HTTP base URL override.
    #[arg(long)]
    internal_url: Option<String>,
    /// Shared secret for Director <-> Cell internal calls.
    #[arg(long, env = "FAST_RELAY_INTERNAL_SECRET")]
    internal_secret: Option<String>,
    /// Optional admin secret accepted via the x-fast-relay-admin-secret header.
    #[arg(long, env = "FAST_RELAY_ADMIN_SECRET")]
    admin_secret: Option<String>,
    /// Lease TTL in seconds.
    #[arg(long)]
    lease_ttl: Option<u64>,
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
    /// Optional TOML config file (CLI flags override file values).
    #[arg(long)]
    config: Option<PathBuf>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct FileConfig {
    role: Option<String>,
    listen: Option<String>,
    data_dir: Option<PathBuf>,
    cell_id: Option<String>,
    director_url: Option<String>,
    advertise_url: Option<String>,
    internal_url: Option<String>,
    internal_secret: Option<String>,
    admin_secret: Option<String>,
    lease_ttl_secs: Option<u64>,
    cell_timeout_ms: Option<u64>,
    heartbeat_interval_ms: Option<u64>,
    max_splices_per_endpoint: Option<usize>,
    host_timeout_ms: Option<u64>,
    cell_capacity: Option<u32>,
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
    /// Cell WebSocket base URL, e.g. ws://127.0.0.1:9000.
    #[arg(long)]
    cell: String,
    /// Host capability token (host_control scope bound to --endpoint).
    #[arg(long, env = "FAST_RELAY_HOST_TOKEN")]
    token: String,
    /// Maximum concurrent logical streams accepted per mux splice.
    #[arg(long, default_value_t = 128)]
    max_streams: usize,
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
    let filter = match EnvFilter::try_from_default_env() {
        Ok(filter) => filter,
        Err(err) => {
            eprintln!("warning: invalid RUST_LOG filter ({err}); defaulting to info");
            EnvFilter::new("info")
        }
    };
    if format.eq_ignore_ascii_case("json") {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
            .json()
            .try_init()
            .map_err(|err| anyhow!("failed to initialize tracing: {err}"))?;
    } else {
        tracing_subscriber::fmt()
            .with_env_filter(filter)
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

fn build_server_config(args: ServeArgs, global_data_dir: Option<PathBuf>) -> Result<ServerConfig> {
    let mut config = ServerConfig::default();
    if let Some(path) = &args.config {
        let raw = std::fs::read_to_string(path)
            .with_context(|| format!("read config file {}", path.display()))?;
        let file: FileConfig = toml::from_str(&raw)
            .with_context(|| format!("parse config file {}", path.display()))?;
        apply_file_config(&mut config, file)?;
    }
    if let Some(role) = args.role {
        config.role = role;
    }
    if let Some(listen) = args.listen {
        config.listen_addr = parse_addr(&listen)?;
    }
    if let Some(dir) = global_data_dir {
        config.data_dir = dir;
    }
    if let Some(cell_id) = args.cell_id {
        config.cell_id = cell_id;
    }
    if let Some(director_url) = args.director_url {
        config.director_url = Some(director_url);
    }
    if let Some(advertise_url) = args.advertise_url {
        config.advertise_url = Some(advertise_url);
    }
    if let Some(internal_url) = args.internal_url {
        config.internal_url = Some(internal_url);
    }
    if let Some(internal_secret) = args.internal_secret {
        config.internal_secret = internal_secret;
    }
    if let Some(admin_secret) = args.admin_secret {
        config.admin_secret = Some(admin_secret);
    }
    if let Some(lease_ttl) = args.lease_ttl {
        config.lease_ttl_secs = lease_ttl;
    }
    if let Some(cell_timeout_ms) = args.cell_timeout_ms {
        config.cell_timeout_ms = cell_timeout_ms;
    }
    if let Some(heartbeat_interval_ms) = args.heartbeat_interval_ms {
        config.heartbeat_interval_ms = heartbeat_interval_ms;
    }
    if let Some(max_splices_per_endpoint) = args.max_splices_per_endpoint {
        config.max_splices_per_endpoint = max_splices_per_endpoint;
    }
    if let Some(host_timeout_ms) = args.host_timeout_ms {
        config.host_timeout_ms = host_timeout_ms;
    }
    if let Some(cell_capacity) = args.cell_capacity {
        config.cell_capacity = cell_capacity;
    }
    Ok(config)
}

fn apply_file_config(config: &mut ServerConfig, file: FileConfig) -> Result<()> {
    if let Some(role) = file.role {
        config.role = role.parse().map_err(anyhow::Error::msg)?;
    }
    if let Some(listen) = file.listen {
        config.listen_addr = parse_addr(&listen)?;
    }
    if let Some(data_dir) = file.data_dir {
        config.data_dir = data_dir;
    }
    if let Some(cell_id) = file.cell_id {
        config.cell_id = cell_id;
    }
    if let Some(director_url) = file.director_url {
        config.director_url = Some(director_url);
    }
    if let Some(advertise_url) = file.advertise_url {
        config.advertise_url = Some(advertise_url);
    }
    if let Some(internal_url) = file.internal_url {
        config.internal_url = Some(internal_url);
    }
    if let Some(internal_secret) = file.internal_secret {
        config.internal_secret = internal_secret;
    }
    if let Some(admin_secret) = file.admin_secret {
        config.admin_secret = Some(admin_secret);
    }
    if let Some(lease_ttl_secs) = file.lease_ttl_secs {
        config.lease_ttl_secs = lease_ttl_secs;
    }
    if let Some(cell_timeout_ms) = file.cell_timeout_ms {
        config.cell_timeout_ms = cell_timeout_ms;
    }
    if let Some(heartbeat_interval_ms) = file.heartbeat_interval_ms {
        config.heartbeat_interval_ms = heartbeat_interval_ms;
    }
    if let Some(max_splices_per_endpoint) = file.max_splices_per_endpoint {
        config.max_splices_per_endpoint = max_splices_per_endpoint;
    }
    if let Some(host_timeout_ms) = file.host_timeout_ms {
        config.host_timeout_ms = host_timeout_ms;
    }
    if let Some(cell_capacity) = file.cell_capacity {
        config.cell_capacity = cell_capacity;
    }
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
    let authority = TokenAuthority::load_or_generate(data_dir)?;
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

async fn run_expose(args: ExposeArgs) -> Result<()> {
    validate_endpoint_id(&args.endpoint).context("invalid --endpoint")?;
    if args.max_streams == 0 {
        bail!("--max-streams must be greater than zero");
    }
    let config = HostConfig::new(args.cell, args.token, args.endpoint, args.target)
        .with_max_concurrent_streams(args.max_streams);
    let handle = HostAgent::start(config).await?;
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
    let client = ClientDialer::new(ClientConfig::new(
        director,
        args.token,
        args.endpoint.clone(),
    ))?;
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
    let shutdown = tokio::signal::ctrl_c();
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            result = &mut shutdown => {
                result.context("wait for shutdown signal")?;
                tracing::info!("shutdown signal received");
                break;
            }
            accepted = listener.accept() => {
                let (tcp, peer) = accepted.context("accept local TCP connection")?;
                match &tunnel {
                    Some(tunnel) => {
                        let tunnel = std::sync::Arc::clone(tunnel);
                        tokio::spawn(async move {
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
                        });
                    }
                    None => {
                        let client = client.clone();
                        tokio::spawn(async move {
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
                        });
                    }
                }
            }
        }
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
            let config = build_server_config(args, global_data_dir)?;
            run_serve(config).await
        }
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
        },
        Command::Token { command } => match command {
            TokenCommand::Issue(args) => {
                let data_dir = resolve_data_dir(global_data_dir);
                run_token_issue(&data_dir, args)
            }
        },
        Command::Expose(args) => run_expose(args).await,
        Command::Dial(args) => run_dial(require_director(director)?, args).await,
    }
}
