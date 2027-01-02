#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Randomized walks that hold the store to the invariants of `spec/tla`.
//!
//! Each walk drives the public store API with a reproducible sequence of
//! operations, keeps its own small account of what happened, and checks after
//! every step the properties the TLA+ models prove of the protocol. A change
//! that makes the store drift from a model fails the walk that names it.

mod support;

use std::collections::{BTreeMap, BTreeSet};

use relay_proto::{ActiveLease, AdmissionMembership, CellAdmissionState, LeaseKind, LeaseVerdict};
use relay_store::{
    AdmissionChange, AdmissionError, AssignOutcome, DrainChange, MaintenancePolicy, RelayStore,
    ResolveOutcome, StoreError, admission,
};
use support::*;

macro_rules! walks {
    ($($name:ident),* $(,)?) => {
        mod sqlite {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            async fn $name() {
                for seed in super::SEEDS {
                    super::$name(super::open(super::Backend::Sqlite).await, seed).await;
                }
            })*
        }
        mod postgres {
            $(#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
            #[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
            async fn $name() {
                for seed in super::SEEDS {
                    super::$name(super::open(super::Backend::Postgres).await, seed).await;
                }
            })*
        }
    };
}

walks!(
    routes_keep_the_invariants_of_route_epoch_fencing,
    drain_decisions_keep_the_generation_order_of_cell_evacuation,
    reconciliation_keeps_the_invariants_of_revoke_convergence,
    selector_changes_keep_the_invariants_of_admission_selector_cas,
);

/// Seeds of the walks. A failure prints its seed and step.
const SEEDS: [u64; 4] = [1, 0x5eed, 0xfa57_4e1a, 0x0123_4567_89ab_cdef];
/// Steps per seed.
const STEPS: usize = 250;
/// A Cell whose last heartbeat is older than this is not live.
const CELL_TIMEOUT_MS: u64 = 1_000;
/// Longer than any walk runs.
const LONG_LEASE_MS: u64 = 3_600_000;

/// xorshift64*: reproducible, and no dependency for the tests to carry.
struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, bound: u64) -> u64 {
        self.next() % bound
    }

    fn index(&mut self, len: usize) -> usize {
        usize::try_from(self.below(len as u64)).unwrap()
    }

    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

// ---------------------------------------------------------------------------
// RouteEpochFencing.tla
// ---------------------------------------------------------------------------

struct RouteWalk {
    now: u64,
    cells: Vec<FakeCell>,
    alive: Vec<bool>,
    last_beat: Vec<u64>,
    draining: Vec<bool>,
    /// Route of each endpoint as last listed.
    routes: BTreeMap<String, (String, u64)>,
    /// Highest epoch issued for each endpoint: the model's `highWater`.
    high: BTreeMap<String, u64>,
    /// The Cell each issued epoch names: `EpochNamesOneCell`.
    owners: BTreeMap<(String, u64), String>,
    /// Every ticket ever issued, stale ones included.
    tickets: Vec<(String, String, u64)>,
    /// Every lease ever issued: `(id, endpoint, cell, epoch)`.
    leases: Vec<(String, String, String, u64)>,
}

impl RouteWalk {
    fn healthy_after(&self) -> u64 {
        self.now.saturating_sub(CELL_TIMEOUT_MS)
    }

    fn live(&self, cell: usize) -> bool {
        self.last_beat[cell] > 0 && self.last_beat[cell] >= self.healthy_after()
    }

    fn cell_index(&self, id: &str) -> usize {
        self.cells.iter().position(|cell| cell.id == id).unwrap()
    }

    /// One heartbeat; a seat the answer fences is closed, as a Cell closes it.
    async fn beat(&mut self, store: &dyn RelayStore, cell: usize) -> Vec<(String, u64)> {
        let outcome = self.cells[cell].beat(store, self.now).await;
        self.last_beat[cell] = self.now;
        let fenced: Vec<(String, u64)> = outcome
            .fenced_seats
            .iter()
            .map(|seat| (seat.endpoint_id.clone(), seat.generation))
            .collect();
        for (endpoint, generation) in &fenced {
            let holds = self.cells[cell]
                .seats
                .get(endpoint)
                .is_some_and(|seat| seat.generation == *generation);
            if holds {
                self.cells[cell].leave(endpoint);
            }
        }
        fenced
    }

