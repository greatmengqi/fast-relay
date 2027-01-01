//! SQLite implementation of [`RelayStore`] built on `sqlx`.

use std::path::Path;
use std::time::Duration;

use relay_proto::LeaseGrant;
use sqlx::Row;
use sqlx::sqlite::{
    SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions, SqliteRow,
    SqliteSynchronous,
};

use crate::models::{CellHeartbeat, CellRecord, LeaseRecord, RouteRecord, RouteResolution};
use crate::{RelayStore, StoreError, StoreFuture};

const MIGRATION_SQL: &str = include_str!("../migrations/0001_init.sql");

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
        sqlx::raw_sql(MIGRATION_SQL)
            .execute(&pool)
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

fn row_to_cell(row: &SqliteRow, endpoints: Vec<String>) -> Result<CellRecord, StoreError> {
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
                sqlx::query(
                    "INSERT INTO routes (endpoint_id, cell_id, epoch, updated_at_ms)
                     VALUES (?, ?, 1, ?)",
                )
                .bind(endpoint)
                .bind(cell_id)
                .bind(now_ms)
                .execute(&mut *conn)
                .await?;
            }
            Some(route) => {
                let current_cell: String = route.try_get("cell_id")?;
                if current_cell != cell_id {
                    let current =
                        sqlx::query("SELECT healthy, draining FROM cells WHERE cell_id = ?")
                            .bind(&current_cell)
                            .fetch_optional(&mut *conn)
                            .await?;
                    let eligible = match current {
                        Some(row) => {
                            row.try_get::<i64, _>("healthy")? != 0
                                && row.try_get::<i64, _>("draining")? == 0
                        }
                        None => false,
                    };
                    if !eligible {
                        let epoch: i64 = route.try_get("epoch")?;
                        sqlx::query(
                            "UPDATE routes SET cell_id = ?, epoch = ?, updated_at_ms = ?
                             WHERE endpoint_id = ?",
                        )
                        .bind(cell_id)
                        .bind(epoch.saturating_add(1))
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
        Box::pin(async move {
            let now = to_i64(hb.now_unix_ms);
            let mut tx = self.pool.begin().await?;

            let existing =
                sqlx::query("SELECT epoch, healthy, draining FROM cells WHERE cell_id = ?")
                    .bind(&hb.cell_id)
                    .fetch_optional(&mut *tx)
                    .await?;

            let (epoch, draining) = match existing {
                Some(row) => {
                    let old_epoch: i64 = row.try_get("epoch")?;
                    let was_healthy = row.try_get::<i64, _>("healthy")? != 0;
                    let draining = row.try_get::<i64, _>("draining")? != 0;
                    let epoch = if was_healthy {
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
                    epoch, draining, healthy, last_heartbeat_ms, created_at_ms, updated_at_ms
                 ) VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, ?, ?)
                 ON CONFLICT(cell_id) DO UPDATE SET
                    advertise_url = excluded.advertise_url,
                    internal_url = excluded.internal_url,
                    capacity = excluded.capacity,
                    active_splices = excluded.active_splices,
                    epoch = excluded.epoch,
                    draining = excluded.draining,
                    healthy = 1,
                    last_heartbeat_ms = excluded.last_heartbeat_ms,
                    updated_at_ms = excluded.updated_at_ms",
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
            .execute(&mut *tx)
            .await?;

            sync_cell_routes_tx(&mut tx, &hb.cell_id, &hb.endpoints, now).await?;

            let cell = fetch_cell(&mut tx, &hb.cell_id)
                .await?
                .ok_or_else(|| StoreError::Config("cell disappeared during upsert".into()))?;
            tx.commit().await?;
            Ok(cell)
        })
    }

    fn reap_unhealthy_cells<'a>(
        &'a self,
        cutoff_ms: u64,
        now_ms: u64,
    ) -> StoreFuture<'a, Vec<String>> {
        Box::pin(async move {
            let cutoff = to_i64(cutoff_ms);
            let now = to_i64(now_ms);
            let mut tx = self.pool.begin().await?;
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
        })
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

    fn set_cell_draining<'a>(
        &'a self,
        cell_id: &'a str,
        draining: bool,
        now_ms: u64,
    ) -> StoreFuture<'a, Option<CellRecord>> {
        Box::pin(async move {
            let now = to_i64(now_ms);
            let result =
                sqlx::query("UPDATE cells SET draining = ?, updated_at_ms = ? WHERE cell_id = ?")
                    .bind(i64::from(draining))
                    .bind(now)
                    .bind(cell_id)
                    .execute(&self.pool)
                    .await?;
            if result.rows_affected() == 0 {
                return Ok(None);
            }
            let mut conn = self.pool.acquire().await?;
            fetch_cell(&mut conn, cell_id).await
        })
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

    fn sync_cell_routes<'a>(
        &'a self,
        cell_id: &'a str,
        endpoints: &'a [String],
        now_ms: u64,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            let mut tx = self.pool.begin().await?;
            sync_cell_routes_tx(&mut tx, cell_id, endpoints, to_i64(now_ms)).await?;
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
            let now = to_i64(now_ms);
            let healthy_after = to_i64(healthy_after_ms);
            let mut tx = self.pool.begin().await?;

            let primary = sqlx::query(
                "SELECT r.endpoint_id AS route_endpoint, r.cell_id AS route_cell, r.epoch AS route_epoch,
                        r.updated_at_ms AS route_updated
                 FROM routes r JOIN cells c ON c.cell_id = r.cell_id
                 WHERE r.endpoint_id = ?
                   AND c.healthy = 1 AND c.draining = 0 AND c.last_heartbeat_ms >= ?",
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
                       AND c.healthy = 1 AND c.draining = 0 AND c.last_heartbeat_ms >= ?
                     ORDER BY c.active_splices ASC, c.cell_id ASC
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
                let epoch = old_epoch.saturating_add(1);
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
        })
    }

    fn insert_lease<'a>(&'a self, lease: &'a LeaseGrant) -> StoreFuture<'a, ()> {
        Box::pin(async move {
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
            .execute(&self.pool)
            .await?;
            Ok(())
        })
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
        Box::pin(async move {
            let now = to_i64(now_ms);
            let mut tx = self.pool.begin().await?;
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
        })
    }

    fn revoke_endpoint_leases<'a>(
        &'a self,
        endpoint_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, u64> {
        Box::pin(async move {
            let now = to_i64(now_ms);
            let mut tx = self.pool.begin().await?;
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
        })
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

    fn count_revocations(&self) -> StoreFuture<'_, u64> {
        Box::pin(async move {
            let row = sqlx::query("SELECT COUNT(*) AS count FROM revocations")
                .fetch_one(&self.pool)
                .await?;
            let count: i64 = row.try_get("count")?;
            Ok(to_u64(count))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    fn heartbeat(cell_id: &str, endpoints: &[&str], now_ms: u64) -> CellHeartbeat {
        CellHeartbeat {
            cell_id: cell_id.into(),
            advertise_url: format!("ws://127.0.0.1:9100/{cell_id}"),
            internal_url: format!("http://127.0.0.1:9100/{cell_id}"),
            capacity: 32,
            active_splices: 0,
            endpoints: endpoints.iter().map(|e| (*e).to_owned()).collect(),
            draining: false,
            now_unix_ms: now_ms,
        }
    }

    #[tokio::test]
    async fn heartbeat_registers_cell_and_routes() {
        let store = SqliteStore::open_in_memory().await.unwrap();
        let cell = store
            .upsert_cell_heartbeat(&heartbeat("cell-1", &["echo@dev"], 1_000))
            .await
            .unwrap();
        assert_eq!(cell.cell_id, "cell-1");
        assert_eq!(cell.epoch, 1);
        assert!(cell.healthy);
        assert_eq!(cell.endpoints, vec!["echo@dev".to_string()]);

        let routes = store.list_routes().await.unwrap();
        assert_eq!(routes.len(), 1);
        assert_eq!(routes[0].endpoint_id, "echo@dev");
        assert_eq!(routes[0].cell_id, "cell-1");
        assert_eq!(routes[0].epoch, 1);

        // Cooking the same heartbeat keeps the epoch stable.
        let cell = store
            .upsert_cell_heartbeat(&heartbeat("cell-1", &["echo@dev"], 2_000))
            .await
            .unwrap();
        assert_eq!(cell.epoch, 1);
        assert_eq!(cell.last_heartbeat_unix_ms, 2_000);
    }

    #[tokio::test]
    async fn routes_are_sticky_and_fail_over_to_second_cell() {
        let store = SqliteStore::open_in_memory().await.unwrap();
        store
            .upsert_cell_heartbeat(&heartbeat("cell-1", &["echo@dev"], 1_000))
            .await
            .unwrap();
        store
            .upsert_cell_heartbeat(&heartbeat("cell-2", &["echo@dev"], 1_000))
            .await
            .unwrap();

        let resolution = store
            .resolve_route("echo@dev", 1_000, 0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resolution.route.cell_id, "cell-1");
        assert_eq!(resolution.route.epoch, 1);

        // Draining cell-1 moves the route to cell-2 on the next sync.
        store
            .set_cell_draining("cell-1", true, 1_100)
            .await
            .unwrap();
        store
            .upsert_cell_heartbeat(&heartbeat("cell-2", &["echo@dev"], 1_100))
            .await
            .unwrap();
        let resolution = store
            .resolve_route("echo@dev", 1_100, 0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(resolution.route.cell_id, "cell-2");
        assert_eq!(resolution.route.epoch, 2);
        assert!(resolution.cell.endpoints.contains(&"echo@dev".to_string()));
    }

    #[tokio::test]
    async fn reaper_removes_stale_cells_and_routes() {
        let store = SqliteStore::open_in_memory().await.unwrap();
        store
            .upsert_cell_heartbeat(&heartbeat("cell-1", &["echo@dev"], 1_000))
            .await
            .unwrap();
        let reaped = store.reap_unhealthy_cells(1_500, 2_000).await.unwrap();
        assert_eq!(reaped, vec!["cell-1".to_string()]);
        assert!(store.list_routes().await.unwrap().is_empty());
        let cell = store.get_cell("cell-1").await.unwrap().unwrap();
        assert!(!cell.healthy);
        assert!(cell.endpoints.is_empty());
        assert!(
            store
                .resolve_route("echo@dev", 2_000, 0)
                .await
                .unwrap()
                .is_none()
        );

        // Re-registering increments the cell epoch.
        let cell = store
            .upsert_cell_heartbeat(&heartbeat("cell-1", &["echo@dev"], 2_100))
            .await
            .unwrap();
        assert!(cell.healthy);
        assert_eq!(cell.epoch, 2);
    }

    #[tokio::test]
    async fn leases_can_be_revoked_by_id_or_endpoint() {
        let store = SqliteStore::open_in_memory().await.unwrap();
        let lease = LeaseGrant {
            lease_id: "lease_1".into(),
            endpoint_id: "echo@dev".into(),
            cell_id: "cell-1".into(),
            subject: "client-a".into(),
            epoch: 1,
            issued_at_unix_ms: 1_000,
            expires_at_unix_ms: 5_000,
        };
        store.insert_lease(&lease).await.unwrap();
        assert_eq!(store.count_active_leases(2_000).await.unwrap(), 1);
        assert!(store.revoke_lease("lease_1", "test", 2_000).await.unwrap());
        assert!(!store.revoke_lease("lease_1", "test", 2_100).await.unwrap());
        let stored = store.get_lease("lease_1").await.unwrap().unwrap();
        assert_eq!(stored.revoked_at_unix_ms, Some(2_000));
        assert_eq!(store.count_active_leases(2_000).await.unwrap(), 0);

        let lease2 = LeaseGrant {
            lease_id: "lease_2".into(),
            endpoint_id: "echo@dev".into(),
            ..lease.clone()
        };
        let lease3 = LeaseGrant {
            lease_id: "lease_3".into(),
            endpoint_id: "other@dev".into(),
            ..lease
        };
        store.insert_lease(&lease2).await.unwrap();
        store.insert_lease(&lease3).await.unwrap();
        let revoked = store
            .revoke_endpoint_leases("echo@dev", "endpoint_revoke", 3_000)
            .await
            .unwrap();
        assert_eq!(revoked, 1);
        assert!(
            store
                .get_lease("lease_2")
                .await
                .unwrap()
                .unwrap()
                .revoked_at_unix_ms
                .is_some()
        );
        assert!(
            store
                .get_lease("lease_3")
                .await
                .unwrap()
                .unwrap()
                .revoked_at_unix_ms
                .is_none()
        );
        assert_eq!(store.count_revocations().await.unwrap(), 2);
    }
}
