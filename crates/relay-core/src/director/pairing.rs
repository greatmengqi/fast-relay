//! Device pairing endpoints: one-time invite redemption, rolling resume
//! refresh, Host-issued client invites and operator pairing administration.

use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, header};
use axum::routing::{get, post};
use axum::{Json, Router};
use relay_proto::ids::{random_bytes, random_id};
use relay_proto::{
    AdminCreatePairInviteRequest, DeviceListResponse, DeviceRevokeResponse, DeviceRole, DeviceView,
    HostCreatePairInviteRequest, PairInviteCreatedResponse, PairInviteListResponse,
    PairInviteState, PairInviteView, PairRedeemRequest, PairRedeemResponse, PairRefreshRequest,
    PairRefreshResponse, TokenScope, now_unix_ms, validate_resource_id,
};
use relay_store::{
    PairedDeviceRecord, PairingInviteInput, PairingInviteRecord, RedeemInput, RefreshInput,
};

use super::DirectorState;
use crate::auth::AuthError;
use crate::error::ApiError;

/// Routes served for pairing.
pub(super) fn routes() -> Router<Arc<DirectorState>> {
    Router::new()
        .route("/v1/pair/redeem", post(redeem))
        .route("/v1/pair/refresh", post(refresh))
        .route("/v1/pair/invites", post(host_invite))
        .route(
            "/v1/admin/pair/invites",
            post(admin_create_invite).get(admin_list_invites),
        )
        .route("/v1/admin/devices", get(admin_list_devices))
        .route(
            "/v1/admin/devices/{device_id}/revoke",
            post(admin_revoke_device),
        )
}

fn new_code() -> String {
    format!("pair_{}", relay_proto::hex::encode(&random_bytes::<24>()))
}

fn new_resume_secret() -> String {
    format!("resume_{}", relay_proto::hex::encode(&random_bytes::<32>()))
}

async fn mint_device_token(
    state: &DirectorState,
    device_id: &str,
    role: DeviceRole,
    endpoint_id: &str,
) -> Result<(String, u64), ApiError> {
    let scope = match role {
        DeviceRole::Host => TokenScope::HostBase {
            endpoint: endpoint_id.to_owned(),
        },
        DeviceRole::Client => TokenScope::ClientConnect {
            endpoint: endpoint_id.to_owned(),
        },
    };
    let (token, claims) =
        state
            .authority
            .issue(scope, device_id, state.settings.pair_token_ttl_secs)?;
    Ok((token, claims.expires_at_unix_ms()))
}

async fn issue_invite(
    state: &DirectorState,
    role: DeviceRole,
    endpoint_id: String,
    pinned_pubkey: Option<String>,
    label: Option<String>,
    ttl_secs: Option<u64>,
    now_ms: u64,
) -> Result<PairInviteCreatedResponse, ApiError> {
    let code = new_code();
    let ttl_secs = ttl_secs.unwrap_or(state.settings.pair_invite_ttl_secs);
    let record = state
        .store
        .create_pairing_invite(&PairingInviteInput {
            invite_id: random_id("pairinv"),
            code: code.clone(),
            role,
            endpoint_id,
            pinned_pubkey,
            label,
            now_ms,
            ttl_ms: ttl_secs.saturating_mul(1_000),
        })
        .await?;
    Ok(created_response(record, code))
}

fn created_response(record: PairingInviteRecord, code: String) -> PairInviteCreatedResponse {
    PairInviteCreatedResponse {
        invite_id: record.invite_id,
        code,
        role: record.role,
        endpoint_id: record.endpoint_id,
        pinned_host_pubkey: record.pinned_pubkey,
        label: record.label,
        created_at_unix_ms: record.created_at_ms,
        expires_at_unix_ms: record.expires_at_ms,
    }
}