    /// `MonotonicEpoch`, `RouteWithinHighWater`, `EpochNamesOneCell`, and no
    /// Cell above its `max_hosts`.
    async fn check(&mut self, store: &dyn RelayStore, at: &str) {
        let listed: BTreeMap<String, (String, u64)> = store
            .list_routes()
            .await
            .unwrap()
            .into_iter()
            .map(|route| (route.endpoint_id, (route.cell_id, route.epoch)))
            .collect();
        for (endpoint, (cell, epoch)) in &listed {
            let high = self.high.get(endpoint).copied().unwrap_or(0);
            assert!(
                *epoch <= high,
                "{at}: route of {endpoint} at {epoch}, above every epoch issued ({high})"
            );
            if let Some((before_cell, before_epoch)) = self.routes.get(endpoint) {
                assert!(epoch >= before_epoch, "{at}: epoch of {endpoint} fell");
                assert!(
                    cell == before_cell || epoch > before_epoch,
                    "{at}: {endpoint} changed Cell without a higher epoch"
                );
            }
            assert_eq!(
                self.owners.get(&(endpoint.clone(), *epoch)),
                Some(cell),
                "{at}: epoch {epoch} of {endpoint} names two Cells"
            );
        }
        self.routes = listed;
        for cell in store.list_cells().await.unwrap() {
            assert!(
                cell.assigned_routes <= cell.max_hosts,
                "{at}: {} holds {} hosts, takes {}",
                cell.cell_id,
                cell.assigned_routes,
                cell.max_hosts
            );
        }
    }
}

impl RouteWalk {
    /// A host asks where to go: `assign_route` against `keeps_placement` and `choose_cell`.
    async fn ask(&mut self, store: &dyn RelayStore, endpoint: &str, reconnect: bool, at: &str) {
        let mut input = assign_input(endpoint, reconnect, self.now);
        input.healthy_after_ms = self.healthy_after();
        let current = self.routes.get(endpoint).cloned();
        let high = self.high.get(endpoint).copied().unwrap_or(0);
        let stays = current.as_ref().is_some_and(|(cell, _)| {
            let cell = self.cell_index(cell);
            !reconnect || (self.live(cell) && !self.draining[cell])
        });
        let loads: BTreeMap<String, u32> = store
            .list_cells()
            .await
            .unwrap()
            .into_iter()
            .map(|cell| (cell.cell_id, cell.assigned_routes))
            .collect();
        let admissible: Vec<usize> = (0..self.cells.len())
            .filter(|cell| self.live(*cell) && !self.draining[*cell])
            .filter(|cell| {
                current
                    .as_ref()
                    .is_none_or(|(id, _)| *id != self.cells[*cell].id)
            })
            .collect();
        let roomy: Vec<usize> = admissible
            .iter()
            .copied()
            .filter(|cell| loads[&self.cells[*cell].id] < self.cells[*cell].max_hosts)
            .collect();
        match store.assign_route(&input).await.unwrap() {
            AssignOutcome::Assigned {
                placement, moved, ..
            } => {
                let placed = (placement.cell_id.clone(), placement.epoch);
                if stays {
                    assert_eq!((Some(placed), moved), (current, false), "{at}");
                } else {
                    // A move mints exactly the next epoch, on the least loaded Cell with room.
                    assert!(moved, "{at}");
                    assert_eq!(placement.epoch, high + 1, "{at}");
                    let chosen = self.cell_index(&placement.cell_id);
                    assert!(roomy.contains(&chosen), "{at}: placed on {}", placed.0);
                    let least = roomy.iter().map(|cell| loads[&self.cells[*cell].id]).min();
                    assert_eq!(Some(loads[&placement.cell_id]), least, "{at}");
                }
                let owner = self
                    .owners
                    .entry((endpoint.to_owned(), placement.epoch))
                    .or_insert_with(|| placement.cell_id.clone());
                assert_eq!(*owner, placement.cell_id, "{at}: one epoch, two Cells");
                self.high
                    .insert(endpoint.to_owned(), high.max(placement.epoch));
                self.tickets
                    .push((endpoint.to_owned(), placement.cell_id, placement.epoch));
            }
            AssignOutcome::NoCellAvailable => {
                assert!(!stays && admissible.is_empty(), "{at}");
            }
            AssignOutcome::CapacityExhausted => {
                assert!(!stays && !admissible.is_empty() && roomy.is_empty(), "{at}");
            }
        }
    }

