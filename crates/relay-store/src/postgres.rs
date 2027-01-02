//! PostgreSQL backend shared by every Director.
//!
//! Every primitive that takes a list is one statement over `unnest`, so the
//! number of round trips a heartbeat or a placement costs does not depend on
//! how many endpoints it touches. Row locks are always taken in primary-key
//! order behind the per-endpoint mutex (`route_epochs`), and maintenance skips
//! rows another transaction holds instead of waiting for them.

use std::future::Future;
use std::str::FromStr;
use std::time::Duration;

use relay_proto::{
    ActiveLease, CellAdmissionState, FencedSeat, LeaseGrant, LeaseKind, SeatState, SeatView,
};
use sqlx::pool::PoolConnection;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Connection as _, PgPool, Postgres};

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
use crate::sqlite::EXPIRED_LEASE_GRACE_MS;
use crate::txn::{ConnFate, DbError, FailureClass, SavepointStep, TxBackend, TxVerb};
use crate::url::redact_database_url;
use crate::{PoolSettings, StoreError};

/// Advisory lock key that lets one Director at a time run maintenance.
const MAINTENANCE_LOCK_KEY: i64 = 0x6661_7374_7265_6c02;
/// Class of the two-key advisory locks that serialize placements onto one Cell.
const HOST_SLOTS_LOCK_CLASS: i32 = 0x6672_0001;
/// How much longer than the server-side statement timeout the client waits for a reply.
const READ_TIMEOUT_MARGIN: Duration = Duration::from_secs(2);

/// Transaction backend of [`PostgresStore`], for callers that run their own
/// statements under the store's retry and lost-reply rules.
pub struct PgBackend {
    pool: PgPool,
    read_limit: Duration,
    operations: std::sync::atomic::AtomicU64,
}

impl std::fmt::Debug for PgBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgBackend").finish_non_exhaustive()
    }
}

impl PgBackend {
    fn limit(&self) -> Duration {
        self.operations
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.read_limit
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
        timed(self.read_limit, statement).await
    }

    /// Client-side deadline for one reply.
    #[must_use]
    pub const fn read_limit(&self) -> Duration {
        self.read_limit
    }

