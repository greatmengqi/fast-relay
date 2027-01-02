//! Cell data plane: host Control WebSockets, blind splice forwarding, quota,
//! drain and real-time revocation.

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use relay_proto::protocol::{MAX_CONTROL_FRAME_BYTES, MAX_SPLICE_FRAME_BYTES};
use relay_proto::{
    CellDrainRequest, CellDrainResponse, CellRevokeRequest, CellRevokeResponse, ControlMessage,
    HealthResponse, HeartbeatRequest, HeartbeatResponse, LeaseVerifyRequest, LeaseVerifyResponse,
    PROTOCOL_VERSION, TokenScope, close_codes,
    ids::{random_id, validate_endpoint_id, validate_resource_id},
    now_unix_ms,
};
use relay_store::{CellHeartbeat, RelayStore};
use serde::Deserialize;
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::auth::{
    AuthError, INTERNAL_SECRET_HEADER, TokenVerifier, constant_time_eq, require_cell,
    require_endpoint, require_scope,
};
use crate::director::{effective_drain_deadline_ms, metrics_response};
use crate::error::{ApiError, bearer_token, parse_optional_json};
use crate::metrics::{Metrics, TrafficObserver, TrafficSnapshot};

/// Cell-specific configuration values.
#[derive(Debug, Clone)]
pub struct CellConfig {
    /// Role label reported by `/healthz`.
    pub role_label: String,
    /// Cell identifier.
    pub cell_id: String,
    /// Dialer-facing WebSocket base URL.
    pub advertise_url: String,
    /// Director-to-Cell internal HTTP base URL.
    pub internal_url: String,
    /// Shared secret for internal calls.
    pub internal_secret: String,
    /// Advertised total splice capacity.
    pub capacity: u32,
    /// Maximum concurrent inbound splices per endpoint.
    pub max_splices_per_endpoint: usize,
    /// How long to wait for the host to dial back after `OpenSplice`.
    pub host_timeout_ms: u64,
    /// Heartbeat interval in milliseconds.
    pub heartbeat_interval_ms: u64,
    /// Director base HTTP URL.
    pub director_url: String,
    /// Idle timeout for host Control WebSocket sessions in milliseconds.
    pub control_idle_timeout_ms: u64,
    /// Heartbeat interval advertised to hosts in `HelloAck`.
    pub control_heartbeat_interval_ms: u64,
    /// First-frame (`Hello`) timeout in milliseconds.
    pub hello_timeout_ms: u64,
    /// Bounded peer-frame drain timeout after sending a splice close frame.
    pub close_drain_timeout_ms: u64,
    /// Default drain grace deadline in milliseconds when a push omits one.
    pub drain_default_deadline_ms: u64,
    /// Maximum drain grace deadline in milliseconds.
    pub drain_max_deadline_ms: u64,
}

impl CellConfig {
    /// Builds the Cell configuration from the unified server config.
    #[must_use]
    pub fn from_server_config(config: &crate::config::ServerConfig) -> Self {
        Self {
            role_label: config.role.as_str().to_owned(),
            cell_id: config.cell_id.clone(),
            advertise_url: config.advertise_url.clone().unwrap_or_default(),
            internal_url: config.internal_url.clone().unwrap_or_default(),
            internal_secret: config.internal_secret.clone(),
            capacity: config.cell_capacity,
            max_splices_per_endpoint: config.max_splices_per_endpoint,
            host_timeout_ms: config.host_timeout_ms,
            heartbeat_interval_ms: config.heartbeat_interval_ms,
            director_url: config.director_url.clone().unwrap_or_default(),
            control_idle_timeout_ms: config.control_idle_timeout_ms,
            control_heartbeat_interval_ms: config.control_heartbeat_interval_ms,
            hello_timeout_ms: config.cell_hello_timeout_ms,
            close_drain_timeout_ms: config.cell_close_drain_timeout_ms,
            drain_default_deadline_ms: config.drain_default_deadline_ms,
            drain_max_deadline_ms: config.drain_max_deadline_ms,
        }
    }

    /// Overrides the resolved Cell identity and internal secret.
    #[must_use]
    pub fn with_identity(mut self, cell_id: String, internal_secret: String) -> Self {
        self.cell_id = cell_id;
        self.internal_secret = internal_secret;
        self
    }

    /// Overrides the resolved URLs used by the Cell.
    #[must_use]
    pub fn with_resolved_urls(
        mut self,
        advertise_url: String,
        internal_url: String,
        director_url: String,
    ) -> Self {
        self.advertise_url = advertise_url;
        self.internal_url = internal_url;
        self.director_url = director_url;
        self
    }
}

/// Reason a splice task is being torn down.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpliceCancel {
    /// Normal operation.
    Active,
    /// Lease or endpoint was revoked.
    Revoked,
    /// Cell drain deadline elapsed.
    Drained,
    /// Host Control connection disappeared.
    HostGone,
    /// The server is shutting down.
    Shutdown,
}

impl SpliceCancel {
    const fn drains_after_close(self) -> bool {
        match self {
            Self::Revoked | Self::Drained | Self::HostGone => true,
            Self::Active | Self::Shutdown => false,
        }
    }
}

fn close_info(signal: SpliceCancel) -> (u16, &'static str) {
    match signal {
        SpliceCancel::Active => (1000, "normal"),
        SpliceCancel::Revoked => (close_codes::REVOKED, "revoked"),
        SpliceCancel::Drained => (close_codes::DRAINING, "draining"),
        SpliceCancel::HostGone => (close_codes::ENDPOINT_OFFLINE, "host_disconnected"),
        SpliceCancel::Shutdown => (1001, "server_shutdown"),
    }
}

enum ControlCommand {
    Message(ControlMessage),
    Close { code: u16, reason: &'static str },
}

struct EndpointControl {
    conn_id: String,
    tx: mpsc::Sender<ControlCommand>,
}

struct SpliceSignal {
    token: CancellationToken,
    reason: Mutex<SpliceCancel>,
}

impl SpliceSignal {
    fn new() -> Self {
        Self {
            token: CancellationToken::new(),
            reason: Mutex::new(SpliceCancel::Active),
        }
    }

