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

fn run_status_with_rust_log(rust_log: Option<&str>) -> Output {
    let mut command = Command::new(support::BIN);
    command
        .arg("status")
        .env_remove("FAST_RELAY_DIRECTOR")
        .env_remove("FAST_RELAY_ADMIN_TOKEN");
    match rust_log {
        Some(value) => {
            command.env("RUST_LOG", value);
        }
        None => {
            command.env_remove("RUST_LOG");
        }
    }
    command.output().expect("spawn fast-relay status")
}

#[test]
fn unset_rust_log_defaults_silently_and_invalid_value_warns() {
    let unset = run_status_with_rust_log(None);
    assert_eq!(unset.status.code(), Some(1));
    let unset_stderr = String::from_utf8_lossy(&unset.stderr);
    assert!(
        unset_stderr.contains("--director or FAST_RELAY_DIRECTOR is required"),
        "expected status validation error after tracing init: {unset_stderr}"
    );
    assert!(
        !unset_stderr.contains("invalid RUST_LOG"),
        "unset RUST_LOG must not warn: {unset_stderr}"
    );

    let valid = run_status_with_rust_log(Some("info"));
    assert_eq!(valid.status.code(), Some(1));
    let valid_stderr = String::from_utf8_lossy(&valid.stderr);
    assert!(
        !valid_stderr.contains("invalid RUST_LOG"),
        "valid RUST_LOG must not warn: {valid_stderr}"
    );

    let invalid = run_status_with_rust_log(Some("="));
    assert_eq!(invalid.status.code(), Some(1));
    let invalid_stderr = String::from_utf8_lossy(&invalid.stderr);
    assert!(
        invalid_stderr.contains("warning: invalid RUST_LOG filter")
            && invalid_stderr.contains("defaulting to info"),
        "invalid RUST_LOG must warn and default to info: {invalid_stderr}"
    );
}
