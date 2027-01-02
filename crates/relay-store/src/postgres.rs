//! PostgreSQL implementation of [`RelayStore`] built on `sqlx`.
//!
//! Multiple Directors share one PostgreSQL database. Startup migrations are
//! serialized through a session-level `pg_advisory_lock`, write paths follow a
//! deterministic lock order (cell row -> endpoint advisory lock -> route row),
//! and periodic reaper work uses `pg_try_advisory_xact_lock` so only one
//! Director scans and mutates stale state per cycle.

use std::collections::{BTreeMap, BTreeSet};
use std::str::FromStr;
use std::time::Duration;

use relay_proto::LeaseGrant;
use sqlx::postgres::{PgConnectOptions, PgConnection, PgPool, PgPoolOptions, PgRow};
use sqlx::{Postgres, Row, Transaction};

use crate::models::{CellHeartbeat, CellRecord, LeaseRecord, RouteRecord, RouteResolution};
use crate::{RelayStore, StoreError, StoreFuture, WalCheckpointMode};

const MIGRATION_ADVISORY_LOCK_KEY: i64 = 0x66_72_5f_6d_69_67_72_61;
const CELL_REAPER_ADVISORY_LOCK_KEY: i64 = 0x66_72_5f_72_65_61_70_31;
const LEASE_CLEANUP_ADVISORY_LOCK_KEY: i64 = 0x66_72_5f_72_65_61_70_32;
const ROUTE_ADVISORY_LOCK_SEED: i32 = 0x72_6f_75_74;
const DEFAULT_MAX_CONNECTIONS: u32 = 32;
const MIN_MAX_CONNECTIONS: u32 = 4;
const MAX_MAX_CONNECTIONS: u32 = 256;
const DEFAULT_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10);

/// PostgreSQL-backed [`RelayStore`] for multi-Director HA deployments.
#[derive(Debug, Clone)]
pub struct PostgresStore {
    pool: PgPool,
}

impl PostgresStore {
    /// Connects to PostgreSQL and applies embedded migrations under
    /// `pg_advisory_lock` so concurrent Directors never race on DDL.
    ///
    /// # Errors
    /// Returns [`StoreError`] when the URL is invalid, the connection fails, or
    /// migrations fail.
    pub async fn open(database_url: &str) -> Result<Self, StoreError> {
        Self::open_configured(
            database_url,
            DEFAULT_MAX_CONNECTIONS,
            DEFAULT_ACQUIRE_TIMEOUT,
        )
        .await
    }

    /// Connects with explicit pool limits and applies migrations.
    ///
    /// # Errors
    /// Returns [`StoreError`] when the URL or pool configuration is invalid,
    /// the connection fails, or migrations fail.
    pub async fn open_configured(
        database_url: &str,
        max_connections: u32,
        acquire_timeout: Duration,
    ) -> Result<Self, StoreError> {
        let options = PgConnectOptions::from_str(database_url)
            .map_err(|err| StoreError::Config(format!("invalid postgres url: {err}")))?;
        Self::open_with_options(options, max_connections, acquire_timeout).await
    }

    /// Connects using explicit [`PgConnectOptions`], pool limits and migrations.
    ///
    /// # Errors
    /// Returns [`StoreError`] when pool limits are invalid, connecting fails,
    /// or migrations fail.
    pub async fn open_with_options(
        options: PgConnectOptions,
        max_connections: u32,
        acquire_timeout: Duration,
    ) -> Result<Self, StoreError> {
        if !(MIN_MAX_CONNECTIONS..=MAX_MAX_CONNECTIONS).contains(&max_connections) {
            return Err(StoreError::Config(format!(
                "database_max_connections must be between {MIN_MAX_CONNECTIONS} and \
                 {MAX_MAX_CONNECTIONS}, got {max_connections}"
            )));
        }
        let pool = PgPoolOptions::new()
            .max_connections(max_connections)
            .acquire_timeout(acquire_timeout)
            .connect_with(options)
            .await?;
        Self::migrate_locked(&pool).await?;
        Ok(Self { pool })
    }

    async fn migrate_locked(pool: &PgPool) -> Result<(), StoreError> {
        let mut conn = pool.acquire().await?;
        sqlx::query("SELECT pg_advisory_lock($1)")
            .bind(MIGRATION_ADVISORY_LOCK_KEY)
            .execute(&mut *conn)
            .await?;
        let migration_result = sqlx::migrate!("./migrations_postgres")
            .run(&mut *conn)
            .await;
        let unlock_result = sqlx::query("SELECT pg_advisory_unlock($1) AS unlocked")
            .bind(MIGRATION_ADVISORY_LOCK_KEY)
            .fetch_one(&mut *conn)
            .await;
        match unlock_result {
            Ok(row) => {
                let unlocked: bool = row.try_get("unlocked")?;
                if !unlocked {
                    tracing::warn!("postgres migration advisory lock was not held");
                }
            }
            Err(err) => tracing::warn!(error = %err, "failed to release migration advisory lock"),
        }
        drop(conn);
        migration_result.map_err(|err| StoreError::Migration(err.to_string()))
    }

    /// Returns a reference to the underlying pool.
    #[must_use]
    pub fn pool(&self) -> &PgPool {
        &self.pool
    }
}

fn to_i64(value: u64, field: &str) -> Result<i64, StoreError> {
    i64::try_from(value)
        .map_err(|_| StoreError::Decode(format!("{field} value {value} cannot be stored as i64")))
}

fn to_u64(value: i64, field: &str) -> Result<u64, StoreError> {
    u64::try_from(value)
        .map_err(|_| StoreError::Decode(format!("{field} value {value} is negative")))
}