    fn cancel(&self, reason: SpliceCancel) {
        {
            let mut guard = lock(&self.reason);
            if *guard == SpliceCancel::Active {
                *guard = reason;
            }
        }
        self.token.cancel();
    }

    fn reason(&self) -> SpliceCancel {
        *lock(&self.reason)
    }
}

struct ActiveSplice {
    endpoint_id: String,
    lease_id: String,
    signal: Arc<SpliceSignal>,
}

struct PendingSplice {
    endpoint_id: String,
    host_tx: oneshot::Sender<HostJoin>,
}

struct HostJoin {
    ws: WebSocket,
}

#[derive(Clone)]
pub(crate) struct DirectorClient {
    base_url: String,
    internal_secret: String,
    http: reqwest::Client,
}

#[derive(Debug)]
pub(crate) enum VerifyError {
    EpochStale(String),
    Unavailable(String),
}

impl DirectorClient {
    async fn verify_lease(
        &self,
        request: &LeaseVerifyRequest,
    ) -> Result<LeaseVerifyResponse, VerifyError> {
        let url = format!(
            "{}/v1/internal/leases/verify",
            self.base_url.trim_end_matches('/')
        );
        let response = self
            .http
            .post(url)
            .header(INTERNAL_SECRET_HEADER, &self.internal_secret)
            .json(request)
            .send()
            .await
            .map_err(|err| VerifyError::Unavailable(err.to_string()))?;
        let status = response.status();
        if status == StatusCode::CONFLICT {
            let message = response
                .text()
                .await
                .unwrap_or_else(|err| format!("epoch stale: {err}"));
            return Err(VerifyError::EpochStale(message));
        }
        if !status.is_success() {
            return Err(VerifyError::Unavailable(format!(
                "director returned HTTP {status}"
            )));
        }
        response
            .json::<LeaseVerifyResponse>()
            .await
            .map_err(|err| VerifyError::Unavailable(err.to_string()))
    }
}

struct DrainTimer {
    generation: u64,
    director_deadline_ms: Option<u64>,
    cancel: CancellationToken,
}

/// Shared Cell state.
pub struct CellState {
    pub(crate) config: CellConfig,
    pub(crate) verifier: TokenVerifier,
    pub(crate) director: DirectorClient,
    pub(crate) store: Option<Arc<dyn RelayStore>>,
    pub(crate) metrics: Arc<Metrics>,
    pub(crate) observer: Arc<TrafficObserver>,
    pub(crate) http: reqwest::Client,
    endpoints: Mutex<HashMap<String, EndpointControl>>,
    pending: Mutex<HashMap<String, PendingSplice>>,
    active: Mutex<HashMap<String, ActiveSplice>>,
    draining: AtomicBool,
    drain_generation: AtomicU64,
    drain_timer: Mutex<Option<DrainTimer>>,
    pub(crate) cell_incarnation: String,
    /// Serializes endpoint snapshots with route syncs so a stale heartbeat can
    /// never remove a route that was just registered.
    route_sync: AsyncMutex<()>,
    pub(crate) cancel: CancellationToken,
    pub(crate) tracker: TaskTracker,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl CellState {
    /// Whether the Cell is currently draining.
    #[must_use]
    pub fn is_draining(&self) -> bool {
        self.draining.load(Ordering::Relaxed)
    }

    fn begin_drain(&self) {
        let was_draining = self.draining.swap(true, Ordering::Relaxed);
        if was_draining {
            return;
        }
        if self.config.role_label != crate::config::Role::Combined.as_str() {
            self.metrics.record_drain(&self.config.role_label);
        }
        let endpoints = lock(&self.endpoints);
        for control in endpoints.values() {
            if let Err(err) = control.tx.try_send(ControlCommand::Close {
                code: close_codes::DRAINING,
                reason: "cell_draining",
            }) {
                tracing::debug!(error = ?err, "could not notify control connection of drain");
            }
        }
    }

    fn end_drain(&self) {
        let was_draining = self.draining.swap(false, Ordering::Relaxed);
        self.drain_generation.fetch_add(1, Ordering::SeqCst);
        if let Some(timer) = lock(&self.drain_timer).take() {
            timer.cancel.cancel();
        }
        if was_draining {
            tracing::info!(cell_id = %self.config.cell_id, "cell left draining state");
        }
    }

    fn schedule_drain(self: &Arc<Self>, deadline_ms: u64, director_deadline_ms: Option<u64>) {
        let generation = self
            .drain_generation
            .fetch_add(1, Ordering::SeqCst)
            .saturating_add(1);
        let cancel = {
            let mut guard = lock(&self.drain_timer);
            if let Some(previous) = guard.take() {
                previous.cancel.cancel();
            }
            let cancel = CancellationToken::new();
            *guard = Some(DrainTimer {
                generation,
                director_deadline_ms,
                cancel: cancel.clone(),
            });
            cancel
        };
        if !self.is_draining() {
            return;
        }
        let now = now_unix_ms();
        if deadline_ms <= now {
            let (kicked, _) = self.cancel_matching(None, None, SpliceCancel::Drained);
            tracing::info!(kicked_splices = kicked, "drain deadline elapsed");
            return;
        }
        let delay = Duration::from_millis(deadline_ms.saturating_sub(now));
        let state = Arc::clone(self);
        self.tracker.spawn(async move {
            tokio::select! {
                () = state.cancel.cancelled() => {}
                () = cancel.cancelled() => {}
                () = tokio::time::sleep(delay) => {
                    let should_kick = {
                        let guard = lock(&state.drain_timer);
                        state.is_draining()
                            && state.drain_generation.load(Ordering::SeqCst) == generation
                            && guard
                                .as_ref()
                                .is_some_and(|timer| timer.generation == generation)
                    };
                    if should_kick {
                        let (kicked, _) =
                            state.cancel_matching(None, None, SpliceCancel::Drained);
                        tracing::info!(kicked_splices = kicked, "drain deadline elapsed");
                    }
                }
            }
        });
    }

    fn apply_authoritative_drain(
        self: &Arc<Self>,
        draining: bool,
        drain_deadline_ms: Option<u64>,
        server_time_unix_ms: u64,
    ) {
        if !draining {
            self.end_drain();
            return;
        }
        self.begin_drain();
        let Some(deadline_abs) = drain_deadline_ms else {
            if lock(&self.drain_timer).is_none() {
                let effective = effective_drain_deadline_ms(
                    None,
                    self.config.drain_default_deadline_ms,
                    self.config.drain_max_deadline_ms,
                );
                let deadline = now_unix_ms().saturating_add(effective);
                self.schedule_drain(deadline, None);
            }
            return;
        };
        let already_scheduled = {
            let guard = lock(&self.drain_timer);
            guard
                .as_ref()
                .is_some_and(|timer| timer.director_deadline_ms == Some(deadline_abs))
        };
        if already_scheduled {
            return;
        }
        let relative_ms = deadline_abs.saturating_sub(server_time_unix_ms);
        let local_deadline = now_unix_ms().saturating_add(relative_ms);
        self.schedule_drain(local_deadline, Some(deadline_abs));
    }

    /// Current active (including pending) splice count.
    #[must_use]
    pub fn active_splices(&self) -> u32 {
        let active = lock(&self.active);
        u32::try_from(active.len()).unwrap_or(u32::MAX)
    }

    /// Lease ids currently held by active or pending splices, sorted and deduped.
    #[must_use]
    pub fn active_lease_ids(&self) -> Vec<String> {
        let active = lock(&self.active);
        let mut ids: Vec<String> = active
            .values()
            .map(|entry| entry.lease_id.clone())
            .collect();
        ids.sort();
        ids.dedup();
        ids
    }

    /// Sorted list of currently registered endpoints.
    #[must_use]
    pub fn endpoint_ids(&self) -> Vec<String> {
        let endpoints = lock(&self.endpoints);
        let mut ids: Vec<String> = endpoints.keys().cloned().collect();
        ids.sort();
        ids
    }

    /// Returns a snapshot of recently relayed ciphertext frames.
    #[must_use]
    pub fn traffic_snapshot(&self) -> TrafficSnapshot {
        self.observer.snapshot()
    }

    /// Authenticates an internal Director → Cell request.
    ///
    /// # Errors
    /// Returns a 401 [`ApiError`] when the internal secret is missing or wrong.
    pub fn require_internal(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        let provided = headers
            .get(INTERNAL_SECRET_HEADER)
            .and_then(|value| value.to_str().ok())
            .ok_or_else(|| {
                ApiError::unauthorized("missing_internal_secret", "internal secret header missing")
            })?;
        if constant_time_eq(provided.as_bytes(), self.config.internal_secret.as_bytes()) {
            Ok(())
        } else {
            Err(ApiError::unauthorized(
                "invalid_internal_secret",
                "internal secret mismatch",
            ))
        }
    }

    fn register_endpoint(&self, endpoint_id: String, tx: mpsc::Sender<ControlCommand>) -> String {
        let conn_id = random_id("ctrl");
        let previous = {
            let mut endpoints = lock(&self.endpoints);
            endpoints.insert(
                endpoint_id,
                EndpointControl {
                    conn_id: conn_id.clone(),
                    tx,
                },
            )
        };
        if let Some(old) = previous
            && let Err(err) = old
                .tx
                .try_send(ControlCommand::Message(ControlMessage::Error {
                    code: "superseded".to_owned(),
                    message: "a new Control connection replaced this one".to_owned(),
                }))
        {
            tracing::debug!(error = ?err, "superseded control connection could not be notified");
        }
        self.metrics.record_control_opened(&self.config.role_label);
        conn_id
    }

    async fn unregister_endpoint(&self, endpoint_id: &str, conn_id: &str) -> bool {
        let removed = {
            let mut endpoints = lock(&self.endpoints);
            let matches = endpoints
                .get(endpoint_id)
                .is_some_and(|control| control.conn_id == conn_id);
            if matches {
                endpoints.remove(endpoint_id);
                true
            } else {
                false
            }
        };
        if removed {
            self.metrics.record_control_closed();
            self.sync_routes_if_shared().await;
            if !self.is_draining() {
                let (kicked, _) =
                    self.cancel_matching(Some(endpoint_id), None, SpliceCancel::HostGone);
                if kicked > 0 {
                    tracing::debug!(
                        endpoint_id = %endpoint_id,
                        kicked_splices = kicked,
                        "cancelled splices after host control disconnected"
                    );
                }
            }
        }
        removed
    }

    async fn sync_routes_if_shared(&self) {
        if let Some(store) = &self.store {
            let _guard = self.route_sync.lock().await;
            let endpoints = self.endpoint_ids();
            if let Err(err) = store
                .sync_cell_routes(&self.config.cell_id, &endpoints, now_unix_ms())
                .await
            {
                tracing::warn!(error = %err, "failed to sync cell routes");
            }
        }
    }

    fn cancel_matching(
        &self,
        endpoint_id: Option<&str>,
        lease_id: Option<&str>,
        reason: SpliceCancel,
    ) -> (u64, Vec<String>) {
        let active = lock(&self.active);
        let match_all = endpoint_id.is_none() && lease_id.is_none();
        let mut kicked = 0_u64;
        let mut affected = BTreeSet::new();
        for entry in active.values() {
            let matches = match_all
                || endpoint_id.is_some_and(|target| target == entry.endpoint_id)
                || lease_id.is_some_and(|target| target == entry.lease_id);
            if matches {
                entry.signal.cancel(reason);
                kicked = kicked.saturating_add(1);
                affected.insert(entry.endpoint_id.clone());
            }
        }
        (kicked, affected.into_iter().collect())
    }

    fn cleanup_splice(&self, splice_id: &str) {
        let removed = lock(&self.active).remove(splice_id);
        drop(removed);
    }
}

/// Builds the Cell API routes (without `/healthz` and `/metrics`).
pub fn cell_api_routes() -> Router<Arc<CellState>> {
    Router::new()
        .route("/v1/control", get(control_ws))
        .route("/v1/splice", get(splice_dialer))
        .route("/v1/splice/host", get(splice_host))
        .route("/v1/internal/revoke", post(internal_revoke))
        .route("/v1/internal/drain", post(internal_drain))
        .route("/v1/internal/undrain", post(internal_undrain))
}

/// `GET /healthz` for the Cell role.
pub async fn cell_health(State(state): State<Arc<CellState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_owned(),
        role: state.config.role_label.clone(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    })
}

/// `GET /readyz` for the Cell role: fails while draining or before JWKS is ready.
pub async fn cell_ready(State(state): State<Arc<CellState>>) -> Response {
    if state.is_draining() {
        return ApiError::service_unavailable(
            "cell_draining",
            "cell is draining and not ready for traffic",
        )
        .into_response();
    }
    if !state.verifier.is_ready().await {
        return ApiError::service_unavailable(
            "jwks_unavailable",
            "cell has not cached public keys from the director",
        )
        .into_response();
    }
    Json(HealthResponse {
        status: "ready".to_owned(),
        role: state.config.role_label.clone(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    })
    .into_response()
}

/// `GET /metrics` for the Cell role.
pub async fn cell_metrics(State(state): State<Arc<CellState>>) -> Response {
    metrics_response(&state.metrics)
}

#[derive(Debug, Deserialize)]
struct ControlQuery {
    endpoint: String,
}

#[derive(Debug, Deserialize)]
struct SpliceDialerQuery {
    #[serde(default)]
    splice_id: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SpliceHostQuery {
    splice_id: String,
    endpoint: String,
}

async fn control_ws(
    State(state): State<Arc<CellState>>,
    headers: HeaderMap,
    Query(query): Query<ControlQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let token = bearer_token(&headers)?;
    let claims = state.verifier.verify(token).await?;
    require_scope(&claims, TokenScope::HostControl)?;
    require_endpoint(&claims, &query.endpoint)?;
    require_cell(&claims, &state.config.cell_id)?;
    validate_endpoint_id(&query.endpoint).map_err(ApiError::from)?;
    if claims.cell_id.is_some() && claims.route_epoch.is_none() {
        return Err(ApiError::forbidden(
            "missing_route_epoch",
            "cell-bound host tokens must carry a route_epoch",
        ));
    }
    if let Some(route_epoch) = claims.route_epoch {
        let verdict = state
            .director
            .verify_lease(&LeaseVerifyRequest {
                lease_id: claims.jti.clone(),
                endpoint_id: query.endpoint.clone(),
                cell_id: state.config.cell_id.clone(),
                route_epoch: Some(route_epoch),
            })
            .await;
        match verdict {
            Ok(response) if response.valid => {}
            Ok(response) => {
                return Err(ApiError::unauthorized(
                    response
                        .reason
                        .unwrap_or_else(|| "assignment_invalid".to_owned()),
                    "host assignment rejected by director",
                ));
            }
            Err(VerifyError::EpochStale(message)) => {
                state
                    .metrics
                    .record_epoch_fencing_rejection(&state.config.role_label);
                return Err(ApiError::new(StatusCode::CONFLICT, "epoch_stale", message));
            }
            Err(VerifyError::Unavailable(message)) => {
                return Err(ApiError::service_unavailable(
                    "director_unavailable",
                    message,
                ));
            }
        }
    }
    if state.is_draining() {
        return Err(ApiError::service_unavailable(
            "cell_draining",
            "cell is draining and rejects new Control registrations",
        ));
    }
    let state_for_task = state.clone();
    let endpoint_id = query.endpoint;
    Ok(ws
        .max_message_size(MAX_CONTROL_FRAME_BYTES)
        .max_frame_size(MAX_CONTROL_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            if state_for_task.cancel.is_cancelled() {
                return;
            }
            let task_state = state_for_task.clone();
            state_for_task
                .tracker
                .spawn(control_session(task_state, socket, endpoint_id));
        }))
}

async fn send_control_message(socket: &mut WebSocket, message: &ControlMessage) -> Result<(), ()> {
    let text = serde_json::to_string(message).map_err(|_| ())?;
    socket
        .send(Message::Text(text.into()))
        .await
        .map_err(|_| ())
}

async fn close_socket(socket: &mut WebSocket, code: u16, reason: &str) {
    if let Err(err) = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.to_owned().into(),
        })))
        .await
    {
        tracing::debug!(error = ?err, code, "failed to send websocket close frame");
    }
}