async fn redeem(
    State(state): State<Arc<DirectorState>>,
    Json(request): Json<PairRedeemRequest>,
) -> Result<Json<PairRedeemResponse>, ApiError> {
    request.validate()?;
    let now_ms = now_unix_ms();
    let resume = new_resume_secret();
    let device = state
        .store
        .redeem_pairing_invite(&RedeemInput {
            code: request.code,
            device_id: random_id("dev"),
            host_pubkey: request.host_pubkey,
            resume_secret: resume.clone(),
            now_ms,
            resume_ttl_ms: state.settings.pair_resume_ttl_ms,
        })
        .await?;
    let (token, expires_at_ms) =
        mint_device_token(&state, &device.device_id, device.role, &device.endpoint_id).await?;
    Ok(Json(PairRedeemResponse {
        device_id: device.device_id,
        role: device.role,
        endpoint_id: device.endpoint_id,
        pinned_host_pubkey: device.pinned_host_pubkey,
        label: device.label,
        token,
        expires_at_unix_ms: expires_at_ms,
        resume,
        resume_ver: device.current_ver,
    }))
}

async fn refresh(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<PairRefreshRequest>,
) -> Result<Json<PairRefreshResponse>, ApiError> {
    if headers.contains_key(header::AUTHORIZATION) {
        return Err(ApiError::bad_request(
            "authorization_not_allowed",
            "refresh authenticates with the rolling resume secret, not a bearer token",
        ));
    }
    request.validate()?;
    let candidate = new_resume_secret();
    let outcome = state
        .store
        .refresh_pairing(&RefreshInput {
            device_id: request.device_id,
            presented_secret: request.resume,
            candidate_secret: candidate.clone(),
            now_ms: now_unix_ms(),
            rotation_interval_ms: state.settings.pair_rotation_interval_ms,
            grace_window_ms: state.settings.pair_grace_window_ms,
            resume_ttl_ms: state.settings.pair_resume_ttl_ms,
        })
        .await?;
    let device = outcome.device;
    let (token, expires_at_ms) =
        mint_device_token(&state, &device.device_id, device.role, &device.endpoint_id).await?;
    let (resume, resume_ver) = match outcome.resume_ver {
        Some(ver) => (Some(candidate), Some(ver)),
        None => (None, None),
    };
    Ok(Json(PairRefreshResponse {
        token,
        expires_at_unix_ms: expires_at_ms,
        resume,
        resume_ver,
    }))
}

async fn host_invite(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<HostCreatePairInviteRequest>,
) -> Result<Json<PairInviteCreatedResponse>, ApiError> {
    request.validate()?;
    let claims = state.authority.verify(super::bearer(&headers)?)?;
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
    if let Some(device) = state.store.get_paired_device(&claims.sub).await? {
        if device.revoked_at_ms.is_some() {
            return Err(ApiError::unauthorized(
                "device_revoked",
                "paired device is revoked",
            ));
        }
        if device.role != DeviceRole::Host || device.endpoint_id != *endpoint {
            return Err(AuthError::EndpointMismatch.into());
        }
    }
    let Some(pinned) = state.store.get_endpoint_host_pin(endpoint).await? else {
        return Err(ApiError::conflict(
            "host_pin_missing",
            "endpoint has no pinned host public key; pair the host first",
        ));
    };
    let created = issue_invite(
        &state,
        DeviceRole::Client,
        request.endpoint_id,
        Some(pinned),
        request.label,
        None,
        now_unix_ms(),
    )
    .await?;
    Ok(Json(created))
}

async fn admin_create_invite(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Json(request): Json<AdminCreatePairInviteRequest>,
) -> Result<Json<PairInviteCreatedResponse>, ApiError> {
    state.require_admin(&headers)?;
    request.validate()?;
    let pinned = match request.role {
        DeviceRole::Host => None,
        DeviceRole::Client => client_pin(&state, &request).await?,
    };
    let created = issue_invite(
        &state,
        request.role,
        request.endpoint_id,
        pinned,
        request.label,
        request.ttl_secs,
        now_unix_ms(),
    )
    .await?;
    Ok(Json(created))
}

