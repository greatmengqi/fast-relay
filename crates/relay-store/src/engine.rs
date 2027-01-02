//! Backend-independent store logic.

use std::collections::{BTreeMap, BTreeSet};

use backon::{ConstantBuilder, Retryable as _};

use relay_proto::{
    CellAdmissionState, DeviceRole, LeaseGrant, LeaseKind, LeaseVerdict, SeatState, SeatView,
};

use crate::admission::{self, AdmissionError, Intent, Selector};
use crate::dialect::{Candidate, Dialect, PlacementRow, Sql};
use crate::models::{
    AdmissionApplied, AdmissionChange, AdmissionInspection, AdmissionIntent, AssignInput,
    AssignOutcome, CellHeartbeat, CellRecord, DrainChange, HeartbeatOutcome, LeaseCheck,
    LeaseRecord, MaintenancePolicy, MaintenanceReport, Placement, ResolveOutcome, RouteRecord,
};
use crate::pairing::{
    PairedDeviceRecord, PairingError, PairingInviteInput, PairingInviteRecord, RedeemInput,
    RefreshInput, RefreshKind, RefreshOutcome, hash_secret,
};
use crate::seat::{PageKind, SeatCursor, SeatPlan, plan_changes, plan_snapshot, seat_outranks};
use crate::txn::{FailureClass, RetryPolicy, Tx, run_transaction, with_connection};
use crate::{RelayStore, StoreError, StoreFuture};

/// How often the store starts a placement again after the runner gave up on it.
const STORE_RESTARTS: usize = 3;
/// How often a placement chooses again after the Cell it chose filled up first.
const PLACEMENT_RECHOICES: usize = 8;

/// Runs one primitive inside a transaction attempt.
macro_rules! q {
    ($tx:expr, $d:ident . $method:ident ( $($arg:expr),* $(,)? )) => {
        $tx.run(async |c| $d.$method(c, $($arg),*).await).await
    };
}

/// Runs a transaction body that borrows the attempt as `$tx`.
macro_rules! transact {
    ($self:ident, |$d:ident, $tx:ident| $body:expr) => {{
        let $d = &$self.dialect;
        run_transaction($d, &$self.policy, move |mut attempt| {
            Box::pin(async move {
                let result = {
                    let $tx = &mut attempt;
                    $body
                };
                (attempt, result)
            })
        })
    }};
}

/// A refusal decided inside a transaction before it wrote anything.
type Decided<T> = Result<T, StoreError>;

pub(crate) struct Engine<D: Dialect> {
    dialect: D,
    policy: RetryPolicy,
}

impl<D: Dialect> Engine<D> {
    pub(crate) const fn new(dialect: D) -> Self {
        Self {
            dialect,
            policy: RetryPolicy::DEFAULT,
        }
    }

    pub(crate) const fn dialect(&self) -> &D {
        &self.dialect
    }
}

fn sorted(endpoints: impl IntoIterator<Item = String>) -> Vec<String> {
    endpoints
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn cell_is_live(cell: &crate::dialect::PlacementCell, healthy_after_ms: u64) -> bool {
    cell.ready && cell.last_heartbeat_ms > 0 && cell.last_heartbeat_ms >= healthy_after_ms
}

async fn selector_or_initial<D: Dialect>(d: &D, tx: &mut Tx<'_, D>, now_ms: u64) -> Sql<Selector> {
    if let Some(selector) = q!(tx, d.selector(true))? {
        return Ok(selector);
    }
    let admissions = q!(tx, d.cell_admissions(false))?;
    let initial = Selector {
        generation: 0,
        attempt_id: None,
        membership: admission::membership_of(&admissions),
    };
    q!(tx, d.write_selector(&initial, None, now_ms))?;
    Ok(q!(tx, d.selector(true))?.unwrap_or(initial))
}

/// Before the first operator change the selector simply mirrors the Cells.
async fn mirror_selector<D: Dialect>(d: &D, tx: &mut Tx<'_, D>, now_ms: u64) -> Sql<()> {
    let admissions = q!(tx, d.cell_admissions(false))?;
    let mirrored = Selector {
        generation: 0,
        attempt_id: None,
        membership: admission::membership_of(&admissions),
    };
    q!(tx, d.write_selector(&mirrored, Some(0), now_ms))?;
    Ok(())
}

async fn heartbeat_tx<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    hb: &CellHeartbeat,
) -> Sql<Decided<HeartbeatOutcome>> {
    let pulse = match q!(tx, d.touch_cell(hb))? {
        Some(pulse) => pulse,
        None => {
            if selector_or_initial(d, tx, hb.now_ms).await?.generation > 0 {
                return Ok(Err(StoreError::CellNotAdmitted(hb.cell_id.clone())));
            }
            q!(tx, d.insert_cell(hb))?;
            mirror_selector(d, tx, hb.now_ms).await?;
            match q!(tx, d.touch_cell(hb))? {
                Some(pulse) => pulse,
                None => return Ok(Err(StoreError::Corrupt("cell row vanished".into()))),
            }
        }
    };

    let page = PageKind::classify(pulse.seat_cursor.as_ref(), &hb.seats);
    let seat_resync_required = page == PageKind::Resync;
    match page {
        PageKind::Unchanged | PageKind::Resync => {}
        PageKind::Full(full) => {
            let known = q!(tx, d.seats_of_cell(&hb.cell_id, None))?;
            let endpoints = sorted(
                known
                    .iter()
                    .chain(full)
                    .map(|seat| seat.endpoint_id.clone()),
            );
            let epochs = q!(tx, d.lock_endpoints(&endpoints))?;
            let plan = plan_snapshot(&known, full);
            apply_seat_plan(d, tx, hb, &plan, &epochs).await?;
        }
        PageKind::Delta(changes) => {
            let endpoints = sorted(changes.iter().map(|change| change.seat.endpoint_id.clone()));
            let epochs = q!(tx, d.lock_endpoints(&endpoints))?;
            let known = q!(tx, d.seats_of_cell(&hb.cell_id, Some(&endpoints)))?;
            let plan = plan_changes(&known, changes);
            apply_seat_plan(d, tx, hb, &plan, &epochs).await?;
        }
    }

    let fenced_seats = q!(tx, d.fenced_seats(&hb.cell_id))?;
    let revoked_lease_ids = if hb.active_leases.is_empty() {
        Vec::new()
    } else {
        q!(tx, d.revoked_among(&hb.active_leases))?
    };
    Ok(Ok(HeartbeatOutcome {
        draining: pulse.draining,
        drain_deadline_ms: pulse.drain_deadline_ms,
        drain_generation: pulse.drain_generation,
        seat_resync_required,
        revoked_lease_ids,
        fenced_seats,
    }))
}

