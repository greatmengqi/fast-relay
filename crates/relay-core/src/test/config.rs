#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::collections::HashMap;

use super::*;

fn apply_env_pairs(config: &mut ServerConfig, pairs: &[(&str, &str)]) -> Result<(), CoreError> {
    let map: HashMap<String, String> = pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    config.apply_env_with(|name| Ok(map.get(name).cloned()))
}

fn config_error(result: Result<(), CoreError>) -> String {
    match result {
        Err(CoreError::Config(message)) => message,
        other => panic!("expected CoreError::Config, got {other:?}"),
    }
}

#[test]
fn default_config_is_valid() {
    ServerConfig::default().validate().expect("defaults valid");
}

#[test]
fn reference_template_parses_and_validates_as_defaults() {
    let config = ServerConfig::from_toml_str(CONFIG_EXAMPLE_TOML).expect("template parses");
    config.validate().expect("template validates");
    assert_eq!(config.role, Role::Combined);
    assert_eq!(
        config.rate_limit_global_per_sec,
        DEFAULT_RATE_LIMIT_GLOBAL_PER_SEC
    );
    assert_eq!(config.rate_limit_ip_burst, DEFAULT_RATE_LIMIT_IP_BURST);
    assert_eq!(config.drain_max_deadline_ms, DEFAULT_DRAIN_MAX_DEADLINE_MS);
    assert_eq!(config.readyz_cache_ttl_ms, DEFAULT_READYZ_CACHE_TTL_MS);
    assert_eq!(config.heartbeat_interval_ms, DEFAULT_HEARTBEAT_INTERVAL_MS);
    assert_eq!(config.cell_timeout_ms, DEFAULT_CELL_TIMEOUT_MS);
    assert_eq!(config.lease_ttl_secs, DEFAULT_LEASE_TTL_SECS);
    assert_eq!(config.cell_capacity, DEFAULT_CELL_CAPACITY);
    assert_eq!(
        config.max_splices_per_endpoint,
        DEFAULT_MAX_SPLICES_PER_ENDPOINT
    );
}

#[test]
fn toml_rejects_unknown_keys_and_invalid_syntax() {
    let unknown =
        ServerConfig::from_toml_str("not_a_real_setting = 1").expect_err("unknown field must fail");
    assert!(
        matches!(unknown, CoreError::Config(ref message) if message.contains("not_a_real_setting")),
        "unexpected error: {unknown:?}"
    );

    let syntax = ServerConfig::from_toml_str("role = ").expect_err("syntax error must fail");
    assert!(matches!(syntax, CoreError::Config(_)));
}

#[test]
fn toml_accepts_documented_aliases() {
    let config = ServerConfig::from_toml_str(
        r#"
role = "combined"
listen = "127.0.0.1:9100"
cell_id = "cell-alias"
rate_limit_global_per_second = 123
rate_limit_per_ip_per_second = 45
rate_limit_per_ip_burst = 67
trusted_proxy = "127.0.0.1, 10.0.0.0/8"
verify_key_path = "verify.pem"
tls_cert = "cert.pem"
tls_key = "key.pem"
"#,
    )
    .expect("aliases parse");
    assert_eq!(config.listen_addr, "127.0.0.1:9100".parse().expect("addr"));
    assert_eq!(config.rate_limit_global_per_sec, 123);
    assert_eq!(config.rate_limit_ip_per_sec, 45);
    assert_eq!(config.rate_limit_ip_burst, 67);
    assert_eq!(config.trusted_proxies, vec!["127.0.0.1", "10.0.0.0/8"]);
    assert_eq!(config.verify_key_paths, vec![PathBuf::from("verify.pem")]);
    assert_eq!(config.tls_cert_path, Some(PathBuf::from("cert.pem")));
    assert_eq!(config.tls_key_path, Some(PathBuf::from("key.pem")));
    config.validate().expect("aliases validate");
}

#[test]
fn toml_accepts_arrays_for_paths_and_trusted_proxies() {
    let config = ServerConfig::from_toml_str(
        r#"
verify_key_paths = ["one.pem", "two.pem"]
trusted_proxies = ["127.0.0.1", "::1", "10.0.0.0/8"]
"#,
    )
    .expect("arrays parse");
    assert_eq!(config.verify_key_paths.len(), 2);
    assert_eq!(config.trusted_proxies.len(), 3);
    config.validate().expect("arrays validate");
}

