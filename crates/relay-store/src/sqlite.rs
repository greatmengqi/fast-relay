//! SQLite implementation of [`RelayStore`] built on `sqlx`.

use std::future::Future;
use std::path::Path;
use std::time::Duration;

use relay_proto::LeaseGrant;
use sqlx::Row;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteRow,
    SqliteSynchronous,
};

use crate::models::{CellHeartbeat, CellRecord, LeaseRecord, RouteRecord, RouteResolution};
use crate::{RelayStore, StoreError, StoreFuture, WalCheckpointMode};

const SQLITE_BUSY: i64 = 5;
const BUSY_RETRY_MAX_ATTEMPTS: u32 = 6;
const BUSY_RETRY_BASE_MS: u64 = 10;
const BUSY_RETRY_MAX_MS: u64 = 200;

/// SQLite-backed [`RelayStore`].
#[derive(Debug, Clone)]
pub struct SqliteStore {
    pool: SqlitePool,
}

impl SqliteStore {
    /// Opens (or creates) a SQLite database file and applies the embedded migration.
    ///
    /// # Errors
    /// Returns [`StoreError`] when the file cannot be opened or migrated.
    pub async fn open(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let options = SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .synchronous(SqliteSynchronous::Normal)
            .foreign_keys(true)
            .busy_timeout(Duration::from_secs(5));
        Self::connect(options, 5).await
    }

    /// Opens an in-memory SQLite database (intended for lightweight unit tests).
    ///
    /// # Errors
    /// Returns [`StoreError`] when the database cannot be created or migrated.
    pub async fn open_in_memory() -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::new()
            .in_memory(true)
            .busy_timeout(Duration::from_secs(5));
        Self::connect(options, 1).await
    }

    async fn connect(
        options: SqliteConnectOptions,
        max_connections: u32,
    ) -> Result<Self, StoreError> {
        let pool = SqlitePoolOptions::new()
            .max_connections(max_connections)
            .acquire_timeout(Duration::from_secs(10))
            .connect_with(options)
            .await?;
        sqlx::migrate!("./migrations")
            .run(&pool)
            .await
            .map_err(|err| StoreError::Migration(err.to_string()))?;
        Ok(Self { pool })
    }

    /// Returns a reference to the underlying pool (for diagnostics/tests).
    #[must_use]
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

async fn with_busy_retry<T, F, Fut>(mut operation: F) -> Result<T, StoreError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, StoreError>>,
{
    let mut retries = 0_u32;
    loop {
        match operation().await {
            Ok(value) => return Ok(value),
            Err(err) if is_busy_error(&err) && retries < BUSY_RETRY_MAX_ATTEMPTS => {
                let delay_ms = BUSY_RETRY_BASE_MS
                    .saturating_mul(1_u64 << retries.min(5))
                    .min(BUSY_RETRY_MAX_MS);
                retries = retries.saturating_add(1);
                tracing::debug!(attempt = retries, delay_ms, "sqlite write busy; retrying");
                tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            }
            Err(err) => return Err(err),
        }
    }
}

fn is_busy_error(err: &StoreError) -> bool {
    match err {
        StoreError::Database(database_error) => {
            database_error.as_database_error().is_some_and(|error| {
                let busy_code = error
                    .code()
                    .and_then(|code| code.parse::<i64>().ok())
                    .is_some_and(|code| (code & 0xff) == SQLITE_BUSY);
                busy_code || error.message().contains("database is locked")
            })
        }
        StoreError::Migration(_)
        | StoreError::Io(_)
        | StoreError::Config(_)
        | StoreError::StaleRoute
        | StoreError::Decode(_) => false,
    }
}

fn to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn to_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn opt_to_u64(value: Option<i64>) -> Option<u64> {
    value.map(to_u64)
}

fn as_u32(value: i64) -> u32 {
    u32::try_from(value).unwrap_or(0)
}

fn decode_active_lease_ids(raw: &str) -> Result<Vec<String>, StoreError> {
    serde_json::from_str(raw).map_err(|err| StoreError::Decode(err.to_string()))
}