async fn control_session(state: Arc<CellState>, mut socket: WebSocket, endpoint_id: String) {
    let hello_timeout = Duration::from_millis(state.config.hello_timeout_ms);
    let first = tokio::time::timeout(hello_timeout, socket.recv()).await;
    let hello = match first {
        Ok(Some(Ok(Message::Text(text)))) => match serde_json::from_str::<ControlMessage>(&text) {
            Ok(message) => message,
            Err(_) => {
                close_socket(&mut socket, close_codes::PROTOCOL_ERROR, "invalid_hello").await;
                return;
            }
        },
        Ok(Some(Ok(Message::Close(_)))) | Ok(None) => return,
        Ok(_) => {
            close_socket(&mut socket, close_codes::PROTOCOL_ERROR, "expected_hello").await;
            return;
        }
        Err(_) => {
            close_socket(&mut socket, close_codes::PROTOCOL_ERROR, "hello_timeout").await;
            return;
        }
    };

    match hello {
        ControlMessage::Hello {
            protocol_version,
            endpoint_id: hello_endpoint,
        } => {
            if protocol_version != PROTOCOL_VERSION {
                close_socket(
                    &mut socket,
                    close_codes::PROTOCOL_ERROR,
                    "unsupported_version",
                )
                .await;
                return;
            }
            if hello_endpoint != endpoint_id {
                close_socket(&mut socket, close_codes::FORBIDDEN, "endpoint_mismatch").await;
                return;
            }
        }
        ControlMessage::HelloAck { .. }
        | ControlMessage::OpenSplice { .. }
        | ControlMessage::Revoke { .. }
        | ControlMessage::Error { .. } => {
            close_socket(&mut socket, close_codes::PROTOCOL_ERROR, "expected_hello").await;
            return;
        }
    }

    if state.is_draining() {
        close_socket(&mut socket, close_codes::DRAINING, "cell_draining").await;
        return;
    }

    let (tx, mut rx) = mpsc::channel::<ControlCommand>(64);
    let conn_id = state.register_endpoint(endpoint_id.clone(), tx);
    state.sync_routes_if_shared().await;

    let ack = ControlMessage::HelloAck {
        protocol_version: PROTOCOL_VERSION,
        cell_id: state.config.cell_id.clone(),
        endpoint_id: endpoint_id.clone(),
        heartbeat_interval_ms: state.config.control_heartbeat_interval_ms,
    };
    if send_control_message(&mut socket, &ack).await.is_err() {
        state.unregister_endpoint(&endpoint_id, &conn_id).await;
        return;
    }

    let idle_timeout = Duration::from_millis(state.config.control_idle_timeout_ms);
    let ping_interval = idle_timeout / 2;
    let mut last_seen = tokio::time::Instant::now();
    let mut next_ping = last_seen + ping_interval;
    loop {
        let idle_deadline = last_seen + idle_timeout;
        tokio::select! {
            () = state.cancel.cancelled() => {
                close_socket(&mut socket, 1001, "server_shutdown").await;
                break;
            }
            outgoing = rx.recv() => {
                match outgoing {
                    Some(ControlCommand::Message(message)) => {
                        if send_control_message(&mut socket, &message).await.is_err() {
                            break;
                        }
                    }
                    Some(ControlCommand::Close { code, reason }) => {
                        close_socket(&mut socket, code, reason).await;
                        break;
                    }
                    None => {
                        close_socket(&mut socket, close_codes::SUPERSEDED, "superseded").await;
                        break;
                    }
                }
            }
            incoming = socket.recv() => {
                last_seen = tokio::time::Instant::now();
                match incoming {
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Text(_))) => {
                        close_socket(&mut socket, close_codes::PROTOCOL_ERROR, "unexpected_control_message")
                            .await;
                        break;
                    }
                    Some(Ok(Message::Binary(_))) => {
                        close_socket(&mut socket, close_codes::PROTOCOL_ERROR, "unexpected_binary_frame")
                            .await;
                        break;
                    }
                    Some(Err(_)) => break,
                }
            }
            () = tokio::time::sleep_until(next_ping) => {
                if socket.send(Message::Ping(Vec::new().into())).await.is_err() {
                    break;
                }
                next_ping = tokio::time::Instant::now() + ping_interval;
            }
            () = tokio::time::sleep_until(idle_deadline) => {
                close_socket(&mut socket, 1000, "control_idle_timeout").await;
                break;
            }
        }
    }

    state.unregister_endpoint(&endpoint_id, &conn_id).await;
    tracing::debug!(endpoint_id = %endpoint_id, "control connection closed");
}

