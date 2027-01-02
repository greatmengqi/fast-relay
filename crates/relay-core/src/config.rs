//! One validated configuration for every serving role.
//!
//! Settings are layered: command line over `FAST_RELAY_*` environment over a
//! TOML file over the defaults below. Every tunable lives in [`ServerConfig`],
//! so no module carries a limit or timeout of its own, and
//! [`ServerConfig::validate`] rejects a bad combination before anything listens.

use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use relay_store::{DatabaseTarget, PoolSettings, redact_database_url};
use serde::Deserialize;

use crate::cors::CorsConfig;
use crate::error::CoreError;
use crate::rate_limit::TrustedProxy;

/// Prefix of every environment variable read by [`ConfigLayer::from_env`].
pub const ENV_PREFIX: &str = "FAST_RELAY_";

/// Role a server process plays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Director and Cell in one process (a single node).
    Combined,
    /// Control plane only.
    Director,
    /// Data plane only.
    Cell,
}

impl Role {
    /// Stable lowercase label.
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

/// A list setting: a TOML array, or comma-separated text on the command line and in the environment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct List(pub Vec<String>);

impl FromStr for List {
    type Err = std::convert::Infallible;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        Ok(Self(
            value
                .split(',')
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect(),
        ))
    }
}

impl<'de> Deserialize<'de> for List {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum Either {
            Many(Vec<String>),
            One(String),
        }
        Ok(match Either::deserialize(deserializer)? {
            Either::Many(items) => Self(items),
            Either::One(text) => text.parse().unwrap_or_default(),
        })
    }
}

impl std::ops::Deref for List {
    type Target = [String];

    fn deref(&self) -> &[String] {
        &self.0
    }
}

trait TomlLiteral {
    fn toml(&self) -> String;
}

macro_rules! bare_literal {
    ($($ty:ty),*) => { $(impl TomlLiteral for $ty { fn toml(&self) -> String { self.to_string() } })* };
}
bare_literal!(u64, bool, NonZeroU32);

macro_rules! quoted_literal {
    ($($ty:ty => |$value:ident| $text:expr),* $(,)?) => {
        $(impl TomlLiteral for $ty {
            fn toml(&self) -> String {
                let $value = self;
                format!("{:?}", $text)
            }
        })*
    };
}
quoted_literal!(
    String => |value| value.as_str(),
    PathBuf => |value| value.display().to_string(),
    SocketAddr => |value| value.to_string(),
    Role => |value| value.as_str(),
);

