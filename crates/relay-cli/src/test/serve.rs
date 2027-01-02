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

fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let vars: HashMap<String, String> = pairs
        .iter()
        .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
        .collect();
    move |name| vars.get(name).cloned()
}

fn flags(config: Option<&std::path::Path>, values: &[(&'static str, &str)]) -> SettingFlags {
    SettingFlags {
        config: config.map(std::path::Path::to_path_buf),
        values: values
            .iter()
            .map(|(name, value)| (*name, (*value).to_owned()))
            .collect(),
    }
}

fn file(dir: &tempfile::TempDir, text: &str) -> std::path::PathBuf {
    let path = dir.path().join("relay.toml");
    std::fs::write(&path, text).unwrap();
    path
}

#[test]
fn the_command_line_beats_the_environment_which_beats_the_file_which_beats_the_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(
        &dir,
        "cell_id = \"from-file\"\nlease_ttl_secs = 11\nhost_timeout_ms = 1111\ncell_capacity = 11\n",
    );
    let environment = env(&[
        ("FAST_RELAY_LEASE_TTL_SECS", "22"),
        ("FAST_RELAY_HOST_TIMEOUT_MS", "2222"),
        ("FAST_RELAY_CELL_CAPACITY", "22"),
    ]);
    let config = resolve(
        &flags(Some(&path), &[("host_timeout_ms", "3333")]),
        environment,
    )
    .unwrap();
    assert_eq!(config.host_timeout_ms, 3_333);
    assert_eq!(
        (config.lease_ttl_secs, config.cell_capacity.get()),
        (22, 22)
    );
    assert_eq!(config.cell_id, "from-file");
    assert_eq!(
        config.heartbeat_interval_ms,
        ServerConfig::default().heartbeat_interval_ms
    );
    assert_eq!(
        resolve(&flags(None, &[]), env(&[])).unwrap(),
        ServerConfig::default()
    );
}

#[test]
fn the_example_file_is_a_valid_configuration_and_resolves_to_the_defaults() {
    let dir = tempfile::tempdir().unwrap();
    let path = file(&dir, &example_toml());
    assert_eq!(
        resolve(&flags(Some(&path), &[]), env(&[])).unwrap(),
        ServerConfig::default()
    );
}

#[test]
fn a_bad_value_is_reported_with_where_it_was_written() {
    let dir = tempfile::tempdir().unwrap();
    let error = |result: anyhow::Result<ServerConfig>| format!("{:#}", result.unwrap_err());

    let unknown = file(&dir, "lease_ttl = 30\n");
    let message = error(resolve(&flags(Some(&unknown), &[]), env(&[])));
    assert!(
        message.contains("relay.toml") && message.contains("lease_ttl"),
        "{message}"
    );

    let message = error(resolve(
        &flags(None, &[]),
        env(&[("FAST_RELAY_LEASE_TTL_SECS", "soon")]),
    ));
    assert!(message.contains("FAST_RELAY_LEASE_TTL_SECS"), "{message}");
    let message = error(resolve(
        &flags(None, &[("lease_ttl_secs", "soon")]),
        env(&[]),
    ));
    assert!(message.contains("--lease-ttl-secs"), "{message}");
    let message = error(resolve(
        &flags(Some(&dir.path().join("absent.toml")), &[]),
        env(&[]),
    ));
    assert!(message.contains("cannot read config file"), "{message}");

    // A combination that is only wrong once every layer is merged is still refused.
    let cell = file(&dir, "role = \"cell\"\ninternal_secret = \"s3cret\"\n");
    let message = error(resolve(&flags(Some(&cell), &[]), env(&[])));
    assert!(message.contains("director_url is required"), "{message}");
    resolve(
        &flags(Some(&cell), &[("director_url", "http://director.example")]),
        env(&[]),
    )
    .unwrap();
}

#[test]
fn a_database_password_never_reaches_an_error_or_the_summary() {
    let message = format!(
        "{:#}",
        resolve(
            &flags(
                None,
                &[(
                    "database_url",
                    "postgress://relay:hunter2@db.example/fast_relay"
                )]
            ),
            env(&[])
        )
        .unwrap_err()
    );
    assert!(
        message.contains("unsupported database url") && !message.contains("hunter2"),
        "{message}"
    );

    let shared = flags(
        None,
        &[
            (
                "database_url",
                "postgres://relay:hunter2@db.example/fast_relay",
            ),
            ("signing_key_path", "/etc/key.pem"),
            ("internal_secret", "s3cret-value"),
        ],
    );
    let config = resolve(&shared, env(&[])).unwrap();
    let shown = summary(&config).unwrap();
    assert!(
        shown.contains("db.example/fast_relay")
            && !shown.contains("hunter2")
            && !shown.contains("s3cret-value"),
        "{shown}"
    );
    let local = summary(&ServerConfig::default()).unwrap();
    assert!(
        local.contains("role=combined")
            && local.contains("fast-relay.sqlite")
            && local.contains("tls=off"),
        "{local}"
    );
}
