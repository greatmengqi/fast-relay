#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::path::Path;
use std::str::FromStr;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::extract::{Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use pretty_assertions::assert_eq;
use relay_core::auth::{INTERNAL_SECRET_HEADER, TokenAuthority};
use relay_core::{Role, ServerConfig, start_cell, start_director};
use relay_proto::{
    AdminStatusResponse, AssignResponse, HeartbeatRequest, JwksView, LeaseGrant, PROTOCOL_VERSION,
    ResolveResponse, TokenScope, now_unix_ms,
};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, HostHandle, SdkError};
use relay_store::{CellHeartbeat, PostgresStore, RelayStore, StoreError};
use serde_json::json;
use sqlx::postgres::PgConnectOptions;
use support::{
    ResultExt as _, loopback_ephemeral, post_revoke, roundtrip, spawn_echo_server, temp_dir,
    wait_for,
};
use tokio::net::TcpListener;
use tokio::task::{JoinHandle, JoinSet};

const POSTGRES_ENV: &str = "FAST_RELAY_TEST_POSTGRES_URL";
const REAPER_LOCK_KEY: i64 = 0x66_72_5f_72_65_61_70_31;

async fn exercise_concurrent_open(database_url: &str) {
    let open = async {
        let (first, second, third, fourth) = tokio::join!(
            PostgresStore::open_configured(database_url, 4, Duration::from_secs(10)),
            PostgresStore::open_configured(database_url, 4, Duration::from_secs(10)),
            PostgresStore::open_configured(database_url, 4, Duration::from_secs(10)),
            PostgresStore::open_configured(database_url, 4, Duration::from_secs(10)),
        );
        let stores = [
            first.expect("concurrent postgres open 1"),
            second.expect("concurrent postgres open 2"),
            third.expect("concurrent postgres open 3"),
            fourth.expect("concurrent postgres open 4"),
        ];
        for store in &stores {
            store.ping().await.expect("postgres ping");
        }
    };
    tokio::time::timeout(Duration::from_secs(20), open)
        .await
        .expect("concurrent startup migrations timed out");
}

async fn exercise_reaper_mutex(database_url: &str, run: &str) {
    let store = PostgresStore::open_configured(database_url, 4, Duration::from_secs(10))
        .await
        .expect("open store for reaper check");
    let stale_cell = format!("{run}-stale");
    let heartbeat = CellHeartbeat {
        cell_id: stale_cell.clone(),
        advertise_url: "ws://127.0.0.1:1".to_owned(),
        internal_url: "http://127.0.0.1:1".to_owned(),
        capacity: 4,
        active_splices: 0,
        endpoints: Vec::new(),
        draining: false,
        cell_incarnation: "inc-stale".to_owned(),
        ready: true,
        active_lease_ids: Vec::new(),
        now_unix_ms: 1_000,
    };
    store
        .upsert_cell_heartbeat(&heartbeat)
        .await
        .expect("insert stale cell");

    let mut tx = store.pool().begin().await.expect("begin advisory lock tx");
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(REAPER_LOCK_KEY)
        .execute(&mut *tx)
        .await
        .expect("hold reaper advisory lock");
    let blocked = store
        .reap_unhealthy_cells(2_000, 3_000)
        .await
        .expect("reap while advisory lock is held");
    assert!(
        blocked.is_empty(),
        "reaper must skip while lock held: {blocked:?}"
    );
    tx.commit().await.expect("release reaper advisory lock");

    let reaped = store
        .reap_unhealthy_cells(2_000, 3_000)
        .await
        .expect("reap after advisory lock release");
    assert!(
        reaped.contains(&stale_cell),
        "reaper should remove stale cell {stale_cell}: {reaped:?}"
    );
}

