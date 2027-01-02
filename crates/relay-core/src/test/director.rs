#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use relay_store::{LeaseRecord, RouteRecord, RouteResolution, SqliteStore, StoreFuture};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

struct CountingStore {
    inner: SqliteStore,
    pings: AtomicUsize,
    fail_ping: AtomicBool,
}

impl RelayStore for CountingStore {
    fn upsert_cell_heartbeat<'a>(&'a self, hb: &'a CellHeartbeat) -> StoreFuture<'a, CellRecord> {
        self.inner.upsert_cell_heartbeat(hb)
    }

    fn upsert_cell_heartbeat_with_healthy_after<'a>(
        &'a self,
        hb: &'a CellHeartbeat,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, CellRecord> {
        self.inner
            .upsert_cell_heartbeat_with_healthy_after(hb, healthy_after_ms)
    }

    fn reap_unhealthy_cells<'a>(
        &'a self,
        cutoff_ms: u64,
        now_ms: u64,
    ) -> StoreFuture<'a, Vec<String>> {
        self.inner.reap_unhealthy_cells(cutoff_ms, now_ms)
    }

    fn list_cells(&self) -> StoreFuture<'_, Vec<CellRecord>> {
        self.inner.list_cells()
    }

    fn get_cell<'a>(&'a self, cell_id: &'a str) -> StoreFuture<'a, Option<CellRecord>> {
        self.inner.get_cell(cell_id)
    }

    fn set_cell_drain_state<'a>(
        &'a self,
        cell_id: &'a str,
        draining: bool,
        drain_deadline_ms: Option<u64>,
        now_ms: u64,
    ) -> StoreFuture<'a, Option<CellRecord>> {
        self.inner
            .set_cell_drain_state(cell_id, draining, drain_deadline_ms, now_ms)
    }

    fn list_routes(&self) -> StoreFuture<'_, Vec<RouteRecord>> {
        self.inner.list_routes()
    }

    fn get_route<'a>(&'a self, endpoint_id: &'a str) -> StoreFuture<'a, Option<RouteRecord>> {
        self.inner.get_route(endpoint_id)
    }

    fn assign_route<'a>(
        &'a self,
        endpoint_id: &'a str,
        now_ms: u64,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, Option<RouteResolution>> {
        self.inner
            .assign_route(endpoint_id, now_ms, healthy_after_ms)
    }

    fn sync_cell_routes<'a>(
        &'a self,
        cell_id: &'a str,
        endpoints: &'a [String],
        now_ms: u64,
    ) -> StoreFuture<'a, ()> {
        self.inner.sync_cell_routes(cell_id, endpoints, now_ms)
    }

    fn resolve_route<'a>(
        &'a self,
        endpoint_id: &'a str,
        now_ms: u64,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, Option<RouteResolution>> {
        self.inner
            .resolve_route(endpoint_id, now_ms, healthy_after_ms)
    }

    fn insert_lease<'a>(&'a self, lease: &'a relay_proto::LeaseGrant) -> StoreFuture<'a, ()> {
        self.inner.insert_lease(lease)
    }

    fn get_lease<'a>(&'a self, lease_id: &'a str) -> StoreFuture<'a, Option<LeaseRecord>> {
        self.inner.get_lease(lease_id)
    }

    fn revoke_lease<'a>(
        &'a self,
        lease_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, bool> {
        self.inner.revoke_lease(lease_id, reason, now_ms)
    }

    fn revoke_endpoint_leases<'a>(
        &'a self,
        endpoint_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, u64> {
        self.inner
            .revoke_endpoint_leases(endpoint_id, reason, now_ms)
    }

    fn count_active_leases<'a>(&'a self, now_ms: u64) -> StoreFuture<'a, u64> {
        self.inner.count_active_leases(now_ms)
    }

    fn cleanup_expired_leases<'a>(
        &'a self,
        now_ms: u64,
        retention_ms: u64,
    ) -> StoreFuture<'a, u64> {
        self.inner.cleanup_expired_leases(now_ms, retention_ms)
    }

    fn checkpoint_wal(&self, mode: WalCheckpointMode) -> StoreFuture<'_, ()> {
        self.inner.checkpoint_wal(mode)
    }

    fn list_active_leases<'a>(&'a self, now_ms: u64) -> StoreFuture<'a, Vec<LeaseRecord>> {
        self.inner.list_active_leases(now_ms)
    }

    fn count_revocations(&self) -> StoreFuture<'_, u64> {
        self.inner.count_revocations()
    }

    fn ping(&self) -> StoreFuture<'_, ()> {
        self.pings.fetch_add(1, Ordering::SeqCst);
        if self.fail_ping.load(Ordering::SeqCst) {
            return Box::pin(async {
                Err(StoreError::Config("simulated ping failure".to_owned()))
            });
        }
        self.inner.ping()
    }
}