async fn splice_dialer(
    State(state): State<Arc<CellState>>,
    headers: HeaderMap,
    Query(query): Query<SpliceDialerQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let token = bearer_token(&headers)?;
    let claims = state.verifier.verify(token).await?;
    require_scope(&claims, TokenScope::LeaseSplice)?;
    require_cell(&claims, &state.config.cell_id)?;
    let endpoint_id = claims.endpoint.clone().ok_or(AuthError::MissingEndpoint)?;
    validate_endpoint_id(&endpoint_id).map_err(ApiError::from)?;
    validate_resource_id("lease_id", &claims.jti).map_err(ApiError::from)?;

    let verdict = state
        .director
        .verify_lease(&LeaseVerifyRequest {
            lease_id: claims.jti.clone(),
            endpoint_id: endpoint_id.clone(),
            cell_id: state.config.cell_id.clone(),
            route_epoch: claims.route_epoch,
        })
        .await;
    let verdict = match verdict {
        Ok(verdict) => verdict,
        Err(VerifyError::EpochStale(message)) => {
            state
                .metrics
                .record_epoch_fencing_rejection(&state.config.role_label);
            return Err(ApiError::new(StatusCode::CONFLICT, "epoch_stale", message));
        }
        Err(VerifyError::Unavailable(message)) => {
            return Err(ApiError::service_unavailable(
                "director_unavailable",
                message,
            ));
        }
    };
    if !verdict.valid {
        return Err(ApiError::unauthorized(
            verdict.reason.unwrap_or_else(|| "lease_invalid".to_owned()),
            "lease rejected by director",
        ));
    }
    if state.is_draining() {
        return Err(ApiError::service_unavailable(
            "cell_draining",
            "cell is draining and rejects new splices",
        ));
    }

    let control_tx = {
        let endpoints = lock(&state.endpoints);
        endpoints
            .get(&endpoint_id)
            .map(|control| control.tx.clone())
    };
    let Some(control_tx) = control_tx else {
        return Err(ApiError::not_found(
            "endpoint_offline",
            format!("endpoint {endpoint_id} is not registered on this cell"),
        ));
    };

    let splice_id = match query.splice_id {
        Some(value) => {
            validate_resource_id("splice_id", &value).map_err(ApiError::from)?;
            value
        }
        None => random_id("splice"),
    };
    let signal = Arc::new(SpliceSignal::new());
    let (host_tx, host_rx) = oneshot::channel::<HostJoin>();

    {
        let mut active = lock(&state.active);
        if active.contains_key(&splice_id) {
            return Err(ApiError::new(
                axum::http::StatusCode::CONFLICT,
                "splice_exists",
                format!("splice {splice_id} already exists"),
            ));
        }
        let capacity = usize::try_from(state.config.capacity).unwrap_or(usize::MAX);
        if active.len() >= capacity {
            return Err(ApiError::too_many_requests(
                "capacity_exceeded",
                format!(
                    "cell {} reached its capacity of {} concurrent splices",
                    state.config.cell_id, state.config.capacity
                ),
            ));
        }
        let current = active
            .values()
            .filter(|entry| entry.endpoint_id == endpoint_id)
            .count();
        if current >= state.config.max_splices_per_endpoint {
            return Err(ApiError::too_many_requests(
                "quota_exceeded",
                format!(
                    "endpoint {endpoint_id} reached the limit of {} concurrent splices",
                    state.config.max_splices_per_endpoint
                ),
            ));
        }
        active.insert(
            splice_id.clone(),
            ActiveSplice {
                endpoint_id: endpoint_id.clone(),
                lease_id: claims.jti.clone(),
                signal: Arc::clone(&signal),
            },
        );
    }
    {
        let mut pending = lock(&state.pending);
        pending.insert(
            splice_id.clone(),
            PendingSplice {
                endpoint_id: endpoint_id.clone(),
                host_tx,
            },
        );
    }

    let open = ControlMessage::OpenSplice {
        splice_id: splice_id.clone(),
        endpoint_id: endpoint_id.clone(),
        lease_id: claims.jti.clone(),
        expires_at_unix_ms: claims.exp.saturating_mul(1000),
    };
    if control_tx
        .send(ControlCommand::Message(open))
        .await
        .is_err()
    {
        state.cleanup_splice(&splice_id);
        drop(lock(&state.pending).remove(&splice_id));
        return Err(ApiError::not_found(
            "endpoint_offline",
            "host control connection closed",
        ));
    }

    let lease_id = claims.jti.clone();
    let state_for_task = state.clone();
    Ok(ws
        .max_message_size(MAX_SPLICE_FRAME_BYTES)
        .max_frame_size(MAX_SPLICE_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            if state_for_task.cancel.is_cancelled() {
                return;
            }
            let task_state = state_for_task.clone();
            state_for_task.tracker.spawn(run_dialer_splice(
                task_state,
                socket,
                splice_id,
                endpoint_id,
                lease_id,
                host_rx,
                signal,
            ));
        }))
}

