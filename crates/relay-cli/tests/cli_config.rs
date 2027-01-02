#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! `fast-relay config`: the example file, and validation with the same
//! layering `serve` uses.

mod support;

use support::*;

#[test]
fn config_example_prints_the_file_that_ships_in_the_repository() {
    let printed = run(fast_relay().args(["config", "example"]));
    assert!(printed.status.success());
    let shipped = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../config.example.toml"
    ))
    .unwrap();
    assert_eq!(
        stdout(&printed),
        shipped,
        "regenerate it with `fast-relay config example > config.example.toml`"
    );
    // It covers every area an operator has to size or secure.
    for setting in [
        "role",
        "listen_addr",
        "director_url",
        "cell_capacity",
        "database_url",
        "db_max_connections",
        "db_statement_timeout_ms",
        "tls_cert_path",
        "tls_handshake_timeout_ms",
        "signing_key_path",
        "jwks_max_stale_ms",
        "rate_limit_per_ip_per_second",
        "trusted_proxies",
        "drain_default_grace_ms",
        "revoke_budget_ms",
        "readiness_timeout_ms",
        "readiness_cache_ms",
    ] {
        assert!(
            shipped.lines().any(|line| line
                .trim_start_matches("# ")
                .starts_with(&format!("{setting} = "))),
            "{setting} is not in the example"
        );
    }
}

#[test]
fn config_validate_accepts_the_example_and_reports_what_it_amounts_to() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relay.toml");
    std::fs::write(
        &path,
        stdout(&run(fast_relay().args(["config", "example"]))),
    )
    .unwrap();
    let output = run(fast_relay()
        .args(["config", "validate", "--config"])
        .arg(&path));
    assert!(output.status.success(), "{}", stderr(&output));
    let summary = stdout(&output);
    assert!(
        summary.starts_with("configuration is valid: role=combined listen_addr=127.0.0.1:9000"),
        "{summary}"
    );
}

#[test]
fn config_validate_applies_flags_over_environment_over_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("relay.toml");
    std::fs::write(&path, "role = \"cell\"\ncell_id = \"from-file\"\ninternal_secret = \"file-secret\"\ndirector_url = \"http://file.example\"\nlisten_addr = \"127.0.0.1:1111\"\n").unwrap();
    let summary = succeed(
        fast_relay()
            .env("FAST_RELAY_CONFIG", &path)
            .env("FAST_RELAY_CELL_ID", "from-env")
            .env("FAST_RELAY_LISTEN_ADDR", "127.0.0.1:2222")
            .args(["config", "validate", "--listen-addr", "127.0.0.1:3333"]),
    );
    assert!(summary.contains("role=cell"), "{summary}");
    assert!(
        summary.contains("cell_id=from-env"),
        "the environment did not beat the file: {summary}"
    );
    assert!(
        summary.contains("listen_addr=127.0.0.1:3333"),
        "the command line did not win: {summary}"
    );
}

#[test]
fn config_validate_exits_non_zero_and_names_what_is_wrong_without_showing_secrets() {
    let dir = tempfile::tempdir().unwrap();
    let invalid = |text: &str, extra: &[&str]| {
        let path = dir.path().join("relay.toml");
        std::fs::write(&path, text).unwrap();
        let output = run(fast_relay()
            .args(["config", "validate", "--config"])
            .arg(&path)
            .args(extra));
        assert!(!output.status.success(), "accepted: {text}");
        assert!(stdout(&output).is_empty());
        stderr(&output)
    };
    assert!(invalid("lease_ttl = 30\n", &[]).contains("lease_ttl"));
    assert!(invalid("lease_ttl_secs = 0\n", &[]).contains("lease_ttl_secs must be between"));
    assert!(invalid("role = \"cell\"\n", &[]).contains("director_url is required"));
    assert!(invalid("", &["--heartbeat-interval-ms", "fast"]).contains("--heartbeat-interval-ms"));
    assert!(
        invalid("tls_cert_path = \"/etc/cert.pem\"\n", &[])
            .contains("tls_cert_path and tls_key_path")
    );
    assert!(invalid("cors_origins = [\"*\"]\n", &[]).contains("wildcards are not allowed"));

    let leaked = invalid(
        "database_url = \"postgress://relay:hunter2@db.example/fast_relay\"\n",
        &[],
    );
    assert!(
        leaked.contains("unsupported database url") && !leaked.contains("hunter2"),
        "{leaked}"
    );
    let shared = invalid(
        "database_url = \"postgres://relay:hunter2@db.example/fast_relay\"\n",
        &[],
    );
    assert!(
        shared.contains("signing_key_path") && !shared.contains("hunter2"),
        "{shared}"
    );

    let missing = run(fast_relay()
        .args(["config", "validate", "--config"])
        .arg(dir.path().join("absent.toml")));
    assert!(!missing.status.success() && stderr(&missing).contains("cannot read config file"));
    let bad_env = run(fast_relay()
        .env("FAST_RELAY_CELL_CAPACITY", "0")
        .args(["config", "validate"]));
    assert!(!bad_env.status.success() && stderr(&bad_env).contains("FAST_RELAY_CELL_CAPACITY"));
}

#[test]
fn serve_refuses_to_start_with_an_invalid_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("empty-key.pem");
    std::fs::write(&key, "").unwrap();
    let output = run(fast_relay()
        .args([
            "serve",
            "--listen-addr",
            "127.0.0.1:0",
            "--signing-key-path",
        ])
        .arg(&key)
        .arg("--data-dir")
        .arg(dir.path().join("data")));
    assert!(!output.status.success());
    assert!(stderr(&output).contains("is empty"), "{}", stderr(&output));
    assert!(!dir.path().join("data").join("signing-key.pem").exists());
}

#[test]
fn an_invalid_log_filter_is_an_error_and_a_valid_one_selects_what_is_logged() {
    let bad = run(fast_relay()
        .env("FAST_RELAY_LOG", "relay_core=verbose")
        .args(["config", "example"]));
    assert!(
        !bad.status.success() && stderr(&bad).contains("FAST_RELAY_LOG"),
        "{}",
        stderr(&bad)
    );

    let dir = tempfile::tempdir().unwrap();
    let quiet = run(fast_relay()
        .env("FAST_RELAY_LOG", "error")
        .args(["generate-ts", "--out"])
        .arg(dir.path().join("quiet")));
    assert!(
        quiet.status.success() && stderr(&quiet).is_empty(),
        "{}",
        stderr(&quiet)
    );
    let json = run(fast_relay()
        .args(["--log-format", "json", "generate-ts", "--out"])
        .arg(dir.path().join("json")));
    let line = stderr(&json);
    assert!(
        line.trim_start().starts_with('{') && line.contains("wrote TypeScript bindings"),
        "{line}"
    );
}
