//! Operator endpoints: status, revocation, drain, token revocation, admission.

use std::collections::BTreeSet;
use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, HeaderValue, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use futures_util::StreamExt as _;
use relay_proto::{
    AddMigrationCellsRequest, AdminStatusResponse, AdmissionResponse, AdmissionSelectorView,
    ApplyAdmissionRequest, CellDrainRequest, CellDrainResponse, CellRevokeRequest,
    CellRevokeResponse, CellView, DrainRequest, DrainResponse, LeaseKind, LeaseView, RevokeRequest,
    RevokeResponse, RouteView, TokenRevokeRequest, TokenRevokeResponse, TokenScope, headers,
    now_unix_ms, validate_cell_id, validate_resource_id,
};
use relay_store::{AdmissionChange, CellRecord, DrainChange};
use serde::Deserialize;
use tokio::sync::mpsc;
use tokio::time::Instant;

use super::{DirectorState, bearer, secrets_match};
use crate::auth::AuthError;
use crate::cell::DrainDecision;
use crate::error::ApiError;

/// Leases listed by `/v1/admin/status`.
const STATUS_LEASE_LIMIT: u32 = 500;

pub(super) fn routes() -> Router<Arc<DirectorState>> {
    Router::new()
        .route("/v1/admin/status", get(status))
        .route("/v1/admin/revoke", post(revoke))
        .route("/v1/admin/tokens/revoke", post(revoke_token))
        .route("/v1/admin/cells/{cell_id}/drain", post(drain))
        .route("/v1/admin/cells/{cell_id}/undrain", post(undrain))
        .route("/v1/admin/cells/{cell_id}/metrics", get(cell_metrics))
        .route("/v1/admin/admission", get(admission).post(apply_admission))
        .route("/v1/admin/admission/cells", post(add_migration_cells))
}

/// Why a push did not get an answer, as a bounded label.
type PushFailure = &'static str;

impl DirectorState {
    pub(super) fn require_admin(&self, headers: &HeaderMap) -> Result<(), ApiError> {
        let secret = headers
            .get(headers::ADMIN_SECRET)
            .and_then(|value| value.to_str().ok());
        if let (Some(presented), Some(expected)) = (secret, &self.settings.admin_secret)
            && secrets_match(presented, expected)
        {
            return Ok(());
        }
        let claims = self.authority.verify(bearer(headers)?)?;
        match claims.scope {
            TokenScope::Admin => Ok(()),
            other @ (TokenScope::ClientConnect { .. }
            | TokenScope::HostBase { .. }
            | TokenScope::HostAssigned { .. }
            | TokenScope::DialerLease { .. }) => Err(AuthError::WrongScope {
                expected: "admin",
                actual: other.kind(),
            }
            .into()),
        }
    }

    fn cell_view(&self, cell: CellRecord, healthy_after_ms: u64) -> CellView {
        CellView {
            healthy: cell.is_healthy(healthy_after_ms),
            cell_id: cell.cell_id,
            advertise_url: cell.advertise_url,
            internal_url: cell.internal_url,
            capacity: cell.capacity,
            active_splices: cell.active_splices,
            epoch: cell.incarnations_seen,
            draining: cell.draining,
            last_heartbeat_unix_ms: cell.last_heartbeat_ms,
            endpoints: cell.endpoints,
            ready: cell.ready,
            admission_state: cell.admission,
            assigned_routes: cell.assigned_routes,
            max_hosts: cell.max_hosts,
            drain_deadline_unix_ms: cell.drain_deadline_ms,
            drain_generation: cell.drain_generation,
        }
    }

    /// Posts to one Cell under the push deadline. The Cell of a combined server
    /// is called directly.
    async fn post_to_cell<B: serde::Serialize + Sync, R: serde::de::DeserializeOwned>(
        &self,
        cell: &CellRecord,
        path: &str,
        body: &B,
    ) -> Result<R, PushFailure> {
        let response = self
            .http
            .post(format!("{}{path}", cell.internal_url.trim_end_matches('/')))
            .header(headers::INTERNAL_SECRET, &self.settings.internal_secret)
            .timeout(self.settings.push_timeout)
            .json(body)
            .send()
            .await
            .map_err(|error| {
                if error.is_timeout() {
                    "timeout"
                } else {
                    "unreachable"
                }
            })?;
        if !response.status().is_success() {
            return Err("refused");
        }
        response.json().await.map_err(|_| "malformed_answer")
    }

