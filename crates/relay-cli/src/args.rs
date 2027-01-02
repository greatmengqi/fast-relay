//! Command-line grammar.

use std::net::SocketAddr;
use std::path::PathBuf;

use clap::{Arg, ArgMatches, Args, Parser, Subcommand, ValueEnum};
use relay_core::setting_docs;
use relay_sdk::HostTarget;

/// Environment variable naming the Director that client-side commands talk to.
pub(crate) const DIRECTOR_VAR: &str = "FAST_RELAY_DIRECTOR";
/// Environment variable naming the configuration file of `serve`.
pub(crate) const CONFIG_VAR: &str = "FAST_RELAY_CONFIG";

#[derive(Debug, Parser)]
#[command(
    name = "fast-relay",
    version,
    about = "Zero-inbound, end-to-end encrypted relay: Director, Cell, and the host and dialer tools"
)]
pub(crate) struct Cli {
    #[command(flatten)]
    pub client: ClientArgs,
    /// Log format.
    #[arg(
        long,
        global = true,
        value_enum,
        env = "FAST_RELAY_LOG_FORMAT",
        default_value = "text"
    )]
    pub log_format: LogFormat,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum LogFormat {
    Text,
    Json,
}

/// What every command that talks to a Director needs.
#[derive(Debug, Args)]
pub(crate) struct ClientArgs {
    /// Director base URL. Falls back to FAST_RELAY_DIRECTOR.
    #[arg(
        long = "director-url",
        visible_alias = "director",
        global = true,
        value_name = "URL"
    )]
    pub director_url: Option<String>,
    /// Admin token for `status`, `revoke`, `cell` and `token revoke`.
    #[arg(
        long,
        global = true,
        env = "FAST_RELAY_ADMIN_TOKEN",
        hide_env_values = true,
        value_name = "TOKEN"
    )]
    pub admin_token: Option<String>,
    /// Admin secret, accepted instead of an admin token.
    #[arg(
        long,
        global = true,
        env = "FAST_RELAY_ADMIN_SECRET",
        hide_env_values = true,
        value_name = "SECRET"
    )]
    pub admin_secret: Option<String>,
    /// PEM file of an extra root certificate trusted for the Director and Cells.
    #[arg(long, global = true, env = "FAST_RELAY_CA_CERT", value_name = "FILE")]
    pub ca_cert: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Run a combined node, a Director or a Cell.
    Serve(SettingFlags),
    /// Inspect the configuration `serve` would run with.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Show Cells, routes and leases as the Director sees them.
    Status,
    /// End the splices and leases of an endpoint, or of one lease.
    Revoke(RevokeArgs),
    /// Drain a Cell, or put it back to work.
    Cell {
        #[command(subcommand)]
        command: CellCommand,
    },
    /// Issue or revoke capability tokens.
    Token {
        #[command(subcommand)]
        command: TokenCommand,
    },
    /// Generate key material.
    Keygen {
        #[command(subcommand)]
        command: KeygenCommand,
    },
    /// Expose a local TCP service through the relay; the host makes outbound connections only.
    Expose(ExposeArgs),
    /// Listen locally and carry each TCP connection to an exposed endpoint.
    Dial(DialArgs),
    /// Write TypeScript bindings of the protocol types.
    GenerateTs(GenerateTsArgs),
    /// Pair devices with one-time invite codes and manage pairing invites.
    Pair {
        #[command(subcommand)]
        command: PairCommand,
    },
    /// List or revoke paired devices.
    Devices {
        #[command(subcommand)]
        command: DevicesCommand,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum PairCommand {
    /// Redeem a one-time invite and save a local device profile.
    Redeem(PairRedeemArgs),
    /// Create a pairing invite as a Director administrator.
    Invite(PairInviteArgs),
    /// Create a client invite for this host's endpoint with a host token.
    HostInvite(PairHostInviteArgs),
    /// List pairing invites without their code secrets.
    Invites,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum PairRoleArg {
    Host,
    Client,
}

impl PairRoleArg {
    pub(crate) const fn device_role(self) -> relay_proto::DeviceRole {
        match self {
            Self::Host => relay_proto::DeviceRole::Host,
            Self::Client => relay_proto::DeviceRole::Client,
        }
    }
}

#[derive(Debug, Args)]
pub(crate) struct PairRedeemArgs {
    /// One-time invite code shown when the invite was created.
    #[arg(long, value_name = "CODE")]
    pub code: String,
    /// Host public key to pin when redeeming a host invite.
    #[arg(long, value_name = "HEX")]
    pub host_pubkey: Option<String>,
    /// Host identity file to derive the host public key from.
    #[arg(long, value_name = "FILE")]
    pub identity: Option<PathBuf>,
    /// Profile name to save under ~/.fast-relay/profiles.
    #[arg(long, default_value = "default", value_name = "NAME")]
    pub profile: String,
}

#[derive(Debug, Args)]
pub(crate) struct PairInviteArgs {
    /// Role the invite pairs.
    #[arg(long, value_enum)]
    pub role: PairRoleArg,
    /// Endpoint the paired device belongs to.
    #[arg(long, value_name = "ID")]
    pub endpoint: String,
    /// Host public key to pin for a client invite.
    #[arg(long, value_name = "HEX")]
    pub host_pubkey: Option<String>,
    /// Optional label for the paired device.
    #[arg(long, value_name = "TEXT")]
    pub label: Option<String>,
}

#[derive(Debug, Args)]
pub(crate) struct PairHostInviteArgs {
    /// Endpoint the host is authenticated for.
    #[arg(long, value_name = "ID")]
    pub endpoint: String,
    /// Host token for the endpoint.
    #[arg(
        long,
        env = "FAST_RELAY_TOKEN",
        hide_env_values = true,
        value_name = "TOKEN"
    )]
    pub token: String,
    /// Optional label for the paired client.
    #[arg(long, value_name = "TEXT")]
    pub label: Option<String>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum DevicesCommand {
    /// List paired devices.
    List,
    /// Revoke a paired device permanently.
    Revoke(DeviceRevokeArgs),
}

#[derive(Debug, Args)]
pub(crate) struct DeviceRevokeArgs {
    /// Device identifier to revoke.
    #[arg(value_name = "DEVICE_ID")]
    pub device_id: String,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ConfigCommand {
    /// Check a configuration without starting anything. Exits non-zero when it is invalid.
    Validate(SettingFlags),
    /// Print a commented configuration file listing every setting with its default.
    Example,
}

/// The configuration file and one flag per setting of the server configuration.
///
/// The flags are generated from the configuration schema, so a setting can
/// never exist in the file and the environment but not on the command line.
#[derive(Debug, Default)]
pub(crate) struct SettingFlags {
    /// TOML file, from `--config` or `FAST_RELAY_CONFIG`.
    pub config: Option<PathBuf>,
    /// `(setting, value)` for each setting given on the command line.
    pub values: Vec<(&'static str, String)>,
}

impl SettingFlags {
    fn augment(mut command: clap::Command) -> clap::Command {
        command = command.arg(
            Arg::new("config")
                .long("config")
                .env(CONFIG_VAR)
                .value_name("FILE")
                .value_parser(clap::value_parser!(PathBuf))
                .help("TOML configuration file. Precedence: command line > FAST_RELAY_* environment > file > defaults"),
        );
        for setting in setting_docs() {
            command = command.arg(
                Arg::new(setting.name)
                    .long(setting.name.replace('_', "-"))
                    .value_name("VALUE")
                    .help(setting.summary),
            );
        }
        command
    }
}

impl Args for SettingFlags {
    fn augment_args(command: clap::Command) -> clap::Command {
        Self::augment(command)
    }

    fn augment_args_for_update(command: clap::Command) -> clap::Command {
        Self::augment(command)
    }
}

impl clap::FromArgMatches for SettingFlags {
    fn from_arg_matches(matches: &ArgMatches) -> Result<Self, clap::Error> {
        Ok(Self {
            config: matches.get_one::<PathBuf>("config").cloned(),
            values: setting_docs()
                .into_iter()
                .filter_map(|setting| {
                    matches
                        .get_one::<String>(setting.name)
                        .map(|value| (setting.name, value.clone()))
                })
                .collect(),
        })
    }

    fn update_from_arg_matches(&mut self, matches: &ArgMatches) -> Result<(), clap::Error> {
        *self = Self::from_arg_matches(matches)?;
        Ok(())
    }
}

#[derive(Debug, Args)]
pub(crate) struct RevokeArgs {
    /// Revoke every lease and splice of this endpoint.
    #[arg(long, value_name = "ID")]
    pub endpoint: Option<String>,
    /// Revoke one lease and its splice.
    #[arg(long, value_name = "ID")]
    pub lease: Option<String>,
    /// Reason recorded with the revocation.
    #[arg(long, default_value = "operator_requested")]
    pub reason: String,
}

#[derive(Debug, Subcommand)]
pub(crate) enum CellCommand {
    /// Stop placing hosts and dialers on a Cell.
    Drain(CellDrainArgs),
    /// Lift a drain.
    Undrain(CellArgs),
}

#[derive(Debug, Args)]
pub(crate) struct CellArgs {
    /// Cell identifier.
    pub cell_id: String,
}

#[derive(Debug, Args)]
pub(crate) struct CellDrainArgs {
    /// Cell identifier.
    pub cell_id: String,
    /// Milliseconds after which splices still running are closed.
    /// Without it the Director's `drain_default_grace_ms` applies.
    #[arg(long, value_name = "MS")]
    pub grace_ms: Option<u64>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum TokenCommand {
    /// Sign a token with the Director's signing key. Prints the token on stdout.
    Issue(TokenIssueArgs),
    /// Revoke a host credential by its id, at the Director.
    Revoke(TokenRevokeArgs),
}

/// What a token issued from the command line is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub(crate) enum IssueScope {
    /// A dialer: may resolve one endpoint.
    Client,
    /// A host: the long-lived credential that exposes one endpoint.
    HostBase,
    /// An operator.
    Admin,
}

impl IssueScope {
    /// A host keeps its credential on disk and renews nothing; the others are session credentials.
    pub(crate) const fn default_ttl_secs(self) -> u64 {
        match self {
            Self::HostBase => 30 * 24 * 3_600,
            Self::Client | Self::Admin => 3_600,
        }
    }
}

#[derive(Debug, Args)]
pub(crate) struct TokenIssueArgs {
    /// What the token is for.
    #[arg(long, value_enum)]
    pub scope: IssueScope,
    /// Endpoint the token is bound to (client and host-base).
    #[arg(long, value_name = "ID")]
    pub endpoint: Option<String>,
    /// Subject recorded in the token.
    #[arg(long, default_value = "cli")]
    pub subject: String,
    /// Lifetime in seconds. Default: 30 days for host-base, one hour otherwise.
    #[arg(long, value_name = "SECONDS")]
    pub ttl_secs: Option<u64>,
    /// The Director's signing key (PKCS#8 PEM).
    #[arg(long, env = "FAST_RELAY_SIGNING_KEY_PATH", value_name = "FILE")]
    pub signing_key_path: Option<PathBuf>,
    /// Data directory of a single node, whose generated key is used when no key file is given.
    #[arg(
        long,
        env = "FAST_RELAY_DATA_DIR",
        default_value = ".fast-relay",
        value_name = "DIR"
    )]
    pub data_dir: PathBuf,
}

#[derive(Debug, Args)]
pub(crate) struct TokenRevokeArgs {
    /// The host credential to revoke; its id and expiry are read from it.
    #[arg(long, value_name = "TOKEN", conflicts_with_all = ["jti", "expires_at_unix_secs"], required_unless_present = "jti")]
    pub token: Option<String>,
    /// Id (`jti`) of the credential to revoke.
    #[arg(long, requires = "expires_at_unix_secs")]
    pub jti: Option<String>,
    /// Expiry of that credential, in seconds since the Unix epoch.
    #[arg(long, value_name = "SECONDS")]
    pub expires_at_unix_secs: Option<u64>,
    /// Reason recorded with the revocation.
    #[arg(long, default_value = "operator_requested")]
    pub reason: String,
}

#[derive(Debug, Subcommand)]
pub(crate) enum KeygenCommand {
    /// Write a new ES256 signing key for a Director.
    SigningKey(OutArgs),
    /// Write a new host identity and print the public key dialers pin.
    HostIdentity(OutArgs),
}

#[derive(Debug, Args)]
pub(crate) struct OutArgs {
    /// File to create. An existing file is never overwritten.
    #[arg(long, value_name = "FILE")]
    pub out: PathBuf,
}

#[derive(Debug, Args)]
pub(crate) struct ExposeArgs {
    /// Endpoint to expose.
    #[arg(long, value_name = "ID")]
    pub endpoint: String,
    /// `host-base` token for the endpoint. Required unless --profile is given.
    #[arg(
        long,
        env = "FAST_RELAY_TOKEN",
        hide_env_values = true,
        value_name = "TOKEN",
        required_unless_present = "profile"
    )]
    pub token: Option<String>,
    /// Device profile under ~/.fast-relay/profiles to use instead of --token.
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,
    /// Local TCP address splices are connected to.
    #[arg(long, value_name = "ADDR")]
    pub target: SocketAddr,
    /// WebSocket URL of one fixed Cell, exactly as that Cell advertises it.
    /// Takes precedence over FAST_RELAY_DIRECTOR; cannot be combined with --director-url.
    #[arg(long, value_name = "URL")]
    pub cell: Option<String>,
    /// File holding the host identity; created on first use.
    #[arg(long, default_value = ".fast-relay/host-identity", value_name = "FILE")]
    pub identity: PathBuf,
    /// Maximum concurrent streams of one multiplexed splice.
    #[arg(long, default_value_t = relay_sdk::MuxConfig::default().max_concurrent_streams)]
    pub max_streams: usize,
}