fn row_to_cell(row: &SqliteRow, endpoints: Vec<String>) -> Result<CellRecord, StoreError> {
    let active_lease_ids_raw: String = row.try_get("active_lease_ids")?;
    Ok(CellRecord {
        cell_id: row.try_get("cell_id")?,
        advertise_url: row.try_get("advertise_url")?,
        internal_url: row.try_get("internal_url")?,
        capacity: as_u32(row.try_get("capacity")?),
        active_splices: as_u32(row.try_get("active_splices")?),
        epoch: to_u64(row.try_get("epoch")?),
        draining: row.try_get::<i64, _>("draining")? != 0,
        healthy: row.try_get::<i64, _>("healthy")? != 0,
        last_heartbeat_unix_ms: to_u64(row.try_get("last_heartbeat_ms")?),
        endpoints,
        cell_incarnation: row.try_get("cell_incarnation")?,
        ready: row.try_get::<i64, _>("ready")? != 0,
        drain_deadline_ms: row
            .try_get::<Option<i64>, _>("drain_deadline_ms")?
            .map(to_u64),
        active_lease_ids: decode_active_lease_ids(&active_lease_ids_raw)?,
    })
}

fn row_to_route(row: &SqliteRow) -> Result<RouteRecord, StoreError> {
    Ok(RouteRecord {
        endpoint_id: row.try_get("endpoint_id")?,
        cell_id: row.try_get("cell_id")?,
        epoch: to_u64(row.try_get("epoch")?),
        updated_at_unix_ms: to_u64(row.try_get("updated_at_ms")?),
    })
}

fn row_to_lease(row: &SqliteRow) -> Result<LeaseRecord, StoreError> {
    Ok(LeaseRecord {
        lease_id: row.try_get("lease_id")?,
        endpoint_id: row.try_get("endpoint_id")?,
        cell_id: row.try_get("cell_id")?,
        subject: row.try_get("subject")?,
        epoch: to_u64(row.try_get("epoch")?),
        issued_at_unix_ms: to_u64(row.try_get("issued_at_ms")?),
        expires_at_unix_ms: to_u64(row.try_get("expires_at_ms")?),
        revoked_at_unix_ms: opt_to_u64(row.try_get("revoked_at_ms")?),
    })
}

