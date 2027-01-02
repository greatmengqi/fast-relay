#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use std::net::SocketAddr;

fn fake_postgres_url() -> String {
    "postgres://fast_relay:fast_relay@127.0.0.1:1/fast_relay".to_owned()
}

#[tokio::test]
async fn postgres_startup_without_explicit_signing_key_is_config_error_before_store() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("pg-data");
    let combined = ServerConfig::default()
        .with_listen_addr(SocketAddr::from(([127, 0, 0, 1], 0)))
        .with_data_dir(&data_dir)
        .with_database_url(fake_postgres_url())
        .with_database_pool(4, 100);
    let Err(err) = start_combined(combined).await else {
        panic!("combined PostgreSQL startup without signing key must fail");
    };
    match &err {
        CoreError::Config(message) => {
            assert!(message.contains("signing key"), "message={message}");
        }
        CoreError::Store(_)
        | CoreError::Auth(_)
        | CoreError::Io(_)
        | CoreError::Http(_)
        | CoreError::Proto(_)
        | CoreError::Internal(_) => panic!("expected CoreError::Config, got {err:?}"),
    }
    assert!(
        !data_dir.exists(),
        "postgres startup must fail before creating the local data_dir"
    );

    let director_data_dir = dir.path().join("pg-director-data");
    let director = ServerConfig::default()
        .with_role(Role::Director)
        .with_listen_addr(SocketAddr::from(([127, 0, 0, 1], 0)))
        .with_data_dir(&director_data_dir)
        .with_database_url(fake_postgres_url())
        .with_database_pool(4, 100)
        .with_internal_secret("test-internal-secret");
    let Err(err) = start_director(director).await else {
        panic!("director PostgreSQL startup without signing key must fail");
    };
    match &err {
        CoreError::Config(message) => {
            assert!(message.contains("signing key"), "message={message}");
        }
        CoreError::Store(_)
        | CoreError::Auth(_)
        | CoreError::Io(_)
        | CoreError::Http(_)
        | CoreError::Proto(_)
        | CoreError::Internal(_) => panic!("expected CoreError::Config, got {err:?}"),
    }
    assert!(!director_data_dir.exists());
}

#[tokio::test]
async fn postgres_only_open_store_does_not_create_local_data_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("pg-only-data");
    let config = ServerConfig::default()
        .with_data_dir(&data_dir)
        .with_database_url(fake_postgres_url())
        .with_database_pool(4, 100);
    let result = open_store(&config).await;
    assert!(result.is_err(), "unreachable PostgreSQL must fail to open");
    assert!(
        !data_dir.exists(),
        "PostgreSQL-only open_store must not create data_dir for SQLite files"
    );
}

#[tokio::test]
async fn sqlite_combined_startup_still_auto_generates_signing_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(SocketAddr::from(([127, 0, 0, 1], 0)))
            .with_data_dir(dir.path()),
    )
    .await
    .expect("sqlite combined startup");
    assert!(
        dir.path().join("signing-key.pem").exists(),
        "combined SQLite startup must auto-generate the signing key"
    );
    server.shutdown().await;
}

#[tokio::test]
async fn invalid_runtime_config_fails_before_creating_data_dir() {
    let dir = tempfile::tempdir().expect("tempdir");
    let data_dir = dir.path().join("invalid-config-data");
    let config = ServerConfig::default()
        .with_listen_addr(SocketAddr::from(([127, 0, 0, 1], 0)))
        .with_data_dir(&data_dir)
        .with_rate_limits(0, 1, 1, 1);
    let Err(err) = start_combined(config).await else {
        panic!("zero rate limit must fail validation");
    };
    match &err {
        CoreError::Config(message) => {
            assert!(
                message.contains("rate_limit_global_per_sec"),
                "message={message}"
            );
        }
        CoreError::Store(_)
        | CoreError::Auth(_)
        | CoreError::Io(_)
        | CoreError::Http(_)
        | CoreError::Proto(_)
        | CoreError::Internal(_) => panic!("expected CoreError::Config, got {err:?}"),
    }
    assert!(
        !data_dir.exists(),
        "invalid config must fail before creating the data directory"
    );
}