/// Route and fencing consequences of the seats taken in one page.
#[derive(Default)]
struct JoinEffects {
    routes: Vec<(String, String, u64)>,
    epochs: Vec<(String, u64)>,
    fences: Vec<(String, String)>,
}

fn join_effects(
    cell_id: &str,
    joined: &[SeatView],
    high_water: &BTreeMap<&str, u64>,
    routes: &BTreeMap<&str, &RouteRecord>,
    rivals: &[(String, SeatView)],
) -> JoinEffects {
    let mut effects = JoinEffects::default();
    for seat in joined {
        let endpoint = seat.endpoint_id.as_str();
        let known_epoch = high_water.get(endpoint).copied().unwrap_or(0);
        let route = routes.get(endpoint);
        let take = |epoch: u64, effects: &mut JoinEffects| {
            effects
                .routes
                .push((endpoint.to_owned(), cell_id.to_owned(), epoch));
            effects.epochs.push((endpoint.to_owned(), epoch));
        };
        let here = match (seat.route_epoch, route) {
            (Some(epoch), Some(route)) if route.cell_id == cell_id && route.epoch == epoch => true,
            (Some(epoch), Some(route)) if route.epoch >= epoch => false,
            (Some(epoch), None) if known_epoch > epoch => false,
            // The Director issued this epoch; a lagging or missing row is restored from it.
            (Some(epoch), Some(_) | None) => {
                take(epoch, &mut effects);
                true
            }
            (None, Some(route)) if route.cell_id == cell_id => true,
            (None, Some(route)) => {
                let holder = rivals
                    .iter()
                    .find(|(cell, rival)| *cell == route.cell_id && rival.endpoint_id == endpoint);
                let wins = holder.is_none_or(|(_, rival)| seat_outranks(seat, rival));
                if wins {
                    take(known_epoch.saturating_add(1), &mut effects);
                }
                wins
            }
            (None, None) => {
                take(known_epoch.saturating_add(1), &mut effects);
                true
            }
        };
        if here {
            effects.fences.extend(
                rivals
                    .iter()
                    .filter(|(cell, rival)| cell != cell_id && rival.endpoint_id == endpoint)
                    .map(|(cell, _)| (cell.clone(), endpoint.to_owned())),
            );
        } else {
            effects
                .fences
                .push((cell_id.to_owned(), endpoint.to_owned()));
        }
    }
    effects
}

async fn apply_seat_plan<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    hb: &CellHeartbeat,
    plan: &SeatPlan,
    epochs: &[(String, u64)],
) -> Sql<()> {
    let removals: Vec<String> = plan
        .removals
        .iter()
        .map(|(seat, _)| seat.endpoint_id.clone())
        .collect();
    if !plan.upserts.is_empty() || !removals.is_empty() {
        q!(
            tx,
            d.write_seats(&hb.cell_id, &plan.upserts, &removals, hb.now_ms)
        )?;
    }
    if !plan.joined.is_empty() {
        let endpoints: Vec<String> = plan
            .joined
            .iter()
            .map(|seat| seat.endpoint_id.clone())
            .collect();
        let routes = q!(tx, d.routes(Some(&endpoints)))?;
        let rivals = q!(tx, d.seats_of_endpoints(&endpoints))?;
        let effects = join_effects(
            &hb.cell_id,
            &plan.joined,
            &epochs
                .iter()
                .map(|(endpoint, epoch)| (endpoint.as_str(), *epoch))
                .collect(),
            &routes
                .iter()
                .map(|route| (route.endpoint_id.as_str(), route))
                .collect(),
            &rivals,
        );
        if !effects.routes.is_empty() {
            q!(tx, d.write_routes(&effects.routes, hb.now_ms))?;
            q!(tx, d.raise_epochs(&effects.epochs))?;
        }
        if !effects.fences.is_empty() {
            q!(tx, d.fence_seats(&effects.fences, hb.now_ms))?;
        }
    }
    let cursor = SeatCursor {
        incarnation: hb.seats.incarnation.clone(),
        seq: hb.seats.seq,
    };
    q!(tx, d.set_seat_cursor(&hb.cell_id, &cursor))?;
    Ok(())
}

