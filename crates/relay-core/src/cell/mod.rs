//! Cell data plane: host seats, splice slots, drain and revocation.

mod control;
mod splice;

use std::collections::HashMap;
use std::num::NonZeroU32;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::ws::WebSocket;
use axum::extract::{ConnectInfo, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use relay_proto::{
    ActiveLease, CellDrainRequest, CellDrainResponse, CellRevokeRequest, CellRevokeResponse,
    ConnTicket, ControlMessage, HealthResponse, HeartbeatRequest, HeartbeatResponse, LeaseVerdict,
    LeaseVerifyRequest, MAX_HEARTBEAT_ACTIVE_LEASES, PROTOCOL_VERSION, SeatState, close_codes,
    headers, now_unix_ms,
};
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::auth::TokenVerifier;
use crate::config::Role;
use crate::control_auth::AuthLimits;
use crate::director::DirectorState;
use crate::error::ApiError;
use crate::forwarder::{ForwardLimits, ProcessQueuedByteBudget};
use crate::metrics::Metrics;
use crate::seat_log::SeatLog;
use crate::tls::ClientAddr;

/// How many control messages may wait for a slow host before new splices are refused.
const CONTROL_OUTBOX: usize = 256;

/// Everything a Cell is configured with.
#[derive(Debug, Clone)]
pub struct CellSettings {
    /// Role the process runs as.
    pub role: Role,
    /// Cell identifier.
    pub cell_id: String,
    /// WebSocket base URL hosts and dialers use.
    pub advertise_url: String,
    /// HTTP base URL the Director uses.
    pub internal_url: String,
    /// Secret shared with the Director.
    pub internal_secret: String,
    /// Maximum concurrent splices.
    pub capacity: NonZeroU32,
    /// Maximum seated hosts.
    pub max_hosts: NonZeroU32,
    /// Maximum concurrent splices per endpoint.
    pub max_splices_per_endpoint: NonZeroU32,
    /// How long a dialer waits for the host to join.
    pub host_timeout: Duration,
    /// How long a new Control connection has to say hello and prove its key.
    pub hello_timeout: Duration,
    /// A silent Control connection is closed after this long.
    pub control_idle_timeout: Duration,
    /// Interval between heartbeats; also suggested to hosts as their ping interval.
    pub heartbeat_interval: Duration,
    /// Allowances for seats whose credential expired.
    pub auth_limits: AuthLimits,
    /// Limits of each splice direction.
    pub forward: ForwardLimits,
}

/// Why a splice is being torn down from outside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpliceCancel {
    Revoked,
    Drained,
    HostGone,
}

impl SpliceCancel {
    pub(crate) const fn close(self) -> (u16, &'static str) {
        match self {
            Self::Revoked => (close_codes::REVOKED, "revoked"),
            Self::Drained => (close_codes::DRAINING, "draining"),
            Self::HostGone => (close_codes::ENDPOINT_OFFLINE, "host_disconnected"),
        }
    }

    pub(crate) const fn label(self) -> &'static str {
        match self {
            Self::Revoked => "revoked",
            Self::Drained => "drained",
            Self::HostGone => "host_gone",
        }
    }
}

/// An instruction to close a Control connection.
pub(crate) type CloseOrder = (u16, &'static str);

struct SeatEntry {
    generation: u64,
    route_epoch: Option<u64>,
    state: SeatState,
    outbox: mpsc::Sender<ControlMessage>,
    close: watch::Sender<Option<CloseOrder>>,
}

struct PendingJoin {
    ticket: ConnTicket,
    host: oneshot::Sender<WebSocket>,
}

/// How far a splice got.
enum SplicePhase {
    /// The slot is held while the lease is checked and the upgrade completes.
    Admitting,
    /// The host was told to join and has not yet.
    Waiting(PendingJoin),
    /// Both sides are connected.
    Relaying,
}

struct SpliceEntry {
    endpoint_id: String,
    lease_id: String,
    generation: u64,
    /// Issue time of the lease, once the Director confirmed it.
    issued_at_ms: Option<u64>,
    cancel: watch::Sender<Option<SpliceCancel>>,
    phase: SplicePhase,
}

impl SpliceEntry {
    /// Sets why the splice is ending. The first cause wins: a seat closing at
    /// the drain deadline must not turn its drained splice into a host loss.
    fn cancel(&self, reason: SpliceCancel) -> bool {
        self.cancel.send_if_modified(|current| {
            if current.is_some() {
                return false;
            }
            *current = Some(reason);
            true
        })
    }
}

/// One drain or undrain decision of the Director.
///
/// Decisions reach a Cell on two paths, a push and the answer to each
/// heartbeat, and the two can arrive in either order. `generation` counts the
/// decisions, so the Cell can tell which is newer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DrainDecision {
    pub draining: bool,
    pub deadline_ms: Option<u64>,
    pub generation: u64,
}

