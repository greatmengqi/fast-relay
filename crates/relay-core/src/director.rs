//! Director control plane: heartbeats, routing, leases, admin APIs and reaper.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use relay_proto::{
    AdminStatusResponse, AssignRequest, AssignResponse, CapabilityClaims, CellDrainRequest,
    CellDrainResponse, CellRevokeRequest, CellRevokeResponse, CellView, DrainRequest,
    DrainResponse, HealthResponse, HeartbeatRequest, HeartbeatResponse, JwksView, LeaseGrant,
    LeaseVerifyRequest, LeaseVerifyResponse, LeaseView, ResolveRequest, ResolveResponse,
    RevokeRequest, RevokeResponse, RouteView, TOKEN_ISSUER, TokenScope, ids::random_id,
    now_unix_ms, validate_cell_id,
};
use relay_store::{CellHeartbeat, CellRecord, RelayStore, StoreError, WalCheckpointMode};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::auth::{
    ADMIN_SECRET_HEADER, INTERNAL_SECRET_HEADER, TokenAuthority, constant_time_eq,
    require_endpoint, require_scope,
};
use crate::error::{ApiError, bearer_token, parse_optional_json};
use crate::metrics::Metrics;

/// Director-specific configuration values.
#[derive(Debug, Clone)]
pub struct DirectorConfig {
    /// Role label reported by `/healthz` and `/v1/admin/status`.
    pub role_label: String,
    /// Shared secret for internal Director ↔ Cell calls.
    pub internal_secret: String,
    /// Optional admin secret header value.
    pub admin_secret: Option<String>,
    /// Cell heartbeat timeout in milliseconds.
    pub cell_timeout_ms: u64,
    /// Lease TTL in seconds.
    pub lease_ttl_secs: u64,
    /// Default drain grace deadline in milliseconds when a request omits one.
    pub drain_default_deadline_ms: u64,
    /// Maximum drain grace deadline in milliseconds.
    pub drain_max_deadline_ms: u64,
    /// Shared readiness cache TTL in milliseconds.
    pub readyz_cache_ttl_ms: u64,
    /// Minimum interval between readiness failure warning logs.
    pub readyz_warn_interval_ms: u64,
    /// TTL in seconds of host assignment tokens.
    pub host_assign_token_ttl_secs: u64,
    /// Retention window for revoked/expired leases during cleanup.
    pub revoked_lease_retention_ms: u64,
    /// Interval between WAL truncation checkpoints.
    pub wal_truncate_interval_ms: u64,
    /// Maximum attempts for Director-to-Cell control pushes.
    pub cell_push_max_attempts: u32,
    /// Base backoff between Director-to-Cell push attempts.
    pub cell_push_retry_backoff_ms: u64,
}

impl DirectorConfig {
    /// Builds the Director configuration from the unified server config.
    #[must_use]
    pub fn from_server_config(config: &crate::config::ServerConfig) -> Self {
        Self {
            role_label: config.role.as_str().to_owned(),
            internal_secret: config.internal_secret.clone(),
            admin_secret: config.admin_secret.clone(),
            cell_timeout_ms: config.cell_timeout_ms,
            lease_ttl_secs: config.lease_ttl_secs,
            drain_default_deadline_ms: config.drain_default_deadline_ms,
            drain_max_deadline_ms: config.drain_max_deadline_ms,
            readyz_cache_ttl_ms: config.readyz_cache_ttl_ms,
            readyz_warn_interval_ms: config.readyz_warn_interval_ms,
            host_assign_token_ttl_secs: config.host_assign_token_ttl_secs,
            revoked_lease_retention_ms: config.revoked_lease_retention_ms,
            wal_truncate_interval_ms: config.wal_truncate_interval_ms,
            cell_push_max_attempts: config.cell_push_max_attempts,
            cell_push_retry_backoff_ms: config.cell_push_retry_backoff_ms,
        }
    }

    /// Overrides the internal secret after role-specific fallback generation.
    #[must_use]
    pub fn with_internal_secret(mut self, internal_secret: String) -> Self {
        self.internal_secret = internal_secret;
        self
    }
}