fn opt_to_u64(value: Option<i64>, field: &str) -> Result<Option<u64>, StoreError> {
    value.map(|inner| to_u64(inner, field)).transpose()
}

fn as_u32(value: i64, field: &str) -> Result<u32, StoreError> {
    u32::try_from(value)
        .map_err(|_| StoreError::Decode(format!("{field} value {value} does not fit in u32")))
}

fn encode_active_lease_ids(ids: &[String]) -> Result<String, StoreError> {
    serde_json::to_string(ids).map_err(|err| StoreError::Decode(err.to_string()))
}

fn decode_active_lease_ids(raw: &str) -> Result<Vec<String>, StoreError> {
    serde_json::from_str(raw).map_err(|err| StoreError::Decode(err.to_string()))
}

fn row_to_cell(row: &PgRow, endpoints: Vec<String>) -> Result<CellRecord, StoreError> {
    let active_lease_ids_raw: String = row.try_get("active_lease_ids")?;
    Ok(CellRecord {
        cell_id: row.try_get("cell_id")?,
        advertise_url: row.try_get("advertise_url")?,
        internal_url: row.try_get("internal_url")?,
        capacity: as_u32(row.try_get("capacity")?, "cells.capacity")?,
        active_splices: as_u32(row.try_get("active_splices")?, "cells.active_splices")?,
        epoch: to_u64(row.try_get("epoch")?, "cells.epoch")?,
        draining: row.try_get("draining")?,
        healthy: row.try_get("healthy")?,
        last_heartbeat_unix_ms: to_u64(row.try_get("last_heartbeat_ms")?, "last_heartbeat_ms")?,
        endpoints,
        cell_incarnation: row.try_get("cell_incarnation")?,
        ready: row.try_get("ready")?,
        drain_deadline_ms: opt_to_u64(row.try_get("drain_deadline_ms")?, "drain_deadline_ms")?,
        active_lease_ids: decode_active_lease_ids(&active_lease_ids_raw)?,
    })
}

fn row_to_route(row: &PgRow) -> Result<RouteRecord, StoreError> {
    Ok(RouteRecord {
        endpoint_id: row.try_get("endpoint_id")?,
        cell_id: row.try_get("cell_id")?,
        epoch: to_u64(row.try_get("epoch")?, "routes.epoch")?,
        updated_at_unix_ms: to_u64(row.try_get("updated_at_ms")?, "routes.updated_at_ms")?,
    })
}

fn row_to_lease(row: &PgRow) -> Result<LeaseRecord, StoreError> {
    Ok(LeaseRecord {
        lease_id: row.try_get("lease_id")?,
        endpoint_id: row.try_get("endpoint_id")?,
        cell_id: row.try_get("cell_id")?,
        subject: row.try_get("subject")?,
        epoch: to_u64(row.try_get("epoch")?, "leases.epoch")?,
        issued_at_unix_ms: to_u64(row.try_get("issued_at_ms")?, "leases.issued_at_ms")?,
        expires_at_unix_ms: to_u64(row.try_get("expires_at_ms")?, "leases.expires_at_ms")?,
        revoked_at_unix_ms: opt_to_u64(row.try_get("revoked_at_ms")?, "revoked_at_ms")?,
    })
}

fn row_to_joined_route_cell(row: &PgRow) -> Result<RouteResolution, StoreError> {
    let endpoints: Vec<String> = row.try_get("endpoints")?;
    let active_lease_ids_raw: String = row.try_get("active_lease_ids")?;
    Ok(RouteResolution {
        route: RouteRecord {
            endpoint_id: row.try_get("route_endpoint_id")?,
            cell_id: row.try_get("route_cell_id")?,
            epoch: to_u64(row.try_get("route_epoch")?, "routes.epoch")?,
            updated_at_unix_ms: to_u64(
                row.try_get("route_updated_at_ms")?,
                "routes.updated_at_ms",
            )?,
        },
        cell: CellRecord {
            cell_id: row.try_get("cell_id")?,
            advertise_url: row.try_get("advertise_url")?,
            internal_url: row.try_get("internal_url")?,
            capacity: as_u32(row.try_get("capacity")?, "cells.capacity")?,
            active_splices: as_u32(row.try_get("active_splices")?, "cells.active_splices")?,
            epoch: to_u64(row.try_get("cell_epoch")?, "cells.epoch")?,
            draining: row.try_get("draining")?,
            healthy: row.try_get("healthy")?,
            last_heartbeat_unix_ms: to_u64(row.try_get("last_heartbeat_ms")?, "last_heartbeat_ms")?,
            endpoints,
            cell_incarnation: row.try_get("cell_incarnation")?,
            ready: row.try_get("ready")?,
            drain_deadline_ms: opt_to_u64(row.try_get("drain_deadline_ms")?, "drain_deadline_ms")?,
            active_lease_ids: decode_active_lease_ids(&active_lease_ids_raw)?,
        },
    })
}

async fn fetch_endpoints(
    conn: &mut PgConnection,
    cell_id: &str,
) -> Result<Vec<String>, StoreError> {
    let rows = sqlx::query(
        "SELECT endpoint_id FROM cell_endpoints WHERE cell_id = $1 ORDER BY endpoint_id",
    )
    .bind(cell_id)
    .fetch_all(&mut *conn)
    .await?;
    let mut endpoints = Vec::with_capacity(rows.len());
    for row in rows {
        endpoints.push(row.try_get::<String, _>("endpoint_id")?);
    }
    Ok(endpoints)
}