/// Deterministic tie-break that spreads endpoints over equally loaded Cells.
fn rendezvous(endpoint_id: &str, cell_id: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in endpoint_id.bytes().chain([0]).chain(cell_id.bytes()) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Why no Cell was chosen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unplaced {
    NoCellAvailable,
    CapacityExhausted,
}

impl From<Unplaced> for AssignOutcome {
    fn from(reason: Unplaced) -> Self {
        match reason {
            Unplaced::NoCellAvailable => Self::NoCellAvailable,
            Unplaced::CapacityExhausted => Self::CapacityExhausted,
        }
    }
}

/// Picks the least loaded admissible Cell.
fn choose_cell<'a>(
    endpoint_id: &str,
    candidates: &'a [Candidate],
    migrating_from: Option<&str>,
) -> Result<&'a Candidate, Unplaced> {
    let admissible: Vec<&Candidate> = candidates
        .iter()
        .filter(|cell| Some(cell.cell_id.as_str()) != migrating_from)
        .filter(|cell| match cell.admission {
            CellAdmissionState::General => true,
            CellAdmissionState::MigrationOnly => migrating_from.is_some(),
            CellAdmissionState::ExistingOnly => false,
        })
        .collect();
    if admissible.is_empty() {
        return Err(Unplaced::NoCellAvailable);
    }
    admissible
        .into_iter()
        .filter(|cell| cell.assigned_routes < cell.max_hosts && cell.active_splices < cell.capacity)
        .min_by(|a, b| {
            let load = |cell: &Candidate| {
                u64::from(cell.active_splices) * 1_000_000 / u64::from(cell.capacity.max(1))
            };
            (a.assigned_routes, load(a))
                .cmp(&(b.assigned_routes, load(b)))
                .then_with(|| {
                    rendezvous(endpoint_id, &b.cell_id).cmp(&rendezvous(endpoint_id, &a.cell_id))
                })
        })
        .ok_or(Unplaced::CapacityExhausted)
}

fn ticket_lease(input: &AssignInput, cell_id: &str, epoch: u64) -> LeaseGrant {
    LeaseGrant {
        lease_id: input.lease_id.clone(),
        kind: LeaseKind::HostAssign,
        endpoint_id: input.endpoint_id.clone(),
        cell_id: cell_id.to_owned(),
        subject: input.subject.clone(),
        epoch,
        issued_at_unix_ms: input.now_ms,
        expires_at_unix_ms: input.now_ms.saturating_add(input.ticket_ttl_ms),
    }
}

/// Whether the host keeps its current placement.
fn keeps_placement(row: &PlacementRow, input: &AssignInput) -> Option<Placement> {
    let cell = row.cell.as_ref()?;
    // A renewal never moves a host that may still be connected; only a host that
    // lost its Control connection is taken off a dead or draining Cell.
    let stays = !input.reconnect || (cell_is_live(cell, input.healthy_after_ms) && !cell.draining);
    stays.then(|| Placement {
        endpoint_id: input.endpoint_id.clone(),
        cell_id: row.cell_id.clone(),
        cell_url: cell.advertise_url.clone(),
        epoch: row.epoch,
    })
}

/// How one placement attempt ended.
// WHY: one value exists per placement attempt; boxing the outcome would add an allocation to save a move.
#[allow(clippy::large_enum_variant)]
enum Placing {
    Done(AssignOutcome),
    /// Another placement filled the chosen Cell first; nothing was written.
    CellFilled,
}

async fn assign_tx<D: Dialect>(d: &D, tx: &mut Tx<'_, D>, input: &AssignInput) -> Sql<Placing> {
    let endpoint = std::slice::from_ref(&input.endpoint_id);
    let epochs = q!(tx, d.lock_endpoints(endpoint))?;
    let current = q!(tx, d.placement(&input.endpoint_id))?;
    if let Some(placement) = current.as_ref().and_then(|row| keeps_placement(row, input)) {
        let lease = ticket_lease(input, &placement.cell_id, placement.epoch);
        q!(tx, d.insert_lease(&lease))?;
        return Ok(Placing::Done(AssignOutcome::Assigned {
            placement,
            lease,
            moved: false,
        }));
    }
    let candidates = q!(tx, d.candidates(input.healthy_after_ms))?;
    let from = current.as_ref().map(|row| row.cell_id.as_str());
    let chosen = match choose_cell(&input.endpoint_id, &candidates, from) {
        Ok(chosen) => chosen,
        Err(unplaced) => return Ok(Placing::Done(unplaced.into())),
    };
    // Placements of other endpoints hold other endpoint mutexes, so the count
    // this Cell was chosen on may be stale. Under the Cell's own lock, counting
    // its hosts and writing the route below are one step.
    if q!(tx, d.lock_host_slots(&chosen.cell_id))? >= chosen.max_hosts {
        return Ok(Placing::CellFilled);
    }
    let high_water = epochs.first().map_or(0, |(_, epoch)| *epoch);
    let epoch = high_water
        .max(current.as_ref().map_or(0, |row| row.epoch))
        .saturating_add(1);
    let route = (input.endpoint_id.clone(), chosen.cell_id.clone(), epoch);
    q!(
        tx,
        d.write_routes(std::slice::from_ref(&route), input.now_ms)
    )?;
    q!(tx, d.raise_epochs(&[(input.endpoint_id.clone(), epoch)]))?;
    let stale: Vec<(String, String)> = q!(tx, d.seats_of_endpoints(endpoint))?
        .into_iter()
        .filter(|(cell, _)| *cell != chosen.cell_id)
        .map(|(cell, seat)| (cell, seat.endpoint_id))
        .collect();
    if !stale.is_empty() {
        q!(tx, d.fence_seats(&stale, input.now_ms))?;
    }
    let lease = ticket_lease(input, &chosen.cell_id, epoch);
    q!(tx, d.insert_lease(&lease))?;
    Ok(Placing::Done(AssignOutcome::Assigned {
        placement: Placement {
            endpoint_id: input.endpoint_id.clone(),
            cell_id: chosen.cell_id.clone(),
            cell_url: chosen.advertise_url.clone(),
            epoch,
        },
        lease,
        moved: true,
    }))
}