enum WaitOutcome {
    Joined(Box<HostJoin>),
    TimedOut,
    Cancelled(SpliceCancel),
}

async fn run_dialer_splice(
    state: Arc<CellState>,
    mut dialer: WebSocket,
    splice_id: String,
    endpoint_id: String,
    lease_id: String,
    host_rx: oneshot::Receiver<HostJoin>,
    signal: Arc<SpliceSignal>,
) {
    let timeout = Duration::from_millis(state.config.host_timeout_ms);
    let outcome = tokio::select! {
        joined = host_rx => match joined {
            Ok(join) => WaitOutcome::Joined(Box::new(join)),
            Err(_) => WaitOutcome::Cancelled(SpliceCancel::HostGone),
        },
        () = tokio::time::sleep(timeout) => WaitOutcome::TimedOut,
        () = signal.token.cancelled() => WaitOutcome::Cancelled(signal.reason()),
        () = state.cancel.cancelled() => WaitOutcome::Cancelled(SpliceCancel::Shutdown),
    };
    drop(lock(&state.pending).remove(&splice_id));

    match outcome {
        WaitOutcome::Joined(join) => {
            let mut host = join.ws;
            let current = signal.reason();
            if current != SpliceCancel::Active {
                let (code, reason) = close_info(current);
                close_socket(&mut dialer, code, reason).await;
                close_socket(&mut host, code, reason).await;
            } else {
                state.metrics.record_splice_opened(&state.config.role_label);
                proxy_splice(state.clone(), dialer, host, &endpoint_id, &lease_id, signal).await;
            }
        }
        WaitOutcome::TimedOut => {
            state.metrics.record_host_timeout(&state.config.role_label);
            close_socket(&mut dialer, close_codes::HOST_TIMEOUT, "host_timeout").await;
        }
        WaitOutcome::Cancelled(signal) => {
            let (code, reason) = close_info(signal);
            close_socket(&mut dialer, code, reason).await;
        }
    }
    state.cleanup_splice(&splice_id);
    tracing::debug!(endpoint_id = %endpoint_id, lease_id = %lease_id, splice_id = %splice_id, "splice task finished");
}

