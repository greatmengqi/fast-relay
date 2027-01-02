//! Persistent state layer for fast-relay.
//!
//! V1 ships a SQLite implementation behind the [`RelayStore`] trait. The trait is
//! object-safe and asynchronous (boxed futures) so a PostgreSQL backend can be
//! plugged in without touching `relay-core`: every SQL statement in
//! `migrations/0001_init.sql` uses portable column types and no SQLite-only
//! syntax.

pub mod models;
pub mod postgres;
pub mod sqlite;

use std::future::Future;
use std::pin::Pin;

use relay_proto::LeaseGrant;

pub use models::{CellHeartbeat, CellRecord, LeaseRecord, RouteRecord, RouteResolution};
pub use postgres::PostgresStore;
pub use sqlite::SqliteStore;

/// SQLite WAL checkpoint mode requested by store maintenance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WalCheckpointMode {
    /// Copies eligible WAL frames without blocking active readers or writers.
    Passive,
    /// Copies all WAL frames and truncates the WAL file once readers allow it.
    Truncate,
}

impl WalCheckpointMode {
    pub(crate) const fn sql(self) -> &'static str {
        match self {
            Self::Passive => "PRAGMA wal_checkpoint(PASSIVE)",
            Self::Truncate => "PRAGMA wal_checkpoint(TRUNCATE)",
        }
    }
}

/// Boxed future returned by [`RelayStore`] methods.
pub type StoreFuture<'a, T> = Pin<Box<dyn Future<Output = Result<T, StoreError>> + Send + 'a>>;

/// Errors returned by the state layer.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// Underlying database error.
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    /// Migration failure.
    #[error("migration error: {0}")]
    Migration(String),
    /// Filesystem error while preparing the database path.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid store configuration.
    #[error("configuration error: {0}")]
    Config(String),
    /// Route changed or became ineligible while issuing a lease.
    #[error("stale route")]
    StaleRoute,
    /// Stored value could not be decoded or converted losslessly.
    #[error("decode error: {0}")]
    Decode(String),
}

/// Abstract state store shared by the Director and the combined role.
pub trait RelayStore: Send + Sync + 'static {
    /// Inserts or refreshes a Cell heartbeat and synchronises its endpoint routes.
    fn upsert_cell_heartbeat<'a>(&'a self, hb: &'a CellHeartbeat) -> StoreFuture<'a, CellRecord>;

    /// Inserts or refreshes a Cell heartbeat using the Director's heartbeat freshness cutoff.
    fn upsert_cell_heartbeat_with_healthy_after<'a>(
        &'a self,
        hb: &'a CellHeartbeat,
        _healthy_after_ms: u64,
    ) -> StoreFuture<'a, CellRecord> {
        self.upsert_cell_heartbeat(hb)
    }

    /// Marks Cells whose last heartbeat is older than `cutoff_ms` as unhealthy and
    /// removes their endpoint routes. Returns the affected Cell ids.
    fn reap_unhealthy_cells<'a>(
        &'a self,
        cutoff_ms: u64,
        now_ms: u64,
    ) -> StoreFuture<'a, Vec<String>>;

    /// Lists all known Cells ordered by id.
    fn list_cells(&self) -> StoreFuture<'_, Vec<CellRecord>>;

    /// Fetches one Cell by id.
    fn get_cell<'a>(&'a self, cell_id: &'a str) -> StoreFuture<'a, Option<CellRecord>>;

    /// Sets the draining flag of a Cell without an explicit deadline.
    fn set_cell_draining<'a>(
        &'a self,
        cell_id: &'a str,
        draining: bool,
        now_ms: u64,
    ) -> StoreFuture<'a, Option<CellRecord>> {
        self.set_cell_drain_state(cell_id, draining, None, now_ms)
    }

    /// Sets the draining flag and absolute drain deadline of a Cell.
    fn set_cell_drain_state<'a>(
        &'a self,
        cell_id: &'a str,
        draining: bool,
        drain_deadline_ms: Option<u64>,
        now_ms: u64,
    ) -> StoreFuture<'a, Option<CellRecord>>;

    /// Lists all endpoint routes ordered by endpoint id.
    fn list_routes(&self) -> StoreFuture<'_, Vec<RouteRecord>>;

    /// Fetches the current route for an endpoint.
    fn get_route<'a>(&'a self, endpoint_id: &'a str) -> StoreFuture<'a, Option<RouteRecord>>;

    /// Assigns an endpoint host to the healthiest least-loaded Cell, keeping the
    /// current route when it is still eligible and bumping the epoch on move.
    fn assign_route<'a>(
        &'a self,
        endpoint_id: &'a str,
        now_ms: u64,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, Option<RouteResolution>>;

    /// Synchronises the endpoint set reported by a Cell and updates sticky routes.
    fn sync_cell_routes<'a>(
        &'a self,
        cell_id: &'a str,
        endpoints: &'a [String],
        now_ms: u64,
    ) -> StoreFuture<'a, ()>;

    /// Resolves an endpoint to a healthy, non-draining Cell, preferring the sticky
    /// primary route and failing over to another candidate when needed.
    fn resolve_route<'a>(
        &'a self,
        endpoint_id: &'a str,
        now_ms: u64,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, Option<RouteResolution>>;

    /// Persists a new lease.
    fn insert_lease<'a>(&'a self, lease: &'a LeaseGrant) -> StoreFuture<'a, ()>;

    /// Fetches a lease by id.
    fn get_lease<'a>(&'a self, lease_id: &'a str) -> StoreFuture<'a, Option<LeaseRecord>>;

    /// Revokes a single lease. Returns `true` if the lease transitioned to revoked.
    fn revoke_lease<'a>(
        &'a self,
        lease_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, bool>;

    /// Revokes every active lease for an endpoint. Returns the number of leases revoked.
    fn revoke_endpoint_leases<'a>(
        &'a self,
        endpoint_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, u64>;

    /// Counts leases that are neither revoked nor expired.
    fn count_active_leases<'a>(&'a self, now_ms: u64) -> StoreFuture<'a, u64>;

    /// Deletes expired unrevoked leases and revoked leases older than `retention_ms`.
    fn cleanup_expired_leases<'a>(&'a self, now_ms: u64, retention_ms: u64)
    -> StoreFuture<'a, u64>;

    /// Runs a WAL checkpoint in the requested mode.
    fn checkpoint_wal(&self, mode: WalCheckpointMode) -> StoreFuture<'_, ()>;

    /// Lists leases that are neither revoked nor expired, oldest first.
    fn list_active_leases<'a>(&'a self, now_ms: u64) -> StoreFuture<'a, Vec<LeaseRecord>>;

    /// Counts revocation log entries.
    fn count_revocations(&self) -> StoreFuture<'_, u64>;

    /// Verifies the backing database is reachable and accepting queries.
    fn ping(&self) -> StoreFuture<'_, ()>;
}