/// Resolves an optional requested drain deadline against the configured default
/// and clamps the result to the configured maximum.
#[must_use]
pub(crate) fn effective_drain_deadline_ms(
    requested: Option<u64>,
    default_ms: u64,
    max_ms: u64,
) -> u64 {
    requested.unwrap_or(default_ms).min(max_ms)
}

#[derive(Default)]
pub(crate) struct ReadyState {
    checked_at: Option<Instant>,
    ready: bool,
    last_error: Option<String>,
    last_warn: Option<Instant>,
}

/// Shared Director state.
pub struct DirectorState {
    /// Director configuration.
    pub config: DirectorConfig,
    /// Persistent state store.
    pub store: Arc<dyn RelayStore>,
    /// ES256 token authority.
    pub authority: Arc<TokenAuthority>,
    /// Prometheus metrics.
    pub metrics: Arc<Metrics>,
    /// HTTP client used for internal pushes to Cells.
    pub http: reqwest::Client,
    pub(crate) ready_cache: tokio::sync::Mutex<ReadyState>,
}

impl DirectorState {
    /// Timestamp before which a Cell heartbeat is considered stale.
    #[must_use]
    pub fn healthy_after(&self, now_ms: u64) -> u64 {
        now_ms.saturating_sub(self.config.cell_timeout_ms)
    }

    /// Probes the state store for `/readyz` with a short shared TTL cache and
    /// singleflight semantics so hostile or frequent probes cannot amplify load.
    ///
    /// # Errors
    /// Returns the cached store error message when the store is unreachable.
    pub async fn check_ready(&self) -> Result<(), String> {
        let mut guard = self.ready_cache.lock().await;
        let now = Instant::now();
        let cache_ttl = Duration::from_millis(self.config.readyz_cache_ttl_ms);
        if let Some(checked_at) = guard.checked_at
            && now.duration_since(checked_at) < cache_ttl
        {
            return if guard.ready {
                Ok(())
            } else {
                Err(guard
                    .last_error
                    .clone()
                    .unwrap_or_else(|| "state store is unavailable".to_owned()))
            };
        }
        let result = self.store.ping().await.map_err(|err| err.to_string());
        guard.checked_at = Some(now);
        match result {
            Ok(()) => {
                guard.ready = true;
                guard.last_error = None;
                Ok(())
            }
            Err(err) => {
                guard.ready = false;
                guard.last_error = Some(err.clone());
                let warn_interval = Duration::from_millis(self.config.readyz_warn_interval_ms);
                let should_warn = guard
                    .last_warn
                    .is_none_or(|last| now.duration_since(last) >= warn_interval);
                if should_warn {
                    guard.last_warn = Some(now);
                    tracing::warn!(error = %err, "readiness probe failed");
                } else {
                    tracing::debug!(error = %err, "readiness probe failed (throttled)");
                }
                Err(err)
            }
        }
    }

    /// Authenticates an internal Director ↔ Cell request.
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

    /// Authenticates an admin request via admin JWT or optional admin secret header.
    ///
    /// # Errors
    /// Returns a 401/403 [`ApiError`] when authentication fails.
    pub async fn require_admin(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        if let Some(secret) = &self.config.admin_secret
            && let Some(provided) = headers
                .get(ADMIN_SECRET_HEADER)
                .and_then(|value| value.to_str().ok())
            && constant_time_eq(provided.as_bytes(), secret.as_bytes())
        {
            return Ok(());
        }
        let token = bearer_token(headers)?;
        let claims = self.authority.verify(token)?;
        require_scope(&claims, TokenScope::Admin)?;
        Ok(())
    }