impl From<&CellDrainRequest> for DrainDecision {
    fn from(request: &CellDrainRequest) -> Self {
        Self {
            draining: request.draining,
            deadline_ms: request.deadline_unix_ms,
            generation: request.generation,
        }
    }
}

#[derive(Default)]
struct Drain {
    draining: bool,
    deadline_ms: Option<u64>,
    /// Generation of the decision in force.
    generation: u64,
    /// Cancels the deadline task. Replaced under the state lock together with
    /// the fields above, so a stale task can never outlive the drain it served.
    timer: Option<CancellationToken>,
}

struct Inner {
    seats: HashMap<String, SeatEntry>,
    log: SeatLog,
    splices: HashMap<String, SpliceEntry>,
    per_endpoint: HashMap<String, u32>,
    drain: Drain,
    lease_cursor: usize,
}

/// How a Cell reaches its Director.
pub(crate) enum DirectorLink {
    /// Same process.
    Local(Arc<DirectorState>),
    /// Over HTTP, authenticated by the internal secret.
    Remote {
        http: reqwest::Client,
        base_url: String,
        secret: String,
    },
}

/// The Director could not be asked, or did not answer usefully.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct LinkDown(pub String);

impl DirectorLink {
    async fn post<B: serde::Serialize + Sync, R: serde::de::DeserializeOwned>(
        http: &reqwest::Client,
        base_url: &str,
        secret: &str,
        path: &str,
        body: &B,
    ) -> Result<R, LinkDown> {
        let response = http
            .post(format!("{}{path}", base_url.trim_end_matches('/')))
            .header(headers::INTERNAL_SECRET, secret)
            .json(body)
            .send()
            .await
            .map_err(|error| {
                LinkDown(if error.is_timeout() {
                    "timeout".into()
                } else {
                    "unreachable".into()
                })
            })?;
        if !response.status().is_success() {
            return Err(LinkDown(format!("status {}", response.status().as_u16())));
        }
        response
            .json()
            .await
            .map_err(|_| LinkDown("malformed answer".into()))
    }

    async fn heartbeat(&self, request: &HeartbeatRequest) -> Result<HeartbeatResponse, LinkDown> {
        match self {
            Self::Local(director) => director
                .apply_heartbeat(request)
                .await
                .map_err(|error| LinkDown(error.code.to_owned())),
            Self::Remote {
                http,
                base_url,
                secret,
            } => Self::post(http, base_url, secret, "/v1/cells/heartbeat", request).await,
        }
    }

    pub(crate) async fn verify_lease(
        &self,
        request: &LeaseVerifyRequest,
    ) -> Result<relay_proto::LeaseVerifyResponse, LinkDown> {
        match self {
            Self::Local(director) => director
                .verify_lease(request)
                .await
                .map_err(|error| LinkDown(error.code.to_owned())),
            Self::Remote {
                http,
                base_url,
                secret,
            } => {
                Self::post(
                    http,
                    base_url,
                    secret,
                    "/v1/internal/leases/verify",
                    request,
                )
                .await
            }
        }
    }

    pub(crate) async fn token_revoked(&self, jti: &str) -> Result<bool, LinkDown> {
        let request = relay_proto::TokenCheckRequest {
            jti: jti.to_owned(),
        };
        match self {
            Self::Local(director) => director
                .token_revoked(jti)
                .await
                .map_err(|error| LinkDown(error.code.to_owned())),
            Self::Remote {
                http,
                base_url,
                secret,
            } => Self::post::<_, relay_proto::TokenCheckResponse>(
                http,
                base_url,
                secret,
                "/v1/internal/tokens/check",
                &request,
            )
            .await
            .map(|answer| answer.revoked),
        }
    }
}