    async fn push_revoke(
        &self,
        cell: &CellRecord,
        request: &CellRevokeRequest,
    ) -> Result<u64, PushFailure> {
        match self.local_cell(&cell.cell_id) {
            Some(local) => Ok(local.apply_revoke(request)),
            None => self
                .post_to_cell::<_, CellRevokeResponse>(cell, "/v1/internal/revoke", request)
                .await
                .map(|answer| answer.kicked_splices),
        }
    }

    async fn push_drain(
        &self,
        cell: &CellRecord,
        request: &CellDrainRequest,
    ) -> Result<(), PushFailure> {
        match self.local_cell(&cell.cell_id) {
            Some(local) => {
                local.set_drain(DrainDecision::from(request));
                Ok(())
            }
            None => self
                .post_to_cell::<_, CellDrainResponse>(cell, "/v1/internal/drain", request)
                .await
                .map(|_| ()),
        }
    }

    /// Tells every healthy Cell about a revocation, several at a time, and
    /// reports which confirmed within the budget. The pushes run detached from
    /// the request, so a caller that gives up does not cut them short; a Cell
    /// that never confirms closes the splices at its next heartbeat instead.
    async fn fan_out_revoke(
        self: &Arc<Self>,
        request: CellRevokeRequest,
    ) -> Result<(u32, u64, Vec<String>), ApiError> {
        let healthy_after_ms = self.healthy_after_ms(now_unix_ms());
        let (healthy, unhealthy): (Vec<CellRecord>, Vec<CellRecord>) = self
            .store
            .list_cells()
            .await?
            .into_iter()
            .partition(|cell| cell.is_healthy(healthy_after_ms));
        let mut unconfirmed: BTreeSet<String> = healthy
            .iter()
            .chain(&unhealthy)
            .map(|cell| cell.cell_id.clone())
            .collect();
        let (results, mut confirmations) = mpsc::channel(healthy.len().max(1));
        let (director, concurrency) = (
            Arc::clone(self),
            self.settings.push_concurrency.get() as usize,
        );
        self.tracker.spawn(async move {
            let request = &request;
            let director = &director;
            futures_util::stream::iter(healthy)
                .for_each_concurrent(concurrency, |cell| {
                    let results = results.clone();
                    async move {
                        let outcome = director.push_revoke(&cell, request).await;
                        if let Err(reason) = outcome {
                            tracing::warn!(cell_id = %cell.cell_id, reason, "cell did not confirm a revocation; its next heartbeat will apply it");
                        }
                        // The requester may have stopped listening; the push itself is what mattered.
                        if results.send((cell.cell_id, outcome)).await.is_err() {
                            tracing::debug!("revocation fan-out outlived its request");
                        }
                    }
                })
                .await;
        });
        let deadline = Instant::now() + self.settings.push_budget;
        let (mut notified, mut kicked) = (0_u32, 0_u64);
        while let Ok(Some((cell_id, outcome))) =
            tokio::time::timeout_at(deadline, confirmations.recv()).await
        {
            if let Ok(count) = outcome {
                unconfirmed.remove(&cell_id);
                notified += 1;
                kicked = kicked.saturating_add(count);
            }
        }
        Ok((notified, kicked, unconfirmed.into_iter().collect()))
    }
}