    async fn push_cell_json<B, R>(
        &self,
        cell: &CellRecord,
        path: &str,
        request: &B,
        action: &str,
    ) -> Result<R, String>
    where
        B: Serialize + Sync,
        R: DeserializeOwned,
    {
        let url = format!("{}{}", cell.internal_url.trim_end_matches('/'), path);
        let attempts = self.config.cell_push_max_attempts;
        let mut last_error = String::from("no push attempt made");
        for attempt in 1..=attempts {
            let result = async {
                let response = self
                    .http
                    .post(&url)
                    .header(INTERNAL_SECRET_HEADER, &self.config.internal_secret)
                    .json(request)
                    .send()
                    .await
                    .map_err(|err| err.to_string())?;
                if !response.status().is_success() {
                    return Err(format!("cell returned HTTP {}", response.status()));
                }
                response.json::<R>().await.map_err(|err| err.to_string())
            }
            .await;
            match result {
                Ok(value) => return Ok(value),
                Err(err) => {
                    last_error = err;
                    tracing::warn!(
                        cell_id = %cell.cell_id,
                        action,
                        attempt,
                        error = %last_error,
                        "cell push failed"
                    );
                    if attempt < attempts {
                        let base = self.config.cell_push_retry_backoff_ms;
                        tokio::time::sleep(Duration::from_millis(
                            base.saturating_mul(u64::from(attempt)),
                        ))
                        .await;
                    }
                }
            }
        }
        Err(last_error)
    }

    async fn push_cell_revoke(
        &self,
        cell: &CellRecord,
        request: &CellRevokeRequest,
    ) -> Result<CellRevokeResponse, String> {
        self.push_cell_json(cell, "/v1/internal/revoke", request, "revoke")
            .await
    }

    async fn push_cell_drain(
        &self,
        cell: &CellRecord,
        request: &CellDrainRequest,
    ) -> Result<(), String> {
        let response: CellDrainResponse = self
            .push_cell_json(cell, "/v1/internal/drain", request, "drain")
            .await?;
        if response.draining {
            Ok(())
        } else {
            Err("cell rejected drain state".to_owned())
        }
    }

    async fn push_cell_undrain(&self, cell: &CellRecord) -> Result<(), String> {
        let response: CellDrainResponse = self
            .push_cell_json(
                cell,
                "/v1/internal/undrain",
                &CellDrainRequest::default(),
                "undrain",
            )
            .await?;
        if response.draining {
            Err("cell rejected undrain state".to_owned())
        } else {
            Ok(())
        }
    }
}

/// Builds the Director API routes (without `/healthz` and `/metrics`).
pub fn director_api_routes() -> Router<Arc<DirectorState>> {
    Router::new()
        .route("/v1/jwks.json", get(jwks))
        .route("/v1/cells/heartbeat", post(cell_heartbeat))
        .route("/v1/resolve", post(resolve))
        .route("/v1/assign", post(assign))
        .route("/v1/admin/status", get(admin_status))
        .route("/v1/admin/revoke", post(admin_revoke))
        .route("/v1/admin/cells/{cell_id}/drain", post(admin_drain))
        .route("/v1/admin/cells/{cell_id}/undrain", post(admin_undrain))
        .route("/v1/admin/cells/{cell_id}/metrics", get(admin_cell_metrics))
        .route("/v1/internal/leases/verify", post(internal_verify_lease))
}

/// Renders Prometheus text metrics into an HTTP response.
#[must_use]
pub fn metrics_response(metrics: &Metrics) -> Response {
    (
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        metrics.render(),
    )
        .into_response()
}