/// Shared state of a Cell.
pub struct CellState {
    pub(crate) settings: CellSettings,
    pub(crate) verifier: TokenVerifier,
    pub(crate) link: DirectorLink,
    pub(crate) metrics: Arc<Metrics>,
    pub(crate) budget: Arc<ProcessQueuedByteBudget>,
    inner: Mutex<Inner>,
    generations: AtomicU64,
    /// Wakes the heartbeat loop when a seat was taken, left or changed state.
    pub(crate) seats_changed: Notify,
    pub(crate) cancel: CancellationToken,
    pub(crate) tracker: TaskTracker,
}

impl std::fmt::Debug for CellState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CellState")
            .field("cell_id", &self.settings.cell_id)
            .finish_non_exhaustive()
    }
}

/// One reserved splice slot. Dropping it, on any path, gives the slot back:
/// a rejected lease, a refused upgrade, a client that vanished before the
/// upgrade finished, a cancelled handler, or the splice ending.
pub(crate) struct SpliceSlotGuard {
    state: Arc<CellState>,
    pub(crate) splice_id: String,
    pub(crate) endpoint_id: String,
    pub(crate) lease_id: String,
    pub(crate) generation: u64,
    pub(crate) cancelled: watch::Receiver<Option<SpliceCancel>>,
}

impl Drop for SpliceSlotGuard {
    fn drop(&mut self) {
        let mut inner = self.state.lock();
        if inner.splices.remove(&self.splice_id).is_some()
            && let Some(count) = inner.per_endpoint.get_mut(&self.endpoint_id)
        {
            *count = count.saturating_sub(1);
            if *count == 0 {
                inner.per_endpoint.remove(&self.endpoint_id);
            }
        }
        self.state
            .metrics
            .set_splice_slots(inner.splices.len() as u64);
    }
}

/// What a lease token says, after verification.
pub(crate) struct LeaseTerms<'a> {
    pub lease_id: &'a str,
    pub endpoint_id: &'a str,
    pub route_epoch: u64,
}

