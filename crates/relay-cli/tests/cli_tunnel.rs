#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! `serve`, `expose` and `dial` as an operator runs them: three processes and
//! a TCP service reached through the relay.

mod support;

use std::net::SocketAddr;

use support::*;

const ENDPOINT: &str = "ep-cli";

/// `expose` for the echo service, registered directly with the node.
fn expose(
    node: &Node,
    dir: &std::path::Path,
    target: SocketAddr,
    token: &str,
) -> (Running, String) {
    let mut command = fast_relay();
    command
        .args([
            "expose",
            "--endpoint",
            ENDPOINT,
            "--token",
            token,
            "--target",
            &target.to_string(),
            "--cell",
            &node.ws_url(),
        ])
        .arg("--identity")
        .arg(dir.join("host-identity"));
    let mut process = Running::spawn(&mut command);
    let public_key = process.stdout_line();
    assert_eq!(
        public_key.len(),
        64,
        "expose printed {public_key:?}; stderr: {}",
        process.stderr_so_far()
    );
    (process, public_key)
}

fn dial(node: &Node, token: &str, extra: &[&str]) -> (Running, SocketAddr) {
    let mut command = fast_relay();
    command
        .args([
            "--director-url",
            &node.http_url(),
            "dial",
            "--endpoint",
            ENDPOINT,
            "--token",
            token,
            "--listen",
            "127.0.0.1:0",
        ])
        .args(extra);
    let mut process = Running::spawn(&mut command);
    let listen = process
        .stdout_line()
        .parse()
        .expect("dial prints the address it listens on");
    (process, listen)
}

fn payload(len: usize) -> Vec<u8> {
    (0..len)
        .map(|index| u8::try_from(index % 251).unwrap())
        .collect()
}

#[test]
fn a_tcp_service_is_reached_through_serve_expose_and_dial_raw_and_multiplexed() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start(&dir.path().join("data"), &[]);
    let service = echo_server();
    let (_host, public_key) = expose(
        &node,
        dir.path(),
        service,
        &node.token("host-base", Some(ENDPOINT)),
    );
    let client = node.token("client", Some(ENDPOINT));

    let (mut raw, raw_addr) = dial(&node, &client, &["--host-pubkey", &public_key]);
    wait_until("the endpoint to be reachable", || {
        echo_through(raw_addr, b"ping").is_ok_and(|echoed| echoed == b"ping")
    });
    let big = payload(300_000);
    assert_eq!(echo_through(raw_addr, &big).unwrap(), big);
    assert!(
        !raw.stderr_so_far().contains("any host key is accepted"),
        "a pinned dial warned about pinning"
    );

    let (_mux, mux_addr) = dial(&node, &client, &["--host-pubkey", &public_key, "--mux"]);
    let echoes: Vec<_> = (0..6)
        .map(|index| {
            std::thread::spawn(move || {
                echo_through(mux_addr, &payload(50_000 + index)).map(|echoed| echoed.len())
            })
        })
        .collect();
    for (index, echo) in echoes.into_iter().enumerate() {
        assert_eq!(echo.join().unwrap().unwrap(), 50_000 + index);
    }
    // Six connections, one splice.
    assert_eq!(node.metric("fast_relay_splices"), 1.0);
}

#[test]
fn dial_without_a_pinned_host_key_works_and_says_what_that_means() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start(&dir.path().join("data"), &[]);
    let (_host, _) = expose(
        &node,
        dir.path(),
        echo_server(),
        &node.token("host-base", Some(ENDPOINT)),
    );
    let (mut unpinned, addr) = dial(&node, &node.token("client", Some(ENDPOINT)), &[]);
    unpinned.wait_for_log("no --host-pubkey given: any host key is accepted");
    wait_until("the endpoint to be reachable", || {
        echo_through(addr, b"ping").is_ok_and(|echoed| echoed == b"ping")
    });

    // A pin for another key is refused: the connection is closed without an echo.
    let wrong_key = "ab".repeat(32);
    let (mut wrong, wrong_addr) = dial(
        &node,
        &node.token("client", Some(ENDPOINT)),
        &["--host-pubkey", &wrong_key],
    );
    assert!(echo_through(wrong_addr, b"ping").is_err());
    wrong.wait_for_log("host identity mismatch");
    let malformed = run(fast_relay().args([
        "--director-url",
        &node.http_url(),
        "dial",
        "--endpoint",
        ENDPOINT,
        "--token",
        "t",
        "--listen",
        "127.0.0.1:0",
        "--host-pubkey",
        "zz",
    ]));
    assert!(!malformed.status.success() && stderr(&malformed).contains("--host-pubkey"));
}