async fn admission_cells<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
) -> Sql<Vec<(String, CellAdmissionState)>> {
    q!(tx, d.cell_admissions(true))
}

fn cell_ids(cells: &[(String, CellAdmissionState)]) -> Vec<String> {
    cells.iter().map(|(cell, _)| cell.clone()).collect()
}

async fn record_intent_tx<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    change: &AdmissionChange,
    now_ms: u64,
) -> Sql<Decided<()>> {
    let cells = admission_cells(d, tx).await?;
    let selector = selector_or_initial(d, tx, now_ms).await?;
    let existing = q!(tx, d.intent(&change.attempt_id))?;
    let decided = admission::decide_intent(
        &cell_ids(&cells),
        &selector,
        existing.as_ref().map(|stored| &stored.intent),
        change,
    );
    match decided {
        Ok(Some(intent)) => q!(tx, d.insert_intent(&intent, false, now_ms)).map(Ok),
        Ok(None) => Ok(Ok(())),
        Err(refusal) => Ok(Err(refusal.into())),
    }
}

async fn apply_admission_tx<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    change: &AdmissionChange,
    now_ms: u64,
) -> Sql<Decided<AdmissionApplied>> {
    let cells = admission_cells(d, tx).await?;
    let selector = selector_or_initial(d, tx, now_ms).await?;
    let next = match admission::decide_apply(&cells, &selector, change) {
        Ok(Some(next)) => next,
        Ok(None) => {
            return Ok(Ok(AdmissionApplied {
                changed: false,
                selector: selector.view(),
            }));
        }
        Err(refusal) => return Ok(Err(refusal.into())),
    };
    q!(
        tx,
        d.set_admissions(&admission::states_of(&next.membership), now_ms)
    )?;
    if !q!(
        tx,
        d.write_selector(&next, Some(change.expected_generation), now_ms)
    )? {
        return Ok(Err(AdmissionError::GenerationMismatch.into()));
    }
    q!(tx, d.commit_intent(&change.attempt_id, now_ms))?;
    Ok(Ok(AdmissionApplied {
        changed: true,
        selector: next.view(),
    }))
}

async fn add_cells_tx<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    attempt_id: &str,
    expected_generation: u64,
    new_cells: &[String],
    now_ms: u64,
) -> Sql<Decided<AdmissionApplied>> {
    let cells = admission_cells(d, tx).await?;
    let selector = selector_or_initial(d, tx, now_ms).await?;
    let recorded = q!(tx, d.intent(attempt_id))?;
    let decided = admission::decide_add_cells(
        &cell_ids(&cells),
        &selector,
        recorded.as_ref().map(|stored| &stored.intent),
        attempt_id,
        expected_generation,
        new_cells,
    );
    let next = match decided {
        Ok(Some(next)) => next,
        Ok(None) => {
            return Ok(Ok(AdmissionApplied {
                changed: false,
                selector: selector.view(),
            }));
        }
        Err(refusal) => return Ok(Err(refusal.into())),
    };
    q!(tx, d.insert_placeholder_cells(new_cells, now_ms))?;
    if !q!(
        tx,
        d.write_selector(&next, Some(expected_generation), now_ms)
    )? {
        return Ok(Err(AdmissionError::GenerationMismatch.into()));
    }
    let intent = Intent {
        attempt_id: attempt_id.to_owned(),
        expected_generation,
        previous_membership: selector.membership,
        membership: next.membership.clone(),
        adds_cells: true,
    };
    q!(tx, d.insert_intent(&intent, true, now_ms))?;
    Ok(Ok(AdmissionApplied {
        changed: true,
        selector: next.view(),
    }))
}