async fn fetch_cell(
    conn: &mut PgConnection,
    cell_id: &str,
) -> Result<Option<CellRecord>, StoreError> {
    let row = sqlx::query("SELECT * FROM cells WHERE cell_id = $1")
        .bind(cell_id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let endpoints = fetch_endpoints(&mut *conn, cell_id).await?;
    Ok(Some(row_to_cell(&row, endpoints)?))
}

async fn lock_route_keys(
    tx: &mut Transaction<'_, Postgres>,
    endpoints: &[String],
) -> Result<BTreeMap<String, (String, i64)>, StoreError> {
    let mut routes = BTreeMap::new();
    if endpoints.is_empty() {
        return Ok(routes);
    }
    for endpoint in endpoints {
        sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), $2)")
            .bind(endpoint)
            .bind(ROUTE_ADVISORY_LOCK_SEED)
            .execute(&mut **tx)
            .await?;
    }
    let rows = sqlx::query(
        "SELECT endpoint_id, cell_id, epoch FROM routes
         WHERE endpoint_id = ANY($1) ORDER BY endpoint_id FOR UPDATE",
    )
    .bind(endpoints)
    .fetch_all(&mut **tx)
    .await?;
    for row in rows {
        let endpoint_id: String = row.try_get("endpoint_id")?;
        let cell_id: String = row.try_get("cell_id")?;
        let epoch: i64 = row.try_get("epoch")?;
        routes.insert(endpoint_id, (cell_id, epoch));
    }
    Ok(routes)
}

async fn next_route_epoch(
    tx: &mut Transaction<'_, Postgres>,
    endpoint_id: &str,
    current_epoch: Option<i64>,
) -> Result<i64, StoreError> {
    let row = sqlx::query("SELECT last_epoch FROM route_epochs WHERE endpoint_id = $1 FOR UPDATE")
        .bind(endpoint_id)
        .fetch_optional(&mut **tx)
        .await?;
    let last: i64 = match row {
        Some(row) => row.try_get("last_epoch")?,
        None => 0,
    };
    let base = current_epoch.map_or(last, |current| current.max(last));
    let next = base.saturating_add(1);
    sqlx::query(
        "INSERT INTO route_epochs (endpoint_id, last_epoch) VALUES ($1, $2)
         ON CONFLICT (endpoint_id) DO UPDATE SET last_epoch = EXCLUDED.last_epoch",
    )
    .bind(endpoint_id)
    .bind(next)
    .execute(&mut **tx)
    .await?;
    Ok(next)
}

async fn cell_eligible(
    tx: &mut Transaction<'_, Postgres>,
    cell_id: &str,
    healthy_after_ms: i64,
) -> Result<bool, StoreError> {
    let row = sqlx::query(
        "SELECT 1 AS present FROM cells
         WHERE cell_id = $1 AND healthy = TRUE AND draining = FALSE
           AND ready = TRUE AND last_heartbeat_ms >= $2",
    )
    .bind(cell_id)
    .bind(healthy_after_ms)
    .fetch_optional(&mut **tx)
    .await?;
    Ok(row.is_some())
}

async fn load_usable_route(
    pool: &PgPool,
    endpoint_id: &str,
    healthy_after_ms: i64,
) -> Result<Option<RouteResolution>, StoreError> {
    let row = sqlx::query(
        "SELECT r.endpoint_id AS route_endpoint_id, r.cell_id AS route_cell_id,
                r.epoch AS route_epoch, r.updated_at_ms AS route_updated_at_ms,
                c.cell_id AS cell_id, c.advertise_url AS advertise_url,
                c.internal_url AS internal_url, c.capacity AS capacity,
                c.active_splices AS active_splices, c.epoch AS cell_epoch,
                c.draining AS draining, c.healthy AS healthy,
                c.last_heartbeat_ms AS last_heartbeat_ms,
                c.cell_incarnation AS cell_incarnation, c.ready AS ready,
                c.drain_deadline_ms AS drain_deadline_ms,
                c.active_lease_ids AS active_lease_ids,
                ARRAY(SELECT ce.endpoint_id FROM cell_endpoints ce
                      WHERE ce.cell_id = c.cell_id ORDER BY ce.endpoint_id) AS endpoints
         FROM routes r
         JOIN cells c ON c.cell_id = r.cell_id
         WHERE r.endpoint_id = $1
           AND c.healthy = TRUE AND c.draining = FALSE AND c.ready = TRUE
           AND c.last_heartbeat_ms >= $2",
    )
    .bind(endpoint_id)
    .bind(healthy_after_ms)
    .fetch_optional(pool)
    .await?;
    row.as_ref().map(row_to_joined_route_cell).transpose()
}