/// `GET /healthz` for the Director role.
pub async fn director_health(State(state): State<Arc<DirectorState>>) -> Json<HealthResponse> {
    Json(HealthResponse {
        status: "ok".to_owned(),
        role: state.config.role_label.clone(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
    })
}

/// `GET /readyz` for Director/Combined roles: requires the shared store to answer.
pub async fn director_ready(State(state): State<Arc<DirectorState>>) -> Response {
    match state.check_ready().await {
        Ok(()) => Json(HealthResponse {
            status: "ready".to_owned(),
            role: state.config.role_label.clone(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        })
        .into_response(),
        Err(_) => {
            ApiError::service_unavailable("dependency_unavailable", "state store is unavailable")
                .into_response()
        }
    }
}

/// `GET /metrics` for the Director role.
pub async fn director_metrics(State(state): State<Arc<DirectorState>>) -> Response {
    metrics_response(&state.metrics)
}

async fn jwks(State(state): State<Arc<DirectorState>>) -> Json<JwksView> {
    Json(state.authority.public_jwks().clone())
}

async fn cell_heartbeat(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(heartbeat): Json<HeartbeatRequest>,
) -> Result<Json<HeartbeatResponse>, ApiError> {
    state.require_internal(&headers)?;
    heartbeat.validate().map_err(ApiError::from)?;
    if heartbeat.advertise_url.trim().is_empty() || heartbeat.internal_url.trim().is_empty() {
        return Err(ApiError::bad_request(
            "invalid_heartbeat",
            "advertise_url and internal_url are required",
        ));
    }
    let now = now_unix_ms();
    let healthy_after = state.healthy_after(now);
    let record = state
        .store
        .upsert_cell_heartbeat_with_healthy_after(
            &CellHeartbeat {
                cell_id: heartbeat.cell_id,
                advertise_url: heartbeat.advertise_url,
                internal_url: heartbeat.internal_url,
                capacity: heartbeat.capacity,
                active_splices: heartbeat.active_splices,
                endpoints: heartbeat.endpoints,
                draining: heartbeat.draining,
                cell_incarnation: heartbeat.cell_incarnation,
                ready: heartbeat.ready,
                active_lease_ids: heartbeat.active_lease_ids,
                now_unix_ms: now,
            },
            healthy_after,
        )
        .await?;
    state.metrics.record_heartbeat(&state.config.role_label);
    Ok(Json(HeartbeatResponse {
        ok: true,
        draining: record.draining,
        server_time_unix_ms: now,
        drain_deadline_ms: record.drain_deadline_ms,
    }))
}

async fn resolve(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<ResolveRequest>,
) -> Result<Json<ResolveResponse>, ApiError> {
    let started = Instant::now();
    let token = bearer_token(&headers)?;
    let claims = state.authority.verify(token)?;
    require_scope(&claims, TokenScope::ClientConnect)?;
    request.validate().map_err(ApiError::from)?;
    require_endpoint(&claims, &request.endpoint_id)?;

    let now = now_unix_ms();
    let healthy_after = state.healthy_after(now);
    let lease_id = random_id("lease");
    let now_secs = now / 1000;
    let exp_secs = now_secs.saturating_add(state.config.lease_ttl_secs);
    let expires_at_unix_ms = exp_secs.saturating_mul(1000);
    let resolution = {
        let mut retried = false;
        loop {
            let Some(resolution) = state
                .store
                .resolve_route(&request.endpoint_id, now, healthy_after)
                .await?
            else {
                return Err(ApiError::not_found(
                    "endpoint_offline",
                    format!(
                        "no healthy, non-draining cell currently hosts endpoint {}",
                        request.endpoint_id
                    ),
                ));
            };
            let lease = LeaseGrant {
                lease_id: lease_id.clone(),
                endpoint_id: request.endpoint_id.clone(),
                cell_id: resolution.cell.cell_id.clone(),
                subject: claims.sub.clone(),
                epoch: resolution.route.epoch,
                issued_at_unix_ms: now,
                expires_at_unix_ms,
            };
            match state.store.insert_lease(&lease).await {
                Ok(()) => break resolution,
                Err(StoreError::StaleRoute) if !retried => {
                    retried = true;
                }
                Err(StoreError::StaleRoute) => {
                    state
                        .metrics
                        .record_epoch_fencing_rejection(&state.config.role_label);
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        "epoch_stale",
                        "route epoch changed while issuing lease",
                    ));
                }
                Err(err) => return Err(err.into()),
            }
        }
    };

    let lease_claims = CapabilityClaims {
        iss: TOKEN_ISSUER.to_owned(),
        sub: claims.sub.clone(),
        iat: now_secs,
        exp: exp_secs,
        jti: lease_id.clone(),
        scope: TokenScope::LeaseSplice,
        endpoint: Some(request.endpoint_id.clone()),
        cell_id: Some(resolution.cell.cell_id.clone()),
        route_epoch: Some(resolution.route.epoch),
    };
    let lease_token = state
        .authority
        .sign_claims(&lease_claims)
        .map_err(ApiError::from)?;
    state
        .metrics
        .record_resolve(&state.config.role_label, started.elapsed());

    Ok(Json(ResolveResponse {
        endpoint_id: request.endpoint_id,
        cell_id: resolution.cell.cell_id,
        cell_url: resolution
            .cell
            .advertise_url
            .trim_end_matches('/')
            .to_owned(),
        lease_id,
        lease_token,
        expires_at_unix_ms,
        epoch: resolution.route.epoch,
    }))
}

