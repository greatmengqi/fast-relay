//! SQLite backend for a single node.

use std::future::Future;
use std::path::Path;
use std::str::FromStr;
use std::time::Duration;

use relay_proto::{
    ActiveLease, CellAdmissionState, FencedSeat, LeaseGrant, LeaseKind, SeatState, SeatView,
};
use sqlx::pool::PoolConnection;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous};
use sqlx::{Sqlite, SqlitePool};

use crate::StoreError;
use crate::admission::{Intent, Selector};
use crate::delegate::delegate_store;
use crate::dialect::{
    Candidate, CellPulse, Dialect, PlacementCell, PlacementRow, Sql, StoredIntent,
};
use crate::engine::Engine;
use crate::models::{
    CellHeartbeat, CellRecord, LeaseRecord, MaintenancePolicy, MaintenanceReport, RouteRecord,
};
use crate::portable::impl_dialect;
use crate::seat::SeatCursor;
use crate::txn::{ConnFate, DbError, FailureClass, SavepointStep, TxBackend, TxVerb};

const STATEMENT_LIMIT: Duration = Duration::from_secs(30);
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);
/// Expired leases are kept this long so a late check still answers "expired".
pub(crate) const EXPIRED_LEASE_GRACE_MS: u64 = 60_000;

/// Transaction backend of [`SqliteStore`], for callers that run their own
/// statements under the store's retry and lost-reply rules.
pub struct SqliteBackend {
    pool: SqlitePool,
    operations: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for SqliteBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteBackend").finish_non_exhaustive()
    }
}

impl SqliteBackend {
    fn limit(&self) -> Duration {
        self.operations
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        STATEMENT_LIMIT
    }

    /// Number of store primitives issued so far. Each is a fixed number of
    /// statements, so this counts round trips up to a constant factor.
    #[must_use]
    pub fn operations(&self) -> u64 {
        self.operations.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// Awaits one caller statement under the store's reply deadline and
    /// classifies its failure.
    ///
    /// # Errors
    /// Returns the classified failure, or a lost-reply failure when no reply
    /// arrived in time.
    pub async fn guard<T>(
        &self,
        statement: impl Future<Output = Result<T, sqlx::Error>> + Send,
    ) -> Result<T, DbError> {
        timed(STATEMENT_LIMIT, statement).await
    }

    /// Classifies a driver error the way the store does.
    #[must_use]
    pub fn classify(error: &sqlx::Error) -> DbError {
        let (class, code) = match error {
            sqlx::Error::Database(database) => {
                let code = database.code().map(|code| code.into_owned());
                let primary = code
                    .as_deref()
                    .and_then(|code| code.parse::<u32>().ok())
                    .map(|code| code & 0xff);
                let class = match primary {
                    // SQLITE_BUSY and SQLITE_LOCKED: another writer holds the database.
                    Some(5 | 6) => FailureClass::Retryable,
                    // SQLITE_CONSTRAINT.
                    Some(19) => FailureClass::Conflict,
                    Some(_) | None => FailureClass::Fatal,
                };
                (class, code)
            }
            sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => {
                (FailureClass::Unavailable, None)
            }
            sqlx::Error::Io(_) | sqlx::Error::WorkerCrashed => (FailureClass::LostReply, None),
            // The driver's error type is open-ended; anything it adds later is fatal until classified.
            sqlx::Error::Configuration(_)
            | sqlx::Error::InvalidArgument(_)
            | sqlx::Error::Tls(_)
            | sqlx::Error::Protocol(_)
            | sqlx::Error::RowNotFound
            | sqlx::Error::TypeNotFound { .. }
            | sqlx::Error::ColumnIndexOutOfBounds { .. }
            | sqlx::Error::ColumnNotFound(_)
            | sqlx::Error::ColumnDecode { .. }
            | sqlx::Error::Encode(_)
            | sqlx::Error::Decode(_)
            | sqlx::Error::AnyDriverError(_)
            | sqlx::Error::Migrate(_)
            | sqlx::Error::InvalidSavePointStatement
            | sqlx::Error::BeginFailed
            | _ => (FailureClass::Fatal, None),
        };
        DbError::new(class, code.as_deref(), error.to_string())
    }
}

fn json_list(items: &[String]) -> String {
    serde_json::Value::from(items).to_string()
}

async fn plain(conn: &mut PoolConnection<Sqlite>, sql: &'static str) -> Sql<()> {
    timed(STATEMENT_LIMIT, async move {
        sqlx::query(sql).execute(&mut **conn).await.map(|_| ())
    })
    .await
}

impl TxBackend for SqliteBackend {
    type Conn = PoolConnection<Sqlite>;

    async fn acquire(&self) -> Sql<Self::Conn> {
        self.pool
            .acquire()
            .await
            .map_err(|error| Self::classify(&error))
    }

