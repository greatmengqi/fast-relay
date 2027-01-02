//! Director control plane. It keeps no placement, lease or seat in memory:
//! every answer is read from, and every decision written to, the store, so any
//! Director behind the load balancer can serve any request.

mod admin;
mod pairing;

use std::num::NonZeroU32;
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use relay_proto::{
    AssignRequest, AssignResponse, CapabilityClaims, HealthResponse, HeartbeatRequest,
    HeartbeatResponse, JwksView, LeaseGrant, LeaseKind, LeaseVerifyRequest, LeaseVerifyResponse,
    ResolveRequest, ResolveResponse, TokenCheckRequest, TokenCheckResponse, TokenScope,
    bearer_token, headers, now_unix_ms,
};
use relay_store::{
    AssignInput, AssignOutcome, CellHeartbeat, MaintenancePolicy, RelayStore, ResolveOutcome,
};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::auth::{AuthError, TokenAuthority};
use crate::cell::CellState;
use crate::config::Role;
use crate::error::ApiError;
use crate::metrics::Metrics;
use crate::readiness::Readiness;

/// How long a dialer or host is told to wait when nothing can serve it right now.
const PLACEMENT_RETRY_AFTER_SECS: u32 = 2;

/// Everything a Director is configured with.
#[derive(Debug, Clone)]
pub struct DirectorSettings {
    /// Role the process runs as.
    pub role: Role,
    /// Secret shared with Cells.
    pub internal_secret: String,
    /// Optional secret accepted by admin endpoints.
    pub admin_secret: Option<String>,
    /// A Cell whose last heartbeat is older than this is unhealthy.
    pub cell_timeout_ms: u64,
    /// Lifetime of a dialer lease.
    pub lease_ttl_secs: u64,
    /// Lifetime of a host control ticket.
    pub host_ticket_ttl_secs: u64,
    /// Lifetime of a one-time pairing invite.
    pub pair_invite_ttl_secs: u64,
    /// Lifetime of a paired device's short-lived capability JWT.
    pub pair_token_ttl_secs: u64,
    /// Minimum interval between scheduled rolling resume rotations.
    pub pair_rotation_interval_ms: u64,
    /// How long a rotated-out resume key stays usable for recovery.
    pub pair_grace_window_ms: u64,
    /// Lifetime of a rolling resume key.
    pub pair_resume_ttl_ms: u64,
    /// Cells pushed to at the same time.
    pub push_concurrency: NonZeroU32,
    /// Deadline for one Cell to confirm a push.
    pub push_timeout: Duration,
    /// Longest an admin request waits for Cells to confirm.
    pub push_budget: Duration,
    /// Interval between maintenance passes.
    pub maintenance_interval: Duration,
    /// How long an unhealthy Cell keeps its seats and routes.
    pub dead_cell_retention_ms: u64,
    /// How long revocations are kept.
    pub revocation_retention_ms: u64,
    /// Maximum body of a Cell heartbeat.
    pub heartbeat_body_bytes: usize,
    /// Grace given to a drain that names none.
    pub drain_default_grace_ms: Option<u64>,
}

/// Shared state of a Director.
pub struct DirectorState {
    pub(crate) settings: DirectorSettings,
    pub(crate) store: Arc<dyn RelayStore>,
    pub(crate) authority: Arc<TokenAuthority>,
    pub(crate) metrics: Arc<Metrics>,
    pub(crate) http: reqwest::Client,
    readiness: Readiness,
    /// The Cell of a combined server, reached without a network hop.
    local_cell: OnceLock<Weak<CellState>>,
    pub(crate) tracker: TaskTracker,
}

impl std::fmt::Debug for DirectorState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DirectorState")
            .field("role", &self.settings.role)
            .finish_non_exhaustive()
    }
}

/// Compares two secrets without revealing where, or at what length, they differ.
fn secrets_match(presented: &str, expected: &str) -> bool {
    let (presented, expected) = (
        Sha256::digest(presented.as_bytes()),
        Sha256::digest(expected.as_bytes()),
    );
    presented
        .iter()
        .zip(expected.iter())
        .fold(0_u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}

/// Requires `expected` in header `name`.
pub(crate) fn require_secret(
    headers: &HeaderMap,
    name: &'static str,
    expected: &str,
) -> Result<(), ApiError> {
    let presented = headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| {
            ApiError::unauthorized("missing_secret", "a shared secret header is required")
        })?;
    if secrets_match(presented, expected) {
        Ok(())
    } else {
        Err(ApiError::unauthorized(
            "invalid_secret",
            "shared secret does not match",
        ))
    }
}