async fn set_admission_tx<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    cell_id: &str,
    state: CellAdmissionState,
    now_ms: u64,
) -> Sql<Decided<()>> {
    let cells = admission_cells(d, tx).await?;
    if !cells.iter().any(|(cell, _)| cell == cell_id) {
        return Ok(Err(AdmissionError::CellNotFound.into()));
    }
    if selector_or_initial(d, tx, now_ms).await?.generation > 0 {
        return Ok(Err(AdmissionError::BoundaryActive.into()));
    }
    q!(tx, d.set_admissions(&[(cell_id.to_owned(), state)], now_ms))?;
    mirror_selector(d, tx, now_ms).await?;
    Ok(Ok(()))
}

async fn inspect_tx<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    attempt_id: Option<&str>,
) -> Sql<AdmissionInspection> {
    let selector = selector_or_initial(d, tx, 0).await?;
    let intent = match attempt_id {
        Some(attempt_id) => q!(tx, d.intent(attempt_id))?.map(|stored| AdmissionIntent {
            state: admission::intent_state(&selector, &stored.intent),
            attempt_id: stored.intent.attempt_id,
            expected_generation: stored.intent.expected_generation,
            previous_membership: stored.intent.previous_membership,
            membership: stored.intent.membership,
        }),
        None => None,
    };
    Ok(AdmissionInspection {
        selector: selector.view(),
        intent,
    })
}

async fn maintain_tx<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    policy: &MaintenancePolicy,
) -> Sql<MaintenanceReport> {
    if q!(tx, d.try_maintenance_lock())? {
        q!(tx, d.purge(policy))
    } else {
        Ok(MaintenanceReport::default())
    }
}

async fn refuse<T, D: Dialect>(tx: &mut Tx<'_, D>, error: PairingError) -> Sql<Decided<T>> {
    tx.rollback().await?;
    Ok(Err(StoreError::Pairing(error)))
}

fn invite_record(input: &PairingInviteInput, pinned_pubkey: Option<String>) -> PairingInviteRecord {
    PairingInviteRecord {
        code_hash: hash_secret(&input.code),
        invite_id: input.invite_id.clone(),
        role: input.role,
        endpoint_id: input.endpoint_id.clone(),
        pinned_pubkey,
        label: input.label.clone(),
        created_at_ms: input.now_ms,
        expires_at_ms: input.now_ms.saturating_add(input.ttl_ms),
        used_at_ms: None,
    }
}

async fn create_invite_tx<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    invite: &PairingInviteRecord,
) -> Sql<PairingInviteRecord> {
    q!(tx, d.insert_invite(invite))?;
    Ok(invite.clone())
}

fn normalized_optional_pubkey(raw: &Option<String>) -> Result<Option<String>, PairingError> {
    raw.as_deref()
        .map(relay_proto::normalize_host_pubkey)
        .transpose()
        .map_err(|error| PairingError::InvalidRequest(error.to_string()))
}

async fn redeem_tx<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    input: &RedeemInput,
) -> Sql<Decided<PairedDeviceRecord>> {
    let code_hash = hash_secret(&input.code);
    if !q!(tx, d.redeem_invite(&code_hash, input.now_ms))? {
        return refuse(tx, PairingError::InviteUnavailable).await;
    }
    let Some(invite) = q!(tx, d.invite(&code_hash))? else {
        tx.rollback().await?;
        return Ok(Err(StoreError::Corrupt("redeemed invite vanished".into())));
    };
    let supplied = match normalized_optional_pubkey(&input.host_pubkey) {
        Ok(pubkey) => pubkey,
        Err(error) => return refuse(tx, error).await,
    };
    let pinned = match invite.role {
        DeviceRole::Host => {
            let Some(pubkey) = supplied else {
                return refuse(
                    tx,
                    PairingError::InvalidRequest("host invite requires host_pubkey".into()),
                )
                .await;
            };
            if !q!(tx, d.pin_host(&invite.endpoint_id, &pubkey))? {
                return refuse(tx, PairingError::HostPubkeyConflict).await;
            }
            Some(pubkey)
        }
        DeviceRole::Client => {
            let invite_pin = invite.pinned_pubkey.as_deref().map(str::to_owned);
            let invite_pin = match normalized_optional_pubkey(&invite_pin) {
                Ok(Some(pin)) => pin,
                Ok(None) | Err(_) => return refuse(tx, PairingError::HostPubkeyMismatch).await,
            };
            let endpoint_pin = q!(tx, d.endpoint_pin(&invite.endpoint_id))?;
            if endpoint_pin.as_deref() != Some(invite_pin.as_str()) {
                return refuse(tx, PairingError::HostPubkeyMismatch).await;
            }
            if supplied.as_deref().is_some_and(|key| key != invite_pin) {
                return refuse(tx, PairingError::HostPubkeyMismatch).await;
            }
            Some(invite_pin)
        }
    };
    let device = PairedDeviceRecord {
        device_id: input.device_id.clone(),
        role: invite.role,
        endpoint_id: invite.endpoint_id,
        label: invite.label,
        pinned_host_pubkey: pinned,
        current_ver: 1,
        current_key_hash: hash_secret(&input.resume_secret),
        current_exp_ms: input.now_ms.saturating_add(input.resume_ttl_ms),
        grace_ver: 0,
        grace_key_hash: None,
        grace_exp_ms: 0,
        last_rotated_at_ms: input.now_ms,
        created_at_ms: input.now_ms,
        last_seen_at_ms: input.now_ms,
        revoked_at_ms: None,
    };
    q!(tx, d.insert_device(&device))?;
    Ok(Ok(device))
}