impl CellState {
    pub(crate) fn new(
        settings: CellSettings,
        verifier: TokenVerifier,
        link: DirectorLink,
        metrics: Arc<Metrics>,
        process_queued_bytes: u64,
        cancel: CancellationToken,
        tracker: TaskTracker,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings,
            verifier,
            link,
            metrics,
            budget: ProcessQueuedByteBudget::new(process_queued_bytes),
            inner: Mutex::new(Inner {
                seats: HashMap::new(),
                log: SeatLog::new(relay_proto::ids::random_id("inc")),
                splices: HashMap::new(),
                per_endpoint: HashMap::new(),
                drain: Drain::default(),
                lease_cursor: 0,
            }),
            generations: AtomicU64::new(0),
            seats_changed: Notify::new(),
            cancel,
            tracker,
        })
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn is_draining(&self) -> bool {
        self.lock().drain.draining
    }

    fn require_internal(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        crate::director::require_secret(
            headers,
            headers::INTERNAL_SECRET,
            &self.settings.internal_secret,
        )
    }

    /// Reserves a splice slot. Nothing about the lease is checked with the
    /// Director yet: the slot exists first, so a revocation racing the check
    /// finds it.
    pub(crate) fn reserve(
        self: &Arc<Self>,
        splice_id: &str,
        lease: &LeaseTerms<'_>,
    ) -> Result<SpliceSlotGuard, ApiError> {
        let mut inner = self.lock();
        if inner.drain.draining {
            return Err(ApiError::unavailable(
                "cell_draining",
                "cell is draining",
                1,
            ));
        }
        let Some(seat) = inner.seats.get(lease.endpoint_id) else {
            return Err(ApiError::not_found(
                "endpoint_offline",
                "no host is connected for this endpoint",
            ));
        };
        if seat
            .route_epoch
            .is_some_and(|epoch| epoch != lease.route_epoch)
        {
            return Err(ApiError::conflict(
                "epoch_stale",
                "the endpoint's placement changed; resolve again",
            ));
        }
        match seat.state {
            SeatState::Active => {}
            SeatState::DrainOnly => {
                return Err(ApiError::unavailable(
                    "host_not_accepting",
                    "the host is not accepting new splices",
                    1,
                ));
            }
        }
        let generation = seat.generation;
        if inner.splices.len() >= self.settings.capacity.get() as usize {
            return Err(ApiError::too_many_requests(
                "cell_at_capacity",
                "cell is at capacity",
            ));
        }
        let used = inner
            .per_endpoint
            .get(lease.endpoint_id)
            .copied()
            .unwrap_or(0);
        if used >= self.settings.max_splices_per_endpoint.get() {
            return Err(ApiError::too_many_requests(
                "quota_exceeded",
                "endpoint splice quota exceeded",
            ));
        }
        if inner.splices.contains_key(splice_id) {
            return Err(ApiError::conflict(
                "splice_exists",
                "splice id is already in use",
            ));
        }
        let (cancel, cancelled) = watch::channel(None);
        inner.splices.insert(
            splice_id.to_owned(),
            SpliceEntry {
                endpoint_id: lease.endpoint_id.to_owned(),
                lease_id: lease.lease_id.to_owned(),
                generation,
                issued_at_ms: None,
                cancel,
                phase: SplicePhase::Admitting,
            },
        );
        inner
            .per_endpoint
            .insert(lease.endpoint_id.to_owned(), used + 1);
        self.metrics.set_splice_slots(inner.splices.len() as u64);
        Ok(SpliceSlotGuard {
            state: Arc::clone(self),
            splice_id: splice_id.to_owned(),
            endpoint_id: lease.endpoint_id.to_owned(),
            lease_id: lease.lease_id.to_owned(),
            generation,
            cancelled,
        })
    }

    /// Tears down matching splices. Returns how many were told to stop.
    pub(crate) fn kick(
        &self,
        endpoint_id: Option<&str>,
        lease_id: Option<&str>,
        reason: SpliceCancel,
    ) -> u64 {
        let inner = self.lock();
        let mut kicked = 0;
        for splice in inner.splices.values() {
            let matches = endpoint_id.is_some_and(|endpoint| splice.endpoint_id == endpoint)
                || lease_id.is_some_and(|lease| splice.lease_id == lease);
            if matches && splice.cancel(reason) {
                kicked += 1;
            }
        }
        kicked
    }

    /// Applies a drain decision of the Director, unless a later one was already applied.
    ///
    /// An answer to a heartbeat sent before an undrain can arrive after the
    /// undrain itself. Applying it would drain the Cell again and, at its
    /// deadline, close splices the operator had just spared. A decision older
    /// than the one in force is therefore dropped, and the same decision
    /// arriving twice changes nothing.
    pub(crate) fn set_drain(self: &Arc<Self>, decision: DrainDecision) {
        let DrainDecision {
            draining,
            deadline_ms,
            generation,
        } = decision;
        let mut inner = self.lock();
        if generation < inner.drain.generation {
            tracing::debug!(
                cell_id = %self.settings.cell_id,
                stale = generation,
                current = inner.drain.generation,
                "ignored a drain decision that a later one had overtaken"
            );
            return;
        }
        inner.drain.generation = generation;
        if inner.drain.draining == draining && inner.drain.deadline_ms == deadline_ms {
            return;
        }
        if let Some(timer) = inner.drain.timer.take() {
            timer.cancel();
        }
        inner.drain.draining = draining;
        inner.drain.deadline_ms = deadline_ms;
        if !draining {
            tracing::info!(cell_id = %self.settings.cell_id, "drain lifted");
            return;
        }
        let grace_ms = deadline_ms.map(|deadline| deadline.saturating_sub(now_unix_ms()));
        tracing::info!(cell_id = %self.settings.cell_id, ?grace_ms, "draining");
        for seat in inner.seats.values() {
            if let Err(error) = seat.outbox.try_send(ControlMessage::Drain { grace_ms }) {
                tracing::debug!(error = %error, "could not tell a host to move");
            }
        }
        if let Some(grace_ms) = grace_ms {
            let timer = self.cancel.child_token();
            inner.drain.timer = Some(timer.clone());
            let state = Arc::clone(self);
            self.tracker.spawn(async move {
                tokio::select! {
                    () = timer.cancelled() => {}
                    () = tokio::time::sleep(Duration::from_millis(grace_ms)) => state.finish_drain(&timer),
                }
            });
        }
    }

    /// Closes what a drain left running once its deadline passed.
    fn finish_drain(&self, timer: &CancellationToken) {
        let inner = self.lock();
        // Checked under the lock that replaces the timer: a superseded task does nothing.
        if timer.is_cancelled() || !inner.drain.draining {
            return;
        }
        let mut closed = 0_u64;
        for splice in inner.splices.values() {
            if splice.cancel(SpliceCancel::Drained) {
                closed += 1;
            }
        }
        for seat in inner.seats.values() {
            seat.close
                .send_replace(Some((close_codes::DRAINING, "cell_draining")));
        }
        tracing::info!(cell_id = %self.settings.cell_id, closed, "drain deadline reached");
    }

    fn heartbeat_request(&self) -> (HeartbeatRequest, crate::seat_log::PageToken) {
        let mut inner = self.lock();
        let (seats, token) = inner.log.page();
        let confirmed: Vec<ActiveLease> = inner
            .splices
            .values()
            .filter_map(|splice| {
                splice.issued_at_ms.map(|issued_at_unix_ms| ActiveLease {
                    lease_id: splice.lease_id.clone(),
                    endpoint_id: splice.endpoint_id.clone(),
                    issued_at_unix_ms,
                })
            })
            .collect();
        // A bounded, rotating window: every splice is reconciled within a few
        // heartbeats however many there are.
        let start = if confirmed.is_empty() {
            0
        } else {
            inner.lease_cursor % confirmed.len()
        };
        let active_leases: Vec<ActiveLease> = confirmed
            .iter()
            .cycle()
            .skip(start)
            .take(confirmed.len().min(MAX_HEARTBEAT_ACTIVE_LEASES))
            .cloned()
            .collect();
        inner.lease_cursor = start + active_leases.len();
        let request = HeartbeatRequest {
            protocol_version: PROTOCOL_VERSION,
            cell_id: self.settings.cell_id.clone(),
            advertise_url: self.settings.advertise_url.clone(),
            internal_url: self.settings.internal_url.clone(),
            capacity: self.settings.capacity.get(),
            max_hosts: self.settings.max_hosts.get(),
            active_splices: u32::try_from(inner.splices.len()).unwrap_or(u32::MAX),
            ready: self.verifier.is_ready(),
            seats,
            active_leases,
        };
        (request, token)
    }

    /// Sends one heartbeat and acts on the Director's answer.
    pub(crate) async fn heartbeat_once(self: &Arc<Self>) -> Result<(), LinkDown> {
        let (request, token) = self.heartbeat_request();
        let answer = self.link.heartbeat(&request).await?;
        self.lock()
            .log
            .acknowledge(token, answer.seat_resync_required);
        self.set_drain(DrainDecision {
            draining: answer.draining,
            deadline_ms: answer.drain_deadline_unix_ms,
            generation: answer.drain_generation,
        });
        for lease_id in &answer.revoked_lease_ids {
            let kicked = self.kick(None, Some(lease_id), SpliceCancel::Revoked);
            self.metrics.add_kicked_splices(kicked);
        }
        if !answer.fenced_seats.is_empty() {
            let inner = self.lock();
            for fenced in &answer.fenced_seats {
                if let Some(seat) = inner
                    .seats
                    .get(&fenced.endpoint_id)
                    .filter(|seat| seat.generation == fenced.generation)
                {
                    seat.close
                        .send_replace(Some((close_codes::EPOCH_STALE, "placement_moved")));
                }
            }
        }
        Ok(())
    }

    /// Heartbeats until the server stops.
    pub(crate) async fn run_heartbeats(self: Arc<Self>) {
        let mut interval = tokio::time::interval(self.settings.heartbeat_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Dialers can reach a host only once the Director knows its seat, so a
        // change is reported early. The pause bounds how often that happens
        // while many hosts arrive together, and lets them share one report.
        let report_pause = self.settings.heartbeat_interval / 5;
        let mut failing = false;
        loop {
            tokio::select! {
                () = self.cancel.cancelled() => return,
                _ = interval.tick() => {}
                () = self.seats_changed.notified() => {
                    tokio::select! {
                        () = self.cancel.cancelled() => return,
                        () = tokio::time::sleep(report_pause) => {}
                    }
                }
            }
            match self.heartbeat_once().await {
                Ok(()) if failing => {
                    failing = false;
                    tracing::info!(cell_id = %self.settings.cell_id, "heartbeats are reaching the director again");
                }
                Ok(()) => {}
                // One line when it starts failing; the rest would only repeat it.
                Err(LinkDown(reason)) if !failing => {
                    failing = true;
                    tracing::warn!(cell_id = %self.settings.cell_id, reason, "heartbeat failed");
                }
                Err(_) => {}
            }
        }
    }
}