/// Body of a health or readiness answer.
pub(crate) fn health(status: &str, role: Role) -> HealthResponse {
    HealthResponse {
        status: status.to_owned(),
        role: role.as_str().to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    }
}

/// `200 ok` or `503 unavailable`.
pub(crate) fn readiness_response(ready: bool, role: Role) -> Response {
    if ready {
        Json(health("ok", role)).into_response()
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(health("unavailable", role)),
        )
            .into_response()
    }
}

/// Prometheus text exposition of `metrics`.
pub(crate) fn metrics_response(metrics: &Metrics) -> Response {
    let content_type =
        HeaderValue::from_static("application/openmetrics-text; version=1.0.0; charset=utf-8");
    ([(header::CONTENT_TYPE, content_type)], metrics.render()).into_response()
}

fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    bearer_token(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
    )
    .ok_or(AuthError::Missing)
}

impl DirectorState {
    pub(crate) fn new(
        settings: DirectorSettings,
        store: Arc<dyn RelayStore>,
        authority: Arc<TokenAuthority>,
        metrics: Arc<Metrics>,
        http: reqwest::Client,
        readiness: Readiness,
        tracker: TaskTracker,
    ) -> Arc<Self> {
        Arc::new(Self {
            settings,
            store,
            authority,
            metrics,
            http,
            readiness,
            local_cell: OnceLock::new(),
            tracker,
        })
    }

    /// Connects the Cell of a combined server.
    pub(crate) fn attach_local_cell(&self, cell: &Arc<CellState>) {
        if self.local_cell.set(Arc::downgrade(cell)).is_err() {
            tracing::error!("a local cell was attached twice");
        }
    }

    pub(crate) fn local_cell(&self, cell_id: &str) -> Option<Arc<CellState>> {
        self.local_cell
            .get()?
            .upgrade()
            .filter(|cell| cell.settings.cell_id == cell_id)
    }

    /// Heartbeats at or after this make a Cell healthy.
    pub(crate) fn healthy_after_ms(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.settings.cell_timeout_ms)
    }

    fn require_internal(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        require_secret(
            headers,
            headers::INTERNAL_SECRET,
            &self.settings.internal_secret,
        )
    }

    /// Whether the store answers, judged at most once per cache window.
    pub(crate) async fn is_ready(&self) -> bool {
        self.readiness
            .check(|| async { self.store.ping().await.is_ok() })
            .await
    }

    /// Applies one Cell heartbeat.
    pub(crate) async fn apply_heartbeat(
        &self,
        request: &HeartbeatRequest,
    ) -> Result<HeartbeatResponse, ApiError> {
        request.validate()?;
        let (Some(capacity), Some(max_hosts)) = (
            NonZeroU32::new(request.capacity),
            NonZeroU32::new(request.max_hosts),
        ) else {
            return Err(ApiError::bad_request(
                "invalid_request",
                "capacity and max_hosts must be non-zero",
            ));
        };
        let now_ms = now_unix_ms();
        let outcome = self
            .store
            .heartbeat(&CellHeartbeat {
                cell_id: request.cell_id.clone(),
                advertise_url: request.advertise_url.clone(),
                internal_url: request.internal_url.clone(),
                capacity,
                max_hosts,
                active_splices: request.active_splices,
                ready: request.ready,
                seats: request.seats.clone(),
                active_leases: request.active_leases.clone(),
                now_ms,
            })
            .await?;
        self.metrics.record_heartbeat();
        Ok(HeartbeatResponse {
            ok: true,
            draining: outcome.draining,
            drain_deadline_unix_ms: outcome.drain_deadline_ms,
            drain_generation: outcome.drain_generation,
            server_time_unix_ms: now_ms,
            seat_resync_required: outcome.seat_resync_required,
            revoked_lease_ids: outcome.revoked_lease_ids,
            fenced_seats: outcome.fenced_seats,
        })
    }

    /// Judges a lease a Cell was presented with.
    pub(crate) async fn verify_lease(
        &self,
        request: &LeaseVerifyRequest,
    ) -> Result<LeaseVerifyResponse, ApiError> {
        let check = self
            .store
            .verify_lease(
                &request.lease_id,
                request.kind,
                &request.endpoint_id,
                &request.cell_id,
                request.route_epoch,
                now_unix_ms(),
            )
            .await?;
        Ok(LeaseVerifyResponse {
            verdict: check.verdict,
            issued_at_unix_ms: check.issued_at_ms,
        })
    }

    /// Whether a host-base token was revoked.
    pub(crate) async fn token_revoked(&self, jti: &str) -> Result<bool, ApiError> {
        Ok(self.store.is_token_revoked(jti).await?)
    }

    fn verify_scope(&self, headers: &HeaderMap) -> Result<CapabilityClaims, ApiError> {
        Ok(self.authority.verify(bearer(headers)?)?)
    }

    /// Removes what nothing needs any more, until the server stops.
    pub(crate) async fn run_maintenance(self: Arc<Self>, cancel: CancellationToken) {
        let mut interval = tokio::time::interval(self.settings.maintenance_interval);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut failing = false;
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                _ = interval.tick() => {}
            }
            let now_ms = now_unix_ms();
            let policy = MaintenancePolicy {
                now_ms,
                healthy_after_ms: self.healthy_after_ms(now_ms),
                dead_cell_retention_ms: self.settings.dead_cell_retention_ms,
                revocation_retention_ms: self.settings.revocation_retention_ms,
            };
            match self.store.maintain(&policy).await {
                Ok(report) if report.routes > 0 || report.seats > 0 => {
                    failing = false;
                    tracing::info!(
                        routes = report.routes,
                        seats = report.seats,
                        "removed the placements of cells that stayed away"
                    );
                }
                Ok(_) => failing = false,
                Err(error) if !failing => {
                    failing = true;
                    tracing::warn!(error = %error, "maintenance failed");
                }
                Err(_) => {}
            }
        }
    }
}

