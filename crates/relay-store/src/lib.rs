//! Authoritative state of a fast-relay deployment.
//!
//! Directors keep nothing in memory that another Director could not read back
//! from here. [`PostgresStore`] is the shared store of a multi-Director
//! deployment; [`SqliteStore`] serves a single node. Both run the same engine
//! over a small set of SQL primitives, so placement, fencing, seat
//! reconciliation and admission behave identically on either.

pub mod admission;
mod delegate;
mod dialect;
mod engine;
pub mod models;
pub mod pairing;
mod portable;
pub mod postgres;
pub mod seat;
pub mod sqlite;
pub mod txn;
pub mod url;

use std::future::Future;
use std::num::NonZeroU32;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use relay_proto::{LeaseGrant, LeaseKind};

pub use admission::AdmissionError;
pub use models::{
    AdmissionApplied, AdmissionChange, AdmissionInspection, AdmissionIntent, AssignInput,
    AssignOutcome, CellHeartbeat, CellRecord, DrainChange, HeartbeatOutcome, IntentState,
    LeaseCheck, LeaseRecord, MaintenancePolicy, MaintenanceReport, Placement, ResolveOutcome,
    RouteRecord,
};
pub use pairing::{
    PairedDeviceRecord, PairingError, PairingInviteInput, PairingInviteRecord, RedeemInput,
    RefreshInput, RefreshKind, RefreshOutcome, hash_secret,
};
pub use postgres::{PgBackend, PostgresStore};
pub use sqlite::{SqliteBackend, SqliteStore};
pub use txn::{DbError, FailureClass, RetryPolicy};
pub use url::{DatabaseTarget, redact_database_url};

