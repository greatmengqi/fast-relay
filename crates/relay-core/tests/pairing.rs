#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! HTTP-level pairing, rolling refresh, Host-issued invites and admin control.

mod support;

use std::time::Duration;

use relay_proto::{
    AdminCreatePairInviteRequest, CapabilityClaims, DeviceListResponse, DeviceRevokeResponse,
    DeviceRole, HostCreatePairInviteRequest, PairInviteCreatedResponse, PairInviteListResponse,
    PairInviteState, PairRedeemRequest, PairRedeemResponse, PairRefreshRequest,
    PairRefreshResponse, TokenScope, headers, now_unix_ms,
};
use support::*;

const HOST_KEY: &str = "aa00000000000000000000000000000000000000000000000000000000000001";
const OTHER_KEY: &str = "bb00000000000000000000000000000000000000000000000000000000000002";

async fn decode<T: serde::de::DeserializeOwned>(response: reqwest::Response) -> (T, String) {
    let status = response.status();
    let text = response.text().await.unwrap();
    assert!(status.is_success(), "answered {status}: {text}");
    let value = serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("invalid JSON ({error}): {text}"));
    (value, text)
}

async fn admin_create(
    base: &str,
    request: &AdminCreatePairInviteRequest,
) -> PairInviteCreatedResponse {
    let response = admin_post(base, "/v1/admin/pair/invites", request).await;
    decode(response).await.0
}

async fn admin_list_invites(base: &str) -> (PairInviteListResponse, String) {
    let response = http()
        .get(format!("{base}/v1/admin/pair/invites"))
        .header(headers::ADMIN_SECRET, ADMIN_SECRET)
        .send()
        .await
        .unwrap();
    decode(response).await
}

async fn admin_list_devices(base: &str) -> (DeviceListResponse, String) {
    let response = http()
        .get(format!("{base}/v1/admin/devices"))
        .header(headers::ADMIN_SECRET, ADMIN_SECRET)
        .send()
        .await
        .unwrap();
    decode(response).await
}

async fn redeem(base: &str, code: &str, host_pubkey: Option<&str>) -> PairRedeemResponse {
    let response = http()
        .post(format!("{base}/v1/pair/redeem"))
        .json(&PairRedeemRequest {
            code: code.to_owned(),
            host_pubkey: host_pubkey.map(str::to_owned),
        })
        .send()
        .await
        .unwrap();
    decode(response).await.0
}

async fn refresh_request(base: &str, device_id: &str, resume: &str) -> reqwest::Response {
    http()
        .post(format!("{base}/v1/pair/refresh"))
        .json(&PairRefreshRequest {
            device_id: device_id.to_owned(),
            resume: resume.to_owned(),
        })
        .send()
        .await
        .unwrap()
}

async fn refresh(base: &str, device_id: &str, resume: &str) -> PairRefreshResponse {
    let response = refresh_request(base, device_id, resume).await;
    decode(response).await.0
}