    async fn control(&self, conn: &mut Self::Conn, verb: TxVerb) -> Sql<()> {
        plain(
            conn,
            match verb {
                // IMMEDIATE takes the write lock up front, so two writers queue
                // instead of deadlocking on a lock upgrade.
                TxVerb::Begin => "BEGIN IMMEDIATE",
                TxVerb::Commit => "COMMIT",
                TxVerb::Rollback => "ROLLBACK",
            },
        )
        .await
    }

    async fn savepoint(&self, conn: &mut Self::Conn, step: SavepointStep) -> Sql<()> {
        match step {
            SavepointStep::Open => plain(conn, "SAVEPOINT step").await,
            SavepointStep::Release => plain(conn, "RELEASE SAVEPOINT step").await,
            SavepointStep::Undo => {
                plain(conn, "ROLLBACK TO SAVEPOINT step").await?;
                plain(conn, "RELEASE SAVEPOINT step").await
            }
        }
    }

    async fn reset_plans(&self, _conn: &mut Self::Conn) {}

    fn release(&self, mut conn: Self::Conn, fate: ConnFate) {
        match fate {
            ConnFate::Reuse => {}
            ConnFate::Destroy => conn.close_on_drop(),
        }
    }
}

impl_dialect! {
    dialect = SqliteBackend,
    row = sqlx::sqlite::SqliteRow,
    for_update = "",
    list = "json_each($1)",
    bind_list = json_list,
    specific = {
        fn insert_placeholder_cells(&self, c: &mut Self::Conn, cell_ids: &[String], now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                for cell_id in cell_ids {
                    sqlx::query(
                        "INSERT INTO cells (cell_id, advertise_url, internal_url, capacity, max_hosts, active_splices,
                            incarnation, incarnations_seen, ready, draining, drain_deadline_ms, admission,
                            last_heartbeat_ms, seat_incarnation, seat_seq, created_at_ms, updated_at_ms)
                         VALUES ($1, '', '', 1, 1, 0, '', 0, FALSE, FALSE, NULL, 'migration_only', 0, NULL, 0, $2, $2)",
                    )
                    .bind(cell_id)
                    .bind(db(now_ms))
                    .execute(&mut **c)
                    .await?;
                }
                Ok(())
            })
        }

        fn set_admissions(&self, c: &mut Self::Conn, states: &[(String, CellAdmissionState)], now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                for (cell_id, state) in states {
                    sqlx::query("UPDATE cells SET admission = $2, updated_at_ms = $3 WHERE cell_id = $1")
                        .bind(cell_id)
                        .bind(state.as_str())
                        .bind(db(now_ms))
                        .execute(&mut **c)
                        .await?;
                }
                Ok(())
            })
        }

        fn lock_endpoints(&self, c: &mut Self::Conn, endpoints: &[String]) -> impl Future<Output = Sql<Vec<(String, u64)>>> + Send {
            timed(self.limit(), async move {
                let list = json_list(endpoints);
                sqlx::query(
                    "INSERT INTO route_epochs (endpoint_id, epoch) SELECT value, 0 FROM json_each($1) WHERE TRUE
                     ON CONFLICT (endpoint_id) DO NOTHING",
                )
                .bind(&list)
                .execute(&mut **c)
                .await?;
                sqlx::query(
                    "SELECT endpoint_id, epoch FROM route_epochs
                     WHERE endpoint_id IN (SELECT value FROM json_each($1)) ORDER BY endpoint_id",
                )
                .bind(&list)
                .fetch_all(&mut **c)
                .await?
                .iter()
                .map(|row| Ok((row.try_get("endpoint_id")?, num(row, "epoch")?)))
                .collect()
            })
        }

        fn raise_epochs(&self, c: &mut Self::Conn, epochs: &[(String, u64)]) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                for (endpoint_id, epoch) in epochs {
                    sqlx::query("UPDATE route_epochs SET epoch = MAX(epoch, $2) WHERE endpoint_id = $1")
                        .bind(endpoint_id)
                        .bind(db(*epoch))
                        .execute(&mut **c)
                        .await?;
                }
                Ok(())
            })
        }

        fn write_seats(&self, c: &mut Self::Conn, cell_id: &str, upserts: &[SeatView], removals: &[String], now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                for seat in upserts {
                    sqlx::query(
                        "INSERT INTO seats (cell_id, endpoint_id, route_epoch, generation, state, joined_at_ms,
                            host_public_key, fenced_at_ms, updated_at_ms)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, NULL, $8)
                         ON CONFLICT (cell_id, endpoint_id) DO UPDATE SET
                            route_epoch = excluded.route_epoch, state = excluded.state,
                            joined_at_ms = excluded.joined_at_ms, host_public_key = excluded.host_public_key,
                            updated_at_ms = excluded.updated_at_ms,
                            fenced_at_ms = CASE WHEN seats.generation = excluded.generation THEN seats.fenced_at_ms ELSE NULL END,
                            generation = excluded.generation",
                    )
                    .bind(cell_id)
                    .bind(&seat.endpoint_id)
                    .bind(seat.route_epoch.map(db))
                    .bind(db(seat.generation))
                    .bind(seat.state.as_str())
                    .bind(db(seat.joined_at_unix_ms))
                    .bind(&seat.host_public_key)
                    .bind(db(now_ms))
                    .execute(&mut **c)
                    .await?;
                }
                if !removals.is_empty() {
                    sqlx::query("DELETE FROM seats WHERE cell_id = $2 AND endpoint_id IN (SELECT value FROM json_each($1))")
                        .bind(json_list(removals))
                        .bind(cell_id)
                        .execute(&mut **c)
                        .await?;
                }
                Ok(())
            })
        }

        fn fence_seats(&self, c: &mut Self::Conn, targets: &[(String, String)], now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                for (cell_id, endpoint_id) in targets {
                    sqlx::query(
                        "UPDATE seats SET fenced_at_ms = COALESCE(fenced_at_ms, $3) WHERE cell_id = $1 AND endpoint_id = $2",
                    )
                    .bind(cell_id)
                    .bind(endpoint_id)
                    .bind(db(now_ms))
                    .execute(&mut **c)
                    .await?;
                }
                Ok(())
            })
        }

        fn write_routes(&self, c: &mut Self::Conn, routes: &[(String, String, u64)], now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                for (endpoint_id, cell_id, epoch) in routes {
                    sqlx::query(
                        "INSERT INTO routes (endpoint_id, cell_id, epoch, updated_at_ms) VALUES ($1, $2, $3, $4)
                         ON CONFLICT (endpoint_id) DO UPDATE SET cell_id = excluded.cell_id, epoch = excluded.epoch,
                            updated_at_ms = excluded.updated_at_ms",
                    )
                    .bind(endpoint_id)
                    .bind(cell_id)
                    .bind(db(*epoch))
                    .bind(db(now_ms))
                    .execute(&mut **c)
                    .await?;
                }
                Ok(())
            })
        }

        fn lock_host_slots(&self, c: &mut Self::Conn, cell_id: &str) -> impl Future<Output = Sql<u32>> + Send {
            timed(self.limit(), async move {
                // The transaction already holds SQLite's single write lock.
                let row = sqlx::query("SELECT count(*) AS assigned_routes FROM routes WHERE cell_id = $1")
                    .bind(cell_id)
                    .fetch_one(&mut **c)
                    .await?;
                small(&row, "assigned_routes")
            })
        }

        fn revoked_among(&self, c: &mut Self::Conn, active: &[ActiveLease]) -> impl Future<Output = Sql<Vec<String>>> + Send {
            timed(self.limit(), async move {
                let rows: Vec<serde_json::Value> = active
                    .iter()
                    .map(|lease| serde_json::json!([lease.lease_id, lease.endpoint_id, db(lease.issued_at_unix_ms)]))
                    .collect();
                // Same rule as PostgreSQL: the lease row decides while it exists.
                sqlx::query(
                    "SELECT a.lease_id FROM (
                        SELECT json_extract(value, '$[0]') AS lease_id, json_extract(value, '$[1]') AS endpoint_id,
                               json_extract(value, '$[2]') AS issued_at_ms
                        FROM json_each($1)) a
                     LEFT JOIN leases l ON l.lease_id = a.lease_id AND l.endpoint_id = a.endpoint_id
                     WHERE l.revoked_at_ms IS NOT NULL
                        OR EXISTS (SELECT 1 FROM revocations r WHERE r.lease_id = a.lease_id)
                        OR EXISTS (SELECT 1 FROM revocations r WHERE r.lease_id IS NULL
                                   AND r.endpoint_id = a.endpoint_id AND r.revoked_at_ms >= a.issued_at_ms
                                   AND (l.lease_id IS NULL OR l.expires_at_ms <= r.revoked_at_ms))
                     ORDER BY a.lease_id",
                )
                .bind(serde_json::Value::from(rows).to_string())
                .fetch_all(&mut **c)
                .await?
                .iter()
                .map(|row| row.try_get("lease_id"))
                .collect()
            })
        }

        fn try_maintenance_lock(&self, _c: &mut Self::Conn) -> impl Future<Output = Sql<bool>> + Send {
            // The transaction already holds SQLite's single write lock.
            std::future::ready(Ok(true))
        }

        fn purge(&self, c: &mut Self::Conn, policy: &MaintenancePolicy) -> impl Future<Output = Sql<MaintenanceReport>> + Send {
            timed(self.limit(), async move {
                let now = policy.now_ms;
                let dead_before = db(now.saturating_sub(policy.dead_cell_retention_ms));
                let dead = "SELECT cell_id FROM cells WHERE last_heartbeat_ms > 0 AND last_heartbeat_ms < $1";
                sqlx::query(sqlx::AssertSqlSafe(format!("UPDATE cells SET seat_incarnation = NULL, seat_seq = 0 WHERE cell_id IN ({dead})")))
                    .bind(dead_before)
                    .execute(&mut **c)
                    .await?;
                let seats = sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM seats WHERE cell_id IN ({dead})")))
                    .bind(dead_before)
                    .execute(&mut **c)
                    .await?;
                let routes = sqlx::query(sqlx::AssertSqlSafe(format!("DELETE FROM routes WHERE cell_id IN ({dead})")))
                    .bind(dead_before)
                    .execute(&mut **c)
                    .await?;
                let retained_after = db(now.saturating_sub(policy.revocation_retention_ms));
                // Revocations first: the lease rows kept for them can then go in the same pass.
                let revocations = sqlx::query("DELETE FROM revocations WHERE revoked_at_ms < $1")
                    .bind(retained_after)
                    .execute(&mut **c)
                    .await?;
                // Same rule as PostgreSQL: a row stays while a retained revocation could be mistaken about it.
                let leases = sqlx::query(
                    "DELETE FROM leases
                     WHERE expires_at_ms < $1
                       AND CASE WHEN revoked_at_ms IS NOT NULL THEN revoked_at_ms < $2
                                ELSE NOT EXISTS (SELECT 1 FROM revocations r WHERE r.lease_id IS NULL
                                     AND r.endpoint_id = leases.endpoint_id AND r.revoked_at_ms >= leases.issued_at_ms)
                           END",
                )
                .bind(db(now.saturating_sub(EXPIRED_LEASE_GRACE_MS)))
                .bind(retained_after)
                .execute(&mut **c)
                .await?;
                let tokens = sqlx::query("DELETE FROM revoked_tokens WHERE expires_at_ms < $1")
                    .bind(db(now))
                    .execute(&mut **c)
                    .await?;
                Ok(MaintenanceReport {
                    ran: true,
                    leases: leases.rows_affected(),
                    revocations: revocations.rows_affected(),
                    revoked_tokens: tokens.rows_affected(),
                    routes: routes.rows_affected(),
                    seats: seats.rows_affected(),
                })
            })
        }
    }
}