async fn refresh_tx<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    input: &RefreshInput,
) -> Sql<Decided<RefreshOutcome>> {
    let presented = hash_secret(&input.presented_secret);
    let candidate = hash_secret(&input.candidate_secret);
    let new_exp_ms = input.now_ms.saturating_add(input.resume_ttl_ms);
    let grace_exp_ms = input.now_ms.saturating_add(input.grace_window_ms);
    let threshold_ms = input.now_ms.saturating_sub(input.rotation_interval_ms);
    let kind = if q!(
        tx,
        d.rotate_current(
            &input.device_id,
            &presented,
            &candidate,
            new_exp_ms,
            grace_exp_ms,
            input.now_ms,
            threshold_ms,
        )
    )? {
        RefreshKind::Rotated
    } else if q!(
        tx,
        d.recover_grace(
            &input.device_id,
            &presented,
            &candidate,
            new_exp_ms,
            input.now_ms,
        )
    )? {
        RefreshKind::Recovered
    } else if q!(
        tx,
        d.touch_current(&input.device_id, &presented, input.now_ms)
    )? {
        RefreshKind::TokenOnly
    } else {
        return refuse(tx, PairingError::Unauthorized).await;
    };
    let Some(device) = q!(tx, d.device(&input.device_id))? else {
        tx.rollback().await?;
        return Ok(Err(StoreError::Corrupt("paired device vanished".into())));
    };
    let resume_ver = match kind {
        RefreshKind::TokenOnly => None,
        RefreshKind::Rotated | RefreshKind::Recovered => Some(device.current_ver),
    };
    Ok(Ok(RefreshOutcome {
        device,
        kind,
        resume_ver,
    }))
}

async fn revoke_tx<D: Dialect>(
    d: &D,
    tx: &mut Tx<'_, D>,
    device_id: &str,
    now_ms: u64,
) -> Sql<Decided<Option<bool>>> {
    if q!(tx, d.revoke_device(device_id, now_ms))? {
        return Ok(Ok(Some(true)));
    }
    let existed = q!(tx, d.device(device_id))?.is_some();
    Ok(Ok(existed.then_some(false)))
}

fn judge_lease(
    lease: Option<&LeaseRecord>,
    placement: Option<&PlacementRow>,
    kind: LeaseKind,
    endpoint_id: &str,
    cell_id: &str,
    route_epoch: u64,
    now_ms: u64,
) -> LeaseCheck {
    let refuse = |verdict| LeaseCheck {
        verdict,
        issued_at_ms: None,
    };
    let Some(lease) = lease.filter(|lease| lease.grant.kind == kind) else {
        return refuse(LeaseVerdict::Unknown);
    };
    let grant = &lease.grant;
    if grant.endpoint_id != endpoint_id {
        return refuse(LeaseVerdict::EndpointMismatch);
    }
    if lease.revoked_at_ms.is_some() {
        return refuse(LeaseVerdict::Revoked);
    }
    if now_ms >= grant.expires_at_unix_ms {
        return refuse(LeaseVerdict::Expired);
    }
    let Some(route) =
        placement.filter(|route| route.cell_id == cell_id && grant.cell_id == cell_id)
    else {
        return refuse(LeaseVerdict::NotHere);
    };
    if route.epoch != grant.epoch || route_epoch != grant.epoch {
        return refuse(LeaseVerdict::EpochStale);
    }
    LeaseCheck {
        verdict: LeaseVerdict::Valid,
        issued_at_ms: Some(grant.issued_at_unix_ms),
    }
}

impl<D: Dialect> Engine<D> {
    async fn read<T>(
        &self,
        statement: impl AsyncFnOnce(&D, &mut D::Conn) -> Sql<T>,
    ) -> Result<T, StoreError> {
        let d = &self.dialect;
        Ok(with_connection(d, async |c| statement(d, c).await).await?)
    }
}