async fn exercise_hotspot_resolve_and_lease(database_url: &str, run: &str) {
    let options = PgConnectOptions::from_str(database_url).expect("parse postgres url");
    let rejected =
        PostgresStore::open_with_options(options.clone(), 3, Duration::from_secs(1)).await;
    assert!(
        matches!(&rejected, Err(StoreError::Config(_))),
        "pool size below 4 must be rejected: {rejected:?}"
    );
    let store = Arc::new(
        PostgresStore::open_with_options(options, 8, Duration::from_secs(5))
            .await
            .expect("open postgres store with explicit pool options"),
    );

    let endpoint = format!("{run}@hotspot");
    let cell_id = format!("{run}-hotspot-cell");
    let now = now_unix_ms();
    let heartbeat = CellHeartbeat {
        cell_id: cell_id.clone(),
        advertise_url: "ws://127.0.0.1:1".to_owned(),
        internal_url: "http://127.0.0.1:1".to_owned(),
        capacity: 64,
        active_splices: 0,
        endpoints: vec![endpoint.clone()],
        draining: false,
        cell_incarnation: "inc-hotspot".to_owned(),
        ready: true,
        active_lease_ids: Vec::new(),
        now_unix_ms: now,
    };
    store
        .upsert_cell_heartbeat_with_healthy_after(&heartbeat, 0)
        .await
        .expect("seed hotspot cell");
    let seed = store
        .resolve_route(&endpoint, now, 0)
        .await
        .expect("seed hotspot resolve")
        .expect("seed hotspot route");
    assert_eq!(seed.cell.cell_id, cell_id);
    let seed_epoch = seed.route.epoch;

    let tasks = 24_usize;
    let iterations = 6_usize;
    let mut join_set = JoinSet::new();
    for task in 0..tasks {
        let store = Arc::clone(&store);
        let endpoint = endpoint.clone();
        let cell_id = cell_id.clone();
        let run = run.to_owned();
        join_set.spawn(async move {
            for iteration in 0..iterations {
                let now = now_unix_ms();
                let resolution = store
                    .resolve_route(&endpoint, now, 0)
                    .await
                    .map_err(|err| format!("task {task} resolve error: {err}"))?
                    .ok_or_else(|| format!("task {task} resolve returned no route"))?;
                if resolution.cell.cell_id != cell_id {
                    return Err(format!(
                        "task {task} resolved unexpected cell {}",
                        resolution.cell.cell_id
                    ));
                }
                if resolution.route.epoch != seed_epoch {
                    return Err(format!(
                        "task {task} resolved unexpected epoch {}",
                        resolution.route.epoch
                    ));
                }
                let lease = LeaseGrant {
                    lease_id: format!("{run}-hotspot-{task:02}-{iteration:02}"),
                    endpoint_id: endpoint.clone(),
                    cell_id: cell_id.clone(),
                    subject: "hotspot".to_owned(),
                    epoch: resolution.route.epoch,
                    issued_at_unix_ms: now,
                    expires_at_unix_ms: now.saturating_add(60_000),
                };
                store
                    .insert_lease(&lease)
                    .await
                    .map_err(|err| format!("task {task} insert_lease error: {err}"))?;
            }
            Ok::<(), String>(())
        });
    }

    let stress = async {
        let mut errors = Vec::new();
        while let Some(result) = join_set.join_next().await {
            match result {
                Ok(Ok(())) => {}
                Ok(Err(err)) => errors.push(err),
                Err(err) => errors.push(format!("hotspot task join error: {err}")),
            }
        }
        errors
    };
    let errors = tokio::time::timeout(Duration::from_secs(30), stress)
        .await
        .expect("hotspot resolve/lease stress timed out (lock timeout?)");
    assert!(
        errors.is_empty(),
        "hotspot resolve/lease errors: {}",
        errors.join("; ")
    );

    let route = store
        .get_route(&endpoint)
        .await
        .expect("read hotspot route")
        .expect("hotspot route exists");
    assert_eq!(route.cell_id, cell_id);
    assert_eq!(route.epoch, seed_epoch);

    let active = store
        .list_active_leases(now_unix_ms())
        .await
        .expect("list active leases after hotspot stress");
    let hotspot_leases: Vec<_> = active
        .iter()
        .filter(|lease| lease.endpoint_id == endpoint)
        .collect();
    assert_eq!(
        hotspot_leases.len(),
        tasks * iterations,
        "every hotspot lease must be persisted"
    );
    for lease in &hotspot_leases {
        assert_eq!(lease.cell_id, cell_id);
        assert_eq!(lease.epoch, seed_epoch);
    }

    let now = now_unix_ms();
    let bad_epoch = LeaseGrant {
        lease_id: format!("{run}-hotspot-bad-epoch"),
        endpoint_id: endpoint.clone(),
        cell_id: cell_id.clone(),
        subject: "stale".to_owned(),
        epoch: seed_epoch.saturating_add(1),
        issued_at_unix_ms: now,
        expires_at_unix_ms: now.saturating_add(60_000),
    };
    assert!(
        matches!(
            store.insert_lease(&bad_epoch).await,
            Err(StoreError::StaleRoute)
        ),
        "lease with ahead epoch must return StaleRoute"
    );

    let drain_now = now_unix_ms();
    let updated = store
        .set_cell_drain_state(
            &cell_id,
            true,
            Some(drain_now.saturating_add(30_000)),
            drain_now,
        )
        .await
        .expect("drain hotspot cell")
        .expect("hotspot cell exists");
    assert!(updated.draining);
    let stale = LeaseGrant {
        lease_id: format!("{run}-hotspot-stale-route"),
        endpoint_id: endpoint.clone(),
        cell_id: cell_id.clone(),
        subject: "stale".to_owned(),
        epoch: seed_epoch,
        issued_at_unix_ms: drain_now,
        expires_at_unix_ms: drain_now.saturating_add(60_000),
    };
    let stale_result = store.insert_lease(&stale).await;
    assert!(
        matches!(&stale_result, Err(StoreError::StaleRoute)),
        "draining cell must make old route insert_lease return StaleRoute: {stale_result:?}"
    );
}