#[test]
fn env_overlays_toml_and_parses_all_value_kinds() {
    let mut config = ServerConfig::from_toml_str(
        r#"
role = "director"
listen_addr = "127.0.0.1:9000"
internal_secret = "toml-secret"
rate_limit_global_per_sec = 10
trusted_proxies = ["127.0.0.1"]
"#,
    )
    .expect("toml parses");
    apply_env_pairs(
        &mut config,
        &[
            ("FAST_RELAY_ROLE", "combined"),
            ("FAST_RELAY_LISTEN", "127.0.0.1:9200"),
            ("FAST_RELAY_RATE_LIMIT_GLOBAL_PER_SECOND", "777"),
            ("FAST_RELAY_RATE_LIMIT_PER_IP_PER_SECOND", "88"),
            ("FAST_RELAY_RATE_LIMIT_PER_IP_BURST", "99"),
            ("FAST_RELAY_TRUSTED_PROXIES", "10.0.0.0/8,192.168.0.0/16"),
            ("FAST_RELAY_RATE_LIMIT_ENABLED", "false"),
            ("FAST_RELAY_VERIFY_KEY_PATHS", "a.pem,b.pem"),
            ("FAST_RELAY_DATABASE_MAX_CONNECTIONS", "16"),
            ("FAST_RELAY_DATABASE_ACQUIRE_TIMEOUT_MS", "2500"),
            ("FAST_RELAY_READYZ_CACHE_TTL_MS", "750"),
            ("FAST_RELAY_HEARTBEAT_INTERVAL_MS", "250"),
            ("FAST_RELAY_CELL_TIMEOUT_MS", "3000"),
            ("FAST_RELAY_DRAIN_DEFAULT_DEADLINE_MS", "1000"),
            ("FAST_RELAY_DRAIN_MAX_DEADLINE_MS", "5000"),
            ("FAST_RELAY_LEASE_TTL", "45"),
            ("FAST_RELAY_CELL_CAPACITY", "2048"),
            ("FAST_RELAY_MAX_SPLICES_PER_ENDPOINT", "8"),
            ("FAST_RELAY_JWKS_REFRESH_INTERVAL_MS", "1000"),
            ("FAST_RELAY_JWKS_FETCH_RETRY_AFTER_MS", "2000"),
            ("FAST_RELAY_JWKS_MAX_STALE_MS", "60000"),
            ("FAST_RELAY_REQUEST_TIMEOUT_MS", "12000"),
            ("FAST_RELAY_SHUTDOWN_GRACE_MS", "4000"),
        ],
    )
    .expect("env applies");
    assert_eq!(config.role, Role::Combined);
    assert_eq!(config.listen_addr, "127.0.0.1:9200".parse().expect("addr"));
    assert_eq!(config.rate_limit_global_per_sec, 777);
    assert_eq!(config.rate_limit_ip_per_sec, 88);
    assert_eq!(config.rate_limit_ip_burst, 99);
    assert_eq!(config.trusted_proxies, vec!["10.0.0.0/8", "192.168.0.0/16"]);
    assert!(!config.rate_limit_enabled);
    assert_eq!(
        config.verify_key_paths,
        vec![PathBuf::from("a.pem"), PathBuf::from("b.pem")]
    );
    assert_eq!(config.database_max_connections, 16);
    assert_eq!(config.database_acquire_timeout_ms, 2500);
    assert_eq!(config.readyz_cache_ttl_ms, 750);
    assert_eq!(config.heartbeat_interval_ms, 250);
    assert_eq!(config.cell_timeout_ms, 3000);
    assert_eq!(config.drain_default_deadline_ms, 1000);
    assert_eq!(config.drain_max_deadline_ms, 5000);
    assert_eq!(config.lease_ttl_secs, 45);
    assert_eq!(config.cell_capacity, 2048);
    assert_eq!(config.max_splices_per_endpoint, 8);
    assert_eq!(config.jwks_refresh_interval_ms, 1000);
    assert_eq!(config.jwks_fetch_retry_after_ms, 2000);
    assert_eq!(config.jwks_max_stale_ms, 60000);
    assert_eq!(config.request_timeout_ms, 12000);
    assert_eq!(config.shutdown_grace_ms, 4000);
    config.validate().expect("env overrides validate");
}