impl<D: Dialect> RelayStore for Engine<D> {
    fn ping(&self) -> StoreFuture<'_, ()> {
        Box::pin(self.read(async |d, c| d.ping(c).await))
    }

    fn heartbeat<'a>(&'a self, hb: &'a CellHeartbeat) -> StoreFuture<'a, HeartbeatOutcome> {
        Box::pin(async move { transact!(self, |d, tx| heartbeat_tx(d, tx, hb).await).await? })
    }

    fn list_cells(&self) -> StoreFuture<'_, Vec<CellRecord>> {
        Box::pin(self.read(async |d, c| d.cells(c, None).await))
    }

    fn get_cell<'a>(&'a self, cell_id: &'a str) -> StoreFuture<'a, Option<CellRecord>> {
        Box::pin(async move {
            Ok(self
                .read(async |d, c| d.cells(c, Some(cell_id)).await)
                .await?
                .into_iter()
                .next())
        })
    }

    fn set_cell_drain<'a>(
        &'a self,
        cell_id: &'a str,
        change: DrainChange,
        now_ms: u64,
    ) -> StoreFuture<'a, Option<CellRecord>> {
        let (draining, deadline_ms) = match change {
            DrainChange::Drain { deadline_ms } => (true, deadline_ms),
            DrainChange::Undrain => (false, None),
        };
        Box::pin(async move {
            let decided = self
                .read(async |d, c| d.set_drain(c, cell_id, draining, deadline_ms, now_ms).await)
                .await?;
            let Some(drain_generation) = decided else {
                return Ok(None);
            };
            // The rest of the row is read afterwards and may already show a later
            // decision; what is returned is this decision, under its own generation.
            Ok(self.get_cell(cell_id).await?.map(|cell| CellRecord {
                draining,
                drain_deadline_ms: deadline_ms,
                drain_generation,
                ..cell
            }))
        })
    }

    fn list_routes(&self) -> StoreFuture<'_, Vec<RouteRecord>> {
        Box::pin(self.read(async |d, c| d.routes(c, None).await))
    }

    fn resolve_route<'a>(
        &'a self,
        endpoint_id: &'a str,
        healthy_after_ms: u64,
    ) -> StoreFuture<'a, ResolveOutcome> {
        Box::pin(async move {
            let Some(row) = self
                .read(async |d, c| d.placement(c, endpoint_id).await)
                .await?
            else {
                return Ok(ResolveOutcome::Unknown);
            };
            let Some(cell) = row
                .cell
                .filter(|cell| cell_is_live(cell, healthy_after_ms) && !cell.draining)
            else {
                return Ok(ResolveOutcome::CellUnavailable);
            };
            Ok(match row.seat_state {
                Some(SeatState::Active) => ResolveOutcome::Placed(Placement {
                    endpoint_id: endpoint_id.to_owned(),
                    cell_id: row.cell_id,
                    cell_url: cell.advertise_url,
                    epoch: row.epoch,
                }),
                Some(SeatState::DrainOnly) | None => ResolveOutcome::HostOffline,
            })
        })
    }

    fn assign_route<'a>(&'a self, input: &'a AssignInput) -> StoreFuture<'a, AssignOutcome> {
        Box::pin(async move {
            // Healthy, already placed hosts are answered from an unlocked read.
            let current = self
                .read(async |d, c| d.placement(c, &input.endpoint_id).await)
                .await?;
            if let Some(placement) = current.as_ref().and_then(|row| keeps_placement(row, input)) {
                let lease = ticket_lease(input, &placement.cell_id, placement.epoch);
                self.read(async |d, c| d.insert_lease(c, &lease).await)
                    .await?;
                return Ok(AssignOutcome::Assigned {
                    placement,
                    lease,
                    moved: false,
                });
            }
            for _ in 0..=PLACEMENT_RECHOICES {
                // The runner gives up after a few aborts; placing a host is worth starting over.
                let placing =
                    || async { transact!(self, |d, tx| assign_tx(d, tx, input).await).await };
                let restarts = ConstantBuilder::default()
                    .with_delay(self.policy.max_backoff)
                    .with_max_times(STORE_RESTARTS);
                let attempt = placing
                    .retry(restarts)
                    .when(|error| {
                        matches!(
                            error.class,
                            FailureClass::Retryable | FailureClass::StalePlan
                        )
                    })
                    .await?;
                match attempt {
                    Placing::Done(outcome) => return Ok(outcome),
                    Placing::CellFilled => {}
                }
            }
            // Every Cell this host chose filled up under it: as good as full for now.
            Ok(AssignOutcome::CapacityExhausted)
        })
    }

    fn insert_lease<'a>(&'a self, lease: &'a LeaseGrant) -> StoreFuture<'a, ()> {
        Box::pin(self.read(async |d, c| d.insert_lease(c, lease).await))
    }

    fn get_lease<'a>(&'a self, lease_id: &'a str) -> StoreFuture<'a, Option<LeaseRecord>> {
        Box::pin(self.read(async |d, c| d.lease(c, lease_id).await))
    }

    fn verify_lease<'a>(
        &'a self,
        lease_id: &'a str,
        kind: LeaseKind,
        endpoint_id: &'a str,
        cell_id: &'a str,
        route_epoch: u64,
        now_ms: u64,
    ) -> StoreFuture<'a, LeaseCheck> {
        Box::pin(self.read(async move |d, c| {
            let lease = d.lease(c, lease_id).await?;
            let placement = d.placement(c, endpoint_id).await?;
            Ok(judge_lease(
                lease.as_ref(),
                placement.as_ref(),
                kind,
                endpoint_id,
                cell_id,
                route_epoch,
                now_ms,
            ))
        }))
    }

    fn revoke_lease<'a>(
        &'a self,
        lease_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, bool> {
        Box::pin(async move {
            Ok(transact!(self, |d, tx| q!(
                tx,
                d.revoke_lease(lease_id, reason, now_ms)
            ))
            .await?)
        })
    }

    fn revoke_endpoint<'a>(
        &'a self,
        endpoint_id: &'a str,
        reason: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, u64> {
        Box::pin(async move {
            Ok(transact!(self, |d, tx| q!(
                tx,
                d.revoke_endpoint(endpoint_id, reason, now_ms)
            ))
            .await?)
        })
    }

    fn count_active_leases<'a>(
        &'a self,
        kind: LeaseKind,
        cell_id: Option<&'a str>,
        now_ms: u64,
    ) -> StoreFuture<'a, u64> {
        Box::pin(self.read(async move |d, c| d.count_leases(c, kind, cell_id, now_ms).await))
    }

    fn list_active_leases(&self, now_ms: u64, limit: u32) -> StoreFuture<'_, Vec<LeaseRecord>> {
        Box::pin(self.read(async move |d, c| d.active_leases(c, now_ms, limit).await))
    }

    fn count_revocations(&self) -> StoreFuture<'_, u64> {
        Box::pin(self.read(async |d, c| d.count_revocations(c).await))
    }

    fn revoke_token<'a>(
        &'a self,
        jti: &'a str,
        reason: &'a str,
        expires_at_ms: u64,
        now_ms: u64,
    ) -> StoreFuture<'a, bool> {
        Box::pin(
            self.read(async move |d, c| {
                d.revoke_token(c, jti, reason, expires_at_ms, now_ms).await
            }),
        )
    }

    fn is_token_revoked<'a>(&'a self, jti: &'a str) -> StoreFuture<'a, bool> {
        Box::pin(self.read(async |d, c| d.token_revoked(c, jti).await))
    }

    fn inspect_admission<'a>(
        &'a self,
        attempt_id: Option<&'a str>,
    ) -> StoreFuture<'a, AdmissionInspection> {
        Box::pin(
            async move { Ok(transact!(self, |d, tx| inspect_tx(d, tx, attempt_id).await).await?) },
        )
    }

    fn set_cell_admission<'a>(
        &'a self,
        cell_id: &'a str,
        state: CellAdmissionState,
        now_ms: u64,
    ) -> StoreFuture<'a, ()> {
        Box::pin(async move {
            transact!(self, |d, tx| set_admission_tx(
                d, tx, cell_id, state, now_ms
            )
            .await)
            .await?
        })
    }

    fn apply_admission<'a>(
        &'a self,
        change: &'a AdmissionChange,
        now_ms: u64,
    ) -> StoreFuture<'a, AdmissionApplied> {
        Box::pin(async move {
            admission::validate_change(change)?;
            transact!(self, |d, tx| record_intent_tx(d, tx, change, now_ms).await).await??;
            transact!(self, |d, tx| apply_admission_tx(d, tx, change, now_ms)
                .await)
            .await?
        })
    }

    fn add_migration_cells<'a>(
        &'a self,
        attempt_id: &'a str,
        expected_generation: u64,
        cell_ids: &'a [String],
        now_ms: u64,
    ) -> StoreFuture<'a, AdmissionApplied> {
        Box::pin(async move {
            transact!(self, |d, tx| {
                add_cells_tx(d, tx, attempt_id, expected_generation, cell_ids, now_ms).await
            })
            .await?
        })
    }

    fn maintain<'a>(&'a self, policy: &'a MaintenancePolicy) -> StoreFuture<'a, MaintenanceReport> {
        Box::pin(
            async move { Ok(transact!(self, |d, tx| maintain_tx(d, tx, policy).await).await?) },
        )
    }

    fn create_pairing_invite<'a>(
        &'a self,
        input: &'a PairingInviteInput,
    ) -> StoreFuture<'a, PairingInviteRecord> {
        Box::pin(async move {
            let pinned_pubkey =
                normalized_optional_pubkey(&input.pinned_pubkey).map_err(StoreError::Pairing)?;
            let invite = invite_record(input, pinned_pubkey);
            let invite_ref = &invite;
            let created =
                transact!(self, |d, tx| create_invite_tx(d, tx, invite_ref).await).await?;
            Ok(created)
        })
    }

    fn list_pairing_invites(&self) -> StoreFuture<'_, Vec<PairingInviteRecord>> {
        Box::pin(self.read(async |d, c| d.invites(c).await))
    }

    fn redeem_pairing_invite<'a>(
        &'a self,
        input: &'a RedeemInput,
    ) -> StoreFuture<'a, PairedDeviceRecord> {
        Box::pin(async move { transact!(self, |d, tx| redeem_tx(d, tx, input).await).await? })
    }

    fn refresh_pairing<'a>(&'a self, input: &'a RefreshInput) -> StoreFuture<'a, RefreshOutcome> {
        Box::pin(async move { transact!(self, |d, tx| refresh_tx(d, tx, input).await).await? })
    }

    fn revoke_paired_device<'a>(
        &'a self,
        device_id: &'a str,
        now_ms: u64,
    ) -> StoreFuture<'a, Option<bool>> {
        Box::pin(async move {
            transact!(self, |d, tx| revoke_tx(d, tx, device_id, now_ms).await).await?
        })
    }

    fn get_paired_device<'a>(
        &'a self,
        device_id: &'a str,
    ) -> StoreFuture<'a, Option<PairedDeviceRecord>> {
        Box::pin(self.read(async move |d, c| d.device(c, device_id).await))
    }

    fn list_paired_devices(&self) -> StoreFuture<'_, Vec<PairedDeviceRecord>> {
        Box::pin(self.read(async |d, c| d.devices(c).await))
    }

    fn get_endpoint_host_pin<'a>(
        &'a self,
        endpoint_id: &'a str,
    ) -> StoreFuture<'a, Option<String>> {
        Box::pin(self.read(async move |d, c| d.endpoint_pin(c, endpoint_id).await))
    }
}