/// Routes served by a Cell.
pub(crate) fn cell_api_routes() -> Router<Arc<CellState>> {
    Router::new()
        .route("/v1/control", get(control::control_ws))
        .route("/v1/splice", get(splice::splice_dialer))
        .route("/v1/splice/host", get(splice::splice_host))
        .route("/v1/internal/revoke", post(internal_revoke))
        .route("/v1/internal/drain", post(internal_drain))
}

/// `GET /healthz` of a standalone Cell.
pub(crate) async fn cell_health(State(state): State<Arc<CellState>>) -> Json<HealthResponse> {
    Json(crate::director::health("ok", state.settings.role))
}

/// `GET /readyz` of a standalone Cell: it can judge credentials and is not draining.
pub(crate) async fn cell_ready(State(state): State<Arc<CellState>>) -> Response {
    let ready = state.verifier.is_ready() && !state.is_draining();
    crate::director::readiness_response(ready, state.settings.role)
}

/// `GET /metrics` of a standalone Cell.
pub(crate) async fn cell_metrics(State(state): State<Arc<CellState>>) -> Response {
    state.metrics.set_queued_bytes(state.budget.queued());
    crate::director::metrics_response(&state.metrics)
}

async fn internal_revoke(
    State(state): State<Arc<CellState>>,
    headers: HeaderMap,
    Json(request): Json<CellRevokeRequest>,
) -> Result<Json<CellRevokeResponse>, ApiError> {
    state.require_internal(&headers)?;
    request.validate()?;
    Ok(Json(CellRevokeResponse {
        kicked_splices: state.apply_revoke(&request),
    }))
}

