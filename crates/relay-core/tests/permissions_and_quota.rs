#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use relay_core::{ServerConfig, start_combined};
use relay_proto::{
    CapabilityClaims, ResolveResponse, TOKEN_ISSUER, TokenScope, ids::random_id, now_unix_ms,
};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig};
use support::{
    ENDPOINT, ResultExt as _, WAIT_TIMEOUT, loopback_ephemeral, roundtrip, spawn_echo_server,
    temp_dir,
};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn unidirectional_permissions_and_quota() {
    let dir = temp_dir();
    let echo = spawn_echo_server().await;
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_max_splices_per_endpoint(1),
    )
    .await
    .expect("start combined");
    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-1", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(TokenScope::ClientConnect, "client-1", Some(ENDPOINT), 120)
        .expect("client token")
        .0;
    let host = HostAgent::start(HostConfig::new(
        server.ws_url.clone(),
        host_token.clone(),
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host agent");

    // Scope isolation: a host token cannot resolve endpoints.
    let host_dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        host_token.clone(),
        ENDPOINT,
    ))
    .expect("host-scoped dialer");
    let error = host_dialer
        .resolve()
        .await
        .expect_err("host token must not resolve");
    assert_eq!(error.http_status(), Some(403), "error={error:?}");

    // Scope isolation: a client token cannot register a Host Control connection.
    let error = HostAgent::start(HostConfig::new(
        server.ws_url.clone(),
        client_token.clone(),
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect_error("client token must not register as host");
    assert_eq!(error.http_status(), Some(403), "error={error:?}");

    // Endpoint isolation: a client token bound to another endpoint is rejected.
    let other_endpoint_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-other",
            Some("other@endpoint"),
            120,
        )
        .expect("other endpoint token")
        .0;
    let wrong_endpoint_dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        other_endpoint_token,
        ENDPOINT,
    ))
    .expect("wrong endpoint dialer");
    let error = wrong_endpoint_dialer
        .resolve()
        .await
        .expect_err("wrong endpoint token must be rejected");
    assert_eq!(error.http_status(), Some(403), "error={error:?}");

    // Expired client capability token is rejected at resolve.
    let now_secs = now_unix_ms() / 1000;
    let expired_claims = CapabilityClaims {
        iss: TOKEN_ISSUER.to_owned(),
        sub: "expired-client".to_owned(),
        iat: now_secs.saturating_sub(120),
        exp: now_secs.saturating_sub(60),
        jti: random_id("tok"),
        scope: TokenScope::ClientConnect,
        endpoint: Some(ENDPOINT.to_owned()),
        cell_id: None,
        route_epoch: None,
    };
    let expired_token = authority
        .sign_claims(&expired_claims)
        .expect("sign expired");
    let expired_dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        expired_token,
        ENDPOINT,
    ))
    .expect("expired dialer");
    let error = expired_dialer
        .resolve()
        .await
        .expect_err("expired token must be rejected");
    assert_eq!(error.http_status(), Some(401), "error={error:?}");

    // An expired lease token is rejected by the Cell before any splice is built.
    let expired_lease_claims = CapabilityClaims {
        iss: TOKEN_ISSUER.to_owned(),
        sub: "client-1".to_owned(),
        iat: now_secs.saturating_sub(120),
        exp: now_secs.saturating_sub(60),
        jti: "lease_expired_test".to_owned(),
        scope: TokenScope::LeaseSplice,
        endpoint: Some(ENDPOINT.to_owned()),
        cell_id: Some("cell-local".to_owned()),
        route_epoch: None,
    };
    let expired_lease_token = authority
        .sign_claims(&expired_lease_claims)
        .expect("sign expired lease");
    let fake_resolved = ResolveResponse {
        endpoint_id: ENDPOINT.to_owned(),
        cell_id: "cell-local".to_owned(),
        cell_url: server.ws_url.clone(),
        lease_id: "lease_expired_test".to_owned(),
        lease_token: expired_lease_token,
        expires_at_unix_ms: now_secs.saturating_sub(60).saturating_mul(1000),
        epoch: 1,
    };
    let dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        client_token.clone(),
        ENDPOINT,
    ))
    .expect("dialer");
    let error = dialer
        .connect_resolved(&fake_resolved)
        .await
        .expect_error("expired lease must be rejected");
    assert_eq!(error.http_status(), Some(401), "error={error:?}");

    // Quota: one concurrent inbound splice per endpoint.
    let resolved1 = dialer.resolve().await.expect("resolve 1");
    let mut stream1 = dialer
        .connect_resolved(&resolved1)
        .await
        .expect("first splice");
    assert_eq!(
        roundtrip(&mut stream1, b"first-splice").await,
        b"first-splice"
    );

    let resolved2 = dialer.resolve().await.expect("resolve 2");
    let error = dialer
        .connect_resolved(&resolved2)
        .await
        .expect_error("second concurrent splice must be rejected by quota");
    assert_eq!(error.http_status(), Some(429), "error={error:?}");
    assert!(
        error.to_string().contains("quota_exceeded"),
        "expected quota_exceeded in error, got {error}"
    );

    // The established splice is unaffected by the rejected newcomer.
    assert_eq!(
        roundtrip(&mut stream1, b"still-alive").await,
        b"still-alive"
    );

    // Closing the splice releases the slot.
    stream1.close().await;
    let deadline = Instant::now() + WAIT_TIMEOUT;
    let mut stream2 = loop {
        match dialer.connect().await {
            Ok((_resolved, stream)) => break stream,
            Err(error) if error.http_status() == Some(429) && Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(error) => panic!("splice did not recover after close: {error:?}"),
        }
    };
    assert_eq!(
        roundtrip(&mut stream2, b"second-splice-after-close").await,
        b"second-splice-after-close"
    );
    stream2.close().await;

    host.shutdown().await;
    server.shutdown().await;
}
