//! Pairing and paired-device commands.

use std::path::PathBuf;

use anyhow::Context as _;
use relay_proto::{
    AdminCreatePairInviteRequest, DeviceListResponse, DeviceRevokeResponse, DeviceRole,
    HostCreatePairInviteRequest, PairInviteCreatedResponse, PairInviteListResponse,
};
use relay_sdk::{HostIdentity, ProfileStore, redeem_pairing_invite};
use serde::Serialize;

use crate::admin::{Director, REQUEST_TIMEOUT, http_client, print_json, read_ca, response_json};
use crate::args::{
    ClientArgs, DIRECTOR_VAR, DeviceRevokeArgs, PairHostInviteArgs, PairInviteArgs, PairRedeemArgs,
    director_url,
};

#[derive(Debug, Serialize)]
struct PairRedeemSummary {
    profile: String,
    profile_path: PathBuf,
    director_url: String,
    device_id: String,
    role: DeviceRole,
    endpoint_id: String,
    pinned_host_pubkey: String,
    label: Option<String>,
    expires_at_unix_ms: u64,
}

fn host_pubkey_for_redeem(args: &PairRedeemArgs) -> anyhow::Result<Option<String>> {
    if let Some(pubkey) = &args.host_pubkey {
        return Ok(Some(pubkey.clone()));
    }
    let Some(path) = args.identity.clone().or_else(|| {
        let default = PathBuf::from(".fast-relay/host-identity");
        default.exists().then_some(default)
    }) else {
        return Ok(None);
    };
    let identity = HostIdentity::load_or_create(&path)
        .with_context(|| format!("host identity {}", path.display()))?;
    Ok(Some(identity.public_key_hex()))
}

pub(crate) async fn redeem(client: &ClientArgs, args: &PairRedeemArgs) -> anyhow::Result<()> {
    let director = director_url(
        client.director_url.as_deref(),
        std::env::var(DIRECTOR_VAR).ok().as_deref(),
    )?;
    let ca = read_ca(client)?;
    let host_pubkey = host_pubkey_for_redeem(args)?;
    let (profile, answer) = redeem_pairing_invite(
        &director,
        &args.code,
        host_pubkey.as_deref(),
        REQUEST_TIMEOUT,
        ca.as_deref(),
    )
    .await?;
    let store = ProfileStore::user_default()?;
    store.save(&args.profile, &profile)?;
    print_json(&PairRedeemSummary {
        profile: args.profile.clone(),
        profile_path: store.root().join(format!("{}.json", args.profile)),
        director_url: profile.director_url.clone(),
        device_id: answer.device_id,
        role: answer.role,
        endpoint_id: answer.endpoint_id,
        pinned_host_pubkey: profile.pinned_host_pubkey,
        label: answer.label,
        expires_at_unix_ms: answer.expires_at_unix_ms,
    })
}

pub(crate) async fn create_invite(
    client: &ClientArgs,
    args: &PairInviteArgs,
) -> anyhow::Result<()> {
    let request = AdminCreatePairInviteRequest {
        role: args.role.device_role(),
        endpoint_id: args.endpoint.clone(),
        pinned_host_pubkey: args.host_pubkey.clone(),
        label: args.label.clone(),
        ttl_secs: None,
    };
    request.validate()?;
    let answer: PairInviteCreatedResponse = Director::new(client)?
        .post("/v1/admin/pair/invites", &request)
        .await?;
    print_json(&answer)
}

pub(crate) async fn host_invite(
    client: &ClientArgs,
    args: &PairHostInviteArgs,
) -> anyhow::Result<()> {
    let request = HostCreatePairInviteRequest {
        endpoint_id: args.endpoint.clone(),
        label: args.label.clone(),
    };
    request.validate()?;
    let base_url = director_url(
        client.director_url.as_deref(),
        std::env::var(DIRECTOR_VAR).ok().as_deref(),
    )?;
    let response = http_client(client)?
        .post(format!("{base_url}/v1/pair/invites"))
        .bearer_auth(&args.token)
        .json(&request)
        .send()
        .await
        .with_context(|| format!("cannot reach the Director at {base_url}"))?;
    let answer: PairInviteCreatedResponse = response_json(response).await?;
    print_json(&answer)
}

pub(crate) async fn list_invites(client: &ClientArgs) -> anyhow::Result<()> {
    print_json(
        &Director::new(client)?
            .get::<PairInviteListResponse>("/v1/admin/pair/invites")
            .await?,
    )
}

pub(crate) async fn list_devices(client: &ClientArgs) -> anyhow::Result<()> {
    print_json(
        &Director::new(client)?
            .get::<DeviceListResponse>("/v1/admin/devices")
            .await?,
    )
}

pub(crate) async fn revoke_device(
    client: &ClientArgs,
    args: &DeviceRevokeArgs,
) -> anyhow::Result<()> {
    relay_proto::validate_resource_id("device_id", &args.device_id)?;
    let answer: DeviceRevokeResponse = Director::new(client)?
        .post(&format!("/v1/admin/devices/{}/revoke", args.device_id), &())
        .await?;
    print_json(&answer)
}