    /// A host takes a seat with a ticket, possibly one of a placement that moved on.
    async fn take_seat(&mut self, store: &dyn RelayStore, ticket: usize, at: &str) {
        let (endpoint, cell_id, epoch) = self.tickets[ticket].clone();
        let cell = self.cell_index(&cell_id);
        if !self.alive[cell] {
            return;
        }
        let generation = self.cells[cell].join(&endpoint, Some(epoch), self.now);
        let route = self.routes.get(&endpoint).cloned();
        let high = self.high[&endpoint];
        let fenced = self.beat(store, cell).await;
        // join_effects: the seat is where the endpoint is, or takes a route
        // that is gone and not outranked; anything else is fenced.
        let here = match &route {
            Some((route_cell, route_epoch)) => {
                (route_cell.as_str(), *route_epoch) == (cell_id.as_str(), epoch)
                    || *route_epoch < epoch
            }
            None => high <= epoch,
        };
        assert_eq!(
            fenced.contains(&(endpoint, generation)),
            !here,
            "{at}: seat ({cell_id}, {epoch}) against route {route:?}"
        );
    }

    /// A Cell dies, or comes back as a new process.
    async fn toggle_cell(&mut self, store: &dyn RelayStore, cell: usize) {
        self.alive[cell] = !self.alive[cell];
        if self.alive[cell] {
            let incarnation = format!("{}-at-{}", self.cells[cell].id, self.now);
            self.cells[cell].restart(&incarnation);
            self.beat(store, cell).await;
        }
    }

    /// An operator drains or undrains a Cell.
    async fn toggle_drain(&mut self, store: &dyn RelayStore, cell: usize) {
        let change = if self.draining[cell] {
            DrainChange::Undrain
        } else {
            DrainChange::Drain { deadline_ms: None }
        };
        let id = self.cells[cell].id.clone();
        store.set_cell_drain(&id, change, self.now).await.unwrap();
        self.draining[cell] = !self.draining[cell];
    }

    /// A dialer resolves the endpoint and is issued a lease that outlives the walk.
    async fn resolve(&mut self, store: &dyn RelayStore, endpoint: &str, id: String, at: &str) {
        let ResolveOutcome::Placed(placement) = store
            .resolve_route(endpoint, self.healthy_after())
            .await
            .unwrap()
        else {
            return;
        };
        let placed = (placement.cell_id, placement.epoch);
        assert_eq!(self.routes.get(endpoint), Some(&placed), "{at}");
        let grant = splice_lease(&id, endpoint, &placed.0, placed.1, self.now, LONG_LEASE_MS);
        store.insert_lease(&grant).await.unwrap();
        self.leases
            .push((id, endpoint.to_owned(), placed.0, placed.1));
    }

    /// A Cell presents a lease: `NoSplitBrainAdmission`. No lease of the walk
    /// expires, so a stale one is refused for its epoch or its Cell alone.
    async fn present(&mut self, store: &dyn RelayStore, lease: usize, at: &str) {
        let (id, endpoint, cell, epoch) = self.leases[lease].clone();
        let check = store
            .verify_lease(&id, LeaseKind::Splice, &endpoint, &cell, epoch, self.now)
            .await
            .unwrap();
        let route = self.routes.get(&endpoint);
        let expected = match route {
            Some((route_cell, route_epoch)) if *route_cell == cell && *route_epoch == epoch => {
                LeaseVerdict::Valid
            }
            Some((route_cell, _)) if *route_cell == cell => LeaseVerdict::EpochStale,
            Some(_) | None => LeaseVerdict::NotHere,
        };
        assert_eq!(
            check.verdict, expected,
            "{at}: a lease of ({cell}, {epoch}) against {route:?}"
        );
    }
}

