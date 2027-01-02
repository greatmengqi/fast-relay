#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::process::{Command, Output};

use pretty_assertions::assert_eq;

fn run_config(args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut command = Command::new(support::BIN);
    command.env_clear().args(args);
    for (name, value) in envs {
        command.env(name, value);
    }
    command.output().expect("spawn fast-relay")
}

fn write_config(dir: &tempfile::TempDir, name: &str, body: &str) -> std::path::PathBuf {
    let path = dir.path().join(name);
    std::fs::write(&path, body).expect("write config");
    path
}

#[test]
fn config_example_prints_the_reference_template() {
    let output = run_config(&["config", "example"], &[]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        String::from_utf8(output.stdout).expect("utf8 template"),
        relay_core::config::CONFIG_EXAMPLE_TOML
    );
    assert!(relay_core::config::CONFIG_EXAMPLE_TOML.contains("database_max_connections"));
    assert!(relay_core::config::CONFIG_EXAMPLE_TOML.contains("trusted_proxies"));
    assert!(relay_core::config::CONFIG_EXAMPLE_TOML.contains("drain_max_deadline_ms"));
}

#[test]
fn config_validate_accepts_shipped_template_and_valid_file() {
    let template = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .join("config.example.toml");
    let template = template.to_str().expect("template path utf8");
    let output = run_config(&["config", "validate", "--config", template], &[]);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(String::from_utf8_lossy(&output.stdout).contains("configuration valid"));

    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(
        &dir,
        "valid.toml",
        r#"
role = "combined"
listen_addr = "127.0.0.1:0"
heartbeat_interval_ms = 250
cell_timeout_ms = 2000
readyz_cache_ttl_ms = 250
drain_default_deadline_ms = 1000
drain_max_deadline_ms = 5000
"#,
    );
    let output = run_config(
        &[
            "config",
            "validate",
            "--config",
            path.to_str().expect("utf8"),
        ],
        &[],
    );
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn config_validate_rejects_invalid_values_with_config_error() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = write_config(
        &dir,
        "invalid.toml",
        "role = \"combined\"\ndatabase_max_connections = 3\n",
    );
    let output = run_config(
        &[
            "config",
            "validate",
            "--config",
            path.to_str().expect("utf8"),
        ],
        &[],
    );
    assert_eq!(output.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("database_max_connections"),
        "stderr: {stderr}"
    );
    assert!(stderr.contains("between 4 and 256"), "stderr: {stderr}");
}

#[test]
fn config_validate_applies_env_over_toml() {
    let dir = tempfile::tempdir().expect("tempdir");
    let invalid_in_file = write_config(
        &dir,
        "invalid.toml",
        "role = \"combined\"\ndatabase_max_connections = 3\n",
    );
    let valid_in_file = write_config(
        &dir,
        "valid.toml",
        "role = \"combined\"\ndatabase_max_connections = 8\n",
    );

    let rescued = run_config(
        &[
            "config",
            "validate",
            "--config",
            invalid_in_file.to_str().expect("utf8"),
        ],
        &[("FAST_RELAY_DATABASE_MAX_CONNECTIONS", "16")],
    );
    assert!(
        rescued.status.success(),
        "env must override invalid TOML value: {}",
        String::from_utf8_lossy(&rescued.stderr)
    );

    let broken = run_config(
        &[
            "config",
            "validate",
            "--config",
            valid_in_file.to_str().expect("utf8"),
        ],
        &[("FAST_RELAY_DATABASE_MAX_CONNECTIONS", "300")],
    );
    assert_eq!(broken.status.code(), Some(1));
    let stderr = String::from_utf8_lossy(&broken.stderr);
    assert!(
        stderr.contains("database_max_connections"),
        "stderr: {stderr}"
    );
}

#[tokio::test]
async fn serve_listen_addr_precedence_is_cli_over_env_over_toml() {
    use std::process::Stdio;
    use std::time::Duration;

    let dir = tempfile::tempdir().expect("tempdir");
    let toml_port = support::free_port();
    let mut env_port = support::free_port();
    while env_port == toml_port {
        env_port = support::free_port();
    }
    let mut cli_port = support::free_port();
    while cli_port == toml_port || cli_port == env_port {
        cli_port = support::free_port();
    }
    let config_path = write_config(
        &dir,
        "serve.toml",
        &format!(
            "role = \"combined\"\nlisten_addr = \"127.0.0.1:{toml_port}\"\nheartbeat_interval_ms = 50\ncell_timeout_ms = 1000\n"
        ),
    );

    let child = Command::new(support::BIN)
        .env_clear()
        .args([
            "serve",
            "--config",
            config_path.to_str().expect("utf8"),
            "--listen-addr",
            &format!("127.0.0.1:{cli_port}"),
            "--data-dir",
            dir.path().join("data").to_str().expect("utf8"),
        ])
        .env("FAST_RELAY_LISTEN_ADDR", format!("127.0.0.1:{env_port}"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn fast-relay serve");
    let _guard = support::ChildGuard::new(child);

    support::wait_for_http(
        &format!("http://127.0.0.1:{cli_port}/healthz"),
        "serve /healthz on CLI port",
    )
    .await;

    for (label, port) in [("env", env_port), ("toml", toml_port)] {
        let rejected = tokio::time::timeout(
            Duration::from_millis(200),
            tokio::net::TcpStream::connect(("127.0.0.1", port)),
        )
        .await;
        assert!(
            !matches!(rejected, Ok(Ok(_))),
            "{label} listen port {port} must not be bound when CLI flag wins"
        );
    }
}
