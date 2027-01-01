#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use relay_core::{ServerConfig, start_combined};
use relay_proto::{ControlMessage, PROTOCOL_VERSION, TokenScope};
use support::{ENDPOINT, fetch_metrics, fetch_status, loopback_ephemeral, temp_dir, wait_for};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn silent_host_control_is_cleaned_up_after_short_idle_timeout() {
    let dir = temp_dir();
    let server = start_combined(
        ServerConfig::default()
            .with_listen_addr(loopback_ephemeral())
            .with_data_dir(dir.path())
            .with_control_idle_timeout_ms(300),
    )
    .await
    .expect("start combined");
    let authority = server.authority().expect("authority");
    let host_token = authority
        .issue_token(TokenScope::HostControl, "host-silent", Some(ENDPOINT), 120)
        .expect("host token")
        .0;
    let admin_token = authority
        .issue_token(TokenScope::Admin, "ops-idle", None, 120)
        .expect("admin token")
        .0;

    let url = format!("{}/v1/control?endpoint={ENDPOINT}", server.ws_url);
    let mut request = url.into_client_request().expect("ws request");
    request.headers_mut().insert(
        "authorization",
        format!("Bearer {host_token}").parse().expect("auth header"),
    );
    let (mut ws, _response) = connect_async(request).await.expect("connect control ws");
    let hello = ControlMessage::Hello {
        protocol_version: PROTOCOL_VERSION,
        endpoint_id: ENDPOINT.to_owned(),
    };
    ws.send(WsMessage::Text(
        serde_json::to_string(&hello).unwrap().into(),
    ))
    .await
    .expect("send hello");
    let ack = tokio::time::timeout(Duration::from_secs(2), ws.next())
        .await
        .expect("hello ack timeout")
        .expect("hello ack stream")
        .expect("hello ack message");
    let WsMessage::Text(ack_text) = ack else {
        panic!("expected text HelloAck, got {ack:?}");
    };
    assert!(matches!(
        serde_json::from_str::<ControlMessage>(&ack_text).expect("parse ack"),
        ControlMessage::HelloAck { .. }
    ));

    wait_for(
        || async {
            fetch_status(&server.http_url, &admin_token)
                .await
                .routes
                .iter()
                .any(|route| route.endpoint_id == ENDPOINT)
        },
        "host route registered",
    )
    .await;

    // Deliberately never poll the socket again, so the server's Ping frames
    // go unanswered and the idle timeout must reap the Control session.
    let silent_ws = ws;
    wait_for(
        || async {
            let status = fetch_status(&server.http_url, &admin_token).await;
            !status
                .routes
                .iter()
                .any(|route| route.endpoint_id == ENDPOINT)
        },
        "silent host route removed",
    )
    .await;
    drop(silent_ws);

    let metrics = fetch_metrics(&server.http_url).await;
    assert!(
        metrics.contains("fast_relay_controls 0"),
        "control gauge must decrement after idle timeout:\n{metrics}"
    );
    assert!(
        metrics.contains("fast_relay_control_registrations_total{role=\"combined\"} 1"),
        "metrics:\n{metrics}"
    );
    assert!(
        server
            .cell_state()
            .expect("combined cell")
            .endpoint_ids()
            .is_empty()
    );

    server.shutdown().await;
}