impl CellState {
    /// Closes the splices a revocation names and tells the host about it.
    pub(crate) fn apply_revoke(&self, request: &CellRevokeRequest) -> u64 {
        let kicked = self.kick(
            request.endpoint_id.as_deref(),
            request.lease_id.as_deref(),
            SpliceCancel::Revoked,
        );
        self.metrics.add_kicked_splices(kicked);
        if let Some(endpoint_id) = &request.endpoint_id
            && let Some(seat) = self.lock().seats.get(endpoint_id)
        {
            let notice = ControlMessage::Revoke {
                endpoint_id: Some(endpoint_id.clone()),
                lease_id: request.lease_id.clone(),
                reason: request.reason.clone(),
            };
            if let Err(error) = seat.outbox.try_send(notice) {
                tracing::debug!(error = %error, "could not tell a host about a revocation");
            }
        }
        kicked
    }
}

async fn internal_drain(
    State(state): State<Arc<CellState>>,
    headers: HeaderMap,
    ConnectInfo(ClientAddr(peer)): ConnectInfo<ClientAddr>,
    Json(request): Json<CellDrainRequest>,
) -> Result<Json<CellDrainResponse>, ApiError> {
    state.require_internal(&headers)?;
    tracing::debug!(peer = %peer, draining = request.draining, generation = request.generation, "drain pushed by the director");
    state.set_drain(DrainDecision::from(&request));
    Ok(Json(CellDrainResponse {
        draining: state.is_draining(),
    }))
}

/// Maps a lease verdict onto the answer a dialer gets.
pub(crate) fn lease_refusal(verdict: LeaseVerdict) -> Option<ApiError> {
    let code = verdict.as_str();
    match verdict {
        LeaseVerdict::Valid => None,
        LeaseVerdict::Unknown | LeaseVerdict::Expired | LeaseVerdict::Revoked => {
            Some(ApiError::unauthorized(code, "lease is not valid"))
        }
        LeaseVerdict::EndpointMismatch => Some(ApiError::forbidden(
            code,
            "lease is bound to another endpoint",
        )),
        LeaseVerdict::NotHere | LeaseVerdict::EpochStale => Some(ApiError::conflict(
            "epoch_stale",
            "the endpoint's placement changed; resolve again",
        )),
    }
}

/// An error answer for a failed WebSocket upgrade precondition.
pub(crate) fn refuse(status: StatusCode, code: &'static str, message: &str) -> Response {
    ApiError::new(status, code, message).into_response()
}
