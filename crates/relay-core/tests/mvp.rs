#![allow(
    clippy::expect_used,
    clippy::unwrap_used,
    clippy::panic,
    clippy::err_expect
)]
//! End-to-end MVP integration tests over real TCP and WebSocket connections.
//!
//! Every test starts real `relay-core` servers on ephemeral loopback ports and
//! drives them through the public SDK. Nothing is mocked: the host exposes a
//! real local TCP echo server and dialers exchange E2EE records through Cells.

use std::future::Future;
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use relay_core::{Role, ServerConfig, start_cell, start_combined, start_director};
use relay_proto::ids::random_id;
use relay_proto::{
    AdminStatusResponse, CapabilityClaims, DrainResponse, ResolveResponse, RevokeRequest,
    RevokeResponse, TOKEN_ISSUER, TokenScope, now_unix_ms,
};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, SdkError};
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;

const ENDPOINT: &str = "echo@test";
const WAIT_TIMEOUT: Duration = Duration::from_secs(8);

fn temp_dir() -> TempDir {
    tempfile::tempdir().expect("tempdir")
}

fn loopback_ephemeral() -> SocketAddr {
    "127.0.0.1:0".parse().expect("loopback addr")
}

async fn spawn_echo_server() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind echo");
    let addr = listener.local_addr().expect("echo addr");
    tokio::spawn(async move {
        loop {
            let Ok((socket, _)) = listener.accept().await else {
                break;
            };
            tokio::spawn(async move {
                let (mut reader, mut writer) = socket.into_split();
                let _ = tokio::io::copy(&mut reader, &mut writer).await;
            });
        }
    });
    addr
}