async fn status(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
) -> Result<Json<AdminStatusResponse>, ApiError> {
    state.require_admin(&headers)?;
    let now_ms = now_unix_ms();
    let healthy_after_ms = state.healthy_after_ms(now_ms);
    let store = &state.store;
    let cells = store
        .list_cells()
        .await?
        .into_iter()
        .map(|cell| state.cell_view(cell, healthy_after_ms))
        .collect();
    let routes = store
        .list_routes()
        .await?
        .into_iter()
        .map(|route| RouteView {
            endpoint_id: route.endpoint_id,
            cell_id: route.cell_id,
            epoch: route.epoch,
            seat_state: route.seat_state,
            host_public_key: route.host_public_key,
        })
        .collect();
    let leases = store
        .list_active_leases(now_ms, STATUS_LEASE_LIMIT)
        .await?
        .into_iter()
        .map(|lease| LeaseView {
            lease_id: lease.grant.lease_id,
            kind: lease.grant.kind,
            endpoint_id: lease.grant.endpoint_id,
            cell_id: lease.grant.cell_id,
            subject: lease.grant.subject,
            epoch: lease.grant.epoch,
            issued_at_unix_ms: lease.grant.issued_at_unix_ms,
            expires_at_unix_ms: lease.grant.expires_at_unix_ms,
        })
        .collect();
    Ok(Json(AdminStatusResponse {
        role: state.settings.role.as_str().to_owned(),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        server_time_unix_ms: now_ms,
        cells,
        routes,
        active_leases: store
            .count_active_leases(LeaseKind::Splice, None, now_ms)
            .await?,
        active_host_tickets: store
            .count_active_leases(LeaseKind::HostAssign, None, now_ms)
            .await?,
        revocations_total: store.count_revocations().await?,
        leases,
        admission: store.inspect_admission(None).await?.selector,
    }))
}

async fn revoke(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<RevokeRequest>,
) -> Result<Json<RevokeResponse>, ApiError> {
    state.require_admin(&headers)?;
    request.validate()?;
    let now_ms = now_unix_ms();
    // The durable record comes first: whatever happens to the pushes, every
    // Cell learns of it from its own heartbeat.
    let mut revoked_leases = 0_u64;
    if let Some(endpoint_id) = &request.endpoint_id {
        revoked_leases += state
            .store
            .revoke_endpoint(endpoint_id, &request.reason, now_ms)
            .await?;
    }
    if let Some(lease_id) = &request.lease_id {
        revoked_leases += u64::from(
            state
                .store
                .revoke_lease(lease_id, &request.reason, now_ms)
                .await?,
        );
    }
    state.metrics.record_revocation();
    let push = CellRevokeRequest {
        endpoint_id: request.endpoint_id.clone(),
        lease_id: request.lease_id.clone(),
        reason: request.reason.clone(),
    };
    let (notified_cells, kicked_splices, unconfirmed_cells) = state.fan_out_revoke(push).await?;
    state
        .metrics
        .add_revoke_unconfirmed(unconfirmed_cells.len() as u64);
    Ok(Json(RevokeResponse {
        revoked: revoked_leases > 0 || kicked_splices > 0,
        revoked_leases,
        notified_cells,
        kicked_splices,
        unconfirmed_cells,
    }))
}

async fn revoke_token(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<TokenRevokeRequest>,
) -> Result<Json<TokenRevokeResponse>, ApiError> {
    state.require_admin(&headers)?;
    validate_resource_id("jti", &request.jti)?;
    let expires_at_ms = request.expires_at_unix_secs.saturating_mul(1_000);
    let revoked = state
        .store
        .revoke_token(&request.jti, &request.reason, expires_at_ms, now_unix_ms())
        .await?;
    Ok(Json(TokenRevokeResponse { revoked }))
}

async fn change_drain(
    state: &DirectorState,
    cell_id: &str,
    change: DrainChange,
) -> Result<Json<DrainResponse>, ApiError> {
    validate_cell_id(cell_id)?;
    let now_ms = now_unix_ms();
    let cell = state
        .store
        .set_cell_drain(cell_id, change, now_ms)
        .await?
        .ok_or_else(|| ApiError::not_found("cell_not_found", "no such cell"))?;
    state.metrics.record_drain();
    // The decision is durable, so the Cell's next heartbeat delivers it if this push does not.
    let push = CellDrainRequest {
        draining: cell.draining,
        deadline_unix_ms: cell.drain_deadline_ms,
        generation: cell.drain_generation,
    };
    let notified_cell = match state.push_drain(&cell, &push).await {
        Ok(()) => true,
        Err(reason) => {
            tracing::warn!(
                cell_id,
                reason,
                "cell did not confirm a drain change; its next heartbeat will apply it"
            );
            false
        }
    };
    Ok(Json(DrainResponse {
        active_leases: state
            .store
            .count_active_leases(LeaseKind::Splice, Some(cell_id), now_ms)
            .await?,
        cell_id: cell.cell_id,
        draining: cell.draining,
        notified_cell,
        drain_deadline_unix_ms: cell.drain_deadline_ms,
        active_splices: cell.active_splices,
        drain_generation: cell.drain_generation,
    }))
}