async fn fetch_jwks(http_url: &str) -> JwksView {
    reqwest::Client::new()
        .get(format!("{http_url}/v1/jwks.json"))
        .send()
        .await
        .expect("jwks request")
        .error_for_status()
        .expect("jwks status")
        .json::<JwksView>()
        .await
        .expect("jwks json")
}

async fn assert_shared_jwks(director1_url: &str, director2_url: &str, active_kid: &str) {
    let jwks1 = fetch_jwks(director1_url).await;
    let jwks2 = fetch_jwks(director2_url).await;
    assert_eq!(jwks1, jwks2, "both Directors must publish identical JWKS");
    assert!(!jwks1.keys.is_empty(), "JWKS must include the active key");
    assert_eq!(jwks1.keys[0].kid, active_kid);
}

#[derive(Clone)]
struct LbState {
    backends: Arc<[String; 2]>,
    active: Arc<AtomicUsize>,
    client: reqwest::Client,
}

struct TestLb {
    url: String,
    state: LbState,
    task: JoinHandle<()>,
}

impl TestLb {
    fn active(&self) -> usize {
        self.state.active.load(Ordering::Acquire)
    }

    async fn shutdown(self) {
        self.task.abort();
        drop(self.task.await);
    }
}

async fn start_lb(backends: [String; 2]) -> TestLb {
    let state = LbState {
        backends: Arc::new(backends),
        active: Arc::new(AtomicUsize::new(0)),
        client: reqwest::Client::builder()
            .connect_timeout(Duration::from_millis(500))
            .timeout(Duration::from_secs(2))
            .build()
            .expect("LB http client"),
    };
    let app = Router::new()
        .fallback(proxy_request)
        .with_state(state.clone());
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind LB");
    let addr = listener.local_addr().expect("LB addr");
    let task = tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, app).await {
            eprintln!("test LB server exited: {err}");
        }
    });
    TestLb {
        url: format!("http://{addr}"),
        state,
        task,
    }
}