/// Boxed future returned by [`RelayStore`] methods.
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// Errors returned by the state layer.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// A classified database failure.
    #[error(transparent)]
    Database(#[from] DbError),
    /// Schema migration failed.
    #[error("migration error: {0}")]
    Migration(String),
    /// Filesystem error while preparing the database path.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid store configuration.
    #[error("configuration error: {0}")]
    Config(String),
    /// An admission selector rule refused the operation.
    #[error(transparent)]
    Admission(#[from] AdmissionError),
    /// An unknown Cell reported after operators took control of admission.
    #[error("cell {0:?} is not admitted; add it through the admission selector")]
    CellNotAdmitted(String),
    /// A pairing invite, host pin or rolling resume rule refused the operation.
    #[error(transparent)]
    Pairing(#[from] PairingError),
    /// A stored value could not be interpreted.
    #[error("corrupt stored value: {0}")]
    Corrupt(String),
}

impl StoreError {
    /// Whether the caller may simply try again later.
    #[must_use]
    pub const fn is_transient(&self) -> bool {
        match self {
            Self::Database(error) => matches!(
                error.class,
                FailureClass::Retryable
                    | FailureClass::StalePlan
                    | FailureClass::LostReply
                    | FailureClass::Unavailable
            ),
            Self::Migration(_)
            | Self::Io(_)
            | Self::Config(_)
            | Self::Admission(_)
            | Self::CellNotAdmitted(_)
            | Self::Pairing(_)
            | Self::Corrupt(_) => false,
        }
    }
}

/// Connection pool and timeout settings of the PostgreSQL store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolSettings {
    /// Maximum pooled connections.
    pub max_connections: NonZeroU32,
    /// How long a caller waits for a free connection.
    pub acquire_timeout: Duration,
    /// Server-side limit on one statement.
    pub statement_timeout: Duration,
    /// Server-side limit on waiting for a lock.
    pub lock_timeout: Duration,
    /// Server closes sessions idle longer than this; `None` leaves them open.
    pub idle_session_timeout: Option<Duration>,
}

impl Default for PoolSettings {
    fn default() -> Self {
        Self {
            max_connections: NonZeroU32::new(16).unwrap_or(NonZeroU32::MIN),
            acquire_timeout: Duration::from_secs(5),
            statement_timeout: Duration::from_secs(5),
            lock_timeout: Duration::from_secs(1),
            idle_session_timeout: Some(Duration::from_secs(600)),
        }
    }
}

impl PoolSettings {
    /// Checks every bound.
    ///
    /// # Errors
    /// Returns [`StoreError::Config`] naming the first setting out of range.
    pub fn validate(&self) -> Result<(), StoreError> {
        let within = |name: &str, value: Duration, min: Duration, max: Duration| {
            if value < min || value > max {
                Err(StoreError::Config(format!(
                    "{name} must be between {min:?} and {max:?}"
                )))
            } else {
                Ok(())
            }
        };
        if self.max_connections.get() > 1_000 {
            return Err(StoreError::Config(
                "max_connections must be at most 1000".into(),
            ));
        }
        let second = Duration::from_secs(1);
        within(
            "acquire_timeout",
            self.acquire_timeout,
            Duration::from_millis(50),
            60 * second,
        )?;
        within(
            "statement_timeout",
            self.statement_timeout,
            Duration::from_millis(50),
            300 * second,
        )?;
        within(
            "lock_timeout",
            self.lock_timeout,
            Duration::from_millis(10),
            self.statement_timeout,
        )?;
        self.idle_session_timeout.map_or(Ok(()), |idle| {
            within("idle_session_timeout", idle, second, 86_400 * second)
        })
    }
}

/// Authoritative store shared by Directors.
pub trait RelayStore: Send + Sync + 'static {
    /// Round-trips one trivial statement.
    fn ping(&self) -> StoreFuture<'_, ()>;

    /// Applies a Cell heartbeat: liveness, seat page, fencing, revocation reconcile.
    fn heartbeat<'a>(&'a self, hb: &'a CellHeartbeat) -> StoreFuture<'a, HeartbeatOutcome>;

    /// Lists all Cells ordered by id.
    fn list_cells(&self) -> StoreFuture<'_, Vec<CellRecord>>;

    /// Fetches one Cell.
    fn get_cell<'a>(&'a self, cell_id: &'a str) -> StoreFuture<'a, Option<CellRecord>>;

    /// Drains or undrains a Cell. Returns the Cell afterwards, if it exists.
    fn set_cell_drain<'a>(
        &'a self,
        cell_id: &'a str,
        change: DrainChange,
        now_ms: u64,
    ) -> StoreFuture<'a, Option<CellRecord>>;

    /// Lists all routes ordered by endpoint id.
    fn list_routes(&self) -> StoreFuture<'_, Vec<RouteRecord>>;

    /// Answers where an endpoint is, without taking any lock.
    fn resolve_route<'a>(
        &'a self,
        endpoint_id: &'a str,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, ResolveOutcome>;

    /// Places a host and records its control ticket lease.
    fn assign_route<'a>(&'a self, input: &'a AssignInput) -> StoreFuture<'a, AssignOutcome>;

    /// Records a lease.
    fn insert_lease<'a>(&'a self, lease: &'a LeaseGrant) -> StoreFuture<'a, ()>;

    /// Fetches a lease.
    fn get_lease<'a>(&'a self, lease_id: &'a str) -> StoreFuture<'a, Option<LeaseRecord>>;

    /// Judges a lease presented to a Cell.
    fn verify_lease<'a>(
        &'a self,
        lease_id: &'a str,
        kind: LeaseKind,
        endpoint_id: &'a str,
        cell_id: &'a str,
        route_epoch: u64,
        now_ms: u64,
    ) -> StoreFuture<'a, LeaseCheck>;

    /// Revokes one lease. Returns `true` if it was active.
    fn revoke_lease<'a>(
        &'a self,
        lease_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, bool>;

    /// Revokes every active lease of an endpoint. Returns how many.
    fn revoke_endpoint<'a>(
        &'a self,
        endpoint_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, u64>;

    /// Counts unexpired, unrevoked leases of a kind, optionally on one Cell.
    fn count_active_leases<'a>(
        &'a self,
        kind: LeaseKind,
        cell_id: Option<&'a str>,
        now_ms: u64,
    ) -> StoreFuture<'a, u64>;

    /// Lists up to `limit` unexpired, unrevoked leases, oldest first.
    fn list_active_leases(&self, now_ms: u64, limit: u32) -> StoreFuture<'_, Vec<LeaseRecord>>;

    /// Counts retained revocation records.
    fn count_revocations(&self) -> StoreFuture<'_, u64>;

    /// Revokes a host-base token by `jti` until it would have expired anyway.
    fn revoke_token<'a>(
        &'a self,
        jti: &'a str,
        reason: &'a str,
        expires_at_ms: u64,
        now_ms: u64,
    ) -> StoreFuture<'a, bool>;

    /// Whether a token `jti` is revoked.
    fn is_token_revoked<'a>(&'a self, jti: &'a str) -> StoreFuture<'a, bool>;

    /// Reads the admission selector and, optionally, one recorded attempt.
    fn inspect_admission<'a>(
        &'a self,
        attempt_id: Option<&'a str>,
    ) -> StoreFuture<'a, AdmissionInspection>;

    /// Sets one Cell's admission state. Only allowed before the first selector change.
    fn set_cell_admission<'a>(
        &'a self,
        cell_id: &'a str,
        state: relay_proto::CellAdmissionState,
        now_ms: u64,
    ) -> StoreFuture<'a, ()>;

    /// Compare-and-sets the admission selector.
    fn apply_admission<'a>(
        &'a self,
        change: &'a AdmissionChange,
        now_ms: u64,
    ) -> StoreFuture<'a, AdmissionApplied>;

    /// Admits new Cells as `migration_only`.
    fn add_migration_cells<'a>(
        &'a self,
        attempt_id: &'a str,
        expected_generation: u64,
        cell_ids: &'a [String],
        now_ms: u64,
    ) -> StoreFuture<'a, AdmissionApplied>;

    /// Runs one maintenance pass unless another Director holds the maintenance lock.
    fn maintain<'a>(&'a self, policy: &'a MaintenancePolicy) -> StoreFuture<'a, MaintenanceReport>;

    /// Creates a one-time pairing invite, storing only the hash of its code.
    fn create_pairing_invite<'a>(
        &'a self,
        input: &'a PairingInviteInput,
    ) -> StoreFuture<'a, PairingInviteRecord>;

    /// Lists pairing invites, newest first.
    fn list_pairing_invites(&self) -> StoreFuture<'_, Vec<PairingInviteRecord>>;

    /// Atomically consumes an invite and creates a paired device.
    fn redeem_pairing_invite<'a>(
        &'a self,
        input: &'a RedeemInput,
    ) -> StoreFuture<'a, PairedDeviceRecord>;

    /// Applies one refresh: scheduled rotation, grace recovery or token-only acceptance.
    fn refresh_pairing<'a>(&'a self, input: &'a RefreshInput) -> StoreFuture<'a, RefreshOutcome>;

    /// Irreversibly revokes one device. `None` when the device does not exist.
    fn revoke_paired_device<'a>(
        &'a self,
        device_id: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, Option<bool>>;

    /// Fetches one paired device.
    fn get_paired_device<'a>(
        &'a self,
        device_id: &'a str,
    ) -> StoreFuture<'a, Option<PairedDeviceRecord>>;

    /// Lists paired devices, newest first.
    fn list_paired_devices(&self) -> StoreFuture<'_, Vec<PairedDeviceRecord>>;

    /// Returns the host public key pinned for an endpoint.
    fn get_endpoint_host_pin<'a>(&'a self, endpoint_id: &'a str)
    -> StoreFuture<'a, Option<String>>;
}

/// Opens the store a deployment is configured with.
///
/// # Errors
/// Returns [`StoreError`] when the database cannot be reached or migrated.
pub async fn open_store(
    target: &DatabaseTarget,
    pool: &PoolSettings,
) -> Result<Arc<dyn RelayStore>, StoreError> {
    match target {
        DatabaseTarget::Postgres(url) => Ok(Arc::new(PostgresStore::connect(url, pool).await?)),
        DatabaseTarget::Sqlite(path) => Ok(Arc::new(SqliteStore::open(path).await?)),
    }
}