#[test]
fn env_reports_parse_errors_with_variable_name() {
    let mut config = ServerConfig::default();
    let err = apply_env_pairs(
        &mut config,
        &[("FAST_RELAY_DATABASE_MAX_CONNECTIONS", "many")],
    )
    .expect_err("invalid number must fail");
    match err {
        CoreError::Config(message) => {
            assert!(
                message.contains("FAST_RELAY_DATABASE_MAX_CONNECTIONS"),
                "{message}"
            );
        }
        CoreError::Store(_)
        | CoreError::Auth(_)
        | CoreError::Io(_)
        | CoreError::Http(_)
        | CoreError::Proto(_)
        | CoreError::Internal(_) => panic!("expected config error, got {err:?}"),
    }

    let mut config = ServerConfig::default();
    let err = apply_env_pairs(&mut config, &[("FAST_RELAY_RATE_LIMIT_ENABLED", "maybe")])
        .expect_err("invalid bool must fail");
    match err {
        CoreError::Config(message) => {
            assert!(
                message.contains("FAST_RELAY_RATE_LIMIT_ENABLED"),
                "{message}"
            );
        }
        CoreError::Store(_)
        | CoreError::Auth(_)
        | CoreError::Io(_)
        | CoreError::Http(_)
        | CoreError::Proto(_)
        | CoreError::Internal(_) => panic!("expected config error, got {err:?}"),
    }

    let mut config = ServerConfig::default();
    let err = apply_env_pairs(&mut config, &[("FAST_RELAY_TRUSTED_PROXIES", "127.0.0.1,")])
        .expect_err("empty list entry must fail");
    assert!(config_error(Err(err)).contains("FAST_RELAY_TRUSTED_PROXIES"));
}

#[test]
fn env_signing_key_pem_and_empty_optional_values() {
    let mut config = ServerConfig::default().with_database_url("postgres://db/fast_relay");
    apply_env_pairs(
        &mut config,
        &[
            (
                "FAST_RELAY_SIGNING_KEY_PEM",
                "-----BEGIN PRIVATE KEY-----\nx\n-----END PRIVATE KEY-----",
            ),
            ("FAST_RELAY_ADMIN_SECRET", ""),
            ("FAST_RELAY_DATABASE_URL", "postgres://db/other"),
        ],
    )
    .expect("env applies");
    assert!(config.signing_key_pem.is_some());
    assert_eq!(config.admin_secret, None);
    assert_eq!(config.database_url.as_deref(), Some("postgres://db/other"));
    config.validate().expect("postgres with pem is valid");
}

