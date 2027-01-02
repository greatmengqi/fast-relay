#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable,
    dead_code
)]

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use relay_proto::{
    ActiveLease, LeaseGrant, LeaseKind, SeatChange, SeatChangeKind, SeatFeed, SeatState, SeatView,
};
use relay_store::{
    AssignInput, AssignOutcome, CellHeartbeat, HeartbeatOutcome, PoolSettings, PostgresStore,
    RelayStore, SqliteStore,
};

pub const POSTGRES_URL_VAR: &str = "FAST_RELAY_TEST_POSTGRES_URL";
/// Heartbeats at or after this are healthy in every test.
pub const HEALTHY_AFTER: u64 = 1_000;
pub const NOW: u64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Backend {
    Sqlite,
    Postgres,
}

pub enum Opened {
    Sqlite(Arc<SqliteStore>),
    Postgres(Arc<PostgresStore>),
}

pub struct TestStore {
    pub backend: Backend,
    pub opened: Opened,
    pub store: Arc<dyn RelayStore>,
    /// Connection URL of this test's private PostgreSQL database.
    pub url: Option<String>,
}

impl TestStore {
    pub fn operations(&self) -> u64 {
        match &self.opened {
            Opened::Sqlite(store) => store.backend().operations(),
            Opened::Postgres(store) => store.backend().operations(),
        }
    }

    pub fn postgres(&self) -> &Arc<PostgresStore> {
        match &self.opened {
            Opened::Postgres(store) => store,
            Opened::Sqlite(_) => panic!("not a PostgreSQL store"),
        }
    }
}

/// Admin URL of the PostgreSQL server the ignored tests run against.
pub fn postgres_admin_url() -> String {
    std::env::var(POSTGRES_URL_VAR).unwrap_or_else(|_| {
        panic!("{POSTGRES_URL_VAR} must point at a PostgreSQL server for the ignored tests")
    })
}

static DATABASE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Creates a private database on the test server and returns its URL.
pub async fn fresh_postgres_database() -> String {
    use sqlx::Connection as _;
    let admin = postgres_admin_url();
    let name = format!(
        "fr_{}_{}_{}",
        std::process::id(),
        relay_proto::now_unix_ms(),
        DATABASE_SEQ.fetch_add(1, Ordering::SeqCst)
    );
    let mut conn = sqlx::PgConnection::connect(&admin)
        .await
        .expect("connect to test postgres");
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut conn)
        .await
        .expect("create test database");
    conn.close().await.expect("close admin connection");
    let (base, _) = admin
        .rsplit_once('/')
        .expect("admin url has a database path");
    format!("{base}/{name}")
}

pub async fn open(backend: Backend) -> TestStore {
    match backend {
        Backend::Sqlite => {
            let store = Arc::new(SqliteStore::in_memory().await.expect("open sqlite"));
            TestStore {
                backend,
                store: store.clone(),
                opened: Opened::Sqlite(store),
                url: None,
            }
        }
        Backend::Postgres => {
            let url = fresh_postgres_database().await;
            let store = Arc::new(
                PostgresStore::connect(&url, &PoolSettings::default())
                    .await
                    .expect("open postgres"),
            );
            TestStore {
                backend,
                store: store.clone(),
                opened: Opened::Postgres(store),
                url: Some(url),
            }
        }
    }
}

pub fn seat(endpoint: &str, route_epoch: Option<u64>, generation: u64, joined_at: u64) -> SeatView {
    SeatView {
        endpoint_id: endpoint.to_owned(),
        route_epoch,
        generation,
        state: SeatState::Active,
        joined_at_unix_ms: joined_at,
        host_public_key: "ab".repeat(32),
    }
}

/// A Cell's own seat log, as the real Cell keeps it.
pub struct FakeCell {
    pub id: String,
    pub incarnation: String,
    pub seq: u64,
    pub seats: BTreeMap<String, SeatView>,
    pub pending: Vec<SeatChange>,
    pub generation: u64,
    pub capacity: u32,
    pub max_hosts: u32,
    pub active_splices: u32,
    pub ready: bool,
    pub active_leases: Vec<ActiveLease>,
}