async fn proxy_request(State(state): State<LbState>, request: Request) -> Response {
    let method = request.method().clone();
    let path = request
        .uri()
        .path_and_query()
        .map_or_else(|| "/".to_owned(), |value| value.as_str().to_owned());
    let headers = request.headers().clone();
    let Ok(body) = to_bytes(request.into_body(), usize::MAX).await else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let start = state.active.load(Ordering::Acquire);
    let mut last_error = String::new();
    for candidate in [start, 1 - start] {
        let url = format!("{}{}", state.backends[candidate], path);
        let mut builder = state
            .client
            .request(method.clone(), &url)
            .body(body.clone());
        for (name, value) in &headers {
            if name == header::HOST
                || name == header::CONTENT_LENGTH
                || name == header::CONNECTION
                || name == header::TRANSFER_ENCODING
            {
                continue;
            }
            builder = builder.header(name, value);
        }
        match builder.send().await {
            Ok(response) => {
                let status = StatusCode::from_u16(response.status().as_u16())
                    .unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
                let response_headers = response.headers().clone();
                match response.bytes().await {
                    Ok(bytes) => {
                        if candidate != start {
                            state.active.store(candidate, Ordering::Release);
                        }
                        let mut output = Response::builder().status(status);
                        for (name, value) in &response_headers {
                            if name == header::CONTENT_LENGTH
                                || name == header::TRANSFER_ENCODING
                                || name == header::CONNECTION
                            {
                                continue;
                            }
                            output = output.header(name, value);
                        }
                        return output
                            .body(Body::from(bytes))
                            .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response());
                    }
                    Err(err) => last_error = err.to_string(),
                }
            }
            Err(err) => last_error = err.to_string(),
        }
        if candidate == start {
            state.active.store(1 - start, Ordering::Release);
        }
    }
    (
        StatusCode::BAD_GATEWAY,
        Json(json!({ "error": "lb_backends_unavailable", "message": last_error })),
    )
        .into_response()
}

async fn exercise_concurrent_burst(
    lb_url: &str,
    endpoint: &str,
    host_token: &str,
    client_token: &str,
    internal_secret: &str,
    scratch_cell: &str,
) {
    let http = reqwest::Client::new();
    let mut tasks = JoinSet::new();
    for _ in 0..4 {
        let http = http.clone();
        let url = format!("{lb_url}/v1/resolve");
        let token = client_token.to_owned();
        let expected = endpoint.to_owned();
        let body = json!({ "endpoint_id": expected });
        tasks.spawn(async move {
            for _ in 0..6 {
                let response = http
                    .post(&url)
                    .bearer_auth(&token)
                    .json(&body)
                    .send()
                    .await
                    .expect("resolve burst request");
                assert_eq!(response.status().as_u16(), 200, "resolve burst status");
                let resolved = response
                    .json::<ResolveResponse>()
                    .await
                    .expect("resolve burst json");
                assert_eq!(resolved.endpoint_id, expected);
            }
        });
    }
    for _ in 0..4 {
        let http = http.clone();
        let url = format!("{lb_url}/v1/assign");
        let token = host_token.to_owned();
        let expected = endpoint.to_owned();
        let body = json!({ "endpoint_id": expected });
        tasks.spawn(async move {
            for _ in 0..6 {
                let response = http
                    .post(&url)
                    .bearer_auth(&token)
                    .json(&body)
                    .send()
                    .await
                    .expect("assign burst request");
                assert_eq!(response.status().as_u16(), 200, "assign burst status");
                let assigned = response
                    .json::<AssignResponse>()
                    .await
                    .expect("assign burst json");
                assert_eq!(assigned.endpoint_id, expected);
                assert!(assigned.route_epoch >= 1);
            }
        });
    }
    for _ in 0..4 {
        let http = http.clone();
        let url = format!("{lb_url}/v1/cells/heartbeat");
        let secret = internal_secret.to_owned();
        let heartbeat = HeartbeatRequest {
            protocol_version: PROTOCOL_VERSION,
            cell_id: scratch_cell.to_owned(),
            advertise_url: "ws://127.0.0.1:1".to_owned(),
            internal_url: "http://127.0.0.1:1".to_owned(),
            capacity: 1,
            active_splices: 1,
            endpoints: Vec::new(),
            draining: false,
            cell_incarnation: "inc-scratch".to_owned(),
            ready: true,
            active_lease_ids: Vec::new(),
        };
        tasks.spawn(async move {
            for _ in 0..6 {
                let response = http
                    .post(&url)
                    .header(INTERNAL_SECRET_HEADER, &secret)
                    .json(&heartbeat)
                    .send()
                    .await
                    .expect("heartbeat burst request");
                assert_eq!(response.status().as_u16(), 200, "heartbeat burst status");
            }
        });
    }
    let drain = async {
        while let Some(result) = tasks.join_next().await {
            result.expect("burst task join");
        }
    };
    tokio::time::timeout(Duration::from_secs(30), drain)
        .await
        .expect("concurrent control-plane burst timed out");
}