async fn routes_keep_the_invariants_of_route_epoch_fencing(t: TestStore, seed: u64) {
    let store = t.store.as_ref();
    let mut rng = Rng::new(seed);
    let endpoints: Vec<String> = (0..4).map(|host| format!("host-{host}")).collect();
    let mut walk = RouteWalk {
        now: NOW,
        cells: Vec::new(),
        alive: vec![true; 3],
        last_beat: vec![0; 3],
        draining: vec![false; 3],
        routes: BTreeMap::new(),
        high: BTreeMap::new(),
        owners: BTreeMap::new(),
        tickets: Vec::new(),
        leases: Vec::new(),
    };
    for id in ["cell-a", "cell-b", "cell-c"] {
        let mut cell = FakeCell::new(id);
        cell.max_hosts = 2;
        walk.cells.push(cell);
    }
    for cell in 0..3 {
        walk.beat(store, cell).await;
    }

    for step in 0..STEPS {
        let at = format!("seed {seed:#x} step {step}");
        match rng.below(100) {
            // Time passes; the Cells that are up heartbeat.
            0..=24 => {
                walk.now += 1 + rng.below(400);
                for cell in 0..3 {
                    if walk.alive[cell] {
                        walk.beat(store, cell).await;
                    }
                }
            }
            25..=49 => {
                let endpoint = &endpoints[rng.index(endpoints.len())];
                walk.ask(store, endpoint, rng.chance(70), &at).await;
            }
            50..=64 if !walk.tickets.is_empty() => {
                walk.take_seat(store, rng.index(walk.tickets.len()), &at)
                    .await;
            }
            65..=72 => walk.toggle_cell(store, rng.index(3)).await,
            73..=78 => walk.toggle_drain(store, rng.index(3)).await,
            // Maintenance forgets the routes and seats of Cells that stayed away.
            79..=82 => {
                store
                    .maintain(&MaintenancePolicy {
                        now_ms: walk.now,
                        healthy_after_ms: walk.healthy_after(),
                        dead_cell_retention_ms: 3 * CELL_TIMEOUT_MS,
                        revocation_retention_ms: 3_600_000,
                    })
                    .await
                    .unwrap();
            }
            83..=90 => {
                let endpoint = &endpoints[rng.index(endpoints.len())];
                walk.resolve(store, endpoint, format!("lease-{seed:x}-{step}"), &at)
                    .await;
            }
            _ if !walk.leases.is_empty() => {
                walk.present(store, rng.index(walk.leases.len()), &at).await;
            }
            _ => {}
        }
        walk.check(store, &at).await;
    }
}

// ---------------------------------------------------------------------------
// CellEvacuation.tla: drain generations as the Store issues them
// ---------------------------------------------------------------------------

async fn drain_decisions_keep_the_generation_order_of_cell_evacuation(t: TestStore, seed: u64) {
    let store = t.store.clone();
    let mut rng = Rng::new(seed);
    let mut cell = FakeCell::new("cell-a");
    cell.beat(store.as_ref(), NOW).await;
    // Every decision made so far, by the generation the Store gave it.
    let mut decisions: BTreeMap<u64, (bool, Option<u64>)> = BTreeMap::from([(0, (false, None))]);
    let mut now = NOW;

    for step in 0..STEPS / 5 {
        let at = format!("seed {seed:#x} step {step}");
        now += 1 + rng.below(50);
        // One to three operators decide at once, through any Director.
        let changes: Vec<DrainChange> = (0..=rng.below(3))
            .map(|_| match rng.below(3) {
                0 => DrainChange::Undrain,
                1 => DrainChange::Drain { deadline_ms: None },
                _ => DrainChange::Drain {
                    deadline_ms: Some(now + rng.below(10_000)),
                },
            })
            .collect();
        let asked = changes.iter().map(|change| {
            let (store, change) = (store.clone(), *change);
            tokio::spawn(async move { store.set_cell_drain("cell-a", change, now).await })
        });
        let recorded = futures_util::future::join_all(asked).await;
        let newest_before = *decisions.keys().next_back().unwrap();
        for (change, record) in changes.iter().zip(recorded) {
            let record = record.unwrap().unwrap().unwrap();
            let wanted = match change {
                DrainChange::Drain { deadline_ms } => (true, *deadline_ms),
                DrainChange::Undrain => (false, None),
            };
            // The answer is the decision just made, under a generation of its own.
            assert_eq!((record.draining, record.drain_deadline_ms), wanted, "{at}");
            assert!(record.drain_generation > newest_before, "{at}");
            assert_eq!(
                decisions.insert(record.drain_generation, wanted),
                None,
                "{at}: generation {} was issued twice",
                record.drain_generation
            );
        }
        // Generations are dense, and a heartbeat is answered with the newest decision.
        let newest = *decisions.keys().next_back().unwrap();
        assert_eq!(newest, decisions.len() as u64 - 1, "{at}");
        let answer = cell.beat(store.as_ref(), now).await;
        assert_eq!(
            (
                answer.drain_generation,
                (answer.draining, answer.drain_deadline_ms)
            ),
            (newest, decisions[&newest]),
            "{at}"
        );
    }
}