/// Routes served by a Director.
pub(crate) fn director_api_routes(heartbeat_body_bytes: usize) -> Router<Arc<DirectorState>> {
    Router::new()
        .route("/v1/jwks.json", get(jwks))
        .route("/v1/resolve", post(resolve))
        .route("/v1/assign", post(assign))
        .merge(pairing::routes())
        .route("/v1/internal/leases/verify", post(internal_verify_lease))
        .route("/v1/internal/tokens/check", post(internal_token_check))
        .merge(admin::routes())
        // Seat pages and lease windows make heartbeats larger than any client request.
        .merge(
            Router::new()
                .route("/v1/cells/heartbeat", post(cell_heartbeat))
                .layer(DefaultBodyLimit::max(heartbeat_body_bytes)),
        )
}

/// `GET /healthz` of a Director.
pub(crate) async fn director_health(
    State(state): State<Arc<DirectorState>>,
) -> Json<HealthResponse> {
    Json(health("ok", state.settings.role))
}

/// `GET /readyz` of a Director.
pub(crate) async fn director_ready(State(state): State<Arc<DirectorState>>) -> Response {
    readiness_response(state.is_ready().await, state.settings.role)
}

/// `GET /metrics` of a Director.
pub(crate) async fn director_metrics(State(state): State<Arc<DirectorState>>) -> Response {
    metrics_response(&state.metrics)
}

async fn jwks(State(state): State<Arc<DirectorState>>) -> Json<JwksView> {
    Json(state.authority.jwks())
}

async fn cell_heartbeat(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<HeartbeatRequest>,
) -> Result<Json<HeartbeatResponse>, ApiError> {
    state.require_internal(&headers)?;
    Ok(Json(state.apply_heartbeat(&request).await?))
}

async fn internal_verify_lease(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<LeaseVerifyRequest>,
) -> Result<Json<LeaseVerifyResponse>, ApiError> {
    state.require_internal(&headers)?;
    Ok(Json(state.verify_lease(&request).await?))
}

async fn internal_token_check(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<TokenCheckRequest>,
) -> Result<Json<TokenCheckResponse>, ApiError> {
    state.require_internal(&headers)?;
    Ok(Json(TokenCheckResponse {
        revoked: state.token_revoked(&request.jti).await?,
    }))
}

fn unavailable(code: &'static str, message: &str) -> ApiError {
    ApiError::unavailable(code, message, PLACEMENT_RETRY_AFTER_SECS)
}