async fn fetch_endpoints(
    conn: &mut sqlx::SqliteConnection,
    cell_id: &str,
) -> Result<Vec<String>, StoreError> {
    let rows = sqlx::query(
        "SELECT endpoint_id FROM cell_endpoints WHERE cell_id = ? ORDER BY endpoint_id",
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
    conn: &mut sqlx::SqliteConnection,
    cell_id: &str,
) -> Result<Option<CellRecord>, StoreError> {
    let row = sqlx::query("SELECT * FROM cells WHERE cell_id = ?")
        .bind(cell_id)
        .fetch_optional(&mut *conn)
        .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let endpoints = fetch_endpoints(&mut *conn, cell_id).await?;
    Ok(Some(row_to_cell(&row, endpoints)?))
}

async fn next_route_epoch_sqlite(
    conn: &mut sqlx::SqliteConnection,
    endpoint_id: &str,
    current_epoch: Option<i64>,
) -> Result<i64, StoreError> {
    let last = sqlx::query("SELECT last_epoch FROM route_epochs WHERE endpoint_id = ?")
        .bind(endpoint_id)
        .fetch_optional(&mut *conn)
        .await?
        .map_or(Ok(0_i64), |row| row.try_get::<i64, _>("last_epoch"))?;
    let base = current_epoch.map_or(last, |current| current.max(last));
    let next = base.saturating_add(1);
    sqlx::query(
        "INSERT INTO route_epochs (endpoint_id, last_epoch) VALUES (?, ?)
         ON CONFLICT(endpoint_id) DO UPDATE SET last_epoch = excluded.last_epoch",
    )
    .bind(endpoint_id)
    .bind(next)
    .execute(&mut *conn)
    .await?;
    Ok(next)
}

async fn sync_cell_routes_tx(
    conn: &mut sqlx::SqliteConnection,
    cell_id: &str,
    endpoints: &[String],
    now_ms: i64,
) -> Result<(), StoreError> {
    let existing_rows = sqlx::query("SELECT endpoint_id FROM cell_endpoints WHERE cell_id = ?")
        .bind(cell_id)
        .fetch_all(&mut *conn)
        .await?;
    let mut existing = Vec::with_capacity(existing_rows.len());
    for row in existing_rows {
        existing.push(row.try_get::<String, _>("endpoint_id")?);
    }

    for old in &existing {
        if !endpoints.contains(old) {
            sqlx::query("DELETE FROM cell_endpoints WHERE cell_id = ? AND endpoint_id = ?")
                .bind(cell_id)
                .bind(old)
                .execute(&mut *conn)
                .await?;
            sqlx::query("DELETE FROM routes WHERE cell_id = ? AND endpoint_id = ?")
                .bind(cell_id)
                .bind(old)
                .execute(&mut *conn)
                .await?;
        }
    }

    for endpoint in endpoints {
        sqlx::query(
            "INSERT INTO cell_endpoints (cell_id, endpoint_id, updated_at_ms)
             VALUES (?, ?, ?)
             ON CONFLICT(cell_id, endpoint_id) DO UPDATE SET updated_at_ms = excluded.updated_at_ms",
        )
        .bind(cell_id)
        .bind(endpoint)
        .bind(now_ms)
        .execute(&mut *conn)
        .await?;

        let route = sqlx::query("SELECT cell_id, epoch FROM routes WHERE endpoint_id = ?")
            .bind(endpoint)
            .fetch_optional(&mut *conn)
            .await?;
        match route {
            None => {
                let next_epoch = next_route_epoch_sqlite(conn, endpoint, None).await?;
                sqlx::query(
                    "INSERT INTO routes (endpoint_id, cell_id, epoch, updated_at_ms)
                     VALUES (?, ?, ?, ?)",
                )
                .bind(endpoint)
                .bind(cell_id)
                .bind(next_epoch)
                .bind(now_ms)
                .execute(&mut *conn)
                .await?;
            }
            Some(route) => {
                let current_cell: String = route.try_get("cell_id")?;
                if current_cell != cell_id {
                    let current =
                        sqlx::query("SELECT healthy, draining, ready FROM cells WHERE cell_id = ?")
                            .bind(&current_cell)
                            .fetch_optional(&mut *conn)
                            .await?;
                    let eligible = match current {
                        Some(row) => {
                            row.try_get::<i64, _>("healthy")? != 0
                                && row.try_get::<i64, _>("draining")? == 0
                                && row.try_get::<i64, _>("ready")? != 0
                        }
                        None => false,
                    };
                    if !eligible {
                        let epoch: i64 = route.try_get("epoch")?;
                        let next_epoch =
                            next_route_epoch_sqlite(conn, endpoint, Some(epoch)).await?;
                        sqlx::query(
                            "UPDATE routes SET cell_id = ?, epoch = ?, updated_at_ms = ?
                             WHERE endpoint_id = ?",
                        )
                        .bind(cell_id)
                        .bind(next_epoch)
                        .bind(now_ms)
                        .bind(endpoint)
                        .execute(&mut *conn)
                        .await?;
                    }
                }
            }
        }
    }
    Ok(())
}

impl RelayStore for SqliteStore {
    fn upsert_cell_heartbeat<'a>(&'a self, hb: &'a CellHeartbeat) -> StoreFuture<'a, CellRecord> {
        Box::pin(with_busy_retry(move || async move {
            let now = to_i64(hb.now_unix_ms);
            let active_lease_ids = serde_json::to_string(&hb.active_lease_ids)
                .map_err(|err| StoreError::Decode(err.to_string()))?;
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

            let existing = sqlx::query(
                "SELECT epoch, healthy, draining, cell_incarnation FROM cells WHERE cell_id = ?",
            )
            .bind(&hb.cell_id)
            .fetch_optional(&mut *tx)
            .await?;

            let (epoch, draining) = match existing {
                Some(row) => {
                    let old_epoch: i64 = row.try_get("epoch")?;
                    let was_healthy = row.try_get::<i64, _>("healthy")? != 0;
                    let draining = row.try_get::<i64, _>("draining")? != 0;
                    let old_incarnation: String = row.try_get("cell_incarnation")?;
                    let same_incarnation =
                        old_incarnation.is_empty() || old_incarnation == hb.cell_incarnation;
                    let epoch = if was_healthy && same_incarnation {
                        old_epoch
                    } else {
                        old_epoch.saturating_add(1)
                    };
                    (epoch, draining)
                }
                None => (1_i64, hb.draining),
            };

            sqlx::query(
                "INSERT INTO cells (
                    cell_id, advertise_url, internal_url, capacity, active_splices,
                    epoch, draining, healthy, last_heartbeat_ms, created_at_ms, updated_at_ms,
                    cell_incarnation, ready, active_lease_ids
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, ?, ?, ?, ?, ?)
                 ON CONFLICT(cell_id) DO UPDATE SET
                    advertise_url = excluded.advertise_url,
                    internal_url = excluded.internal_url,
                    capacity = excluded.capacity,
                    active_splices = excluded.active_splices,
                    epoch = excluded.epoch,
                    draining = excluded.draining,
                    healthy = 1,
                    last_heartbeat_ms = excluded.last_heartbeat_ms,
                    updated_at_ms = excluded.updated_at_ms,
                    cell_incarnation = excluded.cell_incarnation,
                    ready = excluded.ready,
                    active_lease_ids = excluded.active_lease_ids",
            )
            .bind(&hb.cell_id)
            .bind(&hb.advertise_url)
            .bind(&hb.internal_url)
            .bind(i64::from(hb.capacity))
            .bind(i64::from(hb.active_splices))
            .bind(epoch)
            .bind(i64::from(draining))
            .bind(now)
            .bind(now)
            .bind(now)
            .bind(&hb.cell_incarnation)
            .bind(i64::from(hb.ready))
            .bind(&active_lease_ids)
            .execute(&mut *tx)
            .await?;

            sync_cell_routes_tx(&mut tx, &hb.cell_id, &hb.endpoints, now).await?;

            let cell = fetch_cell(&mut tx, &hb.cell_id)
                .await?
                .ok_or_else(|| StoreError::Config("cell disappeared during upsert".into()))?;
            tx.commit().await?;
            Ok(cell)
        }))
    }

    fn reap_unhealthy_cells<'a>(
        &'a self,
        cutoff_ms: u64,
        now_ms: u64,
    ) -> StoreFuture<'a, Vec<String>> {
        Box::pin(with_busy_retry(move || async move {
            let cutoff = to_i64(cutoff_ms);
            let now = to_i64(now_ms);
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let rows = sqlx::query(
                "SELECT cell_id FROM cells WHERE healthy = 1 AND last_heartbeat_ms < ?",
            )
            .bind(cutoff)
            .fetch_all(&mut *tx)
            .await?;
            let mut removed = Vec::with_capacity(rows.len());
            for row in rows {
                let cell_id: String = row.try_get("cell_id")?;
                sqlx::query("UPDATE cells SET healthy = 0, updated_at_ms = ? WHERE cell_id = ?")
                    .bind(now)
                    .bind(&cell_id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM cell_endpoints WHERE cell_id = ?")
                    .bind(&cell_id)
                    .execute(&mut *tx)
                    .await?;
                sqlx::query("DELETE FROM routes WHERE cell_id = ?")
                    .bind(&cell_id)
                    .execute(&mut *tx)
                    .await?;
                removed.push(cell_id);
            }
            tx.commit().await?;
            Ok(removed)
        }))
    }

    fn list_cells(&self) -> StoreFuture<'_, Vec<CellRecord>> {
        Box::pin(async move {
            let rows = sqlx::query("SELECT * FROM cells ORDER BY cell_id")
                .fetch_all(&self.pool)
                .await?;
            let mut cells = Vec::with_capacity(rows.len());
            let mut conn = self.pool.acquire().await?;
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
        Box::pin(with_busy_retry(move || async move {
            let now = to_i64(now_ms);
            let deadline = if draining {
                drain_deadline_ms
                    .map(|value| {
                        i64::try_from(value).map_err(|_| {
                            StoreError::Decode(format!(
                                "drain_deadline_ms {value} cannot be stored"
                            ))
                        })
                    })
                    .transpose()?
            } else {
                None
            };
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let result = sqlx::query(
                "UPDATE cells SET draining = ?, drain_deadline_ms = ?, updated_at_ms = ?
                 WHERE cell_id = ?",
            )
            .bind(i64::from(draining))
            .bind(deadline)
            .bind(now)
            .bind(cell_id)
            .execute(&mut *tx)
            .await?;
            if result.rows_affected() == 0 {
                tx.commit().await?;
                return Ok(None);
            }
            let cell = fetch_cell(&mut tx, cell_id).await?;
            tx.commit().await?;
            Ok(cell)
        }))
    }

    fn list_routes(&self) -> StoreFuture<'_, Vec<RouteRecord>> {
        Box::pin(async move {
            let rows = sqlx::query("SELECT * FROM routes ORDER BY endpoint_id")
                .fetch_all(&self.pool)
                .await?;
            let mut routes = Vec::with_capacity(rows.len());
            for row in rows {
                routes.push(row_to_route(&row)?);
            }
            Ok(routes)
        })
    }

    fn get_route<'a>(&'a self, endpoint_id: &'a str) -> StoreFuture<'a, Option<RouteRecord>> {
        Box::pin(async move {
            let row = sqlx::query("SELECT * FROM routes WHERE endpoint_id = ?")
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
        Box::pin(with_busy_retry(move || async move {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            sync_cell_routes_tx(&mut tx, cell_id, endpoints, to_i64(now_ms)).await?;
            tx.commit().await?;
            Ok(())
        }))
    }

    fn resolve_route<'a>(
        &'a self,
        endpoint_id: &'a str,
        now_ms: u64,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, Option<RouteResolution>> {
        Box::pin(with_busy_retry(move || async move {
            let now = to_i64(now_ms);
            let healthy_after = to_i64(healthy_after_ms);
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;

            let primary = sqlx::query(
                "SELECT r.endpoint_id AS route_endpoint, r.cell_id AS route_cell, r.epoch AS route_epoch,
                        r.updated_at_ms AS route_updated
                 FROM routes r JOIN cells c ON c.cell_id = r.cell_id
                 WHERE r.endpoint_id = ?
                   AND c.healthy = 1 AND c.draining = 0 AND c.ready = 1
                   AND c.last_heartbeat_ms >= ?",
            )
            .bind(endpoint_id)
            .bind(healthy_after)
            .fetch_optional(&mut *tx)
            .await?;

            let (route, cell_id) = if let Some(row) = primary {
                let route = RouteRecord {
                    endpoint_id: row.try_get("route_endpoint")?,
                    cell_id: row.try_get("route_cell")?,
                    epoch: to_u64(row.try_get("route_epoch")?),
                    updated_at_unix_ms: to_u64(row.try_get("route_updated")?),
                };
                let cell_id = route.cell_id.clone();
                (route, cell_id)
            } else {
                let candidate = sqlx::query(
                    "SELECT ce.cell_id FROM cell_endpoints ce
                     JOIN cells c ON c.cell_id = ce.cell_id
                     WHERE ce.endpoint_id = ?
                       AND c.healthy = 1 AND c.draining = 0 AND c.ready = 1
                       AND c.last_heartbeat_ms >= ?
                       AND (c.capacity = 0 OR c.active_splices < c.capacity)
                     ORDER BY (CAST(c.active_splices AS REAL)
                               / CASE WHEN c.capacity > 0 THEN c.capacity ELSE 1 END) ASC,
                              c.active_splices ASC, c.cell_id ASC
                     LIMIT 1",
                )
                .bind(endpoint_id)
                .bind(healthy_after)
                .fetch_optional(&mut *tx)
                .await?;
                let Some(row) = candidate else {
                    tx.commit().await?;
                    return Ok(None);
                };
                let cell_id: String = row.try_get("cell_id")?;
                let old_epoch = sqlx::query("SELECT epoch FROM routes WHERE endpoint_id = ?")
                    .bind(endpoint_id)
                    .fetch_optional(&mut *tx)
                    .await?
                    .map_or(Ok(0_i64), |row| row.try_get::<i64, _>("epoch"))?;
                let epoch = next_route_epoch_sqlite(&mut tx, endpoint_id, Some(old_epoch)).await?;
                sqlx::query(
                    "INSERT INTO routes (endpoint_id, cell_id, epoch, updated_at_ms)
                     VALUES (?, ?, ?, ?)
                     ON CONFLICT(endpoint_id) DO UPDATE SET
                        cell_id = excluded.cell_id,
                        epoch = excluded.epoch,
                        updated_at_ms = excluded.updated_at_ms",
                )
                .bind(endpoint_id)
                .bind(&cell_id)
                .bind(epoch)
                .bind(now)
                .execute(&mut *tx)
                .await?;
                let route = RouteRecord {
                    endpoint_id: endpoint_id.to_owned(),
                    cell_id: cell_id.clone(),
                    epoch: to_u64(epoch),
                    updated_at_unix_ms: now_ms,
                };
                (route, cell_id)
            };

            let cell = fetch_cell(&mut tx, &cell_id)
                .await?
                .ok_or_else(|| StoreError::Config("route points to unknown cell".into()))?;
            tx.commit().await?;
            Ok(Some(RouteResolution { route, cell }))
        }))
    }

    fn assign_route<'a>(
        &'a self,
        endpoint_id: &'a str,
        now_ms: u64,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, Option<RouteResolution>> {
        Box::pin(with_busy_retry(move || async move {
            let now = to_i64(now_ms);
            let healthy_after = to_i64(healthy_after_ms);
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let primary = sqlx::query(
                "SELECT r.endpoint_id AS route_endpoint, r.cell_id AS route_cell,
                        r.epoch AS route_epoch, r.updated_at_ms AS route_updated
                 FROM routes r JOIN cells c ON c.cell_id = r.cell_id
                 WHERE r.endpoint_id = ?
                   AND c.healthy = 1 AND c.draining = 0 AND c.ready = 1
                   AND c.last_heartbeat_ms >= ?",
            )
            .bind(endpoint_id)
            .bind(healthy_after)
            .fetch_optional(&mut *tx)
            .await?;
            let resolution = if let Some(row) = primary {
                let route = RouteRecord {
                    endpoint_id: row.try_get("route_endpoint")?,
                    cell_id: row.try_get("route_cell")?,
                    epoch: to_u64(row.try_get("route_epoch")?),
                    updated_at_unix_ms: to_u64(row.try_get("route_updated")?),
                };
                let cell = fetch_cell(&mut tx, &route.cell_id)
                    .await?
                    .ok_or_else(|| StoreError::Config("route points to unknown cell".into()))?;
                Some(RouteResolution { route, cell })
            } else {
                let candidate = sqlx::query(
                    "SELECT cell_id FROM cells
                     WHERE healthy = 1 AND draining = 0 AND ready = 1
                       AND last_heartbeat_ms >= ?
                       AND (capacity = 0 OR active_splices < capacity)
                     ORDER BY (CAST(active_splices AS REAL) / CASE WHEN capacity > 0 THEN capacity ELSE 1 END) ASC,
                              active_splices ASC, cell_id ASC
                     LIMIT 1",
                )
                .bind(healthy_after)
                .fetch_optional(&mut *tx)
                .await?;
                match candidate {
                    None => None,
                    Some(row) => {
                        let cell_id: String = row.try_get("cell_id")?;
                        let old_epoch =
                            sqlx::query("SELECT epoch FROM routes WHERE endpoint_id = ?")
                                .bind(endpoint_id)
                                .fetch_optional(&mut *tx)
                                .await?
                                .map_or(Ok(0_i64), |row| row.try_get::<i64, _>("epoch"))?;
                        let epoch =
                            next_route_epoch_sqlite(&mut tx, endpoint_id, Some(old_epoch)).await?;
                        sqlx::query(
                            "INSERT INTO routes (endpoint_id, cell_id, epoch, updated_at_ms)
                             VALUES (?, ?, ?, ?)
                             ON CONFLICT(endpoint_id) DO UPDATE SET
                                cell_id = excluded.cell_id,
                                epoch = excluded.epoch,
                                updated_at_ms = excluded.updated_at_ms",
                        )
                        .bind(endpoint_id)
                        .bind(&cell_id)
                        .bind(epoch)
                        .bind(now)
                        .execute(&mut *tx)
                        .await?;
                        let route = RouteRecord {
                            endpoint_id: endpoint_id.to_owned(),
                            cell_id: cell_id.clone(),
                            epoch: to_u64(epoch),
                            updated_at_unix_ms: now_ms,
                        };
                        let cell = fetch_cell(&mut tx, &cell_id)
                            .await?
                            .ok_or_else(|| StoreError::Config("assigned unknown cell".into()))?;
                        Some(RouteResolution { route, cell })
                    }
                }
            };
            tx.commit().await?;
            Ok(resolution)
        }))
    }

    fn insert_lease<'a>(&'a self, lease: &'a LeaseGrant) -> StoreFuture<'a, ()> {
        Box::pin(with_busy_retry(move || async move {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            sqlx::query(
                "INSERT INTO leases (
                    lease_id, endpoint_id, cell_id, subject, epoch,
                    issued_at_ms, expires_at_ms, revoked_at_ms
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, NULL)",
            )
            .bind(&lease.lease_id)
            .bind(&lease.endpoint_id)
            .bind(&lease.cell_id)
            .bind(&lease.subject)
            .bind(to_i64(lease.epoch))
            .bind(to_i64(lease.issued_at_unix_ms))
            .bind(to_i64(lease.expires_at_unix_ms))
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(())
        }))
    }

    fn get_lease<'a>(&'a self, lease_id: &'a str) -> StoreFuture<'a, Option<LeaseRecord>> {
        Box::pin(async move {
            let row = sqlx::query("SELECT * FROM leases WHERE lease_id = ?")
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
        Box::pin(with_busy_retry(move || async move {
            let now = to_i64(now_ms);
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let existing =
                sqlx::query("SELECT endpoint_id, revoked_at_ms FROM leases WHERE lease_id = ?")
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
            sqlx::query("UPDATE leases SET revoked_at_ms = ? WHERE lease_id = ?")
                .bind(now)
                .bind(lease_id)
                .execute(&mut *tx)
                .await?;
            sqlx::query(
                "INSERT INTO revocations (lease_id, endpoint_id, reason, revoked_at_ms)
                 VALUES (?, ?, ?, ?)",
            )
            .bind(lease_id)
            .bind(&endpoint_id)
            .bind(reason)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(true)
        }))
    }

    fn revoke_endpoint_leases<'a>(
        &'a self,
        endpoint_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, u64> {
        Box::pin(with_busy_retry(move || async move {
            let now = to_i64(now_ms);
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let result = sqlx::query(
                "UPDATE leases SET revoked_at_ms = ?
                 WHERE endpoint_id = ? AND revoked_at_ms IS NULL",
            )
            .bind(now)
            .bind(endpoint_id)
            .execute(&mut *tx)
            .await?;
            let revoked = result.rows_affected();
            sqlx::query(
                "INSERT INTO revocations (lease_id, endpoint_id, reason, revoked_at_ms)
                 VALUES (NULL, ?, ?, ?)",
            )
            .bind(endpoint_id)
            .bind(reason)
            .bind(now)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(revoked)
        }))
    }

    fn count_active_leases<'a>(&'a self, now_ms: u64) -> StoreFuture<'a, u64> {
        Box::pin(async move {
            let row = sqlx::query(
                "SELECT COUNT(*) AS count FROM leases
                 WHERE revoked_at_ms IS NULL AND expires_at_ms > ?",
            )
            .bind(to_i64(now_ms))
            .fetch_one(&self.pool)
            .await?;
            let count: i64 = row.try_get("count")?;
            Ok(to_u64(count))
        })
    }

    fn cleanup_expired_leases<'a>(
        &'a self,
        now_ms: u64,
        retention_ms: u64,
    ) -> StoreFuture<'a, u64> {
        Box::pin(with_busy_retry(move || async move {
            let now = to_i64(now_ms);
            let revoked_cutoff = to_i64(now_ms.saturating_sub(retention_ms));
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let result = sqlx::query(
                "DELETE FROM leases
                 WHERE (revoked_at_ms IS NULL AND expires_at_ms <= ?)
                    OR (revoked_at_ms IS NOT NULL AND revoked_at_ms <= ?)",
            )
            .bind(now)
            .bind(revoked_cutoff)
            .execute(&mut *tx)
            .await?;
            tx.commit().await?;
            Ok(result.rows_affected())
        }))
    }

    fn checkpoint_wal(&self, mode: WalCheckpointMode) -> StoreFuture<'_, ()> {
        Box::pin(with_busy_retry(move || async move {
            let row = sqlx::query(mode.sql()).fetch_optional(&self.pool).await?;
            if let Some(row) = row {
                let busy: i64 = row.try_get("busy")?;
                if busy != 0 {
                    tracing::debug!(mode = ?mode, busy, "sqlite wal checkpoint busy");
                }
            }
            Ok(())
        }))
    }

    fn list_active_leases<'a>(&'a self, now_ms: u64) -> StoreFuture<'a, Vec<LeaseRecord>> {
        Box::pin(async move {
            let rows = sqlx::query(
                "SELECT * FROM leases
                 WHERE revoked_at_ms IS NULL AND expires_at_ms > ?
                 ORDER BY issued_at_ms ASC",
            )
            .bind(to_i64(now_ms))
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
            Ok(to_u64(count))
        })
    }

    fn ping(&self) -> StoreFuture<'_, ()> {
        Box::pin(async move {
            sqlx::query("SELECT 1").execute(&self.pool).await?;
            Ok(())
        })
    }
}

#[cfg(test)]
#[path = "test/sqlite.rs"]
mod tests;