    /// Classifies a driver error the way the store does.
    #[must_use]
    pub fn classify(error: &sqlx::Error) -> DbError {
        let (class, code) = match error {
            sqlx::Error::Database(database) => {
                let code = database.code().map(|code| code.into_owned());
                let class = match code.as_deref() {
                    // Deadlock, serialization failure, lock timeout.
                    Some("40P01" | "40001" | "55P03") => FailureClass::Retryable,
                    // A statement prepared before a schema change.
                    Some("0A000") if database.message().contains("cached plan") => {
                        FailureClass::StalePlan
                    }
                    Some("23505") => FailureClass::Conflict,
                    // The server ended the session, or the connection broke.
                    Some("57P01" | "57P02" | "57P03" | "25P03") => FailureClass::LostReply,
                    Some(code) if code.starts_with("08") => FailureClass::LostReply,
                    Some(_) | None => FailureClass::Fatal,
                };
                (class, code)
            }
            sqlx::Error::PoolTimedOut | sqlx::Error::PoolClosed => {
                (FailureClass::Unavailable, None)
            }
            sqlx::Error::Io(_)
            | sqlx::Error::Tls(_)
            | sqlx::Error::Protocol(_)
            | sqlx::Error::WorkerCrashed => (FailureClass::LostReply, None),
            // The driver's error type is open-ended; anything it adds later is fatal until classified.
            sqlx::Error::Configuration(_)
            | sqlx::Error::InvalidArgument(_)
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

fn text_list(items: &[String]) -> Vec<String> {
    items.to_vec()
}

async fn plain(conn: &mut PoolConnection<Postgres>, limit: Duration, sql: &'static str) -> Sql<()> {
    timed(limit, async move {
        sqlx::query(sql).execute(&mut **conn).await.map(|_| ())
    })
    .await
}

impl TxBackend for PgBackend {
    type Conn = PoolConnection<Postgres>;

    async fn acquire(&self) -> Sql<Self::Conn> {
        self.pool
            .acquire()
            .await
            .map_err(|error| Self::classify(&error))
    }

    async fn control(&self, conn: &mut Self::Conn, verb: TxVerb) -> Sql<()> {
        let sql = match verb {
            TxVerb::Begin => "BEGIN",
            TxVerb::Commit => "COMMIT",
            TxVerb::Rollback => "ROLLBACK",
        };
        plain(conn, self.read_limit, sql).await
    }

    async fn savepoint(&self, conn: &mut Self::Conn, step: SavepointStep) -> Sql<()> {
        match step {
            SavepointStep::Open => plain(conn, self.read_limit, "SAVEPOINT step").await,
            SavepointStep::Release => plain(conn, self.read_limit, "RELEASE SAVEPOINT step").await,
            SavepointStep::Undo => {
                plain(conn, self.read_limit, "ROLLBACK TO SAVEPOINT step").await?;
                plain(conn, self.read_limit, "RELEASE SAVEPOINT step").await
            }
        }
    }

    async fn reset_plans(&self, conn: &mut Self::Conn) {
        if let Err(error) = conn.clear_cached_statements().await {
            tracing::warn!(error = %error, "failed to clear cached statement plans");
        }
    }

    fn release(&self, mut conn: Self::Conn, fate: ConnFate) {
        match fate {
            ConnFate::Reuse => {}
            // A statement may still be running on it; the server rolls back when the socket closes.
            ConnFate::Destroy => conn.close_on_drop(),
        }
    }
}

impl_dialect! {
    dialect = PgBackend,
    row = sqlx::postgres::PgRow,
    for_update = " FOR UPDATE",
    list = "unnest($1::text[]) AS t(value)",
    bind_list = text_list,
    specific = {
        fn insert_placeholder_cells(&self, c: &mut Self::Conn, cell_ids: &[String], now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                sqlx::query(
                    "INSERT INTO cells (cell_id, advertise_url, internal_url, capacity, max_hosts, active_splices,
                        incarnation, incarnations_seen, ready, draining, drain_deadline_ms, admission,
                        last_heartbeat_ms, seat_incarnation, seat_seq, created_at_ms, updated_at_ms)
                     SELECT t.cell_id, '', '', 1, 1, 0, '', 0, FALSE, FALSE, NULL, 'migration_only', 0, NULL, 0, $2, $2
                     FROM unnest($1::text[]) AS t(cell_id) ORDER BY t.cell_id",
                )
                .bind(cell_ids)
                .bind(db(now_ms))
                .execute(&mut **c)
                .await
                .map(|_| ())
            })
        }

        fn set_admissions(&self, c: &mut Self::Conn, states: &[(String, CellAdmissionState)], now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                let (cells, admissions): (Vec<&str>, Vec<&str>) =
                    states.iter().map(|(cell, state)| (cell.as_str(), state.as_str())).unzip();
                sqlx::query(
                    "UPDATE cells c SET admission = t.admission, updated_at_ms = $3
                     FROM unnest($1::text[], $2::text[]) AS t(cell_id, admission)
                     WHERE c.cell_id = t.cell_id",
                )
                .bind(cells)
                .bind(admissions)
                .bind(db(now_ms))
                .execute(&mut **c)
                .await
                .map(|_| ())
            })
        }

        fn lock_endpoints(&self, c: &mut Self::Conn, endpoints: &[String]) -> impl Future<Output = Sql<Vec<(String, u64)>>> + Send {
            timed(self.limit(), async move {
                sqlx::query(
                    "INSERT INTO route_epochs (endpoint_id, epoch)
                     SELECT t.endpoint_id, 0 FROM unnest($1::text[]) AS t(endpoint_id) ORDER BY t.endpoint_id
                     ON CONFLICT (endpoint_id) DO NOTHING",
                )
                .bind(endpoints)
                .execute(&mut **c)
                .await?;
                sqlx::query(
                    "SELECT endpoint_id, epoch FROM route_epochs WHERE endpoint_id = ANY($1)
                     ORDER BY endpoint_id FOR UPDATE",
                )
                .bind(endpoints)
                .fetch_all(&mut **c)
                .await?
                .iter()
                .map(|row| Ok((row.try_get("endpoint_id")?, num(row, "epoch")?)))
                .collect()
            })
        }

        fn raise_epochs(&self, c: &mut Self::Conn, epochs: &[(String, u64)]) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                let (endpoints, values): (Vec<&str>, Vec<i64>) =
                    epochs.iter().map(|(endpoint, epoch)| (endpoint.as_str(), db(*epoch))).unzip();
                sqlx::query(
                    "UPDATE route_epochs e SET epoch = GREATEST(e.epoch, t.epoch)
                     FROM unnest($1::text[], $2::bigint[]) AS t(endpoint_id, epoch)
                     WHERE e.endpoint_id = t.endpoint_id",
                )
                .bind(endpoints)
                .bind(values)
                .execute(&mut **c)
                .await
                .map(|_| ())
            })
        }

        fn write_seats(&self, c: &mut Self::Conn, cell_id: &str, upserts: &[SeatView], removals: &[String], now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                if !upserts.is_empty() {
                    sqlx::query(
                        "INSERT INTO seats (cell_id, endpoint_id, route_epoch, generation, state, joined_at_ms,
                            host_public_key, fenced_at_ms, updated_at_ms)
                         SELECT $1, t.endpoint_id, t.route_epoch, t.generation, t.state, t.joined_at_ms,
                                t.host_public_key, NULL, $8
                         FROM unnest($2::text[], $3::bigint[], $4::bigint[], $5::text[], $6::bigint[], $7::text[])
                              AS t(endpoint_id, route_epoch, generation, state, joined_at_ms, host_public_key)
                         ORDER BY t.endpoint_id
                         ON CONFLICT (cell_id, endpoint_id) DO UPDATE SET
                            route_epoch = excluded.route_epoch, state = excluded.state,
                            joined_at_ms = excluded.joined_at_ms, host_public_key = excluded.host_public_key,
                            updated_at_ms = excluded.updated_at_ms,
                            fenced_at_ms = CASE WHEN seats.generation = excluded.generation THEN seats.fenced_at_ms ELSE NULL END,
                            generation = excluded.generation",
                    )
                    .bind(cell_id)
                    .bind(upserts.iter().map(|seat| seat.endpoint_id.as_str()).collect::<Vec<_>>())
                    .bind(upserts.iter().map(|seat| seat.route_epoch.map(db)).collect::<Vec<_>>())
                    .bind(upserts.iter().map(|seat| db(seat.generation)).collect::<Vec<_>>())
                    .bind(upserts.iter().map(|seat| seat.state.as_str()).collect::<Vec<_>>())
                    .bind(upserts.iter().map(|seat| db(seat.joined_at_unix_ms)).collect::<Vec<_>>())
                    .bind(upserts.iter().map(|seat| seat.host_public_key.as_str()).collect::<Vec<_>>())
                    .bind(db(now_ms))
                    .execute(&mut **c)
                    .await?;
                }
                if !removals.is_empty() {
                    sqlx::query("DELETE FROM seats WHERE cell_id = $1 AND endpoint_id = ANY($2)")
                        .bind(cell_id)
                        .bind(removals)
                        .execute(&mut **c)
                        .await?;
                }
                Ok(())
            })
        }

        fn fence_seats(&self, c: &mut Self::Conn, targets: &[(String, String)], now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                let (cells, endpoints): (Vec<&str>, Vec<&str>) =
                    targets.iter().map(|(cell, endpoint)| (cell.as_str(), endpoint.as_str())).unzip();
                sqlx::query(
                    "UPDATE seats s SET fenced_at_ms = COALESCE(s.fenced_at_ms, $3)
                     FROM unnest($1::text[], $2::text[]) AS t(cell_id, endpoint_id)
                     WHERE s.cell_id = t.cell_id AND s.endpoint_id = t.endpoint_id",
                )
                .bind(cells)
                .bind(endpoints)
                .bind(db(now_ms))
                .execute(&mut **c)
                .await
                .map(|_| ())
            })
        }

        fn write_routes(&self, c: &mut Self::Conn, routes: &[(String, String, u64)], now_ms: u64) -> impl Future<Output = Sql<()>> + Send {
            timed(self.limit(), async move {
                sqlx::query(
                    "INSERT INTO routes (endpoint_id, cell_id, epoch, updated_at_ms)
                     SELECT t.endpoint_id, t.cell_id, t.epoch, $4
                     FROM unnest($1::text[], $2::text[], $3::bigint[]) AS t(endpoint_id, cell_id, epoch)
                     ORDER BY t.endpoint_id
                     ON CONFLICT (endpoint_id) DO UPDATE SET cell_id = excluded.cell_id, epoch = excluded.epoch,
                        updated_at_ms = excluded.updated_at_ms",
                )
                .bind(routes.iter().map(|(endpoint, _, _)| endpoint.as_str()).collect::<Vec<_>>())
                .bind(routes.iter().map(|(_, cell, _)| cell.as_str()).collect::<Vec<_>>())
                .bind(routes.iter().map(|(_, _, epoch)| db(*epoch)).collect::<Vec<_>>())
                .bind(db(now_ms))
                .execute(&mut **c)
                .await
                .map(|_| ())
            })
        }

        fn lock_host_slots(&self, c: &mut Self::Conn, cell_id: &str) -> impl Future<Output = Sql<u32>> + Send {
            timed(self.limit(), async move {
                // An advisory lock, not the Cell's row: heartbeats hold that row and then
                // wait for endpoint mutexes, which a placement already holds.
                sqlx::query("SELECT pg_advisory_xact_lock($1, hashtext($2))")
                    .bind(HOST_SLOTS_LOCK_CLASS)
                    .bind(cell_id)
                    .execute(&mut **c)
                    .await?;
                // A statement of its own, so it sees what the previous holder committed.
                let row = sqlx::query("SELECT count(*) AS assigned_routes FROM routes WHERE cell_id = $1")
                    .bind(cell_id)
                    .fetch_one(&mut **c)
                    .await?;
                small(&row, "assigned_routes")
            })
        }

        fn revoked_among(&self, c: &mut Self::Conn, active: &[ActiveLease]) -> impl Future<Output = Sql<Vec<String>>> + Send {
            timed(self.limit(), async move {
                // While a lease row exists it says whether the lease was revoked. Issue and
                // revocation times come from different clocks and only decide for a row that
                // is gone, or that had already expired when its endpoint was revoked.
                sqlx::query(
                    "SELECT a.lease_id
                     FROM unnest($1::text[], $2::text[], $3::bigint[]) AS a(lease_id, endpoint_id, issued_at_ms)
                     LEFT JOIN leases l ON l.lease_id = a.lease_id AND l.endpoint_id = a.endpoint_id
                     WHERE l.revoked_at_ms IS NOT NULL
                        OR EXISTS (SELECT 1 FROM revocations r WHERE r.lease_id = a.lease_id)
                        OR EXISTS (SELECT 1 FROM revocations r WHERE r.lease_id IS NULL
                                   AND r.endpoint_id = a.endpoint_id AND r.revoked_at_ms >= a.issued_at_ms
                                   AND (l.lease_id IS NULL OR l.expires_at_ms <= r.revoked_at_ms))
                     ORDER BY a.lease_id",
                )
                .bind(active.iter().map(|lease| lease.lease_id.as_str()).collect::<Vec<_>>())
                .bind(active.iter().map(|lease| lease.endpoint_id.as_str()).collect::<Vec<_>>())
                .bind(active.iter().map(|lease| db(lease.issued_at_unix_ms)).collect::<Vec<_>>())
                .fetch_all(&mut **c)
                .await?
                .iter()
                .map(|row| row.try_get("lease_id"))
                .collect()
            })
        }

        fn try_maintenance_lock(&self, c: &mut Self::Conn) -> impl Future<Output = Sql<bool>> + Send {
            timed(self.limit(), async move {
                sqlx::query("SELECT pg_try_advisory_xact_lock($1) AS locked")
                    .bind(MAINTENANCE_LOCK_KEY)
                    .fetch_one(&mut **c)
                    .await?
                    .try_get("locked")
            })
        }

        fn purge(&self, c: &mut Self::Conn, policy: &MaintenancePolicy) -> impl Future<Output = Sql<MaintenanceReport>> + Send {
            timed(self.limit(), async move {
                let now = policy.now_ms;
                let dead_before = db(now.saturating_sub(policy.dead_cell_retention_ms));
                // Forgetting a dead Cell's cursor makes it send a snapshot if it returns.
                // Only Cells whose row is free are handled; a busy one is reaped next pass.
                let dead: Vec<String> = sqlx::query(
                    "UPDATE cells SET seat_incarnation = NULL, seat_seq = 0
                     WHERE cell_id IN (
                        SELECT cell_id FROM cells
                        WHERE last_heartbeat_ms > 0 AND last_heartbeat_ms < $1
                        ORDER BY cell_id FOR UPDATE SKIP LOCKED)
                     RETURNING cell_id",
                )
                .bind(dead_before)
                .fetch_all(&mut **c)
                .await?
                .iter()
                .map(|row| row.try_get("cell_id"))
                .collect::<Result<_, _>>()?;
                // Endpoint mutexes first, in primary-key order, skipping busy ones: the
                // same order heartbeats and placements use, so maintenance never deadlocks them.
                let seats = sqlx::query(
                    "WITH doomed AS (
                        SELECT e.endpoint_id FROM route_epochs e
                        WHERE EXISTS (SELECT 1 FROM seats s WHERE s.endpoint_id = e.endpoint_id AND s.cell_id = ANY($1))
                        ORDER BY e.endpoint_id FOR UPDATE OF e SKIP LOCKED)
                     DELETE FROM seats s USING doomed d
                     WHERE s.endpoint_id = d.endpoint_id AND s.cell_id = ANY($1)",
                )
                .bind(&dead)
                .execute(&mut **c)
                .await?;
                let routes = sqlx::query(
                    "WITH doomed AS (
                        SELECT e.endpoint_id FROM route_epochs e
                        JOIN routes r ON r.endpoint_id = e.endpoint_id
                        WHERE r.cell_id = ANY($1)
                        ORDER BY e.endpoint_id FOR UPDATE OF e SKIP LOCKED)
                     DELETE FROM routes r USING doomed d
                     WHERE r.endpoint_id = d.endpoint_id AND r.cell_id = ANY($1)",
                )
                .bind(&dead)
                .execute(&mut **c)
                .await?;
                let retained_after = db(now.saturating_sub(policy.revocation_retention_ms));
                // Revocations first: the lease rows kept for them can then go in the same pass.
                let revocations = sqlx::query("DELETE FROM revocations WHERE revoked_at_ms < $1")
                    .bind(retained_after)
                    .execute(&mut **c)
                    .await?;
                // Reconciliation reads a lease row before it trusts timestamps, so a row
                // outlives its lease for as long as a retained revocation could be mistaken
                // about it: a revoked row with its revocation, an unrevoked one while an
                // endpoint revocation is stamped at or after its issue time.
                let leases = sqlx::query(
                    "DELETE FROM leases WHERE lease_id IN (
                        SELECT l.lease_id FROM leases l
                        WHERE l.expires_at_ms < $1
                          AND CASE WHEN l.revoked_at_ms IS NOT NULL THEN l.revoked_at_ms < $2
                                   ELSE NOT EXISTS (SELECT 1 FROM revocations r WHERE r.lease_id IS NULL
                                        AND r.endpoint_id = l.endpoint_id AND r.revoked_at_ms >= l.issued_at_ms)
                              END
                        ORDER BY l.lease_id FOR UPDATE OF l SKIP LOCKED)",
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

/// PostgreSQL-backed store shared by every Director.
pub struct PostgresStore {
    engine: Engine<PgBackend>,
}

impl std::fmt::Debug for PostgresStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PostgresStore").finish_non_exhaustive()
    }
}