impl TomlLiteral for List {
    fn toml(&self) -> String {
        format!(
            "[{}]",
            self.0
                .iter()
                .map(|item| format!("{item:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

/// Where a layer of textual settings comes from, which is how a bad value is named.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TextSource {
    Environment,
    CommandLine,
}

impl TextSource {
    /// What an operator typed to set `setting`.
    fn spelling(self, setting: &str) -> String {
        match self {
            Self::Environment => format!("{ENV_PREFIX}{}", setting.to_ascii_uppercase()),
            Self::CommandLine => format!("--{}", setting.replace('_', "-")),
        }
    }
}

fn parse_text<T: FromStr>(source: TextSource, setting: &str, raw: &str) -> Result<T, CoreError>
where
    T::Err: std::fmt::Display,
{
    raw.trim()
        .parse()
        .map_err(|error| CoreError::Config(format!("{}: {error}", source.spelling(setting))))
}

/// One setting, as documentation and command lines present it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SettingDoc {
    /// Name in the TOML file; upper-cased after `FAST_RELAY_` in the environment,
    /// dashed after `--` on the command line.
    pub name: &'static str,
    /// What the setting is.
    pub summary: &'static str,
    /// Whether its value must never be printed.
    pub secret: bool,
}

/// Declares every setting once: its type, default, documentation and whether
/// its value must never be printed.
macro_rules! config_schema {
    (
        required { $( $(#[doc = $rdoc:literal])+ $rname:ident : $rty:ty = $rdefault:expr; )* }
        optional { $( $(#[doc = $odoc:literal])+ $(#[secret = $secret:literal])? $oname:ident : $oty:ty = $oexample:literal; )* }
    ) => {
        /// Runtime configuration of a `fast-relay serve` process.
        #[derive(Clone, PartialEq, Eq)]
        pub struct ServerConfig {
            $( $(#[doc = $rdoc])+ pub $rname: $rty, )*
            $( $(#[doc = $odoc])+ pub $oname: Option<$oty>, )*
        }

        impl Default for ServerConfig {
            fn default() -> Self {
                Self { $( $rname: $rdefault, )* $( $oname: None, )* }
            }
        }

        impl std::fmt::Debug for ServerConfig {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                let mut out = f.debug_struct("ServerConfig");
                $( out.field(stringify!($rname), &self.$rname); )*
                $( out.field(stringify!($oname), &config_schema!(@shown self.$oname $(, $secret)?)); )*
                out.finish()
            }
        }

        /// One source of settings; every field is optional.
        #[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
        #[serde(deny_unknown_fields)]
        pub struct ConfigLayer {
            $( $(#[doc = $rdoc])+ pub $rname: Option<$rty>, )*
            $( $(#[doc = $odoc])+ pub $oname: Option<$oty>, )*
        }

        impl ConfigLayer {
            /// Reads each setting as text through `lookup`, which is given the setting's name.
            fn from_text(source: TextSource, lookup: impl Fn(&str) -> Option<String>) -> Result<Self, CoreError> {
                let mut layer = Self::default();
                $(
                    if let Some(raw) = lookup(stringify!($rname)) {
                        layer.$rname = Some(parse_text(source, stringify!($rname), &raw)?);
                    }
                )*
                $(
                    if let Some(raw) = lookup(stringify!($oname)) {
                        layer.$oname = Some(parse_text(source, stringify!($oname), &raw)?);
                    }
                )*
                Ok(layer)
            }

            /// Overwrites the settings this layer carries.
            pub fn apply(self, config: &mut ServerConfig) {
                $( if let Some(value) = self.$rname { config.$rname = value; } )*
                $( if let Some(value) = self.$oname { config.$oname = Some(value); } )*
            }
        }

        /// Every setting, in the order the example file lists them.
        #[must_use]
        pub fn setting_docs() -> Vec<SettingDoc> {
            vec![
                $( SettingDoc { name: stringify!($rname), summary: concat!($($rdoc),+).trim_ascii(), secret: false }, )*
                $( SettingDoc { name: stringify!($oname), summary: concat!($($odoc),+).trim_ascii(), secret: config_schema!(@secret $($secret)?) }, )*
            ]
        }

        /// A commented TOML file listing every setting with its default.
        #[must_use]
        pub fn example_toml() -> String {
            let defaults = ServerConfig::default();
            let mut out = String::from(
                "# fast-relay configuration.\n\
                 # Precedence: command line > FAST_RELAY_* environment > this file > defaults.\n\
                 # Every setting below shows its default; optional ones are commented out.\n",
            );
            $(
                out.push('\n');
                $( out.push_str(concat!("#", $rdoc, "\n")); )+
                out.push_str(&format!("{} = {}\n", stringify!($rname), defaults.$rname.toml()));
            )*
            $(
                out.push('\n');
                $( out.push_str(concat!("#", $odoc, "\n")); )+
                out.push_str(&format!("# {} = {}\n", stringify!($oname), $oexample));
            )*
            out
        }
    };
    (@shown $value:expr, $secret:literal) => { $value.as_ref().map(|_| "***") };
    (@shown $value:expr) => { $value };
    (@secret $secret:literal) => { true };
    (@secret) => { false };
}

config_schema! {
    required {
        /// Role to run: "combined", "director" or "cell".
        role: Role = Role::Combined;
        /// Address to listen on. Port 0 picks a free port.
        listen_addr: SocketAddr = SocketAddr::from(([127, 0, 0, 1], 9000));
        /// Directory for the SQLite database and a generated signing key.
        data_dir: PathBuf = PathBuf::from(".fast-relay");
        /// Identifier of this Cell (cell and combined roles).
        cell_id: String = "cell-local".to_owned();
        /// Interval between Cell heartbeats, in milliseconds.
        heartbeat_interval_ms: u64 = 500;
        /// A Cell whose last heartbeat is older than this is unhealthy.
        cell_timeout_ms: u64 = 5_000;
        /// Lifetime of a dialer lease issued by /v1/resolve, in seconds.
        lease_ttl_secs: u64 = 30;
        /// Lifetime of a host control ticket issued by /v1/assign, in seconds.
        host_ticket_ttl_secs: u64 = 3_600;
        /// Lifetime of a one-time pairing invite, in seconds.
        pair_invite_ttl_secs: u64 = 900;
        /// Lifetime of a paired device's short-lived capability JWT, in seconds.
        pair_token_ttl_secs: u64 = 900;
        /// Minimum interval between scheduled rolling resume rotations, in milliseconds.
        pair_rotation_interval_ms: u64 = 86_400_000;
        /// How long a rotated-out resume key stays usable for recovery, in milliseconds.
        pair_grace_window_ms: u64 = 86_400_000;
        /// Lifetime of a rolling resume key, in milliseconds. Must be longer than
        /// `pair_rotation_interval_ms` and at least `pair_grace_window_ms`.
        pair_resume_ttl_ms: u64 = 2_592_000_000;
        /// How long a Cell waits for a host to join a splice, in milliseconds.
        host_timeout_ms: u64 = 5_000;
        /// How long a new Control connection has to say hello and prove its key.
        control_hello_timeout_ms: u64 = 5_000;
        /// A Control connection silent for this long is closed.
        control_idle_timeout_ms: u64 = 75_000;
        /// After its credential expires a seat keeps existing splices this long.
        expired_auth_grace_ms: u64 = 60_000;
        /// Longest a seat is held past expiry while no verification key can be fetched.
        keys_unavailable_grace_ms: u64 = 1_800_000;
        /// Per-request HTTP timeout, in milliseconds.
        request_timeout_ms: u64 = 30_000;
        /// Deadline of one request between a Director and a Cell.
        internal_request_timeout_ms: u64 = 5_000;
        /// How long shutdown waits for connections and tasks to finish.
        shutdown_grace_ms: u64 = 5_000;
        /// How long a TLS handshake may take before the connection is dropped.
        tls_handshake_timeout_ms: u64 = 5_000;
        /// Maximum TLS handshakes in progress at once.
        max_tls_handshakes: NonZeroU32 = nz(512);
        /// Deadline of the readiness dependency probe, in milliseconds.
        readiness_timeout_ms: u64 = 1_500;
        /// How long a readiness verdict is reused, in milliseconds.
        readiness_cache_ms: u64 = 1_000;
        /// How long a failing dependency stays "ready" after its last success.
        readiness_grace_ms: u64 = 0;
        /// Maximum concurrent splices on this Cell.
        cell_capacity: NonZeroU32 = nz(1_024);
        /// Maximum hosts seated on this Cell.
        cell_max_hosts: NonZeroU32 = nz(100_000);
        /// Maximum concurrent splices per endpoint.
        max_splices_per_endpoint: NonZeroU32 = nz(4);
        /// Maximum HTTP request body, in bytes.
        max_request_body_bytes: u64 = 1_048_576;
        /// Maximum body of a Cell heartbeat, in bytes.
        heartbeat_body_bytes: u64 = 4_194_304;
        /// Whether pre-auth rate limiting is on.
        rate_limit_enabled: bool = true;
        /// Sustained requests per second across all clients.
        rate_limit_global_per_second: NonZeroU32 = nz(10_000);
        /// Burst allowed across all clients.
        rate_limit_global_burst: NonZeroU32 = nz(20_000);
        /// Sustained requests per second per client address.
        rate_limit_per_ip_per_second: NonZeroU32 = nz(500);
        /// Burst allowed per client address.
        rate_limit_per_ip_burst: NonZeroU32 = nz(1_000);
        /// Proxies (addresses or CIDRs) whose X-Forwarded-For entries are trusted.
        trusted_proxies: List = List::default();
        /// Shared secrets of ingresses allowed to sign the client address (current first).
        ingress_secrets: List = List::default();
        /// Cells notified of a revocation at the same time.
        revoke_concurrency: NonZeroU32 = nz(16);
        /// Deadline for one Cell to confirm a pushed revocation or drain.
        revoke_cell_timeout_ms: u64 = 2_000;
        /// Longest an admin request waits for Cells to confirm.
        revoke_budget_ms: u64 = 5_000;
        /// Interval between maintenance passes, in milliseconds.
        maintenance_interval_ms: u64 = 1_000;
        /// How long an unhealthy Cell keeps its seats and routes.
        dead_cell_retention_ms: u64 = 600_000;
        /// How long revocations are kept for reconciliation.
        revocation_retention_ms: u64 = 604_800_000;
        /// Longest a cached key set is trusted while the Director cannot be reached. At least
        /// `jwks_refresh_interval_ms` plus `jwks_request_timeout_ms`.
        jwks_max_stale_ms: u64 = 1_800_000;
        /// Pause between key fetches after one failed, once keys are cached.
        jwks_retry_cooldown_ms: u64 = 30_000;
        /// Interval of the background key refresh.
        jwks_refresh_interval_ms: u64 = 300_000;
        /// First retry delay while no key set was ever fetched.
        jwks_initial_backoff_min_ms: u64 = 100;
        /// Longest retry delay while no key set was ever fetched.
        jwks_initial_backoff_max_ms: u64 = 1_000;
        /// Deadline of one key fetch, in milliseconds.
        jwks_request_timeout_ms: u64 = 2_000;
        /// A key set fetched this recently is not fetched again for an unknown key id.
        jwks_min_refetch_interval_ms: u64 = 1_000;
        /// A splice direction making no progress for this long is closed.
        splice_wedged_timeout_ms: u64 = 10_000;
        /// Slowest drain rate a backpressured splice may sustain, in bytes per second.
        splice_min_drain_bytes_per_sec: u64 = 65_536;
        /// Frames queued per splice direction before the sender is paused.
        splice_queue_frames: NonZeroU32 = nz(256);
        /// Bytes queued per splice direction before the sender is paused.
        splice_queue_bytes: u64 = 1_048_576;
        /// Bytes queued across all splices before new frames are refused.
        process_queued_bytes: u64 = 67_108_864;
        /// Maximum PostgreSQL connections.
        db_max_connections: NonZeroU32 = nz(16);
        /// How long a request waits for a free database connection.
        db_acquire_timeout_ms: u64 = 5_000;
        /// PostgreSQL statement_timeout, in milliseconds.
        db_statement_timeout_ms: u64 = 5_000;
        /// PostgreSQL lock_timeout, in milliseconds.
        db_lock_timeout_ms: u64 = 1_000;
        /// Origins allowed to call the API from a browser. No wildcard.
        cors_origins: List = List::default();
        /// PEM files of additional keys whose tokens are still accepted.
        verify_key_paths: List = List::default();
    }
    optional {
        /// Database: postgres://, postgresql://, sqlite://<path> or a file path.
        /// Defaults to a SQLite file under data_dir.
        #[secret = "url"]
        database_url: String = "\"postgres://relay:secret@db.example/fast_relay\"";
        /// Base HTTP URL of the Director (cell role).
        director_url: String = "\"https://director.example\"";
        /// WebSocket base URL hosts and dialers use to reach this Cell.
        advertise_url: String = "\"wss://cell-1.example\"";
        /// HTTP base URL the Director uses to reach this Cell.
        internal_url: String = "\"https://cell-1.internal.example\"";
        /// Shared secret authenticating Director and Cell internal calls.
        #[secret = "value"]
        internal_secret: String = "\"change-me\"";
        /// Optional secret accepted by admin endpoints instead of an admin token.
        #[secret = "value"]
        admin_secret: String = "\"change-me\"";
        /// ES256 private key (PKCS#8 PEM) that signs tokens. Required with PostgreSQL.
        signing_key_path: PathBuf = "\"/etc/fast-relay/signing-key.pem\"";
        /// PEM certificate chain enabling HTTPS and WSS.
        tls_cert_path: PathBuf = "\"/etc/fast-relay/tls-cert.pem\"";
        /// PEM private key enabling HTTPS and WSS.
        tls_key_path: PathBuf = "\"/etc/fast-relay/tls-key.pem\"";
        /// Directory of a built console bundle to serve at /ui.
        ui_dir: PathBuf = "\"/srv/fast-relay/console\"";
        /// PostgreSQL idle_session_timeout, in milliseconds. Unset leaves idle sessions open.
        db_idle_session_timeout_ms: u64 = "600000";
        /// Grace given to a drain that names none, in milliseconds. Unset: a drain
        /// never closes the splices a Cell still carries.
        drain_default_grace_ms: u64 = "300000";
    }
}

const fn nz(value: u32) -> NonZeroU32 {
    match NonZeroU32::new(value) {
        Some(value) => value,
        None => NonZeroU32::MIN,
    }
}

impl ConfigLayer {
    /// Reads `FAST_RELAY_<SETTING>` variables through `lookup`, which is given the variable's name.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] naming the variable that failed to parse.
    pub fn from_env(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, CoreError> {
        Self::from_text(TextSource::Environment, |setting| {
            lookup(&TextSource::Environment.spelling(setting))
        })
    }

    /// Reads command-line values through `lookup`, which is given the setting's name.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] naming the flag that failed to parse.
    pub fn from_flags(lookup: impl Fn(&str) -> Option<String>) -> Result<Self, CoreError> {
        Self::from_text(TextSource::CommandLine, lookup)
    }

    /// Parses a TOML configuration file.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] for invalid TOML or an unknown setting.
    pub fn from_toml(text: &str) -> Result<Self, CoreError> {
        toml::from_str(text)
            .map_err(|error| CoreError::Config(format!("invalid config file: {error}")))
    }
}

/// A setting the store rejected is a configuration error like any other.
fn store_setting(error: relay_store::StoreError) -> CoreError {
    use relay_store::StoreError;
    match error {
        StoreError::Config(message) => CoreError::Config(message),
        other @ (StoreError::Database(_)
        | StoreError::Migration(_)
        | StoreError::Io(_)
        | StoreError::Admission(_)
        | StoreError::CellNotAdmitted(_)
        | StoreError::Pairing(_)
        | StoreError::Corrupt(_)) => CoreError::Config(other.to_string()),
    }
}

fn within(name: &str, value: u64, min: u64, max: u64) -> Result<(), CoreError> {
    if (min..=max).contains(&value) {
        Ok(())
    } else {
        Err(CoreError::Config(format!(
            "{name} must be between {min} and {max}, got {value}"
        )))
    }
}

impl ServerConfig {
    /// Resolves layers given from lowest to highest precedence and validates the result.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] describing the first invalid setting.
    pub fn from_layers(layers: impl IntoIterator<Item = ConfigLayer>) -> Result<Self, CoreError> {
        let mut config = Self::default();
        for layer in layers {
            layer.apply(&mut config);
        }
        config.validate()?;
        Ok(config)
    }

    /// Where the authoritative state lives.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] for an unsupported `database_url`, without its password.
    pub fn database_target(&self) -> Result<DatabaseTarget, CoreError> {
        match &self.database_url {
            Some(url) => DatabaseTarget::parse(url).map_err(store_setting),
            None => Ok(DatabaseTarget::Sqlite(
                self.data_dir.join("fast-relay.sqlite"),
            )),
        }
    }

    /// Connection pool settings of the PostgreSQL store.
    #[must_use]
    pub fn pool_settings(&self) -> PoolSettings {
        PoolSettings {
            max_connections: self.db_max_connections,
            acquire_timeout: Duration::from_millis(self.db_acquire_timeout_ms),
            statement_timeout: Duration::from_millis(self.db_statement_timeout_ms),
            lock_timeout: Duration::from_millis(self.db_lock_timeout_ms),
            idle_session_timeout: self.db_idle_session_timeout_ms.map(Duration::from_millis),
        }
    }

    /// `database_url` with its password replaced, for logs.
    #[must_use]
    pub fn redacted_database_url(&self) -> Option<String> {
        self.database_url.as_deref().map(redact_database_url)
    }

    /// Checks every bound and every cross-setting rule.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] describing the first invalid setting.
    pub fn validate(&self) -> Result<(), CoreError> {
        self.validate_bounds()?;
        self.validate_shape()?;
        self.validate_role()
    }

    /// `(setting, value, lowest, highest)` for every numeric setting.
    fn bounds(&self) -> Vec<(&'static str, u64, u64, u64)> {
        const MIB: u64 = 1_048_576;
        const DAY_MS: u64 = 86_400_000;
        let frame = u64::try_from(relay_proto::MAX_SPLICE_FRAME_BYTES).unwrap_or(u64::MAX);
        let mut bounds = vec![
            (
                "heartbeat_interval_ms",
                self.heartbeat_interval_ms,
                10,
                60_000,
            ),
            (
                "cell_timeout_ms",
                self.cell_timeout_ms,
                2 * self.heartbeat_interval_ms,
                3_600_000,
            ),
            ("lease_ttl_secs", self.lease_ttl_secs, 1, 3_600),
            ("host_ticket_ttl_secs", self.host_ticket_ttl_secs, 1, 86_400),
            ("host_timeout_ms", self.host_timeout_ms, 50, 120_000),
            (
                "control_hello_timeout_ms",
                self.control_hello_timeout_ms,
                50,
                60_000,
            ),
            (
                "control_idle_timeout_ms",
                self.control_idle_timeout_ms,
                100,
                3_600_000,
            ),
            (
                "expired_auth_grace_ms",
                self.expired_auth_grace_ms,
                0,
                3_600_000,
            ),
            (
                "keys_unavailable_grace_ms",
                self.keys_unavailable_grace_ms,
                0,
                DAY_MS,
            ),
            ("request_timeout_ms", self.request_timeout_ms, 100, 600_000),
            (
                "internal_request_timeout_ms",
                self.internal_request_timeout_ms,
                50,
                120_000,
            ),
            ("shutdown_grace_ms", self.shutdown_grace_ms, 0, 600_000),
            (
                "tls_handshake_timeout_ms",
                self.tls_handshake_timeout_ms,
                50,
                60_000,
            ),
            (
                "max_tls_handshakes",
                u64::from(self.max_tls_handshakes.get()),
                1,
                100_000,
            ),
            (
                "readiness_timeout_ms",
                self.readiness_timeout_ms,
                50,
                30_000,
            ),
            ("readiness_cache_ms", self.readiness_cache_ms, 0, 60_000),
            ("readiness_grace_ms", self.readiness_grace_ms, 0, 3_600_000),
            (
                "cell_capacity",
                u64::from(self.cell_capacity.get()),
                1,
                1_000_000,
            ),
            (
                "cell_max_hosts",
                u64::from(self.cell_max_hosts.get()),
                1,
                10_000_000,
            ),
            (
                "max_request_body_bytes",
                self.max_request_body_bytes,
                1_024,
                64 * MIB,
            ),
            (
                "heartbeat_body_bytes",
                self.heartbeat_body_bytes,
                65_536,
                256 * MIB,
            ),
            (
                "revoke_cell_timeout_ms",
                self.revoke_cell_timeout_ms,
                50,
                60_000,
            ),
            (
                "revoke_budget_ms",
                self.revoke_budget_ms,
                self.revoke_cell_timeout_ms,
                600_000,
            ),
            (
                "maintenance_interval_ms",
                self.maintenance_interval_ms,
                50,
                3_600_000,
            ),
            (
                "dead_cell_retention_ms",
                self.dead_cell_retention_ms,
                self.cell_timeout_ms,
                30 * DAY_MS,
            ),
            (
                "revocation_retention_ms",
                self.revocation_retention_ms,
                60_000,
                365 * DAY_MS,
            ),
            (
                "jwks_max_stale_ms",
                self.jwks_max_stale_ms,
                // An answered refresh must land before the set it replaces stops being
                // trusted, or a Cell with a healthy Director reports itself not ready.
                self.jwks_refresh_interval_ms
                    .saturating_add(self.jwks_request_timeout_ms)
                    .max(100),
                DAY_MS,
            ),
            (
                "jwks_retry_cooldown_ms",
                self.jwks_retry_cooldown_ms,
                10,
                3_600_000,
            ),
            (
                "jwks_refresh_interval_ms",
                self.jwks_refresh_interval_ms,
                50,
                DAY_MS,
            ),
            (
                "jwks_initial_backoff_min_ms",
                self.jwks_initial_backoff_min_ms,
                10,
                60_000,
            ),
            (
                "jwks_initial_backoff_max_ms",
                self.jwks_initial_backoff_max_ms,
                self.jwks_initial_backoff_min_ms,
                60_000,
            ),
            (
                "jwks_request_timeout_ms",
                self.jwks_request_timeout_ms,
                50,
                60_000,
            ),
            (
                "jwks_min_refetch_interval_ms",
                self.jwks_min_refetch_interval_ms,
                10,
                3_600_000,
            ),
            (
                "splice_wedged_timeout_ms",
                self.splice_wedged_timeout_ms,
                100,
                600_000,
            ),
            (
                "splice_min_drain_bytes_per_sec",
                self.splice_min_drain_bytes_per_sec,
                1,
                1_024 * MIB,
            ),
            (
                "splice_queue_bytes",
                self.splice_queue_bytes,
                frame,
                1_024 * MIB,
            ),
            (
                "process_queued_bytes",
                self.process_queued_bytes,
                self.splice_queue_bytes,
                65_536 * MIB,
            ),
        ];
        bounds.extend(self.pairing_bounds());
        if let Some(grace) = self.drain_default_grace_ms {
            bounds.push(("drain_default_grace_ms", grace, 0, 7 * DAY_MS));
        }
        bounds
    }

    fn pairing_bounds(&self) -> [(&'static str, u64, u64, u64); 5] {
        const DAY_MS: u64 = 86_400_000;
        [
            ("pair_invite_ttl_secs", self.pair_invite_ttl_secs, 1, 86_400),
            ("pair_token_ttl_secs", self.pair_token_ttl_secs, 1, 86_400),
            (
                "pair_rotation_interval_ms",
                self.pair_rotation_interval_ms,
                1,
                365 * DAY_MS,
            ),
            (
                "pair_grace_window_ms",
                self.pair_grace_window_ms,
                1,
                365 * DAY_MS,
            ),
            (
                "pair_resume_ttl_ms",
                self.pair_resume_ttl_ms,
                1,
                3_650 * DAY_MS,
            ),
        ]
    }

    fn validate_bounds(&self) -> Result<(), CoreError> {
        for (setting, value, lowest, highest) in self.bounds() {
            within(setting, value, lowest, highest)?;
        }
        self.pool_settings().validate().map_err(store_setting)?;
        if self.rate_limit_global_burst < self.rate_limit_global_per_second
            || self.rate_limit_per_ip_burst < self.rate_limit_per_ip_per_second
        {
            return Err(CoreError::Config(
                "rate limit bursts must be at least the per-second rates".into(),
            ));
        }
        if self.pair_rotation_interval_ms >= self.pair_resume_ttl_ms {
            return Err(CoreError::Config(
                "pair_rotation_interval_ms must be less than pair_resume_ttl_ms".into(),
            ));
        }
        if self.pair_grace_window_ms > self.pair_resume_ttl_ms {
            return Err(CoreError::Config(
                "pair_grace_window_ms must not exceed pair_resume_ttl_ms".into(),
            ));
        }
        Ok(())
    }

    /// Identifiers, URLs, origins, proxies and secrets are well formed.
    fn validate_shape(&self) -> Result<(), CoreError> {
        let invalid = |message: String| Err(CoreError::Config(message));
        let named = |setting: &str, error: relay_proto::ProtoError| {
            CoreError::Config(format!("{setting}: {error}"))
        };
        relay_proto::validate_cell_id(&self.cell_id).map_err(|error| named("cell_id", error))?;
        if let Some(url) = &self.advertise_url {
            relay_proto::validate_ws_url(url).map_err(|error| named("advertise_url", error))?;
        }
        for (setting, url) in [
            ("internal_url", &self.internal_url),
            ("director_url", &self.director_url),
        ] {
            if let Some(url) = url {
                relay_proto::validate_http_url(url).map_err(|error| named(setting, error))?;
            }
        }
        CorsConfig::new(&self.cors_origins)?;
        for proxy in self.trusted_proxies.iter() {
            TrustedProxy::parse(proxy)
                .map_err(|error| CoreError::Config(format!("trusted_proxies: {error}")))?;
        }
        if self
            .ingress_secrets
            .iter()
            .any(|secret| secret.len() < crate::ingress::SECRET_MIN_LENGTH)
        {
            return invalid(format!(
                "ingress_secrets must each be at least {} characters",
                crate::ingress::SECRET_MIN_LENGTH
            ));
        }
        if self.tls_cert_path.is_some() != self.tls_key_path.is_some() {
            return invalid("tls_cert_path and tls_key_path must be set together".into());
        }
        if [&self.internal_secret, &self.admin_secret]
            .into_iter()
            .flatten()
            .any(|secret| secret.trim().is_empty())
        {
            return invalid("secrets must not be blank".into());
        }
        Ok(())
    }

    /// Settings a role needs, and settings it cannot honour.
    fn validate_role(&self) -> Result<(), CoreError> {
        let invalid =
            |message: &str| Err(CoreError::Config(format!("{} role: {message}", self.role)));
        let shared_store = self.database_target()?.is_shared();
        match self.role {
            Role::Combined => {
                if self.director_url.is_some() {
                    return invalid("it is its own Director; remove director_url");
                }
            }
            Role::Director => {
                if self.internal_secret.is_none() {
                    return invalid("internal_secret is required");
                }
                if self.advertise_url.is_some() || self.internal_url.is_some() {
                    return invalid("it carries no traffic; remove advertise_url and internal_url");
                }
            }
            Role::Cell => {
                if self.director_url.is_none() {
                    return invalid("director_url is required");
                }
                if self.internal_secret.is_none() {
                    return invalid("internal_secret is required");
                }
                if self.database_url.is_some() || self.signing_key_path.is_some() {
                    return invalid(
                        "it holds no store and no signing key; remove database_url and signing_key_path",
                    );
                }
            }
        }
        // Directors sharing a database must share one key and one secret:
        // a generated key would make each refuse the tokens of the others.
        if shared_store && (self.signing_key_path.is_none() || self.internal_secret.is_none()) {
            return invalid(
                "a PostgreSQL store requires an explicit signing_key_path and internal_secret",
            );
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "test/config.rs"]
mod tests;