async fn fetch_status_opt(http_url: &str, admin_token: &str) -> Option<AdminStatusResponse> {
    let response = reqwest::Client::new()
        .get(format!("{http_url}/v1/admin/status"))
        .bearer_auth(admin_token)
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<AdminStatusResponse>().await.ok()
}

fn cells_ready(status: &AdminStatusResponse, cell_ids: &[String]) -> bool {
    cell_ids.iter().all(|id| {
        status
            .cells
            .iter()
            .any(|cell| &cell.cell_id == id && cell.healthy && cell.ready)
    })
}

async fn wait_lb_failover(lb: &TestLb, admin_token: &str, cell_ids: &[String], after_ms: u64) {
    wait_for(
        || async {
            if lb.active() != 1 {
                let ready = reqwest::Client::new()
                    .get(format!("{}/readyz", lb.url))
                    .send()
                    .await
                    .is_ok_and(|response| response.status().is_success());
                if !ready {
                    return false;
                }
            }
            if lb.active() != 1 {
                return false;
            }
            let Some(status) = fetch_status_opt(&lb.url, admin_token).await else {
                return false;
            };
            cell_ids.iter().all(|id| {
                status.cells.iter().any(|cell| {
                    &cell.cell_id == id
                        && cell.healthy
                        && cell.ready
                        && cell.last_heartbeat_unix_ms >= after_ms
                })
            })
        },
        "LB failed over and cells keep heartbeating through surviving Director",
    )
    .await;
}

async fn exercise_revoke(lb_url: &str, admin_token: &str, dialer: &ClientDialer, endpoint: &str) {
    let resolved = dialer.resolve().await.expect("resolve before revoke");
    let mut stream = dialer
        .connect_resolved(&resolved)
        .await
        .expect("connect before revoke");
    assert_eq!(
        roundtrip(&mut stream, b"before-revoke").await,
        b"before-revoke"
    );
    let revoked = post_revoke(lb_url, admin_token, endpoint).await;
    assert!(revoked.revoked, "revoked={revoked:?}");
    assert!(revoked.revoked_leases >= 1, "revoked={revoked:?}");
    assert!(revoked.notified_cells >= 1, "revoked={revoked:?}");
    assert!(revoked.kicked_splices >= 1, "revoked={revoked:?}");

    let kicked = tokio::time::timeout(Duration::from_secs(2), stream.recv())
        .await
        .expect("in-flight splice should be kicked promptly");
    let Err(SdkError::Closed { code, .. }) = kicked else {
        panic!("expected close 4001 after revoke, got {kicked:?}");
    };
    assert_eq!(code, 4001);
    let stale = dialer
        .connect_resolved(&resolved)
        .await
        .expect_error("revoked lease must be rejected");
    assert_eq!(stale.http_status(), Some(401), "error={stale:?}");
}

fn director_config(
    data_dir: &Path,
    database_url: &str,
    key_path: &Path,
    internal_secret: &str,
) -> ServerConfig {
    ServerConfig::default()
        .with_role(Role::Director)
        .with_listen_addr(loopback_ephemeral())
        .with_data_dir(data_dir)
        .with_database_url(database_url.to_owned())
        .with_signing_key_path(key_path)
        .with_internal_secret(internal_secret.to_owned())
        .with_heartbeat_interval_ms(50)
        .with_cell_timeout_ms(1_000)
}