async fn sync_cell_routes_pg(
    tx: &mut Transaction<'_, Postgres>,
    cell_id: &str,
    endpoints: &[String],
    now_ms: i64,
    healthy_after_ms: i64,
) -> Result<(), StoreError> {
    let existing_rows = sqlx::query("SELECT endpoint_id FROM cell_endpoints WHERE cell_id = $1")
        .bind(cell_id)
        .fetch_all(&mut **tx)
        .await?;
    let mut existing = Vec::with_capacity(existing_rows.len());
    for row in existing_rows {
        existing.push(row.try_get::<String, _>("endpoint_id")?);
    }
    let mut affected: BTreeSet<String> = existing.iter().cloned().collect();
    for endpoint in endpoints {
        affected.insert(endpoint.clone());
    }
    let affected: Vec<String> = affected.into_iter().collect();
    let mut routes = lock_route_keys(tx, &affected).await?;

    for old in &existing {
        if !endpoints.contains(old) {
            sqlx::query("DELETE FROM cell_endpoints WHERE cell_id = $1 AND endpoint_id = $2")
                .bind(cell_id)
                .bind(old)
                .execute(&mut **tx)
                .await?;
            sqlx::query("DELETE FROM routes WHERE cell_id = $1 AND endpoint_id = $2")
                .bind(cell_id)
                .bind(old)
                .execute(&mut **tx)
                .await?;
            routes.remove(old);
        }
    }

    for endpoint in endpoints {
        sqlx::query(
            "INSERT INTO cell_endpoints (cell_id, endpoint_id, updated_at_ms)
             VALUES ($1, $2, $3)
             ON CONFLICT (cell_id, endpoint_id)
             DO UPDATE SET updated_at_ms = EXCLUDED.updated_at_ms",
        )
        .bind(cell_id)
        .bind(endpoint)
        .bind(now_ms)
        .execute(&mut **tx)
        .await?;

        let route = routes.get(endpoint).cloned();
        match route {
            None => {
                let next_epoch = next_route_epoch(tx, endpoint, None).await?;
                sqlx::query(
                    "INSERT INTO routes (endpoint_id, cell_id, epoch, updated_at_ms)
                     VALUES ($1, $2, $3, $4)",
                )
                .bind(endpoint)
                .bind(cell_id)
                .bind(next_epoch)
                .bind(now_ms)
                .execute(&mut **tx)
                .await?;
                routes.insert(endpoint.clone(), (cell_id.to_owned(), next_epoch));
            }
            Some((current_cell, epoch)) if current_cell != cell_id => {
                let eligible = cell_eligible(tx, &current_cell, healthy_after_ms).await?;
                if !eligible {
                    let next_epoch = next_route_epoch(tx, endpoint, Some(epoch)).await?;
                    sqlx::query(
                        "UPDATE routes SET cell_id = $2, epoch = $3, updated_at_ms = $4
                         WHERE endpoint_id = $1",
                    )
                    .bind(endpoint)
                    .bind(cell_id)
                    .bind(next_epoch)
                    .bind(now_ms)
                    .execute(&mut **tx)
                    .await?;
                    routes.insert(endpoint.clone(), (cell_id.to_owned(), next_epoch));
                }
            }
            Some(_) => {}
        }
    }
    Ok(())
}

async fn heartbeat_tx(
    tx: &mut Transaction<'_, Postgres>,
    hb: &CellHeartbeat,
    now: i64,
    healthy_after_ms: i64,
) -> Result<(), StoreError> {
    let active_lease_ids = encode_active_lease_ids(&hb.active_lease_ids)?;
    loop {
        let existing = sqlx::query(
            "SELECT epoch, healthy, draining, cell_incarnation FROM cells
             WHERE cell_id = $1 FOR UPDATE",
        )
        .bind(&hb.cell_id)
        .fetch_optional(&mut **tx)
        .await?;
        match existing {
            Some(row) => {
                let old_epoch: i64 = row.try_get("epoch")?;
                let was_healthy: bool = row.try_get("healthy")?;
                let draining: bool = row.try_get("draining")?;
                let old_incarnation: String = row.try_get("cell_incarnation")?;
                let same_incarnation =
                    old_incarnation.is_empty() || old_incarnation == hb.cell_incarnation;
                let epoch = if was_healthy && same_incarnation {
                    old_epoch
                } else {
                    old_epoch.saturating_add(1)
                };
                sqlx::query(
                    "UPDATE cells SET advertise_url = $2, internal_url = $3, capacity = $4,
                        active_splices = $5, epoch = $6, draining = $7, healthy = TRUE,
                        last_heartbeat_ms = $8, updated_at_ms = $9,
                        cell_incarnation = $10, ready = $11, active_lease_ids = $12
                     WHERE cell_id = $1",
                )
                .bind(&hb.cell_id)
                .bind(&hb.advertise_url)
                .bind(&hb.internal_url)
                .bind(i64::from(hb.capacity))
                .bind(i64::from(hb.active_splices))
                .bind(epoch)
                .bind(draining)
                .bind(now)
                .bind(now)
                .bind(&hb.cell_incarnation)
                .bind(hb.ready)
                .bind(&active_lease_ids)
                .execute(&mut **tx)
                .await?;
                break;
            }
            None => {
                let inserted = sqlx::query(
                    "INSERT INTO cells (
                        cell_id, advertise_url, internal_url, capacity, active_splices,
                        epoch, draining, healthy, last_heartbeat_ms, created_at_ms, updated_at_ms,
                        cell_incarnation, ready, active_lease_ids
                     ) VALUES ($1, $2, $3, $4, $5, 1, $6, TRUE, $7, $8, $9, $10, $11, $12)
                     ON CONFLICT (cell_id) DO NOTHING",
                )
                .bind(&hb.cell_id)
                .bind(&hb.advertise_url)
                .bind(&hb.internal_url)
                .bind(i64::from(hb.capacity))
                .bind(i64::from(hb.active_splices))
                .bind(hb.draining)
                .bind(now)
                .bind(now)
                .bind(now)
                .bind(&hb.cell_incarnation)
                .bind(hb.ready)
                .bind(&active_lease_ids)
                .execute(&mut **tx)
                .await?;
                if inserted.rows_affected() == 1 {
                    break;
                }
            }
        }
    }
    sync_cell_routes_pg(tx, &hb.cell_id, &hb.endpoints, now, healthy_after_ms).await
}

async fn upsert_heartbeat_pg(
    store: &PostgresStore,
    hb: &CellHeartbeat,
    healthy_after_ms: u64,
) -> Result<CellRecord, StoreError> {
    let mut tx = store.pool.begin().await?;
    let now = to_i64(hb.now_unix_ms, "heartbeat.now_unix_ms")?;
    let healthy_after = to_i64(healthy_after_ms, "healthy_after_ms")?;
    heartbeat_tx(&mut tx, hb, now, healthy_after).await?;
    let cell = fetch_cell(&mut tx, &hb.cell_id)
        .await?
        .ok_or_else(|| StoreError::Config("cell disappeared during upsert".into()))?;
    tx.commit().await?;
    Ok(cell)
}