#[derive(Debug, Args)]
pub(crate) struct DialArgs {
    /// Endpoint to reach.
    #[arg(long, value_name = "ID")]
    pub endpoint: String,
    /// `client` token for the endpoint. Required unless --profile is given.
    #[arg(
        long,
        env = "FAST_RELAY_TOKEN",
        hide_env_values = true,
        value_name = "TOKEN",
        required_unless_present = "profile"
    )]
    pub token: Option<String>,
    /// Device profile under ~/.fast-relay/profiles to use instead of --token.
    #[arg(long, value_name = "NAME")]
    pub profile: Option<String>,
    /// Local TCP address to listen on.
    #[arg(long, value_name = "ADDR")]
    pub listen: SocketAddr,
    /// Hex public key the host must prove. Without it any host key is accepted.
    #[arg(long, value_name = "HEX")]
    pub host_pubkey: Option<String>,
    /// Carry every local connection as a stream of one splice instead of a splice each.
    #[arg(long)]
    pub mux: bool,
    /// Maximum concurrent streams of the multiplexed splice.
    #[arg(long, default_value_t = relay_sdk::MuxConfig::default().max_concurrent_streams)]
    pub max_streams: usize,
}

#[derive(Debug, Args)]
pub(crate) struct GenerateTsArgs {
    /// Directory that receives the `.ts` files and `index.ts`.
    #[arg(long, value_name = "DIR")]
    pub out: PathBuf,
}