async fn proxy_splice(
    state: Arc<CellState>,
    dialer: WebSocket,
    host: WebSocket,
    endpoint_id: &str,
    lease_id: &str,
    signal: Arc<SpliceSignal>,
) {
    let (dialer_tx, dialer_rx) = dialer.split();
    let (host_tx, host_rx) = host.split();
    let stop = CancellationToken::new();
    let forward_dialer_to_host = run_half(
        dialer_rx,
        host_tx,
        Arc::clone(&signal),
        stop.clone(),
        state.clone(),
    );
    let forward_host_to_dialer = run_half(host_rx, dialer_tx, signal, stop, state.clone());
    let (dialer_half, host_half) = tokio::join!(forward_dialer_to_host, forward_host_to_dialer);
    state.metrics.record_splice_closed();
    let drain_timeout = Duration::from_millis(state.config.close_drain_timeout_ms);
    tokio::join!(
        close_half(dialer_half, drain_timeout),
        close_half(host_half, drain_timeout)
    );
    tracing::debug!(endpoint_id = %endpoint_id, lease_id = %lease_id, "splice closed");
}

struct HalfExit {
    rx: SplitStream<WebSocket>,
    tx: SplitSink<WebSocket, Message>,
    drain_after_close: bool,
}

async fn run_half(
    mut rx: SplitStream<WebSocket>,
    mut tx: SplitSink<WebSocket, Message>,
    cancel: Arc<SpliceSignal>,
    stop: CancellationToken,
    state: Arc<CellState>,
) -> HalfExit {
    let mut code: u16 = 1000;
    let mut reason: &'static str = "normal";
    let mut drain_after_close = false;
    loop {
        if cancel.token.is_cancelled() {
            let signal = cancel.reason();
            let (cancel_code, cancel_reason) = close_info(signal);
            code = cancel_code;
            reason = cancel_reason;
            drain_after_close = signal.drains_after_close();
            break;
        }
        tokio::select! {
            biased;
            () = cancel.token.cancelled() => {
                let signal = cancel.reason();
                let (cancel_code, cancel_reason) = close_info(signal);
                code = cancel_code;
                reason = cancel_reason;
                drain_after_close = signal.drains_after_close();
                break;
            }
            () = stop.cancelled() => {
                if cancel.token.is_cancelled() {
                    let signal = cancel.reason();
                    let (cancel_code, cancel_reason) = close_info(signal);
                    code = cancel_code;
                    reason = cancel_reason;
                    drain_after_close = signal.drains_after_close();
                }
                break;
            }
            () = state.cancel.cancelled() => {
                code = 1001;
                reason = "server_shutdown";
                break;
            }
            incoming = rx.next() => {
                match incoming {
                    Some(Ok(Message::Binary(data))) => {
                        state.observer.record(&data);
                        state
                            .metrics
                            .add_splice_bytes(u64::try_from(data.len()).unwrap_or(u64::MAX));
                        if tx.send(Message::Binary(data)).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => break,
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(Message::Text(_))) => {
                        code = close_codes::PROTOCOL_ERROR;
                        reason = "protocol_error";
                        break;
                    }
                    Some(Err(_)) => break,
                }
            }
        }
    }
    if let Err(err) = tx
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.to_owned().into(),
        })))
        .await
    {
        tracing::debug!(error = ?err, code, "failed to send splice close frame");
    }
    if let Err(err) = tx.flush().await {
        tracing::debug!(error = ?err, code, "failed to flush splice close frame");
    }
    stop.cancel();
    HalfExit {
        rx,
        tx,
        drain_after_close,
    }
}