async fn client_pin(
    state: &DirectorState,
    request: &AdminCreatePairInviteRequest,
) -> Result<Option<String>, ApiError> {
    let supplied = request
        .pinned_host_pubkey
        .as_deref()
        .map(relay_proto::normalize_host_pubkey)
        .transpose()?;
    let existing = state
        .store
        .get_endpoint_host_pin(&request.endpoint_id)
        .await?;
    match (supplied, existing) {
        (Some(pin), Some(existing)) if pin != existing => Err(ApiError::conflict(
            "host_pubkey_mismatch",
            "supplied host public key does not match the endpoint pin",
        )),
        (Some(pin), _) => Ok(Some(pin)),
        (None, Some(existing)) => Ok(Some(existing)),
        (None, None) => Err(ApiError::conflict(
            "host_pin_missing",
            "endpoint has no pinned host public key; supply pinned_host_pubkey or pair the host first",
        )),
    }
}

async fn admin_list_invites(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
) -> Result<Json<PairInviteListResponse>, ApiError> {
    state.require_admin(&headers)?;
    let now_ms = now_unix_ms();
    let invites = state
        .store
        .list_pairing_invites()
        .await?
        .into_iter()
        .map(|record| invite_view(record, now_ms))
        .collect();
    Ok(Json(PairInviteListResponse { invites }))
}

fn invite_view(record: PairingInviteRecord, now_ms: u64) -> PairInviteView {
    let state = if record.used_at_ms.is_some() {
        PairInviteState::Used
    } else if record.expires_at_ms <= now_ms {
        PairInviteState::Expired
    } else {
        PairInviteState::Pending
    };
    PairInviteView {
        invite_id: record.invite_id,
        role: record.role,
        endpoint_id: record.endpoint_id,
        pinned_host_pubkey: record.pinned_pubkey,
        label: record.label,
        created_at_unix_ms: record.created_at_ms,
        expires_at_unix_ms: record.expires_at_ms,
        used_at_unix_ms: record.used_at_ms,
        state,
    }
}

async fn admin_list_devices(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
) -> Result<Json<DeviceListResponse>, ApiError> {
    state.require_admin(&headers)?;
    let devices = state
        .store
        .list_paired_devices()
        .await?
        .into_iter()
        .map(device_view)
        .collect();
    Ok(Json(DeviceListResponse { devices }))
}

fn device_view(device: PairedDeviceRecord) -> DeviceView {
    DeviceView {
        device_id: device.device_id,
        role: device.role,
        endpoint_id: device.endpoint_id,
        label: device.label,
        pinned_host_pubkey: device.pinned_host_pubkey,
        current_ver: device.current_ver,
        current_exp_unix_ms: device.current_exp_ms,
        grace_ver: device.grace_ver,
        grace_exp_unix_ms: (device.grace_ver > 0).then_some(device.grace_exp_ms),
        last_rotated_at_unix_ms: device.last_rotated_at_ms,
        created_at_unix_ms: device.created_at_ms,
        last_seen_at_unix_ms: device.last_seen_at_ms,
        revoked_at_unix_ms: device.revoked_at_ms,
    }
}

async fn admin_revoke_device(
    State(state): State<Arc<DirectorState>>,
    headers: HeaderMap,
    Path(device_id): Path<String>,
) -> Result<Json<DeviceRevokeResponse>, ApiError> {
    state.require_admin(&headers)?;
    validate_resource_id("device_id", &device_id)?;
    let revoked = state
        .store
        .revoke_paired_device(&device_id, now_unix_ms())
        .await?
        .ok_or_else(|| ApiError::not_found("device_not_found", "no paired device has this id"))?;
    Ok(Json(DeviceRevokeResponse { device_id, revoked }))
}