/// Where `expose` finds its Cell.
///
/// What was typed on the command line wins over the environment: a `--cell`
/// is never silently replaced by a Director that happens to be exported in the
/// shell. Naming both a Cell and a Director on the command line is a
/// contradiction and is refused.
pub(crate) fn host_target(
    cell: Option<&str>,
    director_flag: Option<&str>,
    director_env: Option<&str>,
) -> anyhow::Result<HostTarget> {
    match (cell, director_flag, director_env) {
        (Some(_), Some(_), _) => anyhow::bail!(
            "--cell and --director-url cannot be used together: name the Cell, or the Director that picks one"
        ),
        (Some(cell), None, _) => Ok(HostTarget::Cell {
            ws_url: cell.to_owned(),
        }),
        (None, Some(director), _) | (None, None, Some(director)) => Ok(HostTarget::Director {
            url: director.to_owned(),
        }),
        (None, None, None) => anyhow::bail!(
            "name a Cell with --cell, or a Director with --director-url or {DIRECTOR_VAR}"
        ),
    }
}

/// The Director a client-side command talks to.
pub(crate) fn director_url(flag: Option<&str>, env: Option<&str>) -> anyhow::Result<String> {
    flag.or(env)
        .map(|url| url.trim_end_matches('/').to_owned())
        .ok_or_else(|| anyhow::anyhow!("name the Director with --director-url or {DIRECTOR_VAR}"))
}

#[cfg(test)]
#[path = "test/args.rs"]
mod tests;