async fn close_half(mut half: HalfExit, drain_timeout: Duration) {
    if half.drain_after_close {
        drain_inbound_after_close(&mut half.rx, drain_timeout).await;
    }
    if let Err(err) = half.tx.close().await {
        tracing::debug!(error = ?err, "failed to close splice sink");
    }
}

async fn drain_inbound_after_close(rx: &mut SplitStream<WebSocket>, drain_timeout: Duration) {
    let drain = async {
        while let Some(incoming) = rx.next().await {
            match incoming {
                Ok(Message::Close(_)) | Err(_) => break,
                Ok(Message::Binary(_) | Message::Text(_) | Message::Ping(_) | Message::Pong(_)) => {
                }
            }
        }
    };
    if tokio::time::timeout(drain_timeout, drain).await.is_err() {
        tracing::debug!("timed out draining peer frames after splice close");
    }
}

async fn splice_host(
    State(state): State<Arc<CellState>>,
    headers: HeaderMap,
    Query(query): Query<SpliceHostQuery>,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    let token = bearer_token(&headers)?;
    let claims = state.verifier.verify(token).await?;
    require_scope(&claims, TokenScope::HostControl)?;
    require_endpoint(&claims, &query.endpoint)?;
    validate_endpoint_id(&query.endpoint).map_err(ApiError::from)?;
    validate_resource_id("splice_id", &query.splice_id).map_err(ApiError::from)?;

    let pending = {
        let mut pending_map = lock(&state.pending);
        pending_map.remove(&query.splice_id)
    };
    let Some(pending) = pending else {
        return Err(ApiError::not_found(
            "splice_not_found",
            "no pending splice with this id",
        ));
    };
    if pending.endpoint_id != query.endpoint {
        let mut pending_map = lock(&state.pending);
        pending_map.insert(query.splice_id.clone(), pending);
        return Err(ApiError::forbidden(
            "endpoint_mismatch",
            "pending splice belongs to a different endpoint",
        ));
    }
    let host_tx = pending.host_tx;
    Ok(ws
        .max_message_size(MAX_SPLICE_FRAME_BYTES)
        .max_frame_size(MAX_SPLICE_FRAME_BYTES)
        .on_upgrade(move |socket| async move {
            if host_tx.send(HostJoin { ws: socket }).is_err() {
                tracing::debug!("dialer splice task ended before host connected");
            }
        }))
}

async fn internal_revoke(
    State(state): State<Arc<CellState>>,
    headers: HeaderMap,
    Json(request): Json<CellRevokeRequest>,
) -> Result<Json<CellRevokeResponse>, ApiError> {
    state.require_internal(&headers)?;
    request.validate().map_err(ApiError::from)?;
    let (kicked, affected) = state.cancel_matching(
        request.endpoint_id.as_deref(),
        request.lease_id.as_deref(),
        SpliceCancel::Revoked,
    );
    if state.config.role_label != crate::config::Role::Combined.as_str() {
        state.metrics.record_revocation(&state.config.role_label);
        state
            .metrics
            .add_kicked_splices(&state.config.role_label, kicked);
    }

    let notification = ControlMessage::Revoke {
        endpoint_id: request.endpoint_id.clone(),
        lease_id: request.lease_id.clone(),
        reason: request.reason.clone(),
    };
    {
        let endpoints = lock(&state.endpoints);
        for endpoint_id in &affected {
            if let Some(control) = endpoints.get(endpoint_id)
                && let Err(err) = control
                    .tx
                    .try_send(ControlCommand::Message(notification.clone()))
            {
                tracing::debug!(
                    endpoint_id = %endpoint_id,
                    error = ?err,
                    "could not deliver revoke notice to control connection"
                );
            }
        }
    }
    tracing::info!(
        endpoint_id = ?request.endpoint_id,
        lease_id = ?request.lease_id,
        kicked_splices = kicked,
        "revocation applied"
    );
    Ok(Json(CellRevokeResponse {
        kicked_splices: kicked,
    }))
}