// ---------------------------------------------------------------------------
// RevokeConvergence.tla
// ---------------------------------------------------------------------------

struct IssuedLease {
    id: String,
    endpoint: String,
    issued_stamp: u64,
    /// Position in the order things really happened.
    event: usize,
}

/// Directors' clocks differ by up to this much; a lease lives far longer.
const CLOCK_SKEW_MS: u64 = 200;
const LEASE_TTL_MS: u64 = 5_000;

async fn reconciliation_keeps_the_invariants_of_revoke_convergence(t: TestStore, seed: u64) {
    let store = t.store.as_ref();
    let mut rng = Rng::new(seed);
    let endpoints = ["host-a", "host-b"];
    let mut cell = FakeCell::new("cell-1");
    for endpoint in endpoints {
        cell.join(endpoint, None, NOW);
    }
    cell.beat(store, NOW).await;

    let mut now = NOW + 10 * CLOCK_SKEW_MS;
    let mut event = 0_usize;
    let mut leases: Vec<IssuedLease> = Vec::new();
    // Endpoint revocations as `(endpoint, event)`, and leases revoked by id.
    let mut endpoint_revocations: Vec<(String, usize)> = Vec::new();
    let mut revoked_ids: BTreeSet<String> = BTreeSet::new();
    let policy = |now_ms: u64, revocation_retention_ms: u64| MaintenancePolicy {
        now_ms,
        healthy_after_ms: now_ms.saturating_sub(CELL_TIMEOUT_MS),
        dead_cell_retention_ms: u64::MAX / 4,
        revocation_retention_ms,
    };

    for step in 0..STEPS {
        let at = format!("seed {seed:#x} step {step}");
        event += 1;
        // Whichever Director acts stamps the event with its own clock.
        let stamp = now + rng.below(2 * CLOCK_SKEW_MS + 1) - CLOCK_SKEW_MS;
        match rng.below(100) {
            0..=39 => {
                let endpoint = endpoints[rng.index(2)];
                let id = format!("lease-{seed:x}-{step}");
                store
                    .insert_lease(&splice_lease(
                        &id,
                        endpoint,
                        "cell-1",
                        1,
                        stamp,
                        LEASE_TTL_MS,
                    ))
                    .await
                    .unwrap();
                leases.push(IssuedLease {
                    id,
                    endpoint: endpoint.to_owned(),
                    issued_stamp: stamp,
                    event,
                });
            }
            40..=49 => {
                let endpoint = endpoints[rng.index(2)];
                store
                    .revoke_endpoint(endpoint, "walk", stamp)
                    .await
                    .unwrap();
                endpoint_revocations.push((endpoint.to_owned(), event));
            }
            50..=57 if !leases.is_empty() => {
                let id = leases[rng.index(leases.len())].id.clone();
                store.revoke_lease(&id, "walk", stamp).await.unwrap();
                revoked_ids.insert(id);
            }
            // Within a moment, or long enough for leases to expire and be purged.
            58..=79 => now += rng.below(3),
            80..=89 => now += LEASE_TTL_MS + rng.below(100_000),
            _ => {
                store.maintain(&policy(now, u64::MAX / 4)).await.unwrap();
            }
        }

        // What each revocation covers, from the order things happened in:
        // the lease named, and every lease of the endpoint that existed then.
        let covered: BTreeSet<&str> = leases
            .iter()
            .filter(|lease| {
                revoked_ids.contains(&lease.id)
                    || endpoint_revocations
                        .iter()
                        .any(|(endpoint, at)| *endpoint == lease.endpoint && lease.event < *at)
            })
            .map(|lease| lease.id.as_str())
            .collect();
        // Every splice is still running: the Cell lists them all.
        cell.active_leases = leases
            .iter()
            .map(|lease| ActiveLease {
                lease_id: lease.id.clone(),
                endpoint_id: lease.endpoint.clone(),
                issued_at_unix_ms: lease.issued_stamp,
            })
            .collect();
        let answer = cell.beat(store, now).await;
        let named: BTreeSet<&str> = answer
            .revoked_lease_ids
            .iter()
            .map(String::as_str)
            .collect();
        // NoFalseEvictionOfUnrevokedSplice and RevokedLeaseEventuallyClosed:
        // exactly the covered leases, whatever the stamps say.
        assert_eq!(named, covered, "{at}");

        // The Cell's check of a lease and the reconciliation never disagree.
        if let Some(lease) = leases.last() {
            let check = store
                .verify_lease(
                    &lease.id,
                    LeaseKind::Splice,
                    &lease.endpoint,
                    "cell-1",
                    1,
                    now,
                )
                .await
                .unwrap();
            assert!(
                check.verdict != LeaseVerdict::Valid || !covered.contains(lease.id.as_str()),
                "{at}: a covered lease is still judged valid"
            );
        }
    }

    // Past the retention window everything is forgotten, and nothing is named.
    let long_after = now + 10_000_000;
    cell.beat(store, long_after).await;
    store
        .maintain(&policy(long_after, 1_000_000))
        .await
        .unwrap();
    assert_eq!(store.count_revocations().await.unwrap(), 0);
    for lease in &leases {
        assert_eq!(
            store.get_lease(&lease.id).await.unwrap(),
            None,
            "{}",
            lease.id
        );
    }
    assert!(
        cell.beat(store, long_after + 1)
            .await
            .revoked_lease_ids
            .is_empty()
    );
}