fn test_director(store: Arc<dyn RelayStore>) -> Arc<DirectorState> {
    let dir = tempfile::tempdir().expect("tempdir");
    let authority = TokenAuthority::load_or_generate(dir.path()).expect("authority");
    let mut config = DirectorConfig::from_server_config(
        &crate::config::ServerConfig::default()
            .with_role(crate::config::Role::Director)
            .with_cell_timeout_ms(1_000),
    );
    config.internal_secret = "test-secret".to_owned();
    config.lease_ttl_secs = 60;
    Arc::new(DirectorState {
        config,
        store,
        authority: Arc::new(authority),
        metrics: Arc::new(Metrics::default()),
        http: reqwest::Client::new(),
        ready_cache: tokio::sync::Mutex::new(ReadyState::default()),
    })
}

#[test]
fn effective_drain_deadline_defaults_clamps_and_allows_zero() {
    let max = crate::config::MAX_DRAIN_MAX_DEADLINE_MS;
    assert_eq!(effective_drain_deadline_ms(None, 30_000, max), 30_000);
    assert_eq!(effective_drain_deadline_ms(Some(0), 30_000, max), 0);
    assert_eq!(effective_drain_deadline_ms(Some(1_500), 30_000, max), 1_500);
    assert_eq!(
        effective_drain_deadline_ms(Some(u64::MAX), 30_000, max),
        max
    );
    assert_eq!(effective_drain_deadline_ms(None, u64::MAX, max), max);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn readyz_probe_is_cached_and_singleflighted_for_success_and_failure() {
    let inner = SqliteStore::open_in_memory().await.expect("sqlite store");
    let counting = Arc::new(CountingStore {
        inner,
        pings: AtomicUsize::new(0),
        fail_ping: AtomicBool::new(false),
    });
    let state = test_director(counting.clone());

    state.check_ready().await.expect("first readiness probe");
    assert_eq!(counting.pings.load(Ordering::SeqCst), 1);

    let mut tasks = Vec::new();
    for _ in 0..32 {
        let state = Arc::clone(&state);
        tasks.push(tokio::spawn(async move { state.check_ready().await }));
    }
    for task in tasks {
        task.await.expect("probe join").expect("cached ready");
    }
    assert_eq!(
        counting.pings.load(Ordering::SeqCst),
        1,
        "concurrent /readyz probes must share one cached store ping"
    );

    let ready_cache_ttl = Duration::from_millis(state.config.readyz_cache_ttl_ms);
    tokio::time::sleep(ready_cache_ttl + Duration::from_millis(25)).await;
    counting.fail_ping.store(true, Ordering::SeqCst);
    let mut failing_tasks = Vec::new();
    for _ in 0..32 {
        let state = Arc::clone(&state);
        failing_tasks.push(tokio::spawn(async move { state.check_ready().await }));
    }
    for task in failing_tasks {
        assert!(
            task.await.expect("probe join").is_err(),
            "failing store must report unready"
        );
    }
    assert_eq!(
        counting.pings.load(Ordering::SeqCst),
        2,
        "concurrent failing probes must share one singleflight ping"
    );
    assert!(state.check_ready().await.is_err());
    assert_eq!(
        counting.pings.load(Ordering::SeqCst),
        2,
        "negative readiness result must be cached within the TTL"
    );

    tokio::time::sleep(ready_cache_ttl + Duration::from_millis(25)).await;
    counting.fail_ping.store(false, Ordering::SeqCst);
    state
        .check_ready()
        .await
        .expect("recovered readiness probe");
    assert_eq!(counting.pings.load(Ordering::SeqCst), 3);
}
