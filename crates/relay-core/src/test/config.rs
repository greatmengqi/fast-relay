#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::collections::HashMap;

use pretty_assertions::assert_eq;

use super::*;

const SECRET: &str = "internal-secret";

fn env(pairs: &[(&str, &str)]) -> Result<ConfigLayer, CoreError> {
    let vars: HashMap<String, String> = pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    ConfigLayer::from_env(|name| vars.get(name).cloned())
}

fn message(result: Result<impl std::fmt::Debug, CoreError>) -> String {
    let Err(CoreError::Config(message)) = result else {
        panic!("expected a configuration error, got {result:?}");
    };
    message
}

fn director() -> ServerConfig {
    ServerConfig {
        role: Role::Director,
        internal_secret: Some(SECRET.into()),
        ..ServerConfig::default()
    }
}

fn cell() -> ServerConfig {
    ServerConfig {
        role: Role::Cell,
        internal_secret: Some(SECRET.into()),
        director_url: Some("http://director.example".into()),
        ..ServerConfig::default()
    }
}

#[test]
fn the_defaults_are_a_valid_single_node() {
    let config = ServerConfig::default();
    config.validate().unwrap();
    assert_eq!(config.role, Role::Combined);
    assert_eq!(
        config.database_target().unwrap(),
        DatabaseTarget::Sqlite(".fast-relay/fast-relay.sqlite".into())
    );
    assert_eq!(ServerConfig::from_layers([]).unwrap(), config);
}

#[test]
fn command_line_beats_environment_beats_file_beats_defaults() {
    let file = ConfigLayer::from_toml(
        r#"
        cell_id = "from-file"
        lease_ttl_secs = 11
        host_timeout_ms = 1111
        cell_capacity = 11
        "#,
    )
    .unwrap();
    let environment = env(&[
        ("FAST_RELAY_LEASE_TTL_SECS", "22"),
        ("FAST_RELAY_HOST_TIMEOUT_MS", "2222"),
    ])
    .unwrap();
    let command_line = ConfigLayer {
        host_timeout_ms: Some(3_333),
        ..ConfigLayer::default()
    };

    let config = ServerConfig::from_layers([file, environment, command_line]).unwrap();
    assert_eq!(
        config.host_timeout_ms, 3_333,
        "the command line did not win"
    );
    assert_eq!(
        config.lease_ttl_secs, 22,
        "the environment did not beat the file"
    );
    assert_eq!(
        config.cell_id, "from-file",
        "the file did not beat the default"
    );
    assert_eq!(config.cell_capacity.get(), 11);
    assert_eq!(
        config.heartbeat_interval_ms,
        ServerConfig::default().heartbeat_interval_ms
    );
}

#[test]
fn every_setting_can_come_from_the_environment_and_a_bad_value_names_its_variable() {
    let layer = env(&[
        ("FAST_RELAY_ROLE", "Director"),
        ("FAST_RELAY_LISTEN_ADDR", "0.0.0.0:9443"),
        ("FAST_RELAY_DATA_DIR", "/var/lib/fast-relay"),
        ("FAST_RELAY_RATE_LIMIT_ENABLED", "false"),
        ("FAST_RELAY_CELL_CAPACITY", " 64 "),
        ("FAST_RELAY_TRUSTED_PROXIES", "10.0.0.0/8, 192.168.0.0/16,"),
        (
            "FAST_RELAY_DATABASE_URL",
            "postgres://relay:pw@db/fast_relay",
        ),
        ("FAST_RELAY_SIGNING_KEY_PATH", "/etc/fast-relay/key.pem"),
        ("FAST_RELAY_DB_IDLE_SESSION_TIMEOUT_MS", "60000"),
        ("FAST_RELAY_UNRELATED", "ignored"),
        ("OTHER_LEASE_TTL_SECS", "99"),
    ])
    .unwrap();
    assert_eq!(layer.role, Some(Role::Director));
    assert_eq!(layer.listen_addr, Some("0.0.0.0:9443".parse().unwrap()));
    assert_eq!(layer.data_dir, Some("/var/lib/fast-relay".into()));
    assert_eq!(layer.rate_limit_enabled, Some(false));
    assert_eq!(layer.cell_capacity.map(NonZeroU32::get), Some(64));
    assert_eq!(
        layer.trusted_proxies,
        Some(List(vec!["10.0.0.0/8".into(), "192.168.0.0/16".into()]))
    );
    assert_eq!(
        layer.database_url.as_deref(),
        Some("postgres://relay:pw@db/fast_relay")
    );
    assert_eq!(
        layer.signing_key_path,
        Some("/etc/fast-relay/key.pem".into())
    );
    assert_eq!(layer.db_idle_session_timeout_ms, Some(60_000));
    assert_eq!(layer.lease_ttl_secs, None);

    for (name, value) in [
        ("FAST_RELAY_LEASE_TTL_SECS", "soon"),
        ("FAST_RELAY_CELL_CAPACITY", "0"),
        ("FAST_RELAY_ROLE", "edge"),
        ("FAST_RELAY_LISTEN_ADDR", "nowhere"),
    ] {
        let error = message(env(&[(name, value)]));
        assert!(error.starts_with(name), "{error}");
    }
}