fn millis(duration: Duration) -> String {
    duration.as_millis().max(1).to_string()
}

impl PostgresStore {
    /// Connects, applies the pool settings and migrates the schema.
    ///
    /// # Errors
    /// Returns [`StoreError`] when the settings are out of range or the
    /// database cannot be reached or migrated. Messages never contain the
    /// password of `url`.
    pub async fn connect(url: &str, settings: &PoolSettings) -> Result<Self, StoreError> {
        settings.validate()?;
        let redacted = redact_database_url(url);
        let mut session = vec![
            ("statement_timeout", millis(settings.statement_timeout)),
            ("lock_timeout", millis(settings.lock_timeout)),
        ];
        if let Some(idle) = settings.idle_session_timeout {
            session.push(("idle_session_timeout", millis(idle)));
        }
        let unbounded = PgConnectOptions::from_str(url)
            .map_err(|error| {
                StoreError::Config(format!(
                    "invalid database url {redacted:?}: {}",
                    scrub(&error, url)
                ))
            })?
            .application_name("fast-relay");
        let cannot_connect = |error: sqlx::Error| {
            StoreError::Config(format!(
                "cannot connect to {redacted:?}: {}",
                scrub(&error, url)
            ))
        };
        let pool = PgPoolOptions::new()
            .max_connections(settings.max_connections.get())
            .acquire_timeout(settings.acquire_timeout)
            .connect_with(unbounded.clone().options(session))
            .await
            .map_err(cannot_connect)?;
        // A schema change is not a request. It runs on a connection of its own
        // without the statement and lock timeouts, since the limits that bound a
        // request would abort a migration on a slow or busy database.
        let migration = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(settings.acquire_timeout)
            .connect_with(unbounded)
            .await
            .map_err(cannot_connect)?;
        let migrated = migrate(&migration).await;
        migration.close().await;
        migrated?;
        let read_limit = settings
            .statement_timeout
            .saturating_add(READ_TIMEOUT_MARGIN);
        Ok(Self {
            engine: Engine::new(PgBackend {
                pool,
                read_limit,
                operations: std::sync::atomic::AtomicU64::new(0),
            }),
        })
    }

    /// Transaction backend of this store.
    #[must_use]
    pub const fn backend(&self) -> &PgBackend {
        self.engine.dialect()
    }

    /// Closes every pooled connection.
    pub async fn close(&self) {
        self.engine.dialect().pool.close().await;
    }
}

/// Driver errors for a bad URL can echo it; never let the password through.
fn scrub(error: &sqlx::Error, url: &str) -> String {
    error.to_string().replace(url, &redact_database_url(url))
}

/// Applies the embedded migrations. The migrator holds a PostgreSQL advisory
/// lock while it runs, so Directors starting together migrate one after another.
async fn migrate(pool: &PgPool) -> Result<(), StoreError> {
    sqlx::migrate!("./migrations/postgres")
        .run(pool)
        .await
        .map_err(|error| StoreError::Migration(error.to_string()))
}

delegate_store!(PostgresStore);