// ---------------------------------------------------------------------------
// AdmissionSelectorCAS.tla
// ---------------------------------------------------------------------------

type Membership = BTreeMap<String, CellAdmissionState>;

fn wire(membership: &Membership) -> AdmissionMembership {
    let of = |state: CellAdmissionState| -> Vec<String> {
        membership
            .iter()
            .filter(|(_, held)| **held == state)
            .map(|(cell, _)| cell.clone())
            .collect()
    };
    AdmissionMembership {
        existing_only: of(CellAdmissionState::ExistingOnly),
        migration_only: of(CellAdmissionState::MigrationOnly),
        general: of(CellAdmissionState::General),
    }
}

const STATES: [CellAdmissionState; 3] = [
    CellAdmissionState::General,
    CellAdmissionState::ExistingOnly,
    CellAdmissionState::MigrationOnly,
];

/// A change as an operator sent it.
#[derive(Clone, PartialEq, Eq)]
struct Attempt {
    expected: u64,
    read: Membership,
    wanted: Membership,
}

const CELL_IDS: [&str; 3] = ["c1", "c2", "c3"];

/// The model's `generation`, `admission` and `selAttempt`, and what the walk
/// needs to know to predict the Store.
struct SelectorWalk {
    now: u64,
    generation: u64,
    membership: Membership,
    in_force: Option<String>,
    /// Memberships an operator may have read, with the generation they were read at.
    seen: Vec<(u64, Membership)>,
    /// Attempts whose intent was recorded.
    recorded: BTreeMap<String, Attempt>,
    /// Where each host is.
    hosts: BTreeMap<String, String>,
    /// The Cell that is down, if one is.
    down: Option<usize>,
}

impl SelectorWalk {
    fn live(&self, cell: &str) -> bool {
        self.down.is_none_or(|index| CELL_IDS[index] != cell)
    }

    /// A Cell's state is set directly: only before the first change.
    async fn set_directly(
        &mut self,
        store: &dyn RelayStore,
        cell: &str,
        state: CellAdmissionState,
        at: &str,
    ) {
        let result = store.set_cell_admission(cell, state, self.now).await;
        if self.generation == 0 {
            result.unwrap();
            self.membership.insert(cell.to_owned(), state);
            self.seen.push((0, self.membership.clone()));
        } else {
            assert!(
                matches!(
                    result,
                    Err(StoreError::Admission(AdmissionError::BoundaryActive))
                ),
                "{at}"
            );
        }
    }