#[test]
fn an_explicit_cell_is_used_even_when_the_environment_names_a_director() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start(&dir.path().join("data"), &[]);
    let token = node.token("host-base", Some(ENDPOINT));
    // The exported Director does not exist; with --cell it must never be asked.
    let mut command = fast_relay();
    command
        .env("FAST_RELAY_DIRECTOR", "http://127.0.0.1:1")
        .args([
            "expose",
            "--endpoint",
            ENDPOINT,
            "--token",
            &token,
            "--target",
            &echo_server().to_string(),
            "--cell",
            &node.ws_url(),
        ])
        .arg("--identity")
        .arg(dir.path().join("host-identity"));
    let mut host = Running::spawn(&mut command);
    assert_eq!(host.stdout_line().len(), 64, "{}", host.stderr_so_far());
    wait_until("the host to be seated", || {
        node.metric("fast_relay_controls") == 1.0
    });

    let both = run(fast_relay().args([
        "--director-url",
        &node.http_url(),
        "expose",
        "--endpoint",
        ENDPOINT,
        "--token",
        &token,
        "--target",
        "127.0.0.1:9",
        "--cell",
        &node.ws_url(),
    ]));
    assert!(!both.status.success());
    assert!(
        stderr(&both).contains("--cell and --director-url cannot be used together"),
        "{}",
        stderr(&both)
    );
    let neither = run(fast_relay().args([
        "expose",
        "--endpoint",
        ENDPOINT,
        "--token",
        &token,
        "--target",
        "127.0.0.1:9",
    ]));
    assert!(!neither.status.success() && stderr(&neither).contains("FAST_RELAY_DIRECTOR"));
}

#[test]
fn expose_exits_non_zero_once_its_host_has_stopped_for_good() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    let mut node = Node::start(&data_dir, &[]);
    let token = node.token("host-base", Some(ENDPOINT));
    let (mut host, _) = expose(&node, dir.path(), echo_server(), &token);
    wait_until("the host to be seated", || {
        node.metric("fast_relay_controls") == 1.0
    });

    // The operator revokes the host's credential; the seat it holds ends with the node.
    let revoked = succeed(node.admin().args(["token", "revoke", "--token", &token]));
    assert!(revoked.contains("\"revoked\": true"), "{revoked}");
    let addr = node.addr;
    node.process.kill();
    let _node = Node::start_at(addr, &data_dir, &[]);

    // The host reconnects, is refused as revoked, and the process ends with a failure
    // a supervisor can see, instead of idling behind a log line.
    let status = host.wait_exit();
    assert!(
        !status.success(),
        "expose exited successfully after its host was refused"
    );
    let log = host.stderr_so_far();
    assert!(
        log.contains("the host stopped for good") && log.contains("credential refused"),
        "{log}"
    );
}

#[test]
fn expose_with_a_credential_the_relay_refuses_fails_at_once() {
    let dir = tempfile::tempdir().unwrap();
    let node = Node::start(&dir.path().join("data"), &[]);
    let wrong_scope = node.token("client", Some(ENDPOINT));
    let output = run(fast_relay()
        .args([
            "expose",
            "--endpoint",
            ENDPOINT,
            "--token",
            &wrong_scope,
            "--target",
            "127.0.0.1:9",
            "--cell",
            &node.ws_url(),
        ])
        .arg("--identity")
        .arg(dir.path().join("host-identity")));
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("could not register the host") && stderr(&output).contains("403"),
        "{}",
        stderr(&output)
    );
    assert!(
        stdout(&output).is_empty(),
        "a public key was printed for a host that never registered"
    );
}