/// PostgreSQL implementation of [`RelayStore`].
impl RelayStore for PostgresStore {
    fn upsert_cell_heartbeat<'a>(&'a self, hb: &'a CellHeartbeat) -> StoreFuture<'a, CellRecord> {
        Box::pin(async move { upsert_heartbeat_pg(self, hb, 0).await })
    }

    fn upsert_cell_heartbeat_with_healthy_after<'a>(
        &'a self,
        hb: &'a CellHeartbeat,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, CellRecord> {
        Box::pin(async move { upsert_heartbeat_pg(self, hb, healthy_after_ms).await })
    }

    fn reap_unhealthy_cells<'a>(
        &'a self,
        cutoff_ms: u64,
        now_ms: u64,
    ) -> StoreFuture<'a, Vec<String>> {
        Box::pin(async move {
            let cutoff = to_i64(cutoff_ms, "cutoff_ms")?;
            let now = to_i64(now_ms, "now_ms")?;
            let mut tx = self.pool.begin().await?;
            let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
                .bind(CELL_REAPER_ADVISORY_LOCK_KEY)
                .fetch_one(&mut *tx)
                .await?;
            if !acquired {
                tx.commit().await?;
                return Ok(Vec::new());
            }
            let rows = sqlx::query(
                "SELECT cell_id FROM cells
                 WHERE healthy = TRUE AND last_heartbeat_ms < $1
                 ORDER BY cell_id FOR UPDATE SKIP LOCKED",
            )
            .bind(cutoff)
            .fetch_all(&mut *tx)
            .await?;
            let mut removed = Vec::with_capacity(rows.len());
            for row in rows {
                let cell_id: String = row.try_get("cell_id")?;
                sqlx::query(
                    "UPDATE cells SET healthy = FALSE, updated_at_ms = $2 WHERE cell_id = $1",
                )
                .bind(&cell_id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
                sqlx::query("DELETE FROM cell_endpoints WHERE cell_id = $1")
                    .bind(&cell_id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM routes WHERE cell_id = $1")
                    .bind(&cell_id)
                    .execute(&mut *tx)
                    .await?;
                removed.push(cell_id);
            }
            tx.commit().await?;
            Ok(removed)
        })
    }

    fn list_cells(&self) -> StoreFuture<'_, Vec<CellRecord>> {
        Box::pin(async move {
            let rows = sqlx::query("SELECT * FROM cells ORDER BY cell_id")
                .fetch_all(&self.pool)
                .await?;
            let mut conn = self.pool.acquire().await?;
            let mut cells = Vec::with_capacity(rows.len());
            for row in rows {
                let cell_id: String = row.try_get("cell_id")?;
                let endpoints = fetch_endpoints(&mut conn, &cell_id).await?;
                cells.push(row_to_cell(&row, endpoints)?);
            }
            Ok(cells)
        })
    }

    fn get_cell<'a>(&'a self, cell_id: &'a str) -> StoreFuture<'a, Option<CellRecord>> {
        Box::pin(async move {
            let mut conn = self.pool.acquire().await?;
            fetch_cell(&mut conn, cell_id).await
        })
    }

    fn set_cell_drain_state<'a>(
        &'a self,
        cell_id: &'a str,
        draining: bool,
        drain_deadline_ms: Option<u64>,
        now_ms: u64,
    ) -> StoreFuture<'a, Option<CellRecord>> {
        Box::pin(async move {
            let now = to_i64(now_ms, "now_ms")?;
            let deadline = if draining {
                drain_deadline_ms
                    .map(|value| to_i64(value, "drain_deadline_ms"))
                    .transpose()?
            } else {
                None
            };
            let mut tx = self.pool.begin().await?;
            let result = sqlx::query(
                "UPDATE cells SET draining = $2, drain_deadline_ms = $3, updated_at_ms = $4
                 WHERE cell_id = $1",
            )
            .bind(cell_id)
            .bind(draining)
            .bind(deadline)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            if result.rows_affected() == 0 {
                tx.commit().await?;
                return Ok(None);
            }
            let cell = fetch_cell(&mut tx, cell_id).await?;
            tx.commit().await?;
            Ok(cell)
        })
    }

    fn list_routes(&self) -> StoreFuture<'_, Vec<RouteRecord>> {
        Box::pin(async move {
            let rows = sqlx::query("SELECT * FROM routes ORDER BY endpoint_id")
                .fetch_all(&self.pool)
                .await?;
            rows.iter().map(row_to_route).collect()
        })
    }

    fn get_route<'a>(&'a self, endpoint_id: &'a str) -> StoreFuture<'a, Option<RouteRecord>> {
        Box::pin(async move {
            let row = sqlx::query("SELECT * FROM routes WHERE endpoint_id = $1")
                .bind(endpoint_id)
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_route).transpose()
        })
    }

    fn sync_cell_routes<'a>(
        &'a self,
        cell_id: &'a str,
        endpoints: &'a [String],
        now_ms: u64,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            let now = to_i64(now_ms, "now_ms")?;
            let mut tx = self.pool.begin().await?;
            sync_cell_routes_pg(&mut tx, cell_id, endpoints, now, 0).await?;
            tx.commit().await?;
            Ok(())
        })
    }

    fn resolve_route<'a>(
        &'a self,
        endpoint_id: &'a str,
        now_ms: u64,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, Option<RouteResolution>> {
        Box::pin(async move {
            let healthy_after = to_i64(healthy_after_ms, "healthy_after_ms")?;
            if let Some(resolution) =
                load_usable_route(&self.pool, endpoint_id, healthy_after).await?
            {
                return Ok(Some(resolution));
            }
            let now = to_i64(now_ms, "now_ms")?;
            let mut tx = self.pool.begin().await?;
            sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), $2)")
                .bind(endpoint_id)
                .bind(ROUTE_ADVISORY_LOCK_SEED)
                .execute(&mut *tx)
                .await?;
            let existing = sqlx::query(
                "SELECT cell_id, epoch, updated_at_ms FROM routes
                 WHERE endpoint_id = $1 FOR UPDATE",
            )
            .bind(endpoint_id)
            .fetch_optional(&mut *tx)
            .await?;

            let route = match existing {
                Some(row) => {
                    let mut route = RouteRecord {
                        endpoint_id: endpoint_id.to_owned(),
                        cell_id: row.try_get("cell_id")?,
                        epoch: to_u64(row.try_get("epoch")?, "routes.epoch")?,
                        updated_at_unix_ms: to_u64(
                            row.try_get("updated_at_ms")?,
                            "routes.updated_at_ms",
                        )?,
                    };
                    if cell_eligible(&mut tx, &route.cell_id, healthy_after).await? {
                        route
                    } else {
                        let Some(candidate) =
                            find_route_candidate(&mut tx, endpoint_id, healthy_after).await?
                        else {
                            tx.commit().await?;
                            return Ok(None);
                        };
                        let current_epoch = to_i64(route.epoch, "route.epoch")?;
                        let next_epoch =
                            next_route_epoch(&mut tx, endpoint_id, Some(current_epoch)).await?;
                        sqlx::query(
                            "UPDATE routes SET cell_id = $2, epoch = $3, updated_at_ms = $4
                             WHERE endpoint_id = $1",
                        )
                        .bind(endpoint_id)
                        .bind(&candidate)
                        .bind(next_epoch)
                        .bind(now)
                        .execute(&mut *tx)
                        .await?;
                        route.cell_id = candidate;
                        route.epoch = to_u64(next_epoch, "route.epoch")?;
                        route.updated_at_unix_ms = now_ms;
                        route
                    }
                }
                None => {
                    let Some(candidate) =
                        find_route_candidate(&mut tx, endpoint_id, healthy_after).await?
                    else {
                        tx.commit().await?;
                        return Ok(None);
                    };
                    let epoch = next_route_epoch(&mut tx, endpoint_id, None).await?;
                    sqlx::query(
                        "INSERT INTO routes (endpoint_id, cell_id, epoch, updated_at_ms)
                         VALUES ($1, $2, $3, $4)",
                    )
                    .bind(endpoint_id)
                    .bind(&candidate)
                    .bind(epoch)
                    .bind(now)
                    .execute(&mut *tx)
                    .await?;
                    RouteRecord {
                        endpoint_id: endpoint_id.to_owned(),
                        cell_id: candidate,
                        epoch: to_u64(epoch, "route.epoch")?,
                        updated_at_unix_ms: now_ms,
                    }
                }
            };

            let cell = fetch_cell(&mut tx, &route.cell_id)
                .await?
                .ok_or_else(|| StoreError::Config("route points to unknown cell".into()))?;
            tx.commit().await?;
            Ok(Some(RouteResolution { route, cell }))
        })
    }

    fn assign_route<'a>(
        &'a self,
        endpoint_id: &'a str,
        now_ms: u64,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, Option<RouteResolution>> {
        Box::pin(async move {
            let healthy_after = to_i64(healthy_after_ms, "healthy_after_ms")?;
            if let Some(resolution) =
                load_usable_route(&self.pool, endpoint_id, healthy_after).await?
            {
                return Ok(Some(resolution));
            }
            let now = to_i64(now_ms, "now_ms")?;
            let mut tx = self.pool.begin().await?;
            sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1), $2)")
                .bind(endpoint_id)
                .bind(ROUTE_ADVISORY_LOCK_SEED)
                .execute(&mut *tx)
                .await?;
            let existing = sqlx::query(
                "SELECT cell_id, epoch, updated_at_ms FROM routes
                 WHERE endpoint_id = $1 FOR UPDATE",
            )
            .bind(endpoint_id)
            .fetch_optional(&mut *tx)
            .await?;
            let resolution = match existing {
                Some(row) => {
                    let mut route = RouteRecord {
                        endpoint_id: endpoint_id.to_owned(),
                        cell_id: row.try_get("cell_id")?,
                        epoch: to_u64(row.try_get("epoch")?, "routes.epoch")?,
                        updated_at_unix_ms: to_u64(
                            row.try_get("updated_at_ms")?,
                            "routes.updated_at_ms",
                        )?,
                    };
                    if cell_eligible(&mut tx, &route.cell_id, healthy_after).await? {
                        let cell = fetch_cell(&mut tx, &route.cell_id).await?.ok_or_else(|| {
                            StoreError::Config("route points to unknown cell".into())
                        })?;
                        Some(RouteResolution { route, cell })
                    } else {
                        let candidate = find_assign_candidate(&mut tx, healthy_after).await?;
                        match candidate {
                            None => None,
                            Some(candidate) => {
                                let current_epoch = to_i64(route.epoch, "route.epoch")?;
                                let next_epoch =
                                    next_route_epoch(&mut tx, endpoint_id, Some(current_epoch))
                                        .await?;
                                sqlx::query(
                                    "UPDATE routes SET cell_id = $2, epoch = $3, updated_at_ms = $4
                                     WHERE endpoint_id = $1",
                                )
                                .bind(endpoint_id)
                                .bind(&candidate)
                                .bind(next_epoch)
                                .bind(now)
                                .execute(&mut *tx)
                                .await?;
                                route.cell_id = candidate.clone();
                                route.epoch = to_u64(next_epoch, "route.epoch")?;
                                route.updated_at_unix_ms = now_ms;
                                let cell =
                                    fetch_cell(&mut tx, &candidate).await?.ok_or_else(|| {
                                        StoreError::Config("assigned unknown cell".into())
                                    })?;
                                Some(RouteResolution { route, cell })
                            }
                        }
                    }
                }
                None => {
                    let candidate = find_assign_candidate(&mut tx, healthy_after).await?;
                    match candidate {
                        None => None,
                        Some(candidate) => {
                            let epoch = next_route_epoch(&mut tx, endpoint_id, None).await?;
                            sqlx::query(
                                "INSERT INTO routes (endpoint_id, cell_id, epoch, updated_at_ms)
                                 VALUES ($1, $2, $3, $4)",
                            )
                            .bind(endpoint_id)
                            .bind(&candidate)
                            .bind(epoch)
                            .bind(now)
                            .execute(&mut *tx)
                            .await?;
                            let route = RouteRecord {
                                endpoint_id: endpoint_id.to_owned(),
                                cell_id: candidate.clone(),
                                epoch: to_u64(epoch, "route.epoch")?,
                                updated_at_unix_ms: now_ms,
                            };
                            let cell = fetch_cell(&mut tx, &candidate).await?.ok_or_else(|| {
                                StoreError::Config("assigned unknown cell".into())
                            })?;
                            Some(RouteResolution { route, cell })
                        }
                    }
                }
            };
            tx.commit().await?;
            Ok(resolution)
        })
    }

    fn insert_lease<'a>(&'a self, lease: &'a LeaseGrant) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            let epoch = to_i64(lease.epoch, "lease.epoch")?;
            let issued_at = to_i64(lease.issued_at_unix_ms, "lease.issued_at_ms")?;
            let expires_at = to_i64(lease.expires_at_unix_ms, "lease.expires_at_ms")?;
            let result = sqlx::query(
                "INSERT INTO leases (
                    lease_id, endpoint_id, cell_id, subject, epoch,
                    issued_at_ms, expires_at_ms, revoked_at_ms
                 )
                 SELECT $1, $2, $3, $4, $5, $6, $7, NULL
                 FROM routes r
                 JOIN cells c ON c.cell_id = r.cell_id
                 WHERE r.endpoint_id = $2
                   AND r.cell_id = $3
                   AND r.epoch = $5
                   AND c.healthy = TRUE
                   AND c.draining = FALSE
                   AND c.ready = TRUE",
            )
            .bind(&lease.lease_id)
            .bind(&lease.endpoint_id)
            .bind(&lease.cell_id)
            .bind(&lease.subject)
            .bind(epoch)
            .bind(issued_at)
            .bind(expires_at)
            .execute(&self.pool)
            .await?;
            if result.rows_affected() == 0 {
                return Err(StoreError::StaleRoute);
            }
            Ok(())
        })
    }

    fn get_lease<'a>(&'a self, lease_id: &'a str) -> StoreFuture<'a, Option<LeaseRecord>> {
        Box::pin(async move {
            let row = sqlx::query("SELECT * FROM leases WHERE lease_id = $1")
                .bind(lease_id)
                .fetch_optional(&self.pool)
                .await?;
            row.as_ref().map(row_to_lease).transpose()
        })
    }

    fn revoke_lease<'a>(
        &'a self,
        lease_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            let now = to_i64(now_ms, "now_ms")?;
            let mut tx = self.pool.begin().await?;
            let existing = sqlx::query(
                "SELECT endpoint_id, revoked_at_ms FROM leases WHERE lease_id = $1 FOR UPDATE",
            )
            .bind(lease_id)
            .fetch_optional(&mut *tx)
            .await?;
            let Some(existing) = existing else {
                tx.commit().await?;
                return Ok(false);
            };
            let endpoint_id: String = existing.try_get("endpoint_id")?;
            let already_revoked = existing
                .try_get::<Option<i64>, _>("revoked_at_ms")?
                .is_some();
            if already_revoked {
                tx.commit().await?;
                return Ok(false);
            }
            sqlx::query("UPDATE leases SET revoked_at_ms = $2 WHERE lease_id = $1")
                .bind(lease_id)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO revocations (lease_id, endpoint_id, reason, revoked_at_ms)
                 VALUES ($1, $2, $3, $4)",
            )
            .bind(lease_id)
            .bind(&endpoint_id)
            .bind(reason)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(true)
        })
    }

    fn revoke_endpoint_leases<'a>(
        &'a self,
        endpoint_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, u64> {
        Box::pin(async move {
            let now = to_i64(now_ms, "now_ms")?;
            let mut tx = self.pool.begin().await?;
            let rows = sqlx::query(
                "SELECT lease_id FROM leases
                 WHERE endpoint_id = $1 AND revoked_at_ms IS NULL
                 ORDER BY lease_id FOR UPDATE",
            )
            .bind(endpoint_id)
            .fetch_all(&mut *tx)
            .await?;
            let mut lease_ids = Vec::with_capacity(rows.len());
            for row in rows {
                lease_ids.push(row.try_get::<String, _>("lease_id")?);
            }
            let revoked = if lease_ids.is_empty() {
                0
            } else {
                sqlx::query(
                    "UPDATE leases SET revoked_at_ms = $2
                     WHERE lease_id = ANY($1) AND revoked_at_ms IS NULL",
                )
                .bind(&lease_ids)
                .bind(now)
                .execute(&mut *tx)
                .await?
                .rows_affected()
            };
            sqlx::query(
                "INSERT INTO revocations (lease_id, endpoint_id, reason, revoked_at_ms)
                 VALUES (NULL, $1, $2, $3)",
            )
            .bind(endpoint_id)
            .bind(reason)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(revoked)
        })
    }

    fn count_active_leases<'a>(&'a self, now_ms: u64) -> StoreFuture<'a, u64> {
        Box::pin(async move {
            let row = sqlx::query(
                "SELECT COUNT(*) AS count FROM leases
                 WHERE revoked_at_ms IS NULL AND expires_at_ms > $1",
            )
            .bind(to_i64(now_ms, "now_ms")?)
            .fetch_one(&self.pool)
            .await?;
            let count: i64 = row.try_get("count")?;
            to_u64(count, "lease_count")
        })
    }

    fn cleanup_expired_leases<'a>(
        &'a self,
        now_ms: u64,
        retention_ms: u64,
    ) -> StoreFuture<'a, u64> {
        Box::pin(async move {
            let now = to_i64(now_ms, "now_ms")?;
            let revoked_cutoff = to_i64(now_ms.saturating_sub(retention_ms), "revoked_cutoff_ms")?;
            let mut tx = self.pool.begin().await?;
            let acquired: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
                .bind(LEASE_CLEANUP_ADVISORY_LOCK_KEY)
                .fetch_one(&mut *tx)
                .await?;
            if !acquired {
                tx.commit().await?;
                return Ok(0);
            }
            let rows = sqlx::query(
                "SELECT lease_id FROM leases
                 WHERE (revoked_at_ms IS NULL AND expires_at_ms <= $1)
                    OR (revoked_at_ms IS NOT NULL AND revoked_at_ms <= $2)
                 ORDER BY lease_id FOR UPDATE SKIP LOCKED",
            )
            .bind(now)
            .bind(revoked_cutoff)
            .fetch_all(&mut *tx)
            .await?;
            let mut lease_ids = Vec::with_capacity(rows.len());
            for row in rows {
                lease_ids.push(row.try_get::<String, _>("lease_id")?);
            }
            let removed = if lease_ids.is_empty() {
                0
            } else {
                sqlx::query("DELETE FROM leases WHERE lease_id = ANY($1)")
                    .bind(&lease_ids)
                    .execute(&mut *tx)
                    .await?
                    .rows_affected()
            };
            tx.commit().await?;
            Ok(removed)
        })
    }

    fn checkpoint_wal(&self, _mode: WalCheckpointMode) -> StoreFuture<'_, ()> {
        Box::pin(async move { Ok(()) })
    }

    fn list_active_leases<'a>(&'a self, now_ms: u64) -> StoreFuture<'a, Vec<LeaseRecord>> {
        Box::pin(async move {
            let rows = sqlx::query(
                "SELECT * FROM leases
                 WHERE revoked_at_ms IS NULL AND expires_at_ms > $1
                 ORDER BY issued_at_ms ASC",
            )
            .bind(to_i64(now_ms, "now_ms")?)
            .fetch_all(&self.pool)
            .await?;
            rows.iter().map(row_to_lease).collect()
        })
    }

    fn count_revocations(&self) -> StoreFuture<'_, u64> {
        Box::pin(async move {
            let row = sqlx::query("SELECT COUNT(*) AS count FROM revocations")
                .fetch_one(&self.pool)
                .await?;
            let count: i64 = row.try_get("count")?;
            to_u64(count, "lease_count")
        })
    }

    fn ping(&self) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            sqlx::query("SELECT 1").execute(&self.pool).await?;
            Ok(())
        })
    }
}

