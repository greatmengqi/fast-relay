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
use relay_core::{Role, RunningServer, ServerConfig, start_cell, start_director};
use relay_proto::{AdminStatusResponse, DrainResponse, TokenScope, now_unix_ms};
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, HostHandle, SecureStream};
use serde_json::{Value, json};
use support::{ENDPOINT, fetch_status, loopback_ephemeral, roundtrip, spawn_echo_server, temp_dir};
use tempfile::TempDir;

const CELL_ID: &str = "cell-drain";
const INTERNAL_SECRET: &str = "integration-drain-deadline-secret";

struct DrainCluster {
    director: RunningServer,
    cell: RunningServer,
    host: HostHandle,
    dialer: ClientDialer,
    admin_token: String,
    _director_dir: TempDir,
    _cell_dir: TempDir,
}

async fn wait_status<F>(
    http_url: &str,
    admin_token: &str,
    mut predicate: F,
    label: &str,
) -> AdminStatusResponse
where
    F: FnMut(&AdminStatusResponse) -> bool,
{
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let status = fetch_status(http_url, admin_token).await;
        if predicate(&status) {
            return status;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

impl DrainCluster {
    async fn start(default_deadline_ms: u64) -> Self {
        let director_dir = temp_dir();
        let cell_dir = temp_dir();
        let echo = spawn_echo_server().await;
        let director = start_director(
            ServerConfig::default()
                .with_role(Role::Director)
                .with_listen_addr(loopback_ephemeral())
                .with_data_dir(director_dir.path())
                .with_internal_secret(INTERNAL_SECRET)
                .with_heartbeat_interval_ms(50)
                .with_cell_timeout_ms(2_000)
                .with_drain_default_deadline_ms(default_deadline_ms),
        )
        .await
        .expect("start director");
        let authority = director.authority().expect("authority");
        let admin_token = authority
            .issue_token(TokenScope::Admin, "ops-drain-deadline", None, 120)
            .expect("admin token")
            .0;
        let host_token = authority
            .issue_token(
                TokenScope::HostControl,
                "host-drain-deadline",
                Some(ENDPOINT),
                120,
            )
            .expect("host token")
            .0;
        let client_token = authority
            .issue_token(
                TokenScope::ClientConnect,
                "client-drain-deadline",
                Some(ENDPOINT),
                120,
            )
            .expect("client token")
            .0;

        let cell = start_cell(
            ServerConfig::default()
                .with_role(Role::Cell)
                .with_listen_addr(loopback_ephemeral())
                .with_data_dir(cell_dir.path())
                .with_cell_id(CELL_ID)
                .with_director_url(director.http_url.clone())
                .with_internal_secret(INTERNAL_SECRET)
                .with_heartbeat_interval_ms(50),
        )
        .await
        .expect("start cell");
        wait_status(
            &director.http_url,
            &admin_token,
            |status| {
                status
                    .cells
                    .iter()
                    .any(|cell| cell.cell_id == CELL_ID && cell.healthy && cell.ready)
            },
            "cell registered",
        )
        .await;

        let host = HostAgent::start(
            HostConfig::new(cell.ws_url.clone(), host_token, ENDPOINT, echo.to_string())
                .with_reconnect_delays(Duration::from_millis(25), Duration::from_millis(120)),
        )
        .await
        .expect("start host");
        wait_status(
            &director.http_url,
            &admin_token,
            |status| {
                status
                    .routes
                    .iter()
                    .any(|route| route.endpoint_id == ENDPOINT && route.cell_id == CELL_ID)
                    && status.cells.iter().any(|cell| {
                        cell.cell_id == CELL_ID
                            && cell.ready
                            && cell.endpoints.iter().any(|endpoint| endpoint == ENDPOINT)
                    })
            },
            "endpoint route registered",
        )
        .await;

        let dialer = ClientDialer::new(ClientConfig::new(
            director.http_url.clone(),
            client_token,
            ENDPOINT,
        ))
        .expect("dialer");
        Self {
            director,
            cell,
            host,
            dialer,
            admin_token,
            _director_dir: director_dir,
            _cell_dir: cell_dir,
        }
    }

    async fn status(&self) -> AdminStatusResponse {
        fetch_status(&self.director.http_url, &self.admin_token).await
    }

    async fn drain(&self, body: Value) -> DrainResponse {
        reqwest::Client::new()
            .post(format!(
                "{}/v1/admin/cells/{CELL_ID}/drain",
                self.director.http_url
            ))
            .bearer_auth(&self.admin_token)
            .json(&body)
            .send()
            .await
            .expect("drain request")
            .error_for_status()
            .expect("drain status")
            .json()
            .await
            .expect("drain json")
    }

    async fn undrain(&self) -> DrainResponse {
        reqwest::Client::new()
            .post(format!(
                "{}/v1/admin/cells/{CELL_ID}/undrain",
                self.director.http_url
            ))
            .bearer_auth(&self.admin_token)
            .json(&json!({}))
            .send()
            .await
            .expect("undrain request")
            .error_for_status()
            .expect("undrain status")
            .json()
            .await
            .expect("undrain json")
    }

    async fn wait_routable(&self) {
        wait_status(
            &self.director.http_url,
            &self.admin_token,
            |status| {
                status
                    .routes
                    .iter()
                    .any(|route| route.endpoint_id == ENDPOINT && route.cell_id == CELL_ID)
                    && status.cells.iter().any(|cell| {
                        cell.cell_id == CELL_ID
                            && cell.healthy
                            && cell.ready
                            && !cell.draining
                            && cell.drain_deadline_ms.is_none()
                            && cell.endpoints.iter().any(|endpoint| endpoint == ENDPOINT)
                    })
            },
            "cell routable after undrain",
        )
        .await;
    }

    async fn connect_stream(&self) -> SecureStream {
        let resolved = self.dialer.resolve().await.expect("resolve splice lease");
        self.dialer
            .connect_resolved(&resolved)
            .await
            .expect("connect splice")
    }

    async fn shutdown(self) {
        self.host.shutdown().await;
        self.cell.shutdown().await;
        self.director.shutdown().await;
    }
}

async fn wait_stream_closed(stream: &mut SecureStream, label: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match tokio::time::timeout(Duration::from_millis(100), stream.recv()).await {
            Ok(Ok(None)) | Ok(Err(_)) => return,
            Ok(Ok(Some(_))) => {}
            Err(_) => {
                assert!(Instant::now() < deadline, "timed out waiting for {label}");
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn undrain_cancels_old_deadline_and_reports_active_state() {
    let cluster = DrainCluster::start(30_000).await;

    let mut old_stream = cluster.connect_stream().await;
    assert_eq!(
        roundtrip(&mut old_stream, b"before-deadline-drain").await,
        b"before-deadline-drain"
    );
    // A resolved but unconnected lease is residual/stale and has no active splice.
    let residual = cluster.dialer.resolve().await.expect("residual lease");
    assert_eq!(residual.endpoint_id, ENDPOINT);

    wait_status(
        &cluster.director.http_url,
        &cluster.admin_token,
        |status| {
            let Some(cell) = status.cells.iter().find(|cell| cell.cell_id == CELL_ID) else {
                return false;
            };
            if cell.active_splices != 1
                || cell.active_lease_ids.len() != 1
                || cell.draining
                || !cell.ready
            {
                return false;
            }
            let active_id = &cell.active_lease_ids[0];
            let leases: Vec<_> = status
                .leases
                .iter()
                .filter(|lease| lease.endpoint_id == ENDPOINT)
                .collect();
            leases.len() == 2
                && leases
                    .iter()
                    .any(|lease| &lease.lease_id == active_id && lease.active_splices == Some(1))
                && leases
                    .iter()
                    .any(|lease| &lease.lease_id != active_id && lease.active_splices == Some(0))
        },
        "active splice vs stale lease enrichment",
    )
    .await;

    let before_drain = now_unix_ms();
    let drain = cluster.drain(json!({ "deadline_ms": 1_000 })).await;
    let after_drain = now_unix_ms();
    assert!(drain.draining && drain.notified_cell);
    assert_eq!(drain.active_splices, 1);
    assert_eq!(drain.active_leases, 2);
    assert_eq!(drain.stale_leases, 1);

    let status = cluster.status().await;
    let cell = status
        .cells
        .iter()
        .find(|cell| cell.cell_id == CELL_ID)
        .expect("cell listed");
    assert!(cell.draining);
    let persisted_deadline = cell
        .drain_deadline_ms
        .expect("drain deadline persisted in cell status");
    assert!(
        persisted_deadline >= before_drain.saturating_add(1_000)
            && persisted_deadline <= after_drain.saturating_add(1_000),
        "deadline {persisted_deadline} must be ~now+1000 (before={before_drain}, after={after_drain})"
    );

    tokio::time::sleep(Duration::from_millis(100)).await;
    let undrain = cluster.undrain().await;
    assert!(!undrain.draining && undrain.notified_cell);
    assert_eq!(undrain.active_splices, 1);
    assert_eq!(undrain.active_leases, 2);
    assert_eq!(undrain.stale_leases, 1);

    cluster.wait_routable().await;
    let mut new_stream = cluster.connect_stream().await;
    assert_eq!(
        roundtrip(&mut new_stream, b"new-after-undrain").await,
        b"new-after-undrain"
    );

    // Sleep past the original 1000ms deadline: both old and new splices must survive.
    tokio::time::sleep(Duration::from_millis(1_150)).await;
    assert_eq!(
        roundtrip(&mut old_stream, b"old-splice-survives").await,
        b"old-splice-survives"
    );
    assert_eq!(
        roundtrip(&mut new_stream, b"new-splice-survives").await,
        b"new-splice-survives"
    );
    let status = cluster.status().await;
    let cell = status
        .cells
        .iter()
        .find(|cell| cell.cell_id == CELL_ID)
        .expect("cell listed");
    assert!(!cell.draining);
    assert_eq!(cell.drain_deadline_ms, None);

    cluster.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_drain_only_last_deadline_fires_and_default_deadline_applies() {
    let cluster = DrainCluster::start(350).await;
    let mut stream = cluster.connect_stream().await;
    assert_eq!(
        roundtrip(&mut stream, b"repeated-drain-warmup").await,
        b"repeated-drain-warmup"
    );

    let first = cluster.drain(json!({ "deadline_ms": 300 })).await;
    assert!(first.draining && first.notified_cell);
    tokio::time::sleep(Duration::from_millis(60)).await;
    let first_status = cluster.status().await;
    let first_deadline = first_status
        .cells
        .iter()
        .find(|cell| cell.cell_id == CELL_ID)
        .and_then(|cell| cell.drain_deadline_ms)
        .expect("first deadline persisted");

    let second_started = Instant::now();
    let second = cluster.drain(json!({ "deadline_ms": 1_000 })).await;
    assert!(second.draining && second.notified_cell);
    let second_status = cluster.status().await;
    let second_deadline = second_status
        .cells
        .iter()
        .find(|cell| cell.cell_id == CELL_ID)
        .and_then(|cell| cell.drain_deadline_ms)
        .expect("second deadline persisted");
    assert!(
        second_deadline > first_deadline,
        "second drain must persist the later deadline"
    );

    // Past the first (300ms) deadline but before the second (1000ms) deadline.
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(
        roundtrip(&mut stream, b"first-timer-cancelled").await,
        b"first-timer-cancelled"
    );

    wait_stream_closed(&mut stream, "last drain deadline closes stream").await;
    assert!(
        second_started.elapsed() >= Duration::from_millis(900),
        "stream closed before the last deadline elapsed: {:?}",
        second_started.elapsed()
    );

    cluster.undrain().await;
    cluster.wait_routable().await;
    let mut default_stream = cluster.connect_stream().await;
    assert_eq!(
        roundtrip(&mut default_stream, b"default-deadline-warmup").await,
        b"default-deadline-warmup"
    );

    let before_default = now_unix_ms();
    let default_drain = cluster.drain(json!({})).await;
    let after_default = now_unix_ms();
    assert!(default_drain.draining && default_drain.notified_cell);
    let status = cluster.status().await;
    let default_deadline = status
        .cells
        .iter()
        .find(|cell| cell.cell_id == CELL_ID)
        .and_then(|cell| cell.drain_deadline_ms)
        .expect("default deadline persisted");
    assert!(
        default_deadline >= before_default.saturating_add(350)
            && default_deadline <= after_default.saturating_add(350),
        "default deadline {default_deadline} must use configured 350ms window"
    );

    wait_stream_closed(&mut default_stream, "default drain deadline closes stream").await;
    cluster.shutdown().await;
}