async fn drain(
    State(state): State<Arc<DirectorState>>,
    Path(cell_id): Path<String>,
    headers: HeaderMap,
    body: Option<Json<DrainRequest>>,
) -> Result<Json<DrainResponse>, ApiError> {
    state.require_admin(&headers)?;
    let grace_ms = body
        .and_then(|Json(request)| request.grace_ms)
        .or(state.settings.drain_default_grace_ms);
    let deadline_ms = grace_ms.map(|grace| now_unix_ms().saturating_add(grace));
    change_drain(&state, &cell_id, DrainChange::Drain { deadline_ms }).await
}

async fn undrain(
    State(state): State<Arc<DirectorState>>,
    Path(cell_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<DrainResponse>, ApiError> {
    state.require_admin(&headers)?;
    change_drain(&state, &cell_id, DrainChange::Undrain).await
}

async fn cell_metrics(
    State(state): State<Arc<DirectorState>>,
    Path(cell_id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    state.require_admin(&headers)?;
    validate_cell_id(&cell_id)?;
    let cell = state
        .store
        .get_cell(&cell_id)
        .await?
        .ok_or_else(|| ApiError::not_found("cell_not_found", "no such cell"))?;
    let text = match state.local_cell(&cell_id) {
        Some(local) => local.metrics.render(),
        None => {
            let unreachable =
                || ApiError::unavailable("cell_unreachable", "the cell did not answer", 1);
            state
                .http
                .get(format!(
                    "{}/metrics",
                    cell.internal_url.trim_end_matches('/')
                ))
                .timeout(state.settings.push_timeout)
                .send()
                .await
                .map_err(|_| unreachable())?
                .error_for_status()
                .map_err(|_| unreachable())?
                .text()
                .await
                .map_err(|_| unreachable())?
        }
    };
    Ok((
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/plain; version=0.0.4; charset=utf-8"),
        )],
        text,
    )
        .into_response())
}

#[derive(Debug, Deserialize)]
struct AdmissionQuery {
    attempt_id: Option<String>,
}

async fn admission(
    State(state): State<Arc<DirectorState>>,
    Query(query): Query<AdmissionQuery>,
    headers: HeaderMap,
) -> Result<Json<AdmissionSelectorView>, ApiError> {
    state.require_admin(&headers)?;
    Ok(Json(
        state
            .store
            .inspect_admission(query.attempt_id.as_deref())
            .await?
            .selector,
    ))
}

async fn apply_admission(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<ApplyAdmissionRequest>,
) -> Result<Json<AdmissionResponse>, ApiError> {
    state.require_admin(&headers)?;
    let change = AdmissionChange {
        attempt_id: request.attempt_id,
        expected_generation: request.expected_generation,
        expected_membership_sha256: request.expected_membership_sha256,
        membership: request.membership,
    };
    let applied = state.store.apply_admission(&change, now_unix_ms()).await?;
    Ok(Json(AdmissionResponse {
        changed: applied.changed,
        selector: applied.selector,
    }))
}

async fn add_migration_cells(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<AddMigrationCellsRequest>,
) -> Result<Json<AdmissionResponse>, ApiError> {
    state.require_admin(&headers)?;
    for cell_id in &request.cell_ids {
        validate_cell_id(cell_id)?;
    }
    let applied = state
        .store
        .add_migration_cells(
            &request.attempt_id,
            request.expected_generation,
            &request.cell_ids,
            now_unix_ms(),
        )
        .await?;
    Ok(Json(AdmissionResponse {
        changed: applied.changed,
        selector: applied.selector,
    }))
}