    /// The refusals of `Submit` in the model, by the rule each stands for.
    fn refusals(&self, attempt: &Attempt) -> Vec<AdmissionError> {
        let reopens = self.generation > 0
            && self.membership.iter().any(|(cell, state)| {
                *state == CellAdmissionState::ExistingOnly
                    && attempt.wanted[cell] != CellAdmissionState::ExistingOnly
            });
        [
            (
                attempt.read != self.membership,
                AdmissionError::MembershipMismatch,
            ),
            (
                attempt.expected != self.generation,
                AdmissionError::GenerationMismatch,
            ),
            (reopens, AdmissionError::LegacyReenable),
        ]
        .into_iter()
        .filter_map(|(applies, refusal)| applies.then_some(refusal))
        .collect()
    }

    /// An operator sends a change: `SingleWinnerPerGeneration`,
    /// `ChangeReplacesWhatItRead`, `NoLegacyCellReEnable`.
    async fn submit(&mut self, store: &dyn RelayStore, id: String, attempt: Attempt, at: &str) {
        let change = AdmissionChange {
            attempt_id: id.clone(),
            expected_generation: attempt.expected,
            expected_membership_sha256: Some(admission::fingerprint(&wire(&attempt.read))),
            membership: wire(&attempt.wanted),
        };
        let already = self.recorded.get(&id);
        let reused_for_another = already.is_some_and(|first| *first != attempt);
        let installed = self.generation == attempt.expected + 1
            && self.in_force.as_deref() == Some(id.as_str())
            && self.membership == attempt.wanted;
        let refusals = self.refusals(&attempt);
        match store.apply_admission(&change, self.now).await {
            Ok(applied) if applied.changed => {
                assert!(
                    refusals.is_empty() && !reused_for_another,
                    "{at}: {refusals:?}"
                );
                assert_eq!(applied.selector.generation, self.generation + 1, "{at}");
                self.generation += 1;
                self.membership = attempt.wanted.clone();
                self.in_force = Some(id.clone());
                self.seen.push((self.generation, self.membership.clone()));
                self.recorded.insert(id, attempt);
            }
            Ok(_) => assert!(installed && !reused_for_another, "{at}: nothing changed"),
            Err(StoreError::Admission(AdmissionError::AttemptMismatch)) => {
                assert!(reused_for_another, "{at}");
            }
            Err(StoreError::Admission(refusal)) => {
                assert!(
                    !installed && refusals.contains(&refusal),
                    "{at}: refused with {refusal:?}, expected one of {refusals:?}"
                );
                // The intent is recorded once the membership it read was confirmed.
                if already.is_none() && refusal != AdmissionError::MembershipMismatch {
                    self.recorded.insert(id, attempt);
                }
            }
            Err(other) => panic!("{at}: {other}"),
        }
    }

    /// A host asks: `NewPlacementOnlyOnGeneral` and `StickyPreservedAcrossUpdates`.
    async fn ask(&mut self, store: &dyn RelayStore, host: String, at: &str) {
        let mut input = assign_input(&host, true, self.now);
        input.healthy_after_ms = self.now.saturating_sub(CELL_TIMEOUT_MS);
        let outcome = store.assign_route(&input).await.unwrap();
        match (self.hosts.get(&host).cloned(), outcome) {
            (None, AssignOutcome::Assigned { placement, .. }) => {
                assert_eq!(
                    self.membership[&placement.cell_id],
                    CellAdmissionState::General,
                    "{at}: a new host on {}",
                    placement.cell_id
                );
                self.hosts.insert(host, placement.cell_id);
            }
            (
                Some(cell),
                AssignOutcome::Assigned {
                    placement, moved, ..
                },
            ) if self.live(&cell) => {
                // Its Cell is live: it keeps it, whatever the admission state.
                assert_eq!((placement.cell_id, moved), (cell, false), "{at}");
            }
            (
                Some(cell),
                AssignOutcome::Assigned {
                    placement, moved, ..
                },
            ) => {
                assert!(moved && placement.cell_id != cell, "{at}");
                assert_ne!(
                    self.membership[&placement.cell_id],
                    CellAdmissionState::ExistingOnly,
                    "{at}: a host moved onto a retired Cell"
                );
                self.hosts.insert(host, placement.cell_id);
            }
            (held, AssignOutcome::NoCellAvailable | AssignOutcome::CapacityExhausted) => {
                let open_to_new = self
                    .membership
                    .iter()
                    .any(|(cell, state)| *state == CellAdmissionState::General && self.live(cell));
                assert!(
                    held.as_deref().is_none_or(|cell| !self.live(cell))
                        && !(held.is_none() && open_to_new),
                    "{at}: {host} was not placed"
                );
            }
        }
    }

