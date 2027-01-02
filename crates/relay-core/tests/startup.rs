#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! A node either starts with exactly the configuration it was given, or does
//! not start; and it says truthfully whether it is ready.

mod support;

use std::time::{Duration, Instant};

use relay_core::{CoreError, start_server};
use relay_proto::HealthResponse;
use support::*;
use tokio::net::TcpListener;

async fn probe(http_url: &str, path: &str) -> (u16, HealthResponse) {
    let response = http()
        .get(format!("{http_url}{path}"))
        .send()
        .await
        .unwrap();
    (response.status().as_u16(), response.json().await.unwrap())
}

fn config_error(result: Result<relay_core::RunningServer, CoreError>) -> String {
    match result {
        Err(CoreError::Config(message)) => message,
        Err(other) => panic!("expected a configuration error, got {other}"),
        Ok(_) => panic!("the server started with a broken configuration"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cell_started_before_its_director_is_ready_soon_after_the_director_is_up() {
    let fixture = Fixture::new();
    // Reserve the Director's address, then leave it unused for a while.
    let reserved = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let director_addr = reserved.local_addr().unwrap();
    drop(reserved);

    let cell = start(fixture.cell("cell-1", &format!("http://{director_addr}"))).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    let (status, body) = probe(&cell.http_url, "/readyz").await;
    assert_eq!(
        (status, body.status.as_str(), body.role.as_str()),
        (503, "unavailable", "cell")
    );
    // Alive, just not ready: the two probes answer different questions.
    assert_eq!(probe(&cell.http_url, "/healthz").await.0, 200);

    let mut director_config = fixture.director();
    director_config.listen_addr = director_addr;
    let director = start(director_config).await;
    let up_at = Instant::now();
    wait_ready(&cell.http_url).await;
    assert!(
        up_at.elapsed() < Duration::from_secs(5),
        "the cell needed {:?} after the director came up",
        up_at.elapsed()
    );
    wait_cells(&director.http_url, &["cell-1"]).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_empty_signing_key_file_stops_the_start_and_no_key_is_generated_in_its_place() {
    let fixture = Fixture::new();
    for contents in ["", "\n\n"] {
        let key_path = fixture.dir.path().join("empty-key.pem");
        std::fs::write(&key_path, contents).unwrap();
        let mut config = fixture.combined();
        config.data_dir = fixture.dir.path().join("data-empty-key");
        config.signing_key_path = Some(key_path.clone());
        let message = config_error(start_server(config.clone()).await);
        assert!(message.contains("is empty"), "{message}");
        assert!(
            !config.data_dir.join("signing-key.pem").exists(),
            "a key was generated next to the empty one"
        );
        assert_eq!(std::fs::read_to_string(&key_path).unwrap(), contents);
    }
    let mut missing = fixture.combined();
    missing.signing_key_path = Some(fixture.dir.path().join("no-such-key.pem"));
    assert!(config_error(start_server(missing).await).contains("cannot read key file"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_misspelled_database_url_stops_the_start_without_showing_the_password_or_creating_a_file()
{
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.database_url = Some("postgress://relay:hunter2@db.example/fast_relay".into());
    let message = config_error(start_server(config.clone()).await);
    assert!(message.contains("unsupported database url"), "{message}");
    assert!(
        !message.contains("hunter2"),
        "the password is in the error: {message}"
    );
    // Nothing was created under a name taken from the URL, here or in the data directory.
    assert!(!std::path::Path::new("postgress:").exists());
    assert!(
        !config.data_dir.exists()
            || std::fs::read_dir(&config.data_dir)
                .unwrap()
                .next()
                .is_none()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_refuses_to_start_with_settings_it_cannot_honour() {
    let fixture = Fixture::new();

    let mut shared_without_key = fixture.combined();
    shared_without_key.database_url = Some("postgres://relay:pw@127.0.0.1:1/fast_relay".into());
    shared_without_key.signing_key_path = None;
    assert!(config_error(start_server(shared_without_key).await).contains("signing_key_path"));

    let mut cell_with_store = fixture.cell("cell-1", "http://127.0.0.1:1");
    cell_with_store.database_url = Some("state.sqlite".into());
    assert!(config_error(start_server(cell_with_store).await).contains("cell role"));

    let mut no_index = fixture.combined();
    let empty_dir = fixture.dir.path().join("empty-ui");
    std::fs::create_dir_all(&empty_dir).unwrap();
    no_index.ui_dir = Some(empty_dir);
    assert!(config_error(start_server(no_index).await).contains("index.html"));

    let mut half_tls = fixture.combined();
    half_tls.tls_cert_path = Some(fixture.dir.path().join("cert.pem"));
    assert!(config_error(start_server(half_tls).await).contains("tls_cert_path and tls_key_path"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_single_node_without_a_configured_key_generates_one_and_keeps_it_across_restarts() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.signing_key_path = None;
    let first = start(config.clone()).await;
    let keys = |url: String| async move {
        http()
            .get(format!("{url}/v1/jwks.json"))
            .send()
            .await
            .unwrap()
            .json::<relay_proto::JwksView>()
            .await
            .unwrap()
    };
    let before = keys(first.http_url.clone()).await;
    assert_eq!(before.keys.len(), 1);
    first.shutdown().await;

    let second = start(config.clone()).await;
    assert_eq!(
        keys(second.http_url.clone()).await,
        before,
        "a restart minted a new key"
    );
    assert!(config.data_dir.join("signing-key.pem").is_file());
    assert!(config.data_dir.join("fast-relay.sqlite").is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn health_and_readiness_name_the_role_and_a_draining_cell_is_not_ready() {
    let fixture = Fixture::new();
    let combined = start(fixture.combined()).await;
    let (status, body) = probe(&combined.http_url, "/healthz").await;
    assert_eq!(
        (status, body.status.as_str(), body.role.as_str()),
        (200, "ok", "combined")
    );
    assert_eq!(body.version, env!("CARGO_PKG_VERSION"));
    assert_eq!(probe(&combined.http_url, "/readyz").await.0, 200);

    let (director, cells) = cluster(&fixture, &["cell-1"]).await;
    assert_eq!(
        probe(&director.http_url, "/readyz").await.1.role,
        "director"
    );
    assert_eq!(probe(&cells[0].http_url, "/readyz").await.0, 200);
    let drain = relay_proto::DrainRequest { grace_ms: None };
    assert!(
        admin_post(&director.http_url, "/v1/admin/cells/cell-1/drain", &drain)
            .await
            .status()
            .is_success()
    );
    eventually("the draining cell to report not ready", || async {
        (probe(&cells[0].http_url, "/readyz").await.0 == 503).then_some(())
    })
    .await;
    // Draining is not unhealthy: the Cell still serves what it carries.
    assert_eq!(probe(&cells[0].http_url, "/healthz").await.0, 200);
    assert!(
        admin_post(&director.http_url, "/v1/admin/cells/cell-1/undrain", &())
            .await
            .status()
            .is_success()
    );
    eventually("the cell to be ready again", || async {
        (probe(&cells[0].http_url, "/readyz").await.0 == 200).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_director_does_not_hang_at_start_when_its_database_never_answers() {
    let fixture = Fixture::new();
    // A database address that accepts connections and never answers.
    let silent = silent_listener().await;
    let mut config = fixture.director();
    config.database_url = Some(format!("postgres://relay:hunter2@{silent}/fast_relay"));
    config.db_acquire_timeout_ms = 1_000;
    let started = Instant::now();
    let result = tokio::time::timeout(Duration::from_secs(20), start_server(config)).await;
    let Ok(Err(error)) = result else {
        panic!("the start neither failed nor returned")
    };
    assert!(
        started.elapsed() < Duration::from_secs(15),
        "the start hung for {:?}",
        started.elapsed()
    );
    assert!(
        !error.to_string().contains("hunter2"),
        "the password is in the error: {error}"
    );
}
