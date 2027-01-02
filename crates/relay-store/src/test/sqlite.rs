#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::sync::Arc;

use super::*;
use crate::WalCheckpointMode;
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
        cell_incarnation: format!("inc-{cell_id}"),
        ready: true,
        active_lease_ids: Vec::new(),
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

#[tokio::test]
async fn embedded_migrations_are_versioned_once() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("migrations.sqlite");
    let first = SqliteStore::open(&path).await.unwrap();
    drop(first);
    let reopened = SqliteStore::open(&path).await.unwrap();
    let applied: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM _sqlx_migrations")
        .fetch_one(reopened.pool())
        .await
        .unwrap();
    assert_eq!(applied, 4);
    let version: i64 =
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations ORDER BY version DESC LIMIT 1")
            .fetch_one(reopened.pool())
            .await
            .unwrap();
    assert_eq!(version, 4);
}

#[tokio::test]
async fn expired_leases_are_cleaned_up_with_retention() {
    let store = SqliteStore::open_in_memory().await.unwrap();
    let expired = LeaseGrant {
        lease_id: "lease_expired".into(),
        endpoint_id: "echo@dev".into(),
        cell_id: "cell-1".into(),
        subject: "client".into(),
        epoch: 1,
        issued_at_unix_ms: 1_000,
        expires_at_unix_ms: 5_000,
    };
    let active = LeaseGrant {
        lease_id: "lease_active".into(),
        expires_at_unix_ms: 20_000,
        ..expired.clone()
    };
    let revoked = LeaseGrant {
        lease_id: "lease_revoked".into(),
        expires_at_unix_ms: 20_000,
        ..expired.clone()
    };
    store.insert_lease(&expired).await.unwrap();
    store.insert_lease(&active).await.unwrap();
    store.insert_lease(&revoked).await.unwrap();
    assert!(
        store
            .revoke_lease("lease_revoked", "test", 6_000)
            .await
            .unwrap()
    );

    assert_eq!(
        store.cleanup_expired_leases(6_000, 60_000).await.unwrap(),
        1
    );
    assert!(store.get_lease("lease_expired").await.unwrap().is_none());
    assert!(store.get_lease("lease_active").await.unwrap().is_some());
    assert!(store.get_lease("lease_revoked").await.unwrap().is_some());

    assert_eq!(
        store.cleanup_expired_leases(70_000, 60_000).await.unwrap(),
        2
    );
    assert!(store.get_lease("lease_active").await.unwrap().is_none());
    assert!(store.get_lease("lease_revoked").await.unwrap().is_none());
}

#[tokio::test]
async fn wal_checkpoint_runs_in_passive_and_truncate_modes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("checkpoint.sqlite");
    let store = SqliteStore::open(&path).await.unwrap();
    store
        .upsert_cell_heartbeat(&heartbeat("cell-1", &["echo@dev"], 1_000))
        .await
        .unwrap();
    store
        .checkpoint_wal(WalCheckpointMode::Passive)
        .await
        .unwrap();
    store
        .checkpoint_wal(WalCheckpointMode::Truncate)
        .await
        .unwrap();
    let cell = store.get_cell("cell-1").await.unwrap().unwrap();
    assert!(cell.healthy);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_heartbeat_resolve_and_lease_writes_do_not_lock() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("stress.sqlite");
    let store = Arc::new(SqliteStore::open(&path).await.unwrap());
    store
        .upsert_cell_heartbeat(&heartbeat("cell-1", &["echo@dev", "echo2@dev"], 1_000))
        .await
        .unwrap();

    let mut tasks = Vec::new();
    for _ in 0..4_u32 {
        let store = Arc::clone(&store);
        tasks.push(tokio::spawn(async move {
            for beat in 0..40_u64 {
                store
                    .upsert_cell_heartbeat(&heartbeat(
                        "cell-1",
                        &["echo@dev", "echo2@dev"],
                        1_000 + beat,
                    ))
                    .await
                    .unwrap();
            }
        }));
    }
    for worker in 0..16_u32 {
        let store = Arc::clone(&store);
        tasks.push(tokio::spawn(async move {
            for index in 0..40_u64 {
                let resolution = store.resolve_route("echo@dev", 2_000, 0).await.unwrap();
                assert!(resolution.is_some());
                let lease = LeaseGrant {
                    lease_id: format!("lease-{worker}-{index}"),
                    endpoint_id: "echo@dev".into(),
                    cell_id: "cell-1".into(),
                    subject: "stress".into(),
                    epoch: 1,
                    issued_at_unix_ms: 2_000,
                    expires_at_unix_ms: 5_000,
                };
                store.insert_lease(&lease).await.unwrap();
            }
        }));
    }
    for task in tasks {
        task.await.unwrap();
    }
    assert_eq!(store.count_active_leases(3_000).await.unwrap(), 16_u64 * 40);
    assert_eq!(
        store.cleanup_expired_leases(6_000, 60_000).await.unwrap(),
        640
    );
    assert_eq!(store.count_active_leases(3_000).await.unwrap(), 0);
    store
        .checkpoint_wal(WalCheckpointMode::Truncate)
        .await
        .unwrap();
}