async fn internal_drain(
    State(state): State<Arc<CellState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<CellDrainResponse>, ApiError> {
    state.require_internal(&headers)?;
    let request: CellDrainRequest = parse_optional_json(&body)?;
    state.begin_drain();
    let effective = effective_drain_deadline_ms(
        request.deadline_ms,
        state.config.drain_default_deadline_ms,
        state.config.drain_max_deadline_ms,
    );
    let deadline = now_unix_ms().saturating_add(effective);
    state.schedule_drain(deadline, None);
    tracing::info!(cell_id = %state.config.cell_id, "cell entered draining state");
    Ok(Json(CellDrainResponse { draining: true }))
}

async fn internal_undrain(
    State(state): State<Arc<CellState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<CellDrainResponse>, ApiError> {
    state.require_internal(&headers)?;
    let _: CellDrainRequest = parse_optional_json(&body)?;
    state.end_drain();
    Ok(Json(CellDrainResponse { draining: false }))
}

/// Periodic HTTP heartbeat loop used by standalone Cells.
pub(crate) async fn cell_http_heartbeat_loop(state: Arc<CellState>, shutdown: CancellationToken) {
    let interval = Duration::from_millis(state.config.heartbeat_interval_ms);
    loop {
        if shutdown.is_cancelled() {
            break;
        }
        state.verifier.warm_up().await;
        let heartbeat = HeartbeatRequest {
            protocol_version: PROTOCOL_VERSION,
            cell_id: state.config.cell_id.clone(),
            advertise_url: state.config.advertise_url.clone(),
            internal_url: state.config.internal_url.clone(),
            capacity: state.config.capacity,
            active_splices: state.active_splices(),
            endpoints: state.endpoint_ids(),
            draining: state.is_draining(),
            cell_incarnation: state.cell_incarnation.clone(),
            ready: !state.is_draining() && state.verifier.is_ready().await,
            active_lease_ids: state.active_lease_ids(),
        };
        let url = format!(
            "{}/v1/cells/heartbeat",
            state.config.director_url.trim_end_matches('/')
        );
        let response = tokio::select! {
            () = shutdown.cancelled() => break,
            response = state
                .http
                .post(url)
                .header(INTERNAL_SECRET_HEADER, &state.config.internal_secret)
                .json(&heartbeat)
                .send() => response,
        };
        match response {
            Ok(response) if response.status().is_success() => {
                match response.json::<HeartbeatResponse>().await {
                    Ok(ack) => state.apply_authoritative_drain(
                        ack.draining,
                        ack.drain_deadline_ms,
                        ack.server_time_unix_ms,
                    ),
                    Err(err) => tracing::warn!(error = %err, "invalid heartbeat ack"),
                }
            }
            Ok(response) => {
                tracing::warn!(status = %response.status(), "heartbeat rejected by director");
            }
            Err(err) => tracing::warn!(error = %err, "heartbeat send failed"),
        }
        tokio::select! {
            () = tokio::time::sleep(interval) => {}
            () = shutdown.cancelled() => break,
        }
    }
}

/// Periodic in-process heartbeat loop used by the combined role.
pub(crate) async fn combined_heartbeat_loop(
    state: Arc<CellState>,
    store: Arc<dyn RelayStore>,
    shutdown: CancellationToken,
) {
    let interval = Duration::from_millis(state.config.heartbeat_interval_ms);
    loop {
        if shutdown.is_cancelled() {
            break;
        }
        let guard = state.route_sync.lock().await;
        let now = now_unix_ms();
        let heartbeat = CellHeartbeat {
            cell_id: state.config.cell_id.clone(),
            advertise_url: state.config.advertise_url.clone(),
            internal_url: state.config.internal_url.clone(),
            capacity: state.config.capacity,
            active_splices: state.active_splices(),
            endpoints: state.endpoint_ids(),
            draining: state.is_draining(),
            cell_incarnation: state.cell_incarnation.clone(),
            ready: !state.is_draining(),
            active_lease_ids: state.active_lease_ids(),
            now_unix_ms: now,
        };
        let heartbeat_result = store.upsert_cell_heartbeat(&heartbeat).await;
        drop(guard);
        match heartbeat_result {
            Ok(record) => state.apply_authoritative_drain(
                record.draining,
                record.drain_deadline_ms,
                record.last_heartbeat_unix_ms,
            ),
            Err(err) => tracing::warn!(error = %err, "local heartbeat failed"),
        }
        tokio::select! {
            () = tokio::time::sleep(interval) => {}
            () = shutdown.cancelled() => break,
        }
    }
}

/// Builds the Cell state from configuration, verifier, metrics and optional store.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_cell_state(
    config: CellConfig,
    verifier: TokenVerifier,
    store: Option<Arc<dyn RelayStore>>,
    metrics: Arc<Metrics>,
    observer: Arc<TrafficObserver>,
    http: reqwest::Client,
    cancel: CancellationToken,
    tracker: TaskTracker,
) -> Arc<CellState> {
    let director = DirectorClient {
        base_url: config.director_url.clone(),
        internal_secret: config.internal_secret.clone(),
        http: http.clone(),
    };
    Arc::new(CellState {
        config,
        verifier,
        director,
        store,
        metrics,
        observer,
        http,
        endpoints: Mutex::new(HashMap::new()),
        pending: Mutex::new(HashMap::new()),
        active: Mutex::new(HashMap::new()),
        draining: AtomicBool::new(false),
        drain_generation: AtomicU64::new(0),
        drain_timer: Mutex::new(None),
        cell_incarnation: random_id("cellinc"),
        route_sync: AsyncMutex::new(()),
        cancel,
        tracker,
    })
}