async fn resolve(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<ResolveRequest>,
) -> Result<Json<ResolveResponse>, ApiError> {
    let started = Instant::now();
    request.validate()?;
    let claims = state.verify_scope(&headers)?;
    let TokenScope::ClientConnect { endpoint } = &claims.scope else {
        return Err(AuthError::WrongScope {
            expected: "client_connect",
            actual: claims.scope.kind(),
        }
        .into());
    };
    if *endpoint != request.endpoint_id {
        return Err(AuthError::EndpointMismatch.into());
    }
    let now_ms = now_unix_ms();
    let placement = match state
        .store
        .resolve_route(endpoint, state.healthy_after_ms(now_ms))
        .await?
    {
        ResolveOutcome::Placed(placement) => placement,
        ResolveOutcome::Unknown => {
            return Err(ApiError::not_found(
                "endpoint_not_found",
                "no host has registered this endpoint",
            ));
        }
        // Neither of these says anything about the caller's credential: come back shortly.
        ResolveOutcome::HostOffline => {
            return Err(unavailable(
                "endpoint_offline",
                "the host is not connected right now",
            ));
        }
        ResolveOutcome::CellUnavailable => {
            return Err(unavailable(
                "cell_unavailable",
                "the host's cell is not serving right now",
            ));
        }
    };
    let lease_id = relay_proto::ids::random_id("lease");
    let (lease_token, lease_claims) = state.authority.issue(
        TokenScope::DialerLease {
            lease_id: lease_id.clone(),
            endpoint: endpoint.clone(),
            cell_id: placement.cell_id.clone(),
            route_epoch: placement.epoch,
        },
        &claims.sub,
        state.settings.lease_ttl_secs,
    )?;
    let expires_at_unix_ms = lease_claims.expires_at_unix_ms();
    state
        .store
        .insert_lease(&LeaseGrant {
            lease_id: lease_id.clone(),
            kind: LeaseKind::Splice,
            endpoint_id: endpoint.clone(),
            cell_id: placement.cell_id.clone(),
            subject: claims.sub.clone(),
            epoch: placement.epoch,
            issued_at_unix_ms: now_ms,
            expires_at_unix_ms,
        })
        .await?;
    state.metrics.record_resolve(started.elapsed());
    Ok(Json(ResolveResponse {
        endpoint_id: placement.endpoint_id,
        cell_id: placement.cell_id,
        cell_url: placement.cell_url,
        lease_id,
        lease_token,
        expires_at_unix_ms,
        epoch: placement.epoch,
    }))
}

async fn assign(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<AssignRequest>,
) -> Result<Json<AssignResponse>, ApiError> {
    request.validate()?;
    let claims = state.verify_scope(&headers)?;
    // Only the long-lived, revocable credential places a host. A control ticket
    // is bound to one Cell and epoch and can never be traded for a fresh one.
    let TokenScope::HostBase { endpoint } = &claims.scope else {
        return Err(AuthError::WrongScope {
            expected: "host_base",
            actual: claims.scope.kind(),
        }
        .into());
    };
    if *endpoint != request.endpoint_id {
        return Err(AuthError::EndpointMismatch.into());
    }
    if state.store.is_token_revoked(&claims.jti).await? {
        return Err(AuthError::Revoked.into());
    }
    let now_ms = now_unix_ms();
    let outcome = state
        .store
        .assign_route(&AssignInput {
            endpoint_id: endpoint.clone(),
            subject: claims.sub.clone(),
            reconnect: request.reconnect,
            lease_id: relay_proto::ids::random_id("ticket"),
            ticket_ttl_ms: state.settings.host_ticket_ttl_secs.saturating_mul(1_000),
            now_ms,
            healthy_after_ms: state.healthy_after_ms(now_ms),
        })
        .await?;
    let (placement, moved) = match outcome {
        AssignOutcome::Assigned {
            placement, moved, ..
        } => (placement, moved),
        AssignOutcome::NoCellAvailable => {
            state.metrics.record_assign("no_cell_available");
            return Err(unavailable(
                "no_cell_available",
                "no healthy cell can take this host right now",
            ));
        }
        AssignOutcome::CapacityExhausted => {
            state.metrics.record_assign("capacity_exhausted");
            return Err(unavailable(
                "capacity_exhausted",
                "every admissible cell is full",
            ));
        }
    };
    state
        .metrics
        .record_assign(if moved { "placed" } else { "kept" });
    let (token, ticket) = state.authority.issue(
        TokenScope::HostAssigned {
            endpoint: endpoint.clone(),
            cell_id: placement.cell_id.clone(),
            route_epoch: placement.epoch,
        },
        &claims.sub,
        state.settings.host_ticket_ttl_secs,
    )?;
    Ok(Json(AssignResponse {
        endpoint_id: placement.endpoint_id,
        cell_id: placement.cell_id,
        cell_ws_url: placement.cell_url,
        route_epoch: placement.epoch,
        token,
        expires_at_unix_ms: ticket.expires_at_unix_ms(),
    }))
}
