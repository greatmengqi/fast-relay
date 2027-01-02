#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Each credential opens exactly one door: the wrong scope, endpoint, Cell,
//! an expired or a revoked credential is refused with the reason.

mod support;

use relay_proto::{
    AssignRequest, AssignResponse, CapabilityClaims, TOKEN_ISSUER, TokenRevokeRequest, TokenScope,
    now_unix_ms,
};
use support::*;

fn scope_host_base() -> TokenScope {
    TokenScope::HostBase {
        endpoint: ENDPOINT.into(),
    }
}

async fn assign(http_url: &str, token: &str, endpoint: &str) -> reqwest::Response {
    http()
        .post(format!("{http_url}/v1/assign"))
        .bearer_auth(token)
        .json(&AssignRequest {
            endpoint_id: endpoint.to_owned(),
            reconnect: true,
        })
        .send()
        .await
        .unwrap()
}

fn expired(fixture: &Fixture, scope: TokenScope) -> String {
    let now = now_unix_ms() / 1_000;
    fixture.sign(&CapabilityClaims {
        iss: TOKEN_ISSUER.into(),
        sub: "host-subject".into(),
        iat: now - 120,
        exp: now - 60,
        jti: "tok-expired".into(),
        scope,
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn every_http_door_refuses_a_missing_wrong_or_expired_credential() {
    let fixture = Fixture::new();
    let server = start(fixture.combined()).await;
    let url = &server.http_url;
    let (host, _pin) = expose(&fixture, &server.ws_url, ENDPOINT).await;
    let _echo = echo(host);

    // Resolve: only a client credential for this very endpoint.
    let resolve_with = |token: Option<String>, endpoint: &'static str| async move {
        let request = http()
            .post(format!("{url}/v1/resolve"))
            .json(&relay_proto::ResolveRequest {
                endpoint_id: endpoint.to_owned(),
            });
        refusal(
            match token {
                Some(token) => request.bearer_auth(token),
                None => request,
            }
            .send()
            .await
            .unwrap(),
        )
        .await
    };
    assert_eq!(resolve_with(None, ENDPOINT).await.0, 401);
    assert_eq!(resolve_with(Some("garbage".into()), ENDPOINT).await.0, 401);
    assert_eq!(
        resolve_with(Some(fixture.host_token(ENDPOINT)), ENDPOINT)
            .await
            .0,
        403
    );
    assert_eq!(
        resolve_with(Some(fixture.admin_token()), ENDPOINT).await.0,
        403
    );
    assert_eq!(
        resolve_with(Some(fixture.client_token("ep-other")), ENDPOINT)
            .await
            .0,
        403
    );
    assert_eq!(
        resolve_with(
            Some(expired(
                &fixture,
                TokenScope::ClientConnect {
                    endpoint: ENDPOINT.into()
                }
            )),
            ENDPOINT
        )
        .await
        .0,
        401
    );
    assert_eq!(
        resolve_with(Some(fixture.client_token("bad id")), "bad id")
            .await
            .0,
        400
    );
    let other_issuer = Fixture::new();
    assert_eq!(
        resolve_with(Some(other_issuer.client_token(ENDPOINT)), ENDPOINT)
            .await
            .0,
        401
    );

    // Assign: only the long-lived host credential.
    assert_eq!(
        refusal(assign(url, &fixture.client_token(ENDPOINT), ENDPOINT).await)
            .await
            .0,
        403
    );
    assert_eq!(
        refusal(assign(url, &fixture.host_token("ep-other"), ENDPOINT).await)
            .await
            .0,
        403
    );
    assert_eq!(
        refusal(assign(url, &expired(&fixture, scope_host_base()), ENDPOINT).await)
            .await
            .0,
        401
    );
    assert!(
        assign(url, &fixture.host_token(ENDPOINT), ENDPOINT)
            .await
            .status()
            .is_success()
    );

    // Admin: the secret or an admin token, nothing else.
    let admin = |request: reqwest::RequestBuilder| async move {
        request.send().await.unwrap().status().as_u16()
    };
    let status_url = format!("{url}/v1/admin/status");
    assert_eq!(admin(http().get(&status_url)).await, 401);
    assert_eq!(
        admin(
            http()
                .get(&status_url)
                .bearer_auth(fixture.host_token(ENDPOINT))
        )
        .await,
        403
    );
    assert_eq!(
        admin(
            http()
                .get(&status_url)
                .bearer_auth(fixture.client_token(ENDPOINT))
        )
        .await,
        403
    );
    assert_eq!(
        admin(
            http()
                .get(&status_url)
                .header(relay_proto::headers::ADMIN_SECRET, "wrong")
        )
        .await,
        401
    );
    assert_eq!(
        admin(
            http()
                .get(&status_url)
                .header(relay_proto::headers::ADMIN_SECRET, ADMIN_SECRET)
        )
        .await,
        200
    );
    assert_eq!(
        admin(http().get(&status_url).bearer_auth(fixture.admin_token())).await,
        200
    );

    // Internal endpoints: the shared secret only; an admin token is not it.
    let internal = format!("{url}/v1/internal/tokens/check");
    let body = relay_proto::TokenCheckRequest {
        jti: "tok-1".into(),
    };
    assert_eq!(admin(http().post(&internal).json(&body)).await, 401);
    assert_eq!(
        admin(
            http()
                .post(&internal)
                .bearer_auth(fixture.admin_token())
                .json(&body)
        )
        .await,
        401
    );
    assert_eq!(
        admin(
            http()
                .post(&internal)
                .header(relay_proto::headers::INTERNAL_SECRET, "wrong")
                .json(&body)
        )
        .await,
        401
    );
    assert_eq!(
        admin(
            http()
                .post(&internal)
                .header(relay_proto::headers::INTERNAL_SECRET, INTERNAL_SECRET)
                .json(&body)
        )
        .await,
        200
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_control_and_splice_sockets_refuse_what_their_credential_does_not_cover() {
    let fixture = Fixture::new();
    let server = start(fixture.combined()).await;
    let control = |token: Option<String>, endpoint: &'static str| {
        let url = format!("{}/v1/control?endpoint={endpoint}", server.ws_url);
        async move { upgrade_refusal(ws_connect(&url, token.as_deref(), &[]).await.unwrap_err()) }
    };
    assert_eq!(control(None, ENDPOINT).await.0, 401);
    assert_eq!(
        control(Some(fixture.client_token(ENDPOINT)), ENDPOINT)
            .await
            .0,
        403
    );
    assert_eq!(control(Some(fixture.admin_token()), ENDPOINT).await.0, 403);
    assert_eq!(
        control(Some(fixture.host_token("ep-other")), ENDPOINT)
            .await
            .0,
        403
    );
    assert_eq!(
        control(Some(expired(&fixture, scope_host_base())), ENDPOINT)
            .await
            .0,
        401
    );
    assert_eq!(
        control(Some(fixture.host_token("bad id")), "bad%20id")
            .await
            .0,
        400
    );
    // A ticket for another Cell never seats a host here.
    let elsewhere = fixture.token(
        TokenScope::HostAssigned {
            endpoint: ENDPOINT.into(),
            cell_id: "cell-other".into(),
            route_epoch: 1,
        },
        "host-subject",
        60,
    );
    assert_eq!(
        control(Some(elsewhere), ENDPOINT).await,
        (403, "wrong_cell".to_owned())
    );

    let (host, _pin) = expose(&fixture, &server.ws_url, ENDPOINT).await;
    let _echo = echo(host);
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;
    let splice = |token: Option<String>| {
        let url = format!("{}/v1/splice?splice_id=sp-1", server.ws_url);
        async move { upgrade_refusal(ws_connect(&url, token.as_deref(), &[]).await.unwrap_err()) }
    };
    assert_eq!(splice(None).await.0, 401);
    // The credentials that got the dialer its lease are not the lease.
    assert_eq!(splice(Some(fixture.client_token(ENDPOINT))).await.0, 403);
    assert_eq!(splice(Some(fixture.host_token(ENDPOINT))).await.0, 403);
    let lease_scope = |lease_id: &str, cell_id: &str, epoch: u64| TokenScope::DialerLease {
        lease_id: lease_id.into(),
        endpoint: ENDPOINT.into(),
        cell_id: cell_id.into(),
        route_epoch: epoch,
    };
    // A lease the Director never recorded, one for another Cell, one at another epoch.
    assert_eq!(
        splice(Some(fixture.token(
            lease_scope("lease-invented", "cell-local", lease.epoch),
            "client-subject",
            30
        )))
        .await,
        (401, "lease_unknown".to_owned())
    );
    assert_eq!(
        splice(Some(fixture.token(
            lease_scope(&lease.lease_id, "cell-other", lease.epoch),
            "client-subject",
            30
        )))
        .await
        .0,
        403
    );
    assert_eq!(
        splice(Some(fixture.token(
            lease_scope(&lease.lease_id, "cell-local", lease.epoch + 1),
            "client-subject",
            30
        )))
        .await
        .0,
        409
    );
    assert_eq!(
        splice(Some(expired(
            &fixture,
            lease_scope(&lease.lease_id, "cell-local", lease.epoch)
        )))
        .await
        .0,
        401
    );
    // None of the refusals left a slot behind, and the real lease still works.
    assert_eq!(metric(&server.http_url, "fast_relay_splices").await, 0.0);
    assert!(dial_raw(&lease, "sp-1").await.is_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_control_ticket_can_never_be_traded_for_another_one() {
    let fixture = Fixture::new();
    let (director, _cells) = cluster(&fixture, &["cell-1"]).await;
    let base = fixture.host_token(ENDPOINT);
    let first: AssignResponse = assign(&director.http_url, &base, ENDPOINT)
        .await
        .json()
        .await
        .unwrap();
    assert_eq!(first.cell_id, "cell-1");

    // The ticket travels to the Cell in a header; whoever sees it there must
    // not be able to keep a host credential alive with it.
    let (status, code) = refusal(assign(&director.http_url, &first.token, ENDPOINT).await).await;
    assert_eq!((status, code.as_str()), (403, "wrong_scope"));
    // It is not a client credential or an admin credential either.
    assert_eq!(resolve_status(&director.http_url, &first.token).await, 403);
    let admin = http()
        .get(format!("{}/v1/admin/status", director.http_url))
        .bearer_auth(&first.token)
        .send()
        .await
        .unwrap();
    assert_eq!(admin.status().as_u16(), 403);
}

async fn resolve_status(http_url: &str, token: &str) -> u16 {
    http()
        .post(format!("{http_url}/v1/resolve"))
        .bearer_auth(token)
        .json(&relay_proto::ResolveRequest {
            endpoint_id: ENDPOINT.to_owned(),
        })
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_revoked_host_credential_places_no_host_and_seats_none_directly() {
    let fixture = Fixture::new();
    let (director, cells) = cluster(&fixture, &["cell-1"]).await;
    let (token, claims) = fixture
        .authority
        .issue(scope_host_base(), "host-subject", 3_600)
        .unwrap();
    assert!(
        assign(&director.http_url, &token, ENDPOINT)
            .await
            .status()
            .is_success()
    );
    let (_seated, _, _) = RawHost::seat(&cells[0].ws_url, ENDPOINT, &token).await;

    let revoked = admin_post(
        &director.http_url,
        "/v1/admin/tokens/revoke",
        &TokenRevokeRequest {
            jti: claims.jti.clone(),
            expires_at_unix_secs: claims.exp,
            reason: "lost laptop".into(),
        },
    )
    .await;
    assert!(revoked.status().is_success(), "{}", revoked.status());

    let (status, code) = refusal(assign(&director.http_url, &token, ENDPOINT).await).await;
    assert_eq!((status, code.as_str()), (401, "token_revoked"));
    // Presented straight to a Cell, the same credential is checked with the Director.
    let direct = ws_connect(
        &format!("{}/v1/control?endpoint={ENDPOINT}", cells[0].ws_url),
        Some(&token),
        &[],
    )
    .await
    .unwrap_err();
    assert_eq!(upgrade_refusal(direct), (401, "token_revoked".to_owned()));
    // Another credential for the same endpoint is untouched.
    assert!(
        assign(&director.http_url, &fixture.host_token(ENDPOINT), ENDPOINT)
            .await
            .status()
            .is_success()
    );
}