// Host assignment tokens use the configured host_assign_token_ttl_secs value.

async fn assign(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<AssignRequest>,
) -> Result<Json<AssignResponse>, ApiError> {
    let started = Instant::now();
    let token = bearer_token(&headers)?;
    let claims = state.authority.verify(token)?;
    require_scope(&claims, TokenScope::HostControl)?;
    request.validate().map_err(ApiError::from)?;
    require_endpoint(&claims, &request.endpoint_id)?;

    let now = now_unix_ms();
    let healthy_after = state.healthy_after(now);
    let lease_id = random_id("lease");
    let now_secs = now / 1000;
    let exp_secs = now_secs.saturating_add(state.config.host_assign_token_ttl_secs);
    let expires_at_unix_ms = exp_secs.saturating_mul(1000);
    let resolution = {
        let mut retried = false;
        loop {
            let Some(resolution) = state
                .store
                .assign_route(&request.endpoint_id, now, healthy_after)
                .await?
            else {
                return Err(ApiError::service_unavailable(
                    "no_available_cell",
                    format!(
                        "no healthy, non-draining cell has capacity for endpoint {}",
                        request.endpoint_id
                    ),
                ));
            };
            let lease = LeaseGrant {
                lease_id: lease_id.clone(),
                endpoint_id: request.endpoint_id.clone(),
                cell_id: resolution.cell.cell_id.clone(),
                subject: claims.sub.clone(),
                epoch: resolution.route.epoch,
                issued_at_unix_ms: now,
                expires_at_unix_ms,
            };
            match state.store.insert_lease(&lease).await {
                Ok(()) => break resolution,
                Err(StoreError::StaleRoute) if !retried => {
                    retried = true;
                }
                Err(StoreError::StaleRoute) => {
                    state
                        .metrics
                        .record_epoch_fencing_rejection(&state.config.role_label);
                    return Err(ApiError::new(
                        StatusCode::CONFLICT,
                        "epoch_stale",
                        "route epoch changed while issuing lease",
                    ));
                }
                Err(err) => return Err(err.into()),
            }
        }
    };
    let host_claims = CapabilityClaims {
        iss: TOKEN_ISSUER.to_owned(),
        sub: claims.sub,
        iat: now_secs,
        exp: exp_secs,
        jti: lease_id,
        scope: TokenScope::HostControl,
        endpoint: Some(request.endpoint_id.clone()),
        cell_id: Some(resolution.cell.cell_id.clone()),
        route_epoch: Some(resolution.route.epoch),
    };
    let assigned_token = state
        .authority
        .sign_claims(&host_claims)
        .map_err(ApiError::from)?;
    state
        .metrics
        .record_resolve(&state.config.role_label, started.elapsed());
    Ok(Json(AssignResponse {
        endpoint_id: request.endpoint_id,
        cell_id: resolution.cell.cell_id,
        cell_ws_url: resolution
            .cell
            .advertise_url
            .trim_end_matches('/')
            .to_owned(),
        route_epoch: resolution.route.epoch,
        expires_at_unix_ms,
        token: assigned_token,
    }))
}