fn scope_of(token: &str) -> TokenScope {
    CapabilityClaims::peek_unverified(token).unwrap().scope
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_http_flow_rolling_recovery_and_revocation() {
    let fixture = Fixture::new();
    let server = start(fixture.combined_with_pairing()).await;
    let base = server.http_url.clone();

    // Admin invite creation and list omit the plaintext code from listings.
    let host_invite = admin_create(
        &base,
        &AdminCreatePairInviteRequest {
            role: DeviceRole::Host,
            endpoint_id: ENDPOINT.to_owned(),
            pinned_host_pubkey: None,
            label: Some("host-laptop".into()),
            ttl_secs: None,
        },
    )
    .await;
    assert!(host_invite.code.starts_with("pair_"));
    assert_eq!(
        host_invite.expires_at_unix_ms - host_invite.created_at_unix_ms,
        5_000
    );
    let (listed, listed_raw) = admin_list_invites(&base).await;
    assert_eq!(listed.invites.len(), 1);
    assert_eq!(listed.invites[0].state, PairInviteState::Pending);
    assert!(
        !listed_raw.contains(&host_invite.code),
        "invite list leaked code"
    );
    assert!(!listed_raw.contains("code_hash"));

    // Host invite requires host_pubkey; the refusal leaves the invite pending.
    let missing = http()
        .post(format!("{base}/v1/pair/redeem"))
        .json(&PairRedeemRequest {
            code: host_invite.code.clone(),
            host_pubkey: None,
        })
        .send()
        .await
        .unwrap();
    let (status, code) = refusal(missing).await;
    assert_eq!((status, code.as_str()), (400, "invalid_pairing_request"));
    assert_eq!(
        admin_list_invites(&base).await.0.invites[0].state,
        PairInviteState::Pending
    );

    // Host redemption pins the endpoint key and returns a HostBase JWT.
    let host = redeem(&base, &host_invite.code, Some(HOST_KEY)).await;
    assert_eq!(host.role, DeviceRole::Host);
    assert_eq!(host.pinned_host_pubkey.as_deref(), Some(HOST_KEY));
    assert_eq!(host.label.as_deref(), Some("host-laptop"));
    assert_eq!(host.resume_ver, 1);
    assert!(host.resume.starts_with("resume_"));
    assert_eq!(
        scope_of(&host.token),
        TokenScope::HostBase {
            endpoint: ENDPOINT.to_owned()
        }
    );
    let claims = CapabilityClaims::peek_unverified(&host.token).unwrap();
    assert_eq!(claims.sub, host.device_id);
    assert!(host.expires_at_unix_ms <= now_unix_ms() + 3_000);
    assert_eq!(
        admin_list_invites(&base).await.0.invites[0].state,
        PairInviteState::Used
    );

    // Reusing the invite is refused.
    let reused = http()
        .post(format!("{base}/v1/pair/redeem"))
        .json(&PairRedeemRequest {
            code: host_invite.code.clone(),
            host_pubkey: Some(HOST_KEY.to_owned()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(refusal(reused).await, (401, "invalid_invite".into()));

    // Host conflict rolls back and leaves the other Host invite pending.
    let conflict_invite = admin_create(
        &base,
        &AdminCreatePairInviteRequest {
            role: DeviceRole::Host,
            endpoint_id: ENDPOINT.to_owned(),
            pinned_host_pubkey: None,
            label: None,
            ttl_secs: None,
        },
    )
    .await;
    let conflict = http()
        .post(format!("{base}/v1/pair/redeem"))
        .json(&PairRedeemRequest {
            code: conflict_invite.code.clone(),
            host_pubkey: Some(OTHER_KEY.to_owned()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(
        refusal(conflict).await,
        (409, "host_pubkey_conflict".into())
    );
    let conflict_view = admin_list_invites(&base)
        .await
        .0
        .invites
        .into_iter()
        .find(|invite| invite.invite_id == conflict_invite.invite_id)
        .unwrap();
    assert_eq!(conflict_view.state, PairInviteState::Pending);
    assert_eq!(conflict_view.used_at_unix_ms, None);

    // An operator-supplied TTL overrides the configured default.
    let short_lived = admin_create(
        &base,
        &AdminCreatePairInviteRequest {
            role: DeviceRole::Host,
            endpoint_id: "ep-short-ttl".to_owned(),
            pinned_host_pubkey: None,
            label: None,
            ttl_secs: Some(2),
        },
    )
    .await;
    assert_eq!(
        short_lived.expires_at_unix_ms - short_lived.created_at_unix_ms,
        2_000
    );

    // Admin client invite pin resolution.
    let mismatch = admin_post(
        &base,
        "/v1/admin/pair/invites",
        &AdminCreatePairInviteRequest {
            role: DeviceRole::Client,
            endpoint_id: ENDPOINT.to_owned(),
            pinned_host_pubkey: Some(OTHER_KEY.to_owned()),
            label: None,
            ttl_secs: None,
        },
    )
    .await;
    assert_eq!(
        refusal(mismatch).await,
        (409, "host_pubkey_mismatch".into())
    );
    let missing_pin = admin_post(
        &base,
        "/v1/admin/pair/invites",
        &AdminCreatePairInviteRequest {
            role: DeviceRole::Client,
            endpoint_id: "ep-unpinned".to_owned(),
            pinned_host_pubkey: None,
            label: None,
            ttl_secs: None,
        },
    )
    .await;
    assert_eq!(refusal(missing_pin).await, (409, "host_pin_missing".into()));

    // A paired Host uses its HostBase JWT to issue a pinned Client invite.
    let host_invite_response = http()
        .post(format!("{base}/v1/pair/invites"))
        .bearer_auth(&host.token)
        .json(&HostCreatePairInviteRequest {
            endpoint_id: ENDPOINT.to_owned(),
            label: Some("phone".into()),
        })
        .send()
        .await
        .unwrap();
    let (client_invite, _): (PairInviteCreatedResponse, _) = decode(host_invite_response).await;
    assert_eq!(client_invite.role, DeviceRole::Client);
    assert_eq!(client_invite.pinned_host_pubkey.as_deref(), Some(HOST_KEY));
    assert_eq!(client_invite.label.as_deref(), Some("phone"));

    // A host token for another endpoint cannot issue invites here.
    let wrong_endpoint = http()
        .post(format!("{base}/v1/pair/invites"))
        .bearer_auth(fixture.host_token("other-ep"))
        .json(&HostCreatePairInviteRequest {
            endpoint_id: ENDPOINT.to_owned(),
            label: None,
        })
        .send()
        .await
        .unwrap();
    assert!(!wrong_endpoint.status().is_success());

    // Client redemption checks the pinned endpoint key.
    let client = redeem(&base, &client_invite.code, None).await;
    assert_eq!(client.role, DeviceRole::Client);
    assert_eq!(client.endpoint_id, ENDPOINT);
    assert_eq!(client.pinned_host_pubkey.as_deref(), Some(HOST_KEY));
    assert_eq!(
        scope_of(&client.token),
        TokenScope::ClientConnect {
            endpoint: ENDPOINT.to_owned()
        }
    );

    // Refresh never accepts a bearer JWT in place of the resume secret.
    let with_bearer = http()
        .post(format!("{base}/v1/pair/refresh"))
        .bearer_auth(&client.token)
        .json(&PairRefreshRequest {
            device_id: client.device_id.clone(),
            resume: client.resume.clone(),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(
        refusal(with_bearer).await,
        (400, "authorization_not_allowed".into())
    );
    let jwt_as_resume = refresh_request(&base, &client.device_id, &client.token).await;
    assert_eq!(refusal(jwt_as_resume).await, (401, "invalid_resume".into()));
    let wrong_secret = refresh_request(&base, &client.device_id, "not-the-secret").await;
    assert_eq!(refusal(wrong_secret).await, (401, "invalid_resume".into()));
    let unknown_device = refresh_request(&base, "dev-missing", &client.resume).await;
    assert_eq!(
        refusal(unknown_device).await,
        (401, "invalid_resume".into())
    );

    // Immediate refresh is token-only and carries no new resume secret.
    let token_only = refresh(&base, &client.device_id, &client.resume).await;
    assert!(token_only.resume.is_none());
    assert!(token_only.resume_ver.is_none());
    assert_eq!(
        scope_of(&token_only.token),
        TokenScope::ClientConnect {
            endpoint: ENDPOINT.to_owned()
        }
    );

    // After the rotation interval, refresh rotates the key.
    tokio::time::sleep(Duration::from_millis(260)).await;
    let rotated = refresh(&base, &client.device_id, &client.resume).await;
    let rotated_secret = rotated.resume.clone().unwrap();
    assert_eq!(rotated.resume_ver, Some(2));
    assert_ne!(rotated_secret, client.resume);

    // Replaying the old key within grace recovers without overwriting grace.
    let recovered = refresh(&base, &client.device_id, &client.resume).await;
    let recovered_secret = recovered.resume.clone().unwrap();
    assert_eq!(recovered.resume_ver, Some(3));
    assert_ne!(recovered_secret, rotated_secret);

    // Admin device views expose state only, never hashes or secrets.
    let (devices, devices_raw) = admin_list_devices(&base).await;
    assert!(!devices_raw.contains("hash"));
    assert!(!devices_raw.contains(&client.resume));
    assert!(!devices_raw.contains(&rotated_secret));
    let client_view = devices
        .devices
        .iter()
        .find(|device| device.device_id == client.device_id)
        .unwrap();
    assert_eq!(client_view.current_ver, 3);
    assert_eq!(client_view.grace_ver, 1);
    assert!(client_view.grace_exp_unix_ms.is_some());
    assert_eq!(client_view.revoked_at_unix_ms, None);

    // Revocation is irreversible and dominates refresh with both keys.
    let revoke = http()
        .post(format!(
            "{base}/v1/admin/devices/{}/revoke",
            client.device_id
        ))
        .header(headers::ADMIN_SECRET, ADMIN_SECRET)
        .send()
        .await
        .unwrap();
    let (revoked, _): (DeviceRevokeResponse, _) = decode(revoke).await;
    assert!(revoked.revoked);
    let revoke_again = http()
        .post(format!(
            "{base}/v1/admin/devices/{}/revoke",
            client.device_id
        ))
        .header(headers::ADMIN_SECRET, ADMIN_SECRET)
        .send()
        .await
        .unwrap();
    let (again, _): (DeviceRevokeResponse, _) = decode(revoke_again).await;
    assert!(!again.revoked);
    for secret in [&client.resume, &rotated_secret, &recovered_secret] {
        let response = refresh_request(&base, &client.device_id, secret).await;
        assert_eq!(refusal(response).await, (401, "invalid_resume".into()));
    }
    let after = admin_list_devices(&base).await.0;
    let revoked_view = after
        .devices
        .iter()
        .find(|device| device.device_id == client.device_id)
        .unwrap();
    assert!(revoked_view.revoked_at_unix_ms.is_some());
    assert_eq!(revoked_view.current_ver, 3);

    // A revoked paired Host cannot issue client invites with its JWT.
    let revoke_host = http()
        .post(format!("{base}/v1/admin/devices/{}/revoke", host.device_id))
        .header(headers::ADMIN_SECRET, ADMIN_SECRET)
        .send()
        .await
        .unwrap();
    assert!(revoke_host.status().is_success());
    let after_revoke_host = http()
        .post(format!("{base}/v1/pair/invites"))
        .bearer_auth(&host.token)
        .json(&HostCreatePairInviteRequest {
            endpoint_id: ENDPOINT.to_owned(),
            label: None,
        })
        .send()
        .await
        .unwrap();
    assert_eq!(
        refusal(after_revoke_host).await,
        (401, "device_revoked".into())
    );

    // Unknown devices and missing admin credentials.
    let not_found = http()
        .post(format!("{base}/v1/admin/devices/dev-nope/revoke"))
        .header(headers::ADMIN_SECRET, ADMIN_SECRET)
        .send()
        .await
        .unwrap();
    assert_eq!(refusal(not_found).await, (404, "device_not_found".into()));
    let unauth = http()
        .get(format!("{base}/v1/admin/devices"))
        .send()
        .await
        .unwrap();
    assert!(!unauth.status().is_success());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn pairing_invite_expiry_returns_invalid_invite_and_keeps_state() {
    let fixture = Fixture::new();
    let mut config = fixture.combined_with_pairing();
    config.pair_invite_ttl_secs = 1;
    let server = start(config).await;
    let base = server.http_url.clone();
    let invite = admin_create(
        &base,
        &AdminCreatePairInviteRequest {
            role: DeviceRole::Host,
            endpoint_id: ENDPOINT.to_owned(),
            pinned_host_pubkey: None,
            label: None,
            ttl_secs: None,
        },
    )
    .await;
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    let expired = http()
        .post(format!("{base}/v1/pair/redeem"))
        .json(&PairRedeemRequest {
            code: invite.code.clone(),
            host_pubkey: Some(HOST_KEY.to_owned()),
        })
        .send()
        .await
        .unwrap();
    assert_eq!(refusal(expired).await, (401, "invalid_invite".into()));
    let listed = admin_list_invites(&base).await.0;
    assert_eq!(listed.invites[0].state, PairInviteState::Expired);
    assert_eq!(listed.invites[0].used_at_unix_ms, None);
    assert!(admin_list_devices(&base).await.0.devices.is_empty());
    drop(server);
}