#[test]
fn a_file_with_an_unknown_setting_or_a_wrong_type_is_refused() {
    for (text, expected) in [
        ("lease_ttl_sec = 30", "lease_ttl_sec"),
        ("[cell]\ncapacity = 5", "cell"),
        ("lease_ttl_secs = \"thirty\"", "lease_ttl_secs"),
        ("cell_capacity = 0", "cell_capacity"),
        ("role = \"edge\"", "role"),
        ("lease_ttl_secs = ", "invalid config file"),
    ] {
        let error = message(ConfigLayer::from_toml(text));
        assert!(error.contains(expected), "{text:?}: {error}");
    }
    // A list is an array, or the same comma-separated text the environment uses.
    let array =
        ConfigLayer::from_toml(r#"cors_origins = ["https://a.example", "https://b.example"]"#)
            .unwrap();
    let text =
        ConfigLayer::from_toml(r#"cors_origins = "https://a.example, https://b.example""#).unwrap();
    assert_eq!(array.cors_origins, text.cors_origins);
    assert_eq!(array.cors_origins.unwrap().len(), 2);
    assert_eq!(ConfigLayer::from_toml("").unwrap(), ConfigLayer::default());
}

#[test]
fn the_example_file_documents_every_setting_and_resolves_to_the_defaults() {
    let example = example_toml();
    let layer = ConfigLayer::from_toml(&example).unwrap();
    assert_eq!(
        ServerConfig::from_layers([layer]).unwrap(),
        ServerConfig::default()
    );

    // Uncommenting every optional setting still parses, so each example value has the right type.
    let uncommented: String = example
        .lines()
        .map(|line| match line.strip_prefix("# ") {
            Some(setting)
                if setting.contains(" = ") && !setting.starts_with(char::is_uppercase) =>
            {
                format!("{setting}\n")
            }
            Some(_) | None => format!("{line}\n"),
        })
        .collect();
    let all = ConfigLayer::from_toml(&uncommented).unwrap();
    assert_eq!(
        all.database_url.as_deref(),
        Some("postgres://relay:secret@db.example/fast_relay")
    );
    assert_eq!(all.drain_default_grace_ms, Some(300_000));
    assert_eq!(all.ui_dir, Some("/srv/fast-relay/console".into()));

    // Every setting is preceded by a comment that says what it is.
    let lines: Vec<&str> = example.lines().collect();
    for (index, line) in lines.iter().enumerate() {
        let setting = line
            .strip_prefix("# ")
            .filter(|rest| rest.contains(" = "))
            .unwrap_or(line);
        if setting.contains(" = ") && !line.starts_with("# Precedence") {
            assert!(
                index > 0 && lines[index - 1].starts_with('#') && !lines[index - 1].contains(" = "),
                "undocumented setting: {line}"
            );
        }
    }
}

#[test]
fn the_example_file_in_the_repository_is_the_generated_one() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../config.example.toml");
    let committed = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
    assert_eq!(
        committed,
        example_toml(),
        "regenerate it with `fast-relay config example > config.example.toml`"
    );
}

#[test]
fn settings_a_role_cannot_honour_are_rejected_before_anything_starts() {
    director().validate().unwrap();
    cell().validate().unwrap();

    let combined_with_director = ServerConfig {
        director_url: Some("http://director.example".into()),
        ..ServerConfig::default()
    };
    assert!(message(combined_with_director.validate()).contains("combined role"));

    let director_with_traffic = ServerConfig {
        advertise_url: Some("ws://cell.example".into()),
        ..director()
    };
    assert!(message(director_with_traffic.validate()).contains("director role"));
    let director_without_secret = ServerConfig {
        internal_secret: None,
        ..director()
    };
    assert!(message(director_without_secret.validate()).contains("internal_secret is required"));

    let cell_with_store = ServerConfig {
        database_url: Some("postgres://relay:pw@db/fast_relay".into()),
        ..cell()
    };
    assert!(message(cell_with_store.validate()).contains("cell role"));
    let cell_with_key = ServerConfig {
        signing_key_path: Some("/etc/key.pem".into()),
        ..cell()
    };
    assert!(message(cell_with_key.validate()).contains("cell role"));
    let cell_without_director = ServerConfig {
        director_url: None,
        ..cell()
    };
    assert!(message(cell_without_director.validate()).contains("director_url is required"));
    let cell_without_secret = ServerConfig {
        internal_secret: None,
        ..cell()
    };
    assert!(message(cell_without_secret.validate()).contains("internal_secret is required"));
}

#[test]
fn directors_sharing_a_database_must_share_a_key_and_a_secret() {
    let shared = ServerConfig {
        database_url: Some("postgres://relay:pw@db/fast_relay".into()),
        ..ServerConfig::default()
    };
    assert!(message(shared.validate()).contains("signing_key_path"));
    let with_key = ServerConfig {
        signing_key_path: Some("/etc/key.pem".into()),
        ..shared.clone()
    };
    assert!(message(with_key.validate()).contains("internal_secret"));
    let complete = ServerConfig {
        internal_secret: Some(SECRET.into()),
        ..with_key
    };
    complete.validate().unwrap();
    assert!(complete.database_target().unwrap().is_shared());
}

#[test]
fn a_misspelled_database_scheme_is_an_error_that_never_shows_the_password() {
    for url in [
        "postgress://relay:hunter2@db/fast_relay",
        "mysql://relay:hunter2@db/fast_relay",
        "Postgres://relay:hunter2@db/x",
    ] {
        let config = ServerConfig {
            database_url: Some(url.into()),
            ..ServerConfig::default()
        };
        let error = message(config.validate());
        assert!(
            !error.contains("hunter2"),
            "the password is in the error: {error}"
        );
        assert!(
            !format!("{config:?}").contains("hunter2"),
            "the password is in the debug output"
        );
    }
    let sqlite = ServerConfig {
        database_url: Some("sqlite:///var/lib/fast-relay/state.sqlite".into()),
        ..ServerConfig::default()
    };
    assert_eq!(
        sqlite.database_target().unwrap(),
        DatabaseTarget::Sqlite("/var/lib/fast-relay/state.sqlite".into())
    );
    let path = ServerConfig {
        database_url: Some("state/relay.sqlite".into()),
        ..ServerConfig::default()
    };
    assert_eq!(
        path.database_target().unwrap(),
        DatabaseTarget::Sqlite("state/relay.sqlite".into())
    );
}

#[test]
fn secrets_never_appear_in_debug_output_or_in_the_logged_database_url() {
    let config = ServerConfig {
        database_url: Some(
            "postgres://relay:hunter2@db.example:5432/fast_relay?sslmode=require".into(),
        ),
        internal_secret: Some("internal-hunter3".into()),
        admin_secret: Some("admin-hunter4".into()),
        signing_key_path: Some("/etc/key.pem".into()),
        ..ServerConfig::default()
    };
    let shown = format!("{config:?}");
    for secret in ["hunter2", "internal-hunter3", "admin-hunter4"] {
        assert!(!shown.contains(secret), "{secret} is shown: {shown}");
    }
    assert!(shown.contains("/etc/key.pem") && shown.contains("\"***\""));
    let redacted = config.redacted_database_url().unwrap();
    assert!(
        !redacted.contains("hunter2") && redacted.contains("db.example:5432/fast_relay"),
        "{redacted}"
    );
    assert_eq!(ServerConfig::default().redacted_database_url(), None);
}

#[test]
fn every_bound_names_the_setting_that_broke_it() {
    type Edit = fn(&mut ServerConfig);
    let cases: Vec<(&str, Edit)> = vec![
        ("heartbeat_interval_ms", |c| c.heartbeat_interval_ms = 1),
        ("cell_timeout_ms", |c| {
            c.cell_timeout_ms = c.heartbeat_interval_ms
        }),
        ("lease_ttl_secs", |c| c.lease_ttl_secs = 0),
        ("host_ticket_ttl_secs", |c| c.host_ticket_ttl_secs = 0),
        ("host_timeout_ms", |c| c.host_timeout_ms = 1),
        ("control_hello_timeout_ms", |c| {
            c.control_hello_timeout_ms = 1
        }),
        ("control_idle_timeout_ms", |c| c.control_idle_timeout_ms = 1),
        ("request_timeout_ms", |c| c.request_timeout_ms = 1),
        ("internal_request_timeout_ms", |c| {
            c.internal_request_timeout_ms = 1
        }),
        ("tls_handshake_timeout_ms", |c| {
            c.tls_handshake_timeout_ms = 1
        }),
        ("readiness_timeout_ms", |c| c.readiness_timeout_ms = 1),
        ("max_request_body_bytes", |c| c.max_request_body_bytes = 1),
        ("heartbeat_body_bytes", |c| c.heartbeat_body_bytes = 1),
        ("revoke_cell_timeout_ms", |c| c.revoke_cell_timeout_ms = 1),
        ("revoke_budget_ms", |c| {
            c.revoke_budget_ms = c.revoke_cell_timeout_ms - 1
        }),
        ("maintenance_interval_ms", |c| c.maintenance_interval_ms = 1),
        ("dead_cell_retention_ms", |c| {
            c.dead_cell_retention_ms = c.cell_timeout_ms - 1
        }),
        ("revocation_retention_ms", |c| c.revocation_retention_ms = 1),
        ("jwks_max_stale_ms", |c| c.jwks_max_stale_ms = 1),
        ("jwks_initial_backoff_max_ms", |c| {
            c.jwks_initial_backoff_max_ms = c.jwks_initial_backoff_min_ms - 1
        }),
        ("jwks_request_timeout_ms", |c| c.jwks_request_timeout_ms = 1),
        ("jwks_min_refetch_interval_ms", |c| {
            c.jwks_min_refetch_interval_ms = 1
        }),
        ("splice_wedged_timeout_ms", |c| {
            c.splice_wedged_timeout_ms = 1
        }),
        ("splice_min_drain_bytes_per_sec", |c| {
            c.splice_min_drain_bytes_per_sec = 0
        }),
        ("splice_queue_bytes", |c| c.splice_queue_bytes = 1),
        ("process_queued_bytes", |c| {
            c.process_queued_bytes = c.splice_queue_bytes - 1
        }),
        ("drain_default_grace_ms", |c| {
            c.drain_default_grace_ms = Some(u64::MAX)
        }),
        ("lock_timeout", |c| {
            c.db_lock_timeout_ms = c.db_statement_timeout_ms + 1
        }),
        ("acquire_timeout", |c| c.db_acquire_timeout_ms = 1),
        ("max_connections", |c| {
            c.db_max_connections = NonZeroU32::MAX
        }),
        ("cell_capacity", |c| c.cell_capacity = NonZeroU32::MAX),
        ("rate limit bursts", |c| {
            c.rate_limit_per_ip_burst = NonZeroU32::MIN
        }),
        ("rate limit bursts", |c| {
            c.rate_limit_global_burst = NonZeroU32::MIN
        }),
        ("cell_id", |c| c.cell_id = "has space".into()),
        ("url", |c| {
            c.advertise_url = Some("http://not-websocket.example".into())
        }),
        ("url", |c| {
            c.internal_url = Some("ws://not-http.example".into())
        }),
        ("cors", |c| c.cors_origins = List(vec!["*".into()])),
        ("trusted_proxies", |c| {
            c.trusted_proxies = List(vec!["10.0.0.0/40".into()])
        }),
        ("ingress_secrets", |c| {
            c.ingress_secrets = List(vec!["short".into()])
        }),
        ("tls_cert_path and tls_key_path", |c| {
            c.tls_cert_path = Some("/etc/cert.pem".into())
        }),
        ("tls_cert_path and tls_key_path", |c| {
            c.tls_key_path = Some("/etc/key.pem".into())
        }),
        ("secrets must not be blank", |c| {
            c.internal_secret = Some("  ".into())
        }),
        ("secrets must not be blank", |c| {
            c.admin_secret = Some(String::new())
        }),
    ];
    for (expected, edit) in cases {
        let mut config = ServerConfig::default();
        edit(&mut config);
        let error = message(config.validate());
        assert!(
            error.contains(expected),
            "expected {expected:?} in {error:?}"
        );
    }
}

#[test]
fn a_cached_key_set_is_trusted_at_least_until_the_refresh_that_replaces_it() {
    // With a shorter trust window a Cell goes stale, and reports itself not
    // ready, before each refresh lands, although its Director answers them all.
    let default = ServerConfig::default();
    let shortest = default.jwks_refresh_interval_ms + default.jwks_request_timeout_ms;
    let trusted_for = |jwks_max_stale_ms| ServerConfig {
        jwks_max_stale_ms,
        ..ServerConfig::default()
    };
    trusted_for(shortest).validate().unwrap();
    let error = message(trusted_for(shortest - 1).validate());
    assert!(
        error.contains("jwks_max_stale_ms") && error.contains(&shortest.to_string()),
        "{error}"
    );
    // The bound moves with the refresh it has to cover.
    let slow_refresh = ServerConfig {
        jwks_refresh_interval_ms: default.jwks_max_stale_ms,
        ..ServerConfig::default()
    };
    assert!(message(slow_refresh.validate()).contains("jwks_max_stale_ms"));
}

#[test]
fn roles_and_lists_read_the_forms_operators_write() {
    assert_eq!("CELL".parse::<Role>().unwrap(), Role::Cell);
    assert_eq!(
        [Role::Combined, Role::Director, Role::Cell].map(|role| role.to_string()),
        ["combined", "director", "cell"]
    );
    assert!(
        "edge"
            .parse::<Role>()
            .unwrap_err()
            .contains("expected combined, director or cell")
    );
    assert_eq!(
        " a, ,b ,".parse::<List>().unwrap(),
        List(vec!["a".into(), "b".into()])
    );
    assert_eq!("".parse::<List>().unwrap(), List::default());
    assert_eq!(&*List(vec!["x".into()]), ["x".to_owned()]);
}

#[test]
fn a_bad_command_line_value_names_its_flag_and_every_setting_has_one() {
    let flags = |pairs: &[(&str, &str)]| {
        let values: HashMap<String, String> = pairs
            .iter()
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        ConfigLayer::from_flags(|setting| values.get(setting).cloned())
    };
    let layer = flags(&[
        ("lease_ttl_secs", "45"),
        ("tls_cert_path", "/etc/cert.pem"),
        ("cors_origins", "https://a.example,https://b.example"),
    ])
    .unwrap();
    assert_eq!(
        (layer.lease_ttl_secs, layer.tls_cert_path),
        (Some(45), Some("/etc/cert.pem".into()))
    );
    assert_eq!(layer.cors_origins.map(|origins| origins.len()), Some(2));
    assert!(message(flags(&[("lease_ttl_secs", "soon")])).starts_with("--lease-ttl-secs:"));

    let docs = setting_docs();
    let example = example_toml();
    for doc in &docs {
        assert!(
            !doc.summary.is_empty() && !doc.summary.starts_with(' '),
            "{}",
            doc.name
        );
        assert!(
            example.contains(&format!("{} = ", doc.name)),
            "{} is missing from the example file",
            doc.name
        );
    }
    let secrets: Vec<&str> = docs
        .iter()
        .filter(|doc| doc.secret)
        .map(|doc| doc.name)
        .collect();
    assert_eq!(secrets, ["database_url", "internal_secret", "admin_secret"]);
    let mut names: Vec<&str> = docs.iter().map(|doc| doc.name).collect();
    let total = names.len();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), total, "a setting is declared twice");
}
