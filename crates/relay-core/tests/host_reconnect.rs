#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::time::Duration;

use pretty_assertions::assert_eq;
use relay_core::{ServerConfig, start_combined};
use relay_proto::TokenScope;
use relay_sdk::{ClientConfig, ClientDialer, HostAgent, HostConfig, HostIdentity};
use support::{ENDPOINT, loopback_ephemeral, roundtrip, spawn_echo_server, temp_dir, wait_for};

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn host_agent_reconnects_after_control_disconnect_and_new_dial_succeeds() {
    let dir = temp_dir();
    let echo = spawn_echo_server().await;
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path()),
    )
    .await
    .expect("start combined");
    let addr = server.addr;
    let http_url = server.http_url.clone();
    let ws_url = server.ws_url.clone();
    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(
            TokenScope::HostControl,
            "host-reconnect",
            Some(ENDPOINT),
            120,
        )
        .expect("host token")
        .0;
    let client_token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-reconnect",
            Some(ENDPOINT),
            120,
        )
        .expect("client token")
        .0;

    let identity = HostIdentity::generate().expect("identity");
    let host = HostAgent::start(
        HostConfig::new(ws_url.clone(), host_token, ENDPOINT, echo.to_string())
            .with_identity(identity.clone())
            .with_reconnect_delays(Duration::from_millis(25), Duration::from_millis(150)),
    )
    .await
    .expect("start host agent");
    let dialer = ClientDialer::new(
        ClientConfig::new(http_url.clone(), client_token, ENDPOINT)
            .with_host_public_key(identity.public_key_bytes()),
    )
    .expect("dialer");
    let mut first = dialer.connect().await.expect("initial connect").1;
    assert_eq!(
        roundtrip(&mut first, b"before-disconnect").await,
        b"before-disconnect"
    );
    first.close().await;

    // Drop the whole server (including the Control connection) while the
    // HostAgent stays alive; restart on the same address and data directory.
    server.shutdown().await;
    let restarted = start_combined(
        ServerConfig::default()
            .with_listen_addr(addr)
            .with_data_dir(dir.path()),
    )
    .await
    .expect("restart combined");
    assert_eq!(restarted.http_url, http_url);
    assert_eq!(restarted.ws_url, ws_url);

    let probe_dialer = dialer.clone();
    wait_for(
        || async { probe_dialer.resolve().await.is_ok() },
        "host auto re-registered after restart",
    )
    .await;

    let mut second = dialer
        .connect()
        .await
        .expect("dial after host auto-reconnect")
        .1;
    assert_eq!(
        roundtrip(&mut second, b"after-auto-reconnect").await,
        b"after-auto-reconnect"
    );
    second.close().await;

    host.shutdown().await;
    restarted.shutdown().await;
}
