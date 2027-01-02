#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Operator commands against a running node, and key and token handling.

mod support;

use support::*;

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("not JSON ({error}): {text}"))
}

#[test]
fn an_operator_reads_status_drains_undrains_and_revokes_from_the_command_line() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start(&dir.path().join("data"), &[]);

    let status = json(&succeed(node.admin().arg("status")));
    assert_eq!(status["role"], "combined");
    assert_eq!(status["cells"][0]["cell_id"], "cell-local");
    assert_eq!(status["cells"][0]["admission_state"], "general");

    let drained = json(&succeed(node.admin().args([
        "cell",
        "drain",
        "cell-local",
        "--grace-ms",
        "60000",
    ])));
    assert_eq!(
        (&drained["draining"], &drained["notified_cell"]),
        (
            &serde_json::Value::Bool(true),
            &serde_json::Value::Bool(true)
        )
    );
    assert!(drained["drain_deadline_unix_ms"].as_u64().is_some());
    let lifted = json(&succeed(node.admin().args([
        "cell",
        "undrain",
        "cell-local",
    ])));
    assert_eq!(lifted["draining"], false);
    let unknown = run(node.admin().args(["cell", "drain", "cell-nope"]));
    assert!(
        !unknown.status.success() && stderr(&unknown).contains("cell_not_found"),
        "{}",
        stderr(&unknown)
    );

    let revoked = json(&succeed(node.admin().args([
        "revoke",
        "--endpoint",
        "ep-1",
        "--reason",
        "test",
    ])));
    assert_eq!(revoked["kicked_splices"], 0);
    let nothing = run(node.admin().arg("revoke"));
    assert!(
        !nothing.status.success()
            && stderr(&nothing).contains("either endpoint_id or lease_id is required")
    );

    // An admin token works like the secret; no credential, or a wrong one, does not.
    let admin_token = node.token("admin", None);
    let with_token = succeed(fast_relay().args([
        "--director-url",
        &node.http_url(),
        "--admin-token",
        &admin_token,
        "status",
    ]));
    assert_eq!(json(&with_token)["role"], "combined");
    let none = run(fast_relay().args(["--director-url", &node.http_url(), "status"]));
    assert!(!none.status.success() && stderr(&none).contains("an admin credential is required"));
    let wrong = run(fast_relay().args([
        "--director-url",
        &node.http_url(),
        "--admin-secret",
        "wrong",
        "status",
    ]));
    assert!(
        !wrong.status.success() && stderr(&wrong).contains("401"),
        "{}",
        stderr(&wrong)
    );
    let host_token = node.token("host-base", Some("ep-1"));
    let not_admin = run(fast_relay().args([
        "--director-url",
        &node.http_url(),
        "--admin-token",
        &host_token,
        "status",
    ]));
    assert!(
        !not_admin.status.success() && stderr(&not_admin).contains("403"),
        "{}",
        stderr(&not_admin)
    );
    let bogus_ca = dir.path().join("bogus-ca.pem");
    std::fs::write(&bogus_ca, "not a certificate").unwrap();
    let bad_ca = run(node.admin().arg("--ca-cert").arg(&bogus_ca).arg("status"));
    assert!(
        !bad_ca.status.success() && stderr(&bad_ca).contains("--ca-cert"),
        "{}",
        stderr(&bad_ca)
    );
    let nowhere = run(fast_relay().args(["--admin-secret", ADMIN_SECRET, "status"]));
    assert!(!nowhere.status.success() && stderr(&nowhere).contains("FAST_RELAY_DIRECTOR"));
}

