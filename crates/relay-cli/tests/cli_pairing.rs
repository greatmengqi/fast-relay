#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Pairing, profile-driven `expose`/`dial`, rolling rotation and revocation
//! through the command line.

mod support;

use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde_json::Value;
use support::*;

const ENDPOINT: &str = "ep-cli-pair";

fn home_command(home: &Path, cwd: &Path) -> Command {
    let mut command = fast_relay();
    command.env("HOME", home).current_dir(cwd);
    command
}

fn parse_json(text: &str) -> Value {
    serde_json::from_str(text).unwrap_or_else(|error| panic!("invalid JSON {text:?}: {error}"))
}

fn profile_json(home: &Path, name: &str) -> Value {
    let path = home
        .join(".fast-relay/profiles")
        .join(format!("{name}.json"));
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|error| panic!("cannot read {}: {error}", path.display()));
    parse_json(&text)
}

fn profile_mode(home: &Path, name: &str) -> u32 {
    use std::os::unix::fs::PermissionsExt as _;
    let path = home
        .join(".fast-relay/profiles")
        .join(format!("{name}.json"));
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

#[test]
fn pair_redeem_expose_dial_rotate_and_revoke_through_profiles() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let cwd = dir.path().join("cwd");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&cwd).unwrap();
    let data_dir = dir.path().join("data");
    let node = Node::start_at(
        free_addr(),
        &data_dir,
        &[
            "--pair-rotation-interval-ms",
            "300",
            "--pair-grace-window-ms",
            "5000",
            "--pair-resume-ttl-ms",
            "60000",
            "--pair-token-ttl-secs",
            "1",
            "--pair-invite-ttl-secs",
            "30",
        ],
    );

    // Admin creates a Host invite.
    let host_invite_text = succeed(node.admin().args([
        "pair",
        "invite",
        "--role",
        "host",
        "--endpoint",
        ENDPOINT,
        "--label",
        "cli-host",
    ]));
    let host_invite = parse_json(&host_invite_text);
    let host_code = host_invite["code"].as_str().unwrap().to_owned();
    assert!(host_code.starts_with("pair_"));
    assert_eq!(host_invite["role"], "host");

    // Redeeming with --identity creates and pins the host identity.
    let identity = dir.path().join("host-identity");
    let host_summary_text = succeed(
        home_command(&home, &cwd)
            .args(["--director-url", &node.http_url()])
            .args(["pair", "redeem", "--code", &host_code, "--profile", "host"])
            .arg("--identity")
            .arg(&identity),
    );
    let host_summary = parse_json(&host_summary_text);
    let host_device = host_summary["device_id"].as_str().unwrap().to_owned();
    let host_pubkey = host_summary["pinned_host_pubkey"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(host_pubkey.len(), 64);
    assert_eq!(host_summary["profile"], "host");
    assert!(!host_summary_text.contains("resume_"));
    assert!(!host_summary_text.contains("token"));
    assert_eq!(profile_mode(&home, "host"), 0o600);
    let host_profile = profile_json(&home, "host");
    assert_eq!(host_profile["role"], "host");
    assert_eq!(host_profile["pinned_host_pubkey"], host_pubkey);
    assert_eq!(host_profile["resume"]["ver"], 1);
    assert!(host_profile.get("fallback").is_none());
    assert!(host_profile.get("token").is_none());
    assert!(identity.exists());

    // Invite listing hides the code and reports the invite used.
    let invites_text = succeed(node.admin().args(["pair", "invites"]));
    assert!(!invites_text.contains(&host_code));
    let invites = parse_json(&invites_text);
    assert!(
        invites["invites"]
            .as_array()
            .unwrap()
            .iter()
            .any(|invite| invite["state"] == "used" && invite["role"] == "host")
    );

    // Pairing the same code again fails.
    let reused = run(home_command(&home, &cwd)
        .args(["--director-url", &node.http_url()])
        .args([
            "pair",
            "redeem",
            "--code",
            &host_code,
            "--host-pubkey",
            &host_pubkey,
            "--profile",
            "reused",
        ]));
    assert!(!reused.status.success());
    assert!(
        stderr(&reused).contains("invalid_invite"),
        "{}",
        stderr(&reused)
    );

    // Admin client invite resolves the endpoint pin automatically.
    let admin_client_text = succeed(node.admin().args([
        "pair",
        "invite",
        "--role",
        "client",
        "--endpoint",
        ENDPOINT,
        "--label",
        "admin-phone",
    ]));
    let admin_client = parse_json(&admin_client_text);
    assert_eq!(admin_client["pinned_host_pubkey"], host_pubkey);
    assert_eq!(admin_client["role"], "client");

    // The manual host token can still issue a client invite for its endpoint.
    let manual_host_token = node.token("host-base", Some(ENDPOINT));
    let client_invite_text = succeed(
        home_command(&home, &cwd)
            .args(["--director-url", &node.http_url()])
            .args([
                "pair",
                "host-invite",
                "--endpoint",
                ENDPOINT,
                "--token",
                &manual_host_token,
                "--label",
                "cli-phone",
            ]),
    );
    let client_invite = parse_json(&client_invite_text);
    let client_code = client_invite["code"].as_str().unwrap().to_owned();
    assert_eq!(client_invite["role"], "client");
    assert_eq!(client_invite["pinned_host_pubkey"], host_pubkey);

    // Client redeem without --identity uses the invite's pin.
    let client_summary_text = succeed(
        home_command(&home, &cwd)
            .args(["--director-url", &node.http_url()])
            .args([
                "pair",
                "redeem",
                "--code",
                &client_code,
                "--profile",
                "client",
            ]),
    );
    let client_summary = parse_json(&client_summary_text);
    let client_device = client_summary["device_id"].as_str().unwrap().to_owned();
    assert_eq!(client_summary["pinned_host_pubkey"], host_pubkey);
    assert_eq!(profile_mode(&home, "client"), 0o600);
    let client_profile = profile_json(&home, "client");
    assert_eq!(client_profile["role"], "client");
    assert_eq!(client_profile["endpoint"], ENDPOINT);
    assert_eq!(client_profile["pinned_host_pubkey"], host_pubkey);
    assert_eq!(client_profile["resume"]["ver"], 1);

    let devices_text = succeed(node.admin().args(["devices", "list"]));
    let devices = parse_json(&devices_text);
    assert!(
        devices["devices"]
            .as_array()
            .unwrap()
            .iter()
            .any(|device| device["device_id"] == host_device && device["role"] == "host")
    );
    assert!(!devices_text.contains("hash"));
    assert!(!devices_text.contains("resume"));

    // Expose with only the host profile (no --token, no --director-url needed because
    // the profile carries the Director URL).
    let service = echo_server();
    let mut expose = home_command(&home, &cwd);
    expose
        .args([
            "expose",
            "--endpoint",
            ENDPOINT,
            "--target",
            &service.to_string(),
        ])
        .args(["--profile", "host"])
        .arg("--identity")
        .arg(&identity);
    let mut host = Running::spawn(&mut expose);
    let printed = host.stdout_line();
    assert_eq!(printed, host_pubkey, "{}", host.stderr_so_far());
    wait_until("host profile to use a paired host", || {
        node.metric("fast_relay_controls") == 1.0
    });

    // Dial with only the client profile; pin comes from the profile.
    let mut dial = home_command(&home, &cwd);
    dial.args([
        "dial",
        "--endpoint",
        ENDPOINT,
        "--profile",
        "client",
        "--listen",
        "127.0.0.1:0",
    ]);
    let mut client = Running::spawn(&mut dial);
    let listen = client
        .stdout_line()
        .parse::<std::net::SocketAddr>()
        .expect("dial prints the listen address");
    wait_until("the paired endpoint to echo", || {
        echo_through(listen, b"paired").is_ok_and(|echoed| echoed == b"paired")
    });

    // Background renewal rolls both profiles without persisting any JWT.
    wait_until("both profiles to rotate with a fallback", || {
        let host = profile_json(&home, "host");
        let client = profile_json(&home, "client");
        host["resume"]["ver"].as_u64().unwrap_or(0) >= 2
            && client["resume"]["ver"].as_u64().unwrap_or(0) >= 2
            && host.get("fallback").is_some()
            && client.get("fallback").is_some()
    });
    for name in ["host", "client"] {
        let profile = profile_json(&home, name);
        assert!(profile.get("token").is_none());
        assert!(
            profile["resume"]["ver"].as_u64().unwrap()
                > profile["fallback"]["ver"].as_u64().unwrap()
        );
        assert_eq!(profile_mode(&home, name), 0o600);
    }
    // The running host and dialer survive rotation and keep echoing.
    std::thread::sleep(Duration::from_millis(1_200));
    assert_eq!(
        echo_through(listen, b"after-rotation").unwrap(),
        b"after-rotation"
    );
    assert!(host.is_running(), "{}", host.stderr_so_far());
    assert!(client.is_running());

    // A mismatching --host-pubkey is refused when a profile pins the host.
    let other_key = "bb".repeat(32);
    let mismatch = run(home_command(&home, &cwd).args([
        "dial",
        "--endpoint",
        ENDPOINT,
        "--profile",
        "client",
        "--listen",
        "127.0.0.1:0",
        "--host-pubkey",
        &other_key,
    ]));
    assert!(!mismatch.status.success());
    assert!(
        stderr(&mismatch).contains("does not match the profile"),
        "{}",
        stderr(&mismatch)
    );

    // A profile cannot be combined with a fixed Cell for expose.
    let cell_conflict = run(home_command(&home, &cwd).args([
        "expose",
        "--endpoint",
        ENDPOINT,
        "--profile",
        "host",
        "--target",
        "127.0.0.1:9",
        "--cell",
        &node.ws_url(),
        "--identity",
        &identity.to_string_lossy(),
    ]));
    assert!(!cell_conflict.status.success());
    assert!(
        stderr(&cell_conflict).contains("--profile cannot be combined with --cell"),
        "{}",
        stderr(&cell_conflict)
    );

    // A mismatching Director URL is refused before any network call.
    let director_conflict = run(home_command(&home, &cwd)
        .args(["--director-url", "http://127.0.0.1:1"])
        .args([
            "expose",
            "--endpoint",
            ENDPOINT,
            "--profile",
            "host",
            "--target",
            "127.0.0.1:9",
        ])
        .arg("--identity")
        .arg(&identity));
    assert!(!director_conflict.status.success());
    assert!(
        stderr(&director_conflict).contains("talks to"),
        "{}",
        stderr(&director_conflict)
    );

    // Revoke the client device; a fresh dial with that profile fails on refresh.
    let revoke_text = succeed(node.admin().args(["devices", "revoke", &client_device]));
    let revoke = parse_json(&revoke_text);
    assert_eq!(revoke["revoked"], true);
    assert_eq!(revoke["device_id"], client_device);
    let revoke_again = succeed(node.admin().args(["devices", "revoke", &client_device]));
    assert_eq!(parse_json(&revoke_again)["revoked"], false);

    client.kill();
    host.kill();
    let mut refused = home_command(&home, &cwd);
    refused.args([
        "dial",
        "--endpoint",
        ENDPOINT,
        "--profile",
        "client",
        "--listen",
        "127.0.0.1:0",
    ]);
    let mut refused = Running::spawn(&mut refused);
    let refused_addr = refused
        .stdout_line()
        .parse::<std::net::SocketAddr>()
        .expect("dial prints the listen address");
    assert!(echo_through(refused_addr, b"revoked").is_err());
    refused.wait_for_log("401");
    refused.kill();
}