impl FakeCell {
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            incarnation: format!("{id}-inc-1"),
            seq: 0,
            seats: BTreeMap::new(),
            pending: Vec::new(),
            generation: 0,
            capacity: 1_024,
            max_hosts: 1_000,
            active_splices: 0,
            ready: true,
            active_leases: Vec::new(),
        }
    }

    pub fn restart(&mut self, incarnation: &str) {
        self.incarnation = incarnation.to_owned();
        self.seq = 0;
        self.seats.clear();
        self.pending.clear();
    }

    fn record(&mut self, kind: SeatChangeKind, seat: SeatView, close_code: Option<u16>) {
        self.seq += 1;
        self.pending.push(SeatChange {
            seq: self.seq,
            kind,
            seat,
            close_code,
        });
    }

    pub fn join(&mut self, endpoint: &str, route_epoch: Option<u64>, joined_at: u64) -> u64 {
        self.generation += 1;
        let seat = seat(endpoint, route_epoch, self.generation, joined_at);
        self.seats.insert(endpoint.to_owned(), seat.clone());
        self.record(SeatChangeKind::Join, seat, None);
        self.generation
    }

    pub fn leave(&mut self, endpoint: &str) {
        if let Some(seat) = self.seats.remove(endpoint) {
            self.record(SeatChangeKind::Leave, seat, Some(1000));
        }
    }

    pub fn set_state(&mut self, endpoint: &str, state: SeatState) {
        let Some(seat) = self.seats.get_mut(endpoint) else {
            return;
        };
        seat.state = state;
        let (seat, kind) = (
            seat.clone(),
            match state {
                SeatState::Active => SeatChangeKind::Active,
                SeatState::DrainOnly => SeatChangeKind::DrainOnly,
            },
        );
        self.record(kind, seat, None);
    }

    pub fn heartbeat(&self, now_ms: u64, full: bool) -> CellHeartbeat {
        CellHeartbeat {
            cell_id: self.id.clone(),
            advertise_url: format!("ws://{}.test:9000", self.id),
            internal_url: format!("http://{}.test:9000", self.id),
            capacity: NonZeroU32::new(self.capacity).expect("capacity"),
            max_hosts: NonZeroU32::new(self.max_hosts).expect("max_hosts"),
            active_splices: self.active_splices,
            ready: self.ready,
            seats: SeatFeed {
                incarnation: self.incarnation.clone(),
                seq: self.seq,
                full: full.then(|| self.seats.values().cloned().collect()),
                changes: if full {
                    Vec::new()
                } else {
                    self.pending.clone()
                },
            },
            active_leases: self.active_leases.clone(),
            now_ms,
        }
    }

    /// Sends pending changes, falling back to a snapshot when the Director asks for one.
    pub async fn beat(&mut self, store: &dyn RelayStore, now_ms: u64) -> HeartbeatOutcome {
        let mut outcome = store
            .heartbeat(&self.heartbeat(now_ms, false))
            .await
            .expect("heartbeat");
        if outcome.seat_resync_required {
            outcome = store
                .heartbeat(&self.heartbeat(now_ms, true))
                .await
                .expect("snapshot");
            assert!(
                !outcome.seat_resync_required,
                "a snapshot must always apply"
            );
        }
        self.pending.clear();
        outcome
    }
}

/// Registers `ids` as healthy general Cells.
pub async fn cells(store: &dyn RelayStore, ids: &[&str]) -> Vec<FakeCell> {
    let mut cells: Vec<FakeCell> = ids.iter().map(|id| FakeCell::new(id)).collect();
    for cell in &mut cells {
        cell.beat(store, NOW).await;
    }
    cells
}

static LEASE_SEQ: AtomicU64 = AtomicU64::new(0);

pub fn assign_input(endpoint: &str, reconnect: bool, now_ms: u64) -> AssignInput {
    AssignInput {
        endpoint_id: endpoint.to_owned(),
        subject: "host".to_owned(),
        reconnect,
        lease_id: format!("ticket_{}", LEASE_SEQ.fetch_add(1, Ordering::SeqCst)),
        ticket_ttl_ms: 60_000,
        now_ms,
        healthy_after_ms: HEALTHY_AFTER,
    }
}

pub async fn assign(
    store: &dyn RelayStore,
    endpoint: &str,
    reconnect: bool,
    now_ms: u64,
) -> AssignOutcome {
    store
        .assign_route(&assign_input(endpoint, reconnect, now_ms))
        .await
        .expect("assign")
}

/// Cell id and epoch of a successful placement.
pub fn placed(outcome: &AssignOutcome) -> (String, u64, bool) {
    match outcome {
        AssignOutcome::Assigned {
            placement, moved, ..
        } => (placement.cell_id.clone(), placement.epoch, *moved),
        AssignOutcome::NoCellAvailable | AssignOutcome::CapacityExhausted => {
            panic!("expected a placement, got {outcome:?}")
        }
    }
}

pub fn splice_lease(
    id: &str,
    endpoint: &str,
    cell: &str,
    epoch: u64,
    issued: u64,
    ttl: u64,
) -> LeaseGrant {
    LeaseGrant {
        lease_id: id.to_owned(),
        kind: LeaseKind::Splice,
        endpoint_id: endpoint.to_owned(),
        cell_id: cell.to_owned(),
        subject: "dialer".to_owned(),
        epoch,
        issued_at_unix_ms: issued,
        expires_at_unix_ms: issued + ttl,
    }
}