    /// The Store holds what the model holds, and no Cell's own state drifted from it.
    async fn check(&self, store: &dyn RelayStore, at: &str) {
        let selector = store.inspect_admission(None).await.unwrap().selector;
        assert_eq!(
            (
                selector.generation,
                selector.attempt_id,
                selector.membership
            ),
            (
                self.generation,
                self.in_force.clone(),
                wire(&self.membership)
            ),
            "{at}"
        );
        let stored: Membership = store
            .list_cells()
            .await
            .unwrap()
            .into_iter()
            .map(|cell| (cell.cell_id, cell.admission))
            .collect();
        assert_eq!(stored, self.membership, "{at}");
    }
}

async fn selector_changes_keep_the_invariants_of_admission_selector_cas(t: TestStore, seed: u64) {
    let store = t.store.as_ref();
    let mut rng = Rng::new(seed);
    let mut cells = cells(store, &CELL_IDS).await;
    let membership: Membership = CELL_IDS
        .iter()
        .map(|cell| ((*cell).to_owned(), CellAdmissionState::General))
        .collect();
    let mut walk = SelectorWalk {
        now: NOW,
        generation: 0,
        seen: vec![(0, membership.clone())],
        membership,
        in_force: None,
        recorded: BTreeMap::new(),
        hosts: BTreeMap::new(),
        down: None,
    };

    for step in 0..STEPS {
        let at = format!("seed {seed:#x} step {step}");
        walk.now += 1 + rng.below(100);
        for (index, cell) in cells.iter_mut().enumerate() {
            if walk.down != Some(index) {
                cell.beat(store, walk.now).await;
            }
        }
        match rng.below(100) {
            0..=9 => {
                let (cell, state) = (CELL_IDS[rng.index(3)], STATES[rng.index(3)]);
                walk.set_directly(store, cell, state, &at).await;
            }
            // A change built on something an operator read, now or earlier; or an old attempt again.
            10..=54 => {
                let replayed = (!walk.recorded.is_empty() && rng.chance(30)).then(|| {
                    let nth = rng.index(walk.recorded.len());
                    walk.recorded.keys().nth(nth).unwrap().clone()
                });
                let (id, attempt) = match replayed {
                    Some(id) if rng.chance(80) => {
                        let attempt = walk.recorded[&id].clone();
                        (id, attempt)
                    }
                    other => {
                        let (read_at, read) = walk.seen[rng.index(walk.seen.len())].clone();
                        let expected = if rng.chance(75) {
                            read_at
                        } else {
                            walk.generation
                        };
                        let mut wanted = if rng.chance(75) {
                            read.clone()
                        } else {
                            walk.membership.clone()
                        };
                        wanted.insert(CELL_IDS[rng.index(3)].to_owned(), STATES[rng.index(3)]);
                        let id = other.unwrap_or_else(|| format!("attempt-{seed:x}-{step}"));
                        (
                            id,
                            Attempt {
                                expected,
                                read,
                                wanted,
                            },
                        )
                    }
                };
                walk.submit(store, id, attempt, &at).await;
            }
            55..=89 => {
                // A host seen before, or one that asks for the first time.
                let host = if rng.chance(40) {
                    format!("host-{seed:x}-{step}")
                } else {
                    format!("host-{}", rng.below(4))
                };
                walk.ask(store, host, &at).await;
            }
            // A Cell dies, or the dead one comes back; long enough for the Director to notice.
            _ => {
                walk.down = match walk.down {
                    Some(_) => None,
                    None => Some(rng.index(3)),
                };
                walk.now += 2 * CELL_TIMEOUT_MS;
            }
        }
        walk.check(store, &at).await;
    }
}