async fn wait_for<F, Fut>(mut check: F, label: &str)
where
    F: FnMut() -> Fut,
    Fut: Future<Output = bool>,
{
    let deadline = Instant::now() + WAIT_TIMEOUT;
    while Instant::now() < deadline {
        if check().await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {label}");
}

async fn fetch_status(http_url: &str, admin_token: &str) -> AdminStatusResponse {
    reqwest::Client::new()
        .get(format!("{http_url}/v1/admin/status"))
        .bearer_auth(admin_token)
        .send()
        .await
        .expect("status request")
        .error_for_status()
        .expect("status 2xx")
        .json::<AdminStatusResponse>()
        .await
        .expect("status json")
}

async fn post_revoke(http_url: &str, admin_token: &str, endpoint_id: &str) -> RevokeResponse {
    reqwest::Client::new()
        .post(format!("{http_url}/v1/admin/revoke"))
        .bearer_auth(admin_token)
        .json(&RevokeRequest {
            endpoint_id: Some(endpoint_id.to_owned()),
            lease_id: None,
            reason: "integration_test_revoke".to_owned(),
        })
        .send()
        .await
        .expect("revoke request")
        .error_for_status()
        .expect("revoke 2xx")
        .json::<RevokeResponse>()
        .await
        .expect("revoke json")
}

async fn roundtrip(stream: &mut relay_sdk::SecureStream, payload: &[u8]) -> Vec<u8> {
    stream.send(payload).await.expect("send plaintext");
    tokio::time::timeout(Duration::from_secs(5), stream.recv())
        .await
        .expect("echo timeout")
        .expect("echo error")
        .expect("echo closed unexpectedly")
}

fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn combined_e2ee_blind_relay() {
    let dir = temp_dir();
    let echo = spawn_echo_server().await;
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path()),
    )
    .await
    .expect("start combined");

    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-a", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(TokenScope::ClientConnect, "client-a", Some(ENDPOINT), 120)
        .expect("client token")
        .0;

    let host = HostAgent::start(HostConfig::new(
        server.ws_url.clone(),
        host_token,
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host agent");
    assert_eq!(host.endpoint_id(), ENDPOINT);
    assert_eq!(host.cell_id(), "cell-local");

    let dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        client_token,
        ENDPOINT,
    ))
    .expect("dialer");

    let resolved = dialer.resolve().await.expect("resolve");
    assert_eq!(resolved.endpoint_id, ENDPOINT);
    assert_eq!(resolved.cell_id, "cell-local");
    assert!(resolved.epoch >= 1);
    assert!(resolved.expires_at_unix_ms > now_unix_ms());

    let mut stream = dialer
        .connect_resolved(&resolved)
        .await
        .expect("connect splice");
    let marker = b"blind-relay-secret-marker-7f3c1a";
    let echoed = roundtrip(&mut stream, marker).await;
    assert_eq!(echoed, marker);

    // Payloads larger than one record must be chunked, encrypted and reassembled.
    let big: Vec<u8> = (0..100_000)
        .map(|index| b"0123456789abcdef"[index % 16])
        .collect();
    stream.send(&big).await.expect("send big payload");
    let mut reassembled = Vec::with_capacity(big.len());
    while reassembled.len() < big.len() {
        let chunk = tokio::time::timeout(Duration::from_secs(5), stream.recv())
            .await
            .expect("big echo timeout")
            .expect("big echo error")
            .expect("big echo closed unexpectedly");
        reassembled.extend_from_slice(&chunk);
    }
    assert_eq!(reassembled, big);

    // The Cell only ever observed ciphertext frames: the plaintext marker must
    // not appear in any frame captured by the traffic observer.
    let snapshot = server
        .traffic_snapshot()
        .expect("combined server exposes traffic observer");
    assert!(snapshot.total_bytes > u64::try_from(marker.len()).expect("len"));
    assert!(!snapshot.frames.is_empty());
    assert!(
        !snapshot
            .frames
            .iter()
            .any(|frame| contains_bytes(frame, marker)),
        "plaintext marker leaked into blindly relayed frames"
    );
    // Handshake frames are visible to the Cell, but they are JSON metadata only.
    assert!(snapshot.total_bytes >= u64::try_from(big.len()).expect("len"));

    stream.close().await;
    host.shutdown().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn in_flight_revoke_kicks_splice_and_rejects_old_lease() {
    let dir = temp_dir();
    let echo = spawn_echo_server().await;
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path()),
    )
    .await
    .expect("start combined");
    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-a", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(TokenScope::ClientConnect, "client-a", Some(ENDPOINT), 120)
        .expect("client token")
        .0;
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops", None, 120)
        .expect("admin token")
        .0;

    let host = HostAgent::start(HostConfig::new(
        server.ws_url.clone(),
        host_token,
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host agent");
    let dialer = ClientDialer::new(ClientConfig::new(
        server.http_url.clone(),
        client_token,
        ENDPOINT,
    ))
    .expect("dialer");
    let resolved = dialer.resolve().await.expect("resolve");
    let mut stream = dialer
        .connect_resolved(&resolved)
        .await
        .expect("connect splice");
    assert_eq!(
        roundtrip(&mut stream, b"before-revoke").await,
        b"before-revoke"
    );

    let started = Instant::now();
    let revoked = post_revoke(&server.http_url, &admin_token, ENDPOINT).await;
    assert!(revoked.revoked);
    assert!(revoked.revoked_leases >= 1, "revoked={revoked:?}");
    assert!(revoked.notified_cells >= 1, "revoked={revoked:?}");
    assert!(revoked.kicked_splices >= 1, "revoked={revoked:?}");

    let kicked = tokio::time::timeout(Duration::from_secs(2), stream.recv())
        .await
        .expect("in-flight splice should be kicked promptly");
    let elapsed = started.elapsed();
    match kicked {
        Err(SdkError::Closed { code, .. }) => assert_eq!(code, 4001),
        other => panic!("expected close code 4001 after revoke, got {other:?}"),
    }
    assert!(
        elapsed < Duration::from_secs(2),
        "revocation took too long: {elapsed:?}"
    );

    // Reusing the revoked lease ticket must be rejected by the Cell.
    let error = dialer
        .connect_resolved(&resolved)
        .await
        .err()
        .expect("revoked lease must be rejected");
    assert_eq!(error.http_status(), Some(401), "error={error:?}");

    // The endpoint itself stays available for new leases.
    let fresh = dialer.resolve().await.expect("fresh resolve");
    let mut stream2 = dialer
        .connect_resolved(&fresh)
        .await
        .expect("connect with fresh lease");
    assert_eq!(
        roundtrip(&mut stream2, b"after-revoke").await,
        b"after-revoke"
    );
    stream2.close().await;

    host.shutdown().await;
    server.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn separated_director_cells_drain_reroute() {
    let dir_director = temp_dir();
    let dir_cell1 = temp_dir();
    let dir_cell2 = temp_dir();
    let echo = spawn_echo_server().await;
    let internal_secret = "integration-test-shared-internal-secret";

    let director = start_director(
        ServerConfig::default()
            .with_role(Role::Director)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir_director.path())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(100)
            .with_cell_timeout_ms(2_000),
    )
    .await
    .expect("start director");
    let authority = director.authority().expect("director authority");
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops", None, 120)
        .expect("admin token")
        .0;
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-1", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(TokenScope::ClientConnect, "client-1", Some(ENDPOINT), 120)
        .expect("client token")
        .0;

    let cell1 = start_cell(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir_cell1.path())
            .with_cell_id("cell-1")
            .with_director_url(director.http_url.clone())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(100),
    )
    .await
    .expect("start cell-1");
    let cell2 = start_cell(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir_cell2.path())
            .with_cell_id("cell-2")
            .with_director_url(director.http_url.clone())
            .with_internal_secret(internal_secret)
            .with_heartbeat_interval_ms(100),
    )
    .await
    .expect("start cell-2");

    // Both cells must register through HTTP heartbeats.
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status.cells.len() == 2
        },
        "two cells registered with director",
    )
    .await;
    let status = fetch_status(&director.http_url, &admin_token).await;
    let registered_cell1 = status
        .cells
        .iter()
        .find(|cell| cell.cell_id == "cell-1")
        .expect("cell-1 in status");
    let registered_cell2 = status
        .cells
        .iter()
        .find(|cell| cell.cell_id == "cell-2")
        .expect("cell-2 in status");
    assert!(registered_cell1.healthy);
    assert!(registered_cell2.healthy);
    assert_eq!(registered_cell1.advertise_url, cell1.ws_url);
    assert_eq!(registered_cell2.advertise_url, cell2.ws_url);

    // Register the same endpoint on both cells; cell-1 wins the first route.
    let host1 = HostAgent::start(HostConfig::new(
        cell1.ws_url.clone(),
        host_token.clone(),
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host on cell-1");
    assert_eq!(host1.cell_id(), "cell-1");
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status
                .routes
                .iter()
                .any(|route| route.endpoint_id == ENDPOINT && route.cell_id == "cell-1")
        },
        "route assigned to cell-1",
    )
    .await;

    let host2 = HostAgent::start(HostConfig::new(
        cell2.ws_url.clone(),
        host_token.clone(),
        ENDPOINT,
        echo.to_string(),
    ))
    .await
    .expect("start host on cell-2");
    assert_eq!(host2.cell_id(), "cell-2");
    wait_for(
        || async {
            let status = fetch_status(&director.http_url, &admin_token).await;
            status.cells.iter().any(|cell| {
                cell.cell_id == "cell-2" && cell.endpoints.iter().any(|e| e == ENDPOINT)
            })
        },
        "cell-2 heartbeat reports endpoint",
    )
    .await;
    // Existing healthy route stays sticky on cell-1.
    let status = fetch_status(&director.http_url, &admin_token).await;
    let route = status
        .routes
        .iter()
        .find(|route| route.endpoint_id == ENDPOINT)
        .expect("route present");
    assert_eq!(route.cell_id, "cell-1");

    let dialer = ClientDialer::new(ClientConfig::new(
        director.http_url.clone(),
        client_token,
        ENDPOINT,
    ))
    .expect("dialer");
    let resolved1 = dialer.resolve().await.expect("resolve with two cells");
    assert_eq!(resolved1.cell_id, "cell-1");
    assert_eq!(resolved1.cell_url, cell1.ws_url);
    let mut stream1 = dialer
        .connect_resolved(&resolved1)
        .await
        .expect("connect via cell-1");
    assert_eq!(roundtrip(&mut stream1, b"via-cell-1").await, b"via-cell-1");

    // Drain cell-1 with an immediate deadline: in-flight splices are kicked and
    // new resolves must be routed to cell-2.
    let drain: DrainResponse = reqwest::Client::new()
        .post(format!("{}/v1/admin/cells/cell-1/drain", director.http_url))
        .bearer_auth(&admin_token)
        .json(&json!({ "deadline_ms": 0 }))
        .send()
        .await
        .expect("drain request")
        .error_for_status()
        .expect("drain 2xx")
        .json()
        .await
        .expect("drain json");
    assert_eq!(drain.cell_id, "cell-1");
    assert!(drain.draining);
    assert!(drain.notified_cell);

    let kicked = tokio::time::timeout(Duration::from_secs(2), stream1.recv())
        .await
        .expect("drain deadline should kick in-flight splice");
    match kicked {
        Err(SdkError::Closed { code, .. }) => assert_eq!(code, 4002),
        other => panic!("expected close code 4002 after drain deadline, got {other:?}"),
    }

    let resolved2 = dialer.resolve().await.expect("resolve after drain");
    assert_eq!(resolved2.cell_id, "cell-2");
    assert_eq!(resolved2.cell_url, cell2.ws_url);
    let mut stream2 = dialer
        .connect_resolved(&resolved2)
        .await
        .expect("connect via cell-2");
    assert_eq!(
        roundtrip(&mut stream2, b"via-cell-2-after-drain").await,
        b"via-cell-2-after-drain"
    );
    stream2.close().await;

    // The draining cell rejects new splices even when presented with an old lease.
    let stale = dialer
        .connect_resolved(&resolved1)
        .await
        .err()
        .expect("draining cell must reject new splices");
    assert_eq!(stale.http_status(), Some(503), "error={stale:?}");

    let status = fetch_status(&director.http_url, &admin_token).await;
    let drained_cell = status
        .cells
        .iter()
        .find(|cell| cell.cell_id == "cell-1")
        .expect("cell-1 still listed");
    assert!(drained_cell.draining);

    host1.shutdown().await;
    host2.shutdown().await;
    cell1.shutdown().await;
    cell2.shutdown().await;
    director.shutdown().await;
}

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
    .err()
    .expect("client token must not register as host");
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
        .err()
        .expect("expired lease must be rejected");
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
        .err()
        .expect("second concurrent splice must be rejected by quota");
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