async fn admin_status(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
) -> Result<Json<AdminStatusResponse>, ApiError> {
    state.require_admin(&headers).await?;
    let now = now_unix_ms();
    let healthy_after = state.healthy_after(now);
    let cells = state.store.list_cells().await?;
    let routes = state.store.list_routes().await?;
    let active_leases = state.store.count_active_leases(now).await?;
    let revocations_total = state.store.count_revocations().await?;
    let cell_active_leases: BTreeMap<String, Vec<String>> = cells
        .iter()
        .map(|cell| (cell.cell_id.clone(), cell.active_lease_ids.clone()))
        .collect();
    let lease_views = state
        .store
        .list_active_leases(now)
        .await?
        .into_iter()
        .map(|lease| {
            let active_splices = cell_active_leases.get(&lease.cell_id).map(|ids| {
                let count = ids.iter().filter(|id| *id == &lease.lease_id).count();
                u32::try_from(count).unwrap_or(u32::MAX)
            });
            LeaseView {
                lease_id: lease.lease_id,
                endpoint_id: lease.endpoint_id,
                cell_id: lease.cell_id,
                subject: lease.subject,
                epoch: lease.epoch,
                issued_at_unix_ms: lease.issued_at_unix_ms,
                expires_at_unix_ms: lease.expires_at_unix_ms,
                active_splices,
            }
        })
        .collect();

    let cell_views = cells
        .into_iter()
        .map(|cell| CellView {
            healthy: cell.healthy && cell.last_heartbeat_unix_ms >= healthy_after,
            cell_id: cell.cell_id,
            advertise_url: cell.advertise_url,
            internal_url: cell.internal_url,
            capacity: cell.capacity,
            active_splices: cell.active_splices,
            epoch: cell.epoch,
            draining: cell.draining,
            last_heartbeat_unix_ms: cell.last_heartbeat_unix_ms,
            endpoints: cell.endpoints,
            cell_incarnation: cell.cell_incarnation,
            ready: cell.ready,
            drain_deadline_ms: cell.drain_deadline_ms,
            active_lease_ids: cell.active_lease_ids,
        })
        .collect();
    let route_views = routes
        .into_iter()
        .map(|route| RouteView {
            endpoint_id: route.endpoint_id,
            cell_id: route.cell_id,
            epoch: route.epoch,
        })
        .collect();
    Ok(Json(AdminStatusResponse {
        role: state.config.role_label.clone(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        server_time_unix_ms: now,
        cells: cell_views,
        routes: route_views,
        active_leases,
        revocations_total,
        leases: lease_views,
    }))
}

async fn admin_revoke(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<RevokeRequest>,
) -> Result<Json<RevokeResponse>, ApiError> {
    state.require_admin(&headers).await?;
    request.validate().map_err(ApiError::from)?;
    let now = now_unix_ms();
    let all_cells = state.store.list_cells().await?;
    let mut target_cells: BTreeMap<String, CellRecord> = BTreeMap::new();
    let mut revoked_leases = 0_u64;

    if let Some(lease_id) = &request.lease_id {
        let lease = state.store.get_lease(lease_id).await?;
        if state
            .store
            .revoke_lease(lease_id, &request.reason, now)
            .await?
        {
            revoked_leases = revoked_leases.saturating_add(1);
        }
        match lease {
            Some(lease) => {
                if let Some(cell) = all_cells.iter().find(|cell| cell.cell_id == lease.cell_id) {
                    target_cells.insert(cell.cell_id.clone(), cell.clone());
                }
            }
            None => {
                for cell in &all_cells {
                    target_cells.insert(cell.cell_id.clone(), cell.clone());
                }
            }
        }
    }
    if let Some(endpoint_id) = &request.endpoint_id {
        revoked_leases = revoked_leases.saturating_add(
            state
                .store
                .revoke_endpoint_leases(endpoint_id, &request.reason, now)
                .await?,
        );
        for cell in &all_cells {
            target_cells.insert(cell.cell_id.clone(), cell.clone());
        }
    }

    let push = CellRevokeRequest {
        endpoint_id: request.endpoint_id.clone(),
        lease_id: request.lease_id.clone(),
        reason: request.reason.clone(),
    };
    let mut notified_cells = 0_u32;
    let mut kicked_splices = 0_u64;
    for cell in target_cells.values() {
        match state.push_cell_revoke(cell, &push).await {
            Ok(result) => {
                notified_cells = notified_cells.saturating_add(1);
                kicked_splices = kicked_splices.saturating_add(result.kicked_splices);
            }
            Err(err) => {
                tracing::warn!(cell_id = %cell.cell_id, error = %err, "failed to push revoke to cell");
            }
        }
    }
    state.metrics.record_revocation(&state.config.role_label);
    state
        .metrics
        .add_kicked_splices(&state.config.role_label, kicked_splices);

    Ok(Json(RevokeResponse {
        revoked: revoked_leases > 0 || kicked_splices > 0,
        revoked_leases,
        notified_cells,
        kicked_splices,
    }))
}

async fn admin_cell_metrics(
    State(state): State<Arc<DirectorState>>,
    Path(cell_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    state.require_admin(&headers).await?;
    validate_cell_id(&cell_id).map_err(ApiError::from)?;
    let Some(cell) = state.store.get_cell(&cell_id).await? else {
        return Err(ApiError::not_found(
            "cell_not_found",
            format!("cell {cell_id} is unknown"),
        ));
    };
    let url = format!("{}/metrics", cell.internal_url.trim_end_matches('/'));
    let response = state.http.get(&url).send().await.map_err(|err| {
        ApiError::service_unavailable(
            "cell_metrics_unavailable",
            format!("failed to fetch {url}: {err}"),
        )
    })?;
    if !response.status().is_success() {
        return Err(ApiError::service_unavailable(
            "cell_metrics_unavailable",
            format!("cell {cell_id} metrics returned HTTP {}", response.status()),
        ));
    }
    let body = response.text().await.map_err(|err| {
        ApiError::service_unavailable(
            "cell_metrics_unavailable",
            format!("failed to read cell metrics: {err}"),
        )
    })?;
    Ok((
        [(
            header::CONTENT_TYPE,
            "text/plain; version=0.0.4; charset=utf-8",
        )],
        body,
    )
        .into_response())
}

async fn cell_drain_counts(
    state: &DirectorState,
    cell: &CellRecord,
    now: u64,
) -> Result<(u64, u64), ApiError> {
    let active = state.store.list_active_leases(now).await?;
    let mut active_leases = 0_u64;
    let mut stale_leases = 0_u64;
    for lease in active {
        if lease.cell_id != cell.cell_id {
            continue;
        }
        active_leases = active_leases.saturating_add(1);
        if !cell.active_lease_ids.iter().any(|id| id == &lease.lease_id) {
            stale_leases = stale_leases.saturating_add(1);
        }
    }
    Ok((active_leases, stale_leases))
}

async fn admin_drain(
    State(state): State<Arc<DirectorState>>,
    Path(cell_id): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<DrainResponse>, ApiError> {
    state.require_admin(&headers).await?;
    validate_cell_id(&cell_id).map_err(ApiError::from)?;
    let request: DrainRequest = parse_optional_json(&body)?;
    let now = now_unix_ms();
    if state.store.get_cell(&cell_id).await?.is_none() {
        return Err(ApiError::not_found(
            "cell_not_found",
            format!("cell {cell_id} is unknown"),
        ));
    }
    let effective = effective_drain_deadline_ms(
        request.deadline_ms,
        state.config.drain_default_deadline_ms,
        state.config.drain_max_deadline_ms,
    );
    let deadline_at = now.saturating_add(effective);
    let Some(cell) = state
        .store
        .set_cell_drain_state(&cell_id, true, Some(deadline_at), now)
        .await?
    else {
        return Err(ApiError::not_found(
            "cell_not_found",
            format!("cell {cell_id} is unknown"),
        ));
    };
    let (active_leases, stale_leases) = cell_drain_counts(&state, &cell, now).await?;
    let push = CellDrainRequest {
        deadline_ms: Some(effective),
    };
    let notified_cell = match state.push_cell_drain(&cell, &push).await {
        Ok(()) => true,
        Err(err) => {
            tracing::warn!(cell_id = %cell.cell_id, error = %err, "failed to push drain to cell");
            false
        }
    };
    state.metrics.record_drain(&state.config.role_label);
    Ok(Json(DrainResponse {
        cell_id,
        draining: true,
        notified_cell,
        active_splices: cell.active_splices,
        active_leases,
        stale_leases,
    }))
}

async fn admin_undrain(
    State(state): State<Arc<DirectorState>>,
    Path(cell_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<DrainResponse>, ApiError> {
    state.require_admin(&headers).await?;
    validate_cell_id(&cell_id).map_err(ApiError::from)?;
    let now = now_unix_ms();
    if state.store.get_cell(&cell_id).await?.is_none() {
        return Err(ApiError::not_found(
            "cell_not_found",
            format!("cell {cell_id} is unknown"),
        ));
    }
    let Some(cell) = state
        .store
        .set_cell_drain_state(&cell_id, false, None, now)
        .await?
    else {
        return Err(ApiError::not_found(
            "cell_not_found",
            format!("cell {cell_id} is unknown"),
        ));
    };
    let (active_leases, stale_leases) = cell_drain_counts(&state, &cell, now).await?;
    let notified_cell = match state.push_cell_undrain(&cell).await {
        Ok(()) => true,
        Err(err) => {
            tracing::warn!(cell_id = %cell.cell_id, error = %err, "failed to push undrain to cell");
            false
        }
    };
    Ok(Json(DrainResponse {
        cell_id,
        draining: false,
        notified_cell,
        active_splices: cell.active_splices,
        active_leases,
        stale_leases,
    }))
}

async fn internal_verify_lease(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<LeaseVerifyRequest>,
) -> Result<Json<LeaseVerifyResponse>, ApiError> {
    state.require_internal(&headers)?;
    let now = now_unix_ms();
    let Some(lease) = state.store.get_lease(&request.lease_id).await? else {
        return Ok(Json(LeaseVerifyResponse {
            valid: false,
            reason: Some("lease_not_found".to_owned()),
        }));
    };
    let (valid, reason) = if lease.revoked_at_unix_ms.is_some() {
        (false, Some("lease_revoked".to_owned()))
    } else if lease.expires_at_unix_ms <= now {
        (false, Some("lease_expired".to_owned()))
    } else if lease.endpoint_id != request.endpoint_id {
        (false, Some("endpoint_mismatch".to_owned()))
    } else if lease.cell_id != request.cell_id {
        (false, Some("cell_mismatch".to_owned()))
    } else {
        (true, None)
    };
    if !valid {
        return Ok(Json(LeaseVerifyResponse { valid, reason }));
    }
    let current_epoch = state
        .store
        .get_route(&request.endpoint_id)
        .await?
        .map(|route| route.epoch);
    let epoch_matches = matches!(current_epoch, Some(epoch) if Some(epoch) == request.route_epoch)
        && request.route_epoch == Some(lease.epoch);
    if !epoch_matches {
        state
            .metrics
            .record_epoch_fencing_rejection(&state.config.role_label);
        let current = current_epoch.map_or_else(|| "none".to_owned(), |epoch| epoch.to_string());
        let presented = request
            .route_epoch
            .map_or_else(|| "none".to_owned(), |epoch| epoch.to_string());
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "epoch_stale",
            format!("lease epoch {presented} does not match current route epoch {current}"),
        ));
    }
    Ok(Json(LeaseVerifyResponse { valid, reason }))
}

/// Background reaper that removes stale Cells and prunes expired lease and WAL state.
pub async fn director_reaper_loop(
    state: Arc<DirectorState>,
    shutdown: tokio_util::sync::CancellationToken,
) {
    let interval = Duration::from_millis(state.config.cell_timeout_ms / 3);
    let wal_truncate_interval = Duration::from_millis(state.config.wal_truncate_interval_ms);
    let mut last_wal_truncate = Instant::now();
    loop {
        if shutdown.is_cancelled() {
            break;
        }
        let now = now_unix_ms();
        let cutoff = now.saturating_sub(state.config.cell_timeout_ms);
        match state.store.reap_unhealthy_cells(cutoff, now).await {
            Ok(removed) if !removed.is_empty() => {
                tracing::warn!(cells = ?removed, "reaped unresponsive cells");
            }
            Ok(_) => {}
            Err(err) => tracing::error!(error = %err, "cell reaper failed"),
        }
        match state
            .store
            .cleanup_expired_leases(now, state.config.revoked_lease_retention_ms)
            .await
        {
            Ok(deleted) if deleted > 0 => {
                tracing::debug!(deleted, "pruned expired leases");
            }
            Ok(_) => {}
            Err(err) => tracing::warn!(error = %err, "lease cleanup failed"),
        }
        let checkpoint_mode = if last_wal_truncate.elapsed() >= wal_truncate_interval {
            last_wal_truncate = Instant::now();
            WalCheckpointMode::Truncate
        } else {
            WalCheckpointMode::Passive
        };
        if let Err(err) = state.store.checkpoint_wal(checkpoint_mode).await {
            tracing::warn!(error = %err, mode = ?checkpoint_mode, "wal checkpoint failed");
        }
        tokio::select! {
            () = tokio::time::sleep(interval) => {}
            () = shutdown.cancelled() => break,
        }
    }
}

#[cfg(test)]
#[path = "test/director.rs"]
mod tests;