/// SQLite-backed store for a single node.
pub struct SqliteStore {
    engine: Engine<SqliteBackend>,
}

impl std::fmt::Debug for SqliteStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SqliteStore").finish_non_exhaustive()
    }
}

impl SqliteStore {
    /// Opens (creating it if needed) the database file at `path`.
    ///
    /// # Errors
    /// Returns [`StoreError`] when the file cannot be opened or migrated.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            tokio::fs::create_dir_all(parent).await?;
        }
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .busy_timeout(BUSY_TIMEOUT);
        Self::with_options(options, 8).await
    }

    /// Opens a private in-memory database.
    ///
    /// # Errors
    /// Returns [`StoreError`] when the database cannot be created.
    pub async fn in_memory() -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")
            .map_err(|error| StoreError::Config(error.to_string()))?;
        // One connection: every connection to `:memory:` is its own database.
        Self::with_options(options, 1).await
    }

    async fn with_options(
        options: SqliteConnectOptions,
        connections: u32,
    ) -> Result<Self, StoreError> {
        let pool = SqlitePoolOptions::new()
            .max_connections(connections)
            .idle_timeout(None)
            .max_lifetime(None)
            .connect_with(options)
            .await
            .map_err(|error| SqliteBackend::classify(&error))?;
        migrate(&pool).await?;
        Ok(Self {
            engine: Engine::new(SqliteBackend {
                pool,
                operations: std::sync::atomic::AtomicU64::new(0),
            }),
        })
    }

    /// Transaction backend of this store.
    #[must_use]
    pub const fn backend(&self) -> &SqliteBackend {
        self.engine.dialect()
    }

    /// Closes every pooled connection.
    pub async fn close(&self) {
        self.engine.dialect().pool.close().await;
    }
}

/// Applies the embedded migrations. A database written by an incompatible
/// earlier release fails the checksum of its first migration and is refused.
async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
    sqlx::migrate!("./migrations/sqlite")
        .run(pool)
        .await
        .map_err(|error| {
            StoreError::Migration(format!(
                "{error}; an incompatible database must be removed or replaced"
            ))
        })
}

delegate_store!(SqliteStore);