fn cell_config(
    data_dir: &Path,
    cell_id: &str,
    lb_url: &str,
    internal_secret: &str,
) -> ServerConfig {
    ServerConfig::default()
        .with_role(Role::Cell)
        .with_listen_addr(loopback_ephemeral())
        .with_data_dir(data_dir)
        .with_cell_id(cell_id)
        .with_director_url(lb_url.to_owned())
        .with_internal_secret(internal_secret.to_owned())
        .with_heartbeat_interval_ms(50)
}

async fn verify_host_migration(
    host: &HostHandle,
    dialer: &ClientDialer,
    lb_url: &str,
    admin_token: &str,
    remaining_cell: &str,
    endpoint: &str,
    previous_epoch: u64,
) {
    wait_for(
        || async { host.current_cell_id() == remaining_cell },
        "host migrated to the surviving cell",
    )
    .await;
    wait_for(
        || async {
            let probe = dialer.clone();
            probe.resolve().await.is_ok_and(|resolved| {
                resolved.cell_id == remaining_cell && resolved.epoch > previous_epoch
            })
        },
        "route moved to surviving cell with bumped epoch",
    )
    .await;
    wait_for(
        || async {
            fetch_status_opt(lb_url, admin_token)
                .await
                .is_some_and(|status| {
                    status.cells.iter().any(|cell| {
                        cell.cell_id == remaining_cell
                            && cell.endpoints.iter().any(|item| item == endpoint)
                    })
                })
        },
        "surviving cell reports endpoint after host migration",
    )
    .await;
    let resolved = dialer.resolve().await.expect("resolve migrated route");
    assert_eq!(resolved.cell_id, remaining_cell);
    assert!(resolved.epoch > previous_epoch);
    let mut stream = dialer
        .connect_resolved(&resolved)
        .await
        .expect("connect migrated route");
    assert_eq!(
        roundtrip(&mut stream, b"after-cell-failover").await,
        b"after-cell-failover"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn postgres_multi_director_active_active_ha() {
    let Ok(database_url) = std::env::var(POSTGRES_ENV) else {
        eprintln!("skipping PostgreSQL HA test: {POSTGRES_ENV} is not set");
        return;
    };
    let database_url = database_url.trim().to_owned();
    if database_url.is_empty() {
        eprintln!("skipping PostgreSQL HA test: {POSTGRES_ENV} is empty");
        return;
    }

    let run = relay_proto::ids::random_id("ha");
    let endpoint = format!("{run}@test");
    let cell_a_id = format!("{run}-cell-a");
    let cell_b_id = format!("{run}-cell-b");
    let cell_ids = vec![cell_a_id.clone(), cell_b_id.clone()];
    let scratch_cell = format!("{run}-scratch");
    let internal_secret = format!("integration-postgres-ha-{run}");

    let key_dir = temp_dir();
    let authority = TokenAuthority::load_or_generate(key_dir.path()).expect("shared authority");
    let key_path = key_dir.path().join("signing-key.pem");
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops-pg-ha", None, 300)
        .expect("admin token")
        .0;
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-pg-ha", Some(&endpoint), 300)
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-pg-ha",
            Some(&endpoint),
            300,
        )
        .expect("client token")
        .0;

    exercise_concurrent_open(&database_url).await;
    exercise_reaper_mutex(&database_url, &run).await;
    exercise_hotspot_resolve_and_lease(&database_url, &run).await;

    let director1_dir = temp_dir();
    let director2_dir = temp_dir();
    let director1_config = director_config(
        director1_dir.path(),
        &database_url,
        &key_path,
        &internal_secret,
    );
    let director2_config = director_config(
        director2_dir.path(),
        &database_url,
        &key_path,
        &internal_secret,
    );
    let (director1, director2) = tokio::join!(
        start_director(director1_config),
        start_director(director2_config)
    );
    let director1 = director1.expect("start director 1");
    let director2 = director2.expect("start director 2");
    assert_shared_jwks(&director1.http_url, &director2.http_url, authority.kid()).await;

    let lb = start_lb([director1.http_url.clone(), director2.http_url.clone()]).await;
    let cell1_dir = temp_dir();
    let cell2_dir = temp_dir();
    let cell1_config = cell_config(cell1_dir.path(), &cell_a_id, &lb.url, &internal_secret);
    let cell2_config = cell_config(cell2_dir.path(), &cell_b_id, &lb.url, &internal_secret);
    let (cell1, cell2) = tokio::join!(start_cell(cell1_config), start_cell(cell2_config));
    let mut cell1 = Some(cell1.expect("start cell a"));
    let mut cell2 = Some(cell2.expect("start cell b"));
    wait_for(
        || async {
            fetch_status_opt(&lb.url, &admin_token)
                .await
                .is_some_and(|status| cells_ready(&status, &cell_ids))
        },
        "two ready cells registered through LB",
    )
    .await;

    let echo = spawn_echo_server().await;
    let host = HostAgent::start(
        HostConfig::new_ha(
            lb.url.clone(),
            host_token.clone(),
            endpoint.clone(),
            echo.to_string(),
        )
        .with_reconnect_delays(Duration::from_millis(25), Duration::from_millis(120)),
    )
    .await
    .expect("start HA host");
    wait_for(
        || async {
            let current = host.current_cell_id();
            if !cell_ids.contains(&current) {
                return false;
            }
            fetch_status_opt(&lb.url, &admin_token)
                .await
                .is_some_and(|status| {
                    status
                        .routes
                        .iter()
                        .any(|route| route.endpoint_id == endpoint && route.cell_id == current)
                })
        },
        "host assigned and routed through LB",
    )
    .await;

    let dialer = ClientDialer::new(ClientConfig::new(
        lb.url.clone(),
        client_token.clone(),
        endpoint.clone(),
    ))
    .expect("dialer");
    wait_for(
        || async {
            let probe = dialer.clone();
            probe
                .resolve()
                .await
                .is_ok_and(|resolved| resolved.endpoint_id == endpoint)
        },
        "endpoint resolvable through LB",
    )
    .await;
    let mut live = dialer.connect().await.expect("connect before failover").1;
    assert_eq!(
        roundtrip(&mut live, b"before-failover").await,
        b"before-failover"
    );

    exercise_concurrent_burst(
        &lb.url,
        &endpoint,
        &host_token,
        &client_token,
        &internal_secret,
        &scratch_cell,
    )
    .await;

    director1.shutdown().await;
    let after_kill_ms = now_unix_ms();
    wait_lb_failover(&lb, &admin_token, &cell_ids, after_kill_ms).await;
    assert_eq!(lb.active(), 1);
    assert_eq!(
        roundtrip(&mut live, b"after-director-failover").await,
        b"after-director-failover"
    );
    let (resolved_after_failover, mut stream_after_failover) = dialer
        .connect()
        .await
        .expect("connect after director failover");
    assert_eq!(
        roundtrip(&mut stream_after_failover, b"after-director-failover").await,
        b"after-director-failover"
    );
    drop(stream_after_failover);
    drop(live);
    let previous_epoch = resolved_after_failover.epoch;

    let active_cell = host.current_cell_id();
    let remaining_cell = if active_cell == cell_a_id {
        if let Some(cell) = cell1.take() {
            cell.shutdown().await;
        }
        cell_b_id.clone()
    } else {
        if let Some(cell) = cell2.take() {
            cell.shutdown().await;
        }
        cell_a_id.clone()
    };
    verify_host_migration(
        &host,
        &dialer,
        &lb.url,
        &admin_token,
        &remaining_cell,
        &endpoint,
        previous_epoch,
    )
    .await;

    exercise_revoke(&lb.url, &admin_token, &dialer, &endpoint).await;

    host.shutdown().await;
    if let Some(cell) = cell1 {
        cell.shutdown().await;
    }
    if let Some(cell) = cell2 {
        cell.shutdown().await;
    }
    lb.shutdown().await;
    director2.shutdown().await;
}