#[test]
fn tokens_are_issued_with_the_lifetime_their_scope_calls_for_and_revoked_by_presenting_them() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start(&dir.path().join("data"), &[]);
    let lifetime = |token: &str| {
        let claims =
            relay_proto::CapabilityClaims::peek_unverified(token).expect("a fast-relay token");
        (claims.exp - claims.iat, claims.scope)
    };
    let (host_life, host_scope) = lifetime(&node.token("host-base", Some("ep-1")));
    assert_eq!(host_life, 30 * 24 * 3_600);
    assert_eq!(
        host_scope,
        relay_proto::TokenScope::HostBase {
            endpoint: "ep-1".into()
        }
    );
    assert_eq!(lifetime(&node.token("client", Some("ep-1"))).0, 3_600);
    assert_eq!(
        lifetime(&node.token("admin", None)),
        (3_600, relay_proto::TokenScope::Admin)
    );

    let short = succeed(
        fast_relay()
            .args([
                "token",
                "issue",
                "--scope",
                "host-base",
                "--endpoint",
                "ep-1",
                "--ttl-secs",
                "120",
                "--subject",
                "laptop",
            ])
            .arg("--data-dir")
            .arg(&node.data_dir),
    );
    let claims = relay_proto::CapabilityClaims::peek_unverified(&short).unwrap();
    assert_eq!(
        (claims.exp - claims.iat, claims.sub.as_str()),
        (120, "laptop")
    );
    let no_endpoint = run(fast_relay()
        .args(["token", "issue", "--scope", "client"])
        .arg("--data-dir")
        .arg(&node.data_dir));
    assert!(
        !no_endpoint.status.success() && stderr(&no_endpoint).contains("--endpoint is required")
    );
    let zero = run(fast_relay()
        .args(["token", "issue", "--scope", "admin", "--ttl-secs", "0"])
        .arg("--data-dir")
        .arg(&node.data_dir));
    assert!(!zero.status.success());

    let revoked = json(&succeed(node.admin().args([
        "token",
        "revoke",
        "--token",
        &short,
        "--reason",
        "lost laptop",
    ])));
    assert_eq!(revoked["revoked"], true);
    let by_id = json(&succeed(node.admin().args([
        "token",
        "revoke",
        "--jti",
        "tok-some-id",
        "--expires-at-unix-secs",
        "4102444800",
    ])));
    assert_eq!(by_id["revoked"], true);
    let garbage = run(node
        .admin()
        .args(["token", "revoke", "--token", "not-a-token"]));
    assert!(!garbage.status.success() && stderr(&garbage).contains("not a fast-relay token"));
}

#[test]
fn generated_keys_are_private_never_overwritten_and_usable() {
    let dir = tempfile::tempdir().unwrap();
    let signing_key = dir.path().join("keys").join("signing-key.pem");
    let kid = succeed(
        fast_relay()
            .args(["keygen", "signing-key", "--out"])
            .arg(&signing_key),
    );
    assert!(!kid.is_empty());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&signing_key)
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    let original = std::fs::read(&signing_key).unwrap();
    let again = run(fast_relay()
        .args(["keygen", "signing-key", "--out"])
        .arg(&signing_key));
    assert!(!again.status.success());
    assert_eq!(
        std::fs::read(&signing_key).unwrap(),
        original,
        "an existing key was overwritten"
    );

    // A token signed with that key file names the same key id.
    let token = succeed(
        fast_relay()
            .args(["token", "issue", "--scope", "admin", "--signing-key-path"])
            .arg(&signing_key),
    );
    let header = token.split('.').next().unwrap();
    assert!(
        String::from_utf8_lossy(&relay_proto::decode_base64url_bounded(Some(header), 512).unwrap())
            .contains(&kid)
    );

    let identity = dir.path().join("host-identity");
    let public_key = succeed(
        fast_relay()
            .args(["keygen", "host-identity", "--out"])
            .arg(&identity),
    );
    assert_eq!(public_key.len(), 64);
    assert!(public_key.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let again = run(fast_relay()
        .args(["keygen", "host-identity", "--out"])
        .arg(&identity));
    assert!(!again.status.success() && stderr(&again).contains("never overwritten"));
}

#[test]
fn generate_ts_writes_the_bindings_the_console_is_built_against() {
    let dir = tempfile::tempdir().unwrap();
    let out = dir.path().join("generated");
    succeed(fast_relay().args(["generate-ts", "--out"]).arg(&out));
    let committed =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../console-web/src/generated");
    let list = |path: &std::path::Path| {
        let mut names: Vec<String> = std::fs::read_dir(path)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    assert_eq!(
        list(&out),
        list(&committed),
        "regenerate with `just generate-ts`"
    );
    for name in list(&out) {
        assert_eq!(
            std::fs::read_to_string(out.join(&name)).unwrap(),
            std::fs::read_to_string(committed.join(&name)).unwrap(),
            "{name} differs; regenerate with `just generate-ts`"
        );
    }
    assert!(list(&out).contains(&"CellAdmissionState.ts".to_owned()));
}