async fn find_route_candidate(
    tx: &mut Transaction<'_, Postgres>,
    endpoint_id: &str,
    healthy_after_ms: i64,
) -> Result<Option<String>, StoreError> {
    let candidate = sqlx::query(
        "SELECT ce.cell_id FROM cell_endpoints ce
         JOIN cells c ON c.cell_id = ce.cell_id
         WHERE ce.endpoint_id = $1
           AND c.healthy = TRUE AND c.draining = FALSE AND c.ready = TRUE
           AND c.last_heartbeat_ms >= $2
           AND (c.capacity = 0 OR c.active_splices < c.capacity)
         ORDER BY (c.active_splices::DOUBLE PRECISION
                   / CASE WHEN c.capacity > 0 THEN c.capacity ELSE 1 END) ASC,
                  c.active_splices ASC, c.cell_id ASC
         LIMIT 1",
    )
    .bind(endpoint_id)
    .bind(healthy_after_ms)
    .fetch_optional(&mut **tx)
    .await?;
    match candidate {
        Some(row) => Ok(Some(row.try_get("cell_id")?)),
        None => Ok(None),
    }
}

async fn find_assign_candidate(
    tx: &mut Transaction<'_, Postgres>,
    healthy_after_ms: i64,
) -> Result<Option<String>, StoreError> {
    let candidate = sqlx::query(
        "SELECT cell_id FROM cells
         WHERE healthy = TRUE AND draining = FALSE AND ready = TRUE
           AND last_heartbeat_ms >= $1
           AND (capacity = 0 OR active_splices < capacity)
         ORDER BY (active_splices::DOUBLE PRECISION / CASE WHEN capacity > 0 THEN capacity ELSE 1 END) ASC,
                  active_splices ASC, cell_id ASC
         LIMIT 1",
    )
    .bind(healthy_after_ms)
    .fetch_optional(&mut **tx)
    .await?;
    match candidate {
        Some(row) => Ok(Some(row.try_get("cell_id")?)),
        None => Ok(None),
    }
}