#[test]
fn validation_rejects_database_out_of_range_and_bad_urls() {
    let err = config_error(
        ServerConfig::default()
            .with_database_pool(3, 100)
            .validate(),
    );
    assert!(err.contains("database_max_connections"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_database_pool(257, 100)
            .validate(),
    );
    assert!(err.contains("database_max_connections"), "{err}");

    let err = config_error(ServerConfig::default().with_database_pool(8, 0).validate());
    assert!(err.contains("database_acquire_timeout_ms"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_database_url("postgresql://")
            .with_signing_key_path("key.pem")
            .validate(),
    );
    assert!(err.contains("PostgreSQL target"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_database_url("mysql://db/fast_relay")
            .validate(),
    );
    assert!(err.contains("database_url"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_database_url("postgres://db/fast_relay")
            .with_role(Role::Director)
            .with_internal_secret("secret")
            .validate(),
    );
    assert!(err.contains("signing key"), "{err}");
}

#[test]
fn validation_rejects_bad_rate_limits_and_proxies() {
    let err = config_error(
        ServerConfig::default()
            .with_rate_limits(0, 10, 10, 10)
            .validate(),
    );
    assert!(err.contains("rate_limit_global_per_sec"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_rate_limits(10, 0, 10, 10)
            .validate(),
    );
    assert!(err.contains("rate_limit_global_burst"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_per_ip_rate_limit(0, 10)
            .validate(),
    );
    assert!(err.contains("rate_limit_ip_per_sec"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_per_ip_rate_limit(10, 0)
            .validate(),
    );
    assert!(err.contains("rate_limit_ip_burst"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_trusted_proxies(vec!["not-an-ip".to_owned()])
            .validate(),
    );
    assert!(err.contains("trusted proxy"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_trusted_proxies(vec!["127.0.0.1/33".to_owned()])
            .validate(),
    );
    assert!(err.contains("trusted proxy"), "{err}");

    let config = ServerConfig::from_toml_str("trusted_proxies = [\"127.0.0.1\", \"\"]")
        .expect("toml parses");
    let err = config_error(config.validate());
    assert!(err.contains("trusted proxy"), "{err}");
}

#[test]
fn validation_rejects_inconsistent_lifecycle_and_drain() {
    let err = config_error(
        ServerConfig::default()
            .with_heartbeat_interval_ms(500)
            .with_cell_timeout_ms(500)
            .validate(),
    );
    assert!(err.contains("heartbeat_interval_ms"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_readyz_cache_ttl_ms(0)
            .validate(),
    );
    assert!(err.contains("readyz_cache_ttl_ms"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_drain_default_deadline_ms(20_000)
            .with_drain_max_deadline_ms(10_000)
            .validate(),
    );
    assert!(err.contains("drain_default_deadline_ms"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_drain_max_deadline_ms(MAX_DRAIN_MAX_DEADLINE_MS + 1)
            .validate(),
    );
    assert!(err.contains("drain_max_deadline_ms"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_max_splices_per_endpoint(2_000)
            .validate(),
    );
    assert!(err.contains("max_splices_per_endpoint"), "{err}");
}

#[test]
fn validation_rejects_jwks_and_key_misconfiguration() {
    let mut config = ServerConfig::default();
    config.jwks_fetch_retry_after_ms = config.jwks_max_stale_ms + 1;
    let err = config_error(config.validate());
    assert!(err.contains("jwks_fetch_retry_after_ms"), "{err}");

    let config = ServerConfig {
        jwks_refresh_interval_ms: 0,
        ..ServerConfig::default()
    };
    let err = config_error(config.validate());
    assert!(err.contains("jwks_refresh_interval_ms"), "{err}");

    let config = ServerConfig {
        signing_key_path: Some(PathBuf::new()),
        ..ServerConfig::default()
    };
    let err = config_error(config.validate());
    assert!(err.contains("signing_key_path"), "{err}");

    let config = ServerConfig {
        rate_limit_global_burst: 0,
        ..ServerConfig::default()
    };
    let err = config_error(config.validate());
    assert!(err.contains("rate_limit_global_burst"), "{err}");
}

#[test]
fn validation_rejects_role_specific_and_tls_mismatches() {
    let config = ServerConfig {
        tls_cert_path: Some(PathBuf::from("cert.pem")),
        ..ServerConfig::default()
    };
    let err = config_error(config.validate());
    assert!(err.contains("tls_key_path"), "{err}");

    let config = ServerConfig {
        role: Role::Director,
        ..ServerConfig::default()
    };
    let err = config_error(config.validate());
    assert!(err.contains("internal_secret"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_cell_id("")
            .with_director_url("http://127.0.0.1:9000")
            .with_internal_secret("secret")
            .validate(),
    );
    assert!(err.contains("cell_id"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_cell_id("cell-1")
            .with_internal_secret("secret")
            .validate(),
    );
    assert!(err.contains("director_url"), "{err}");

    let err = config_error(
        ServerConfig::default()
            .with_role(Role::Cell)
            .with_cell_id("cell-1")
            .with_internal_secret("secret")
            .with_director_url("ftp://director")
            .validate(),
    );
    assert!(err.contains("director_url"), "{err}");

    let config = ServerConfig {
        listen_addr: "127.0.0.1:0".parse().expect("addr"),
        data_dir: PathBuf::new(),
        ..ServerConfig::default()
    };
    let err = config_error(config.validate());
    assert!(err.contains("data_dir"), "{err}");
}

#[test]
fn cell_role_config_is_valid() {
    ServerConfig::default()
        .with_role(Role::Cell)
        .with_cell_id("cell-1")
        .with_director_url("https://director.example.internal:9000")
        .with_internal_secret("secret")
        .validate()
        .expect("cell config valid");
}
