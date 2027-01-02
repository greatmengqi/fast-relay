#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! The Control handshake: a seat is given only to a host that proved its key,
//! and nothing about the current holder changes before that.

mod support;

use relay_proto::{ControlMessage, PROTOCOL_VERSION, close_codes};
use support::*;
use tokio_tungstenite::tungstenite::Message;

async fn node(fixture: &Fixture) -> relay_core::RunningServer {
    start(fixture.combined()).await
}

/// A node that gives a handshake very little time, for the tests about running out of it.
async fn impatient_node(fixture: &Fixture) -> relay_core::RunningServer {
    let mut config = fixture.combined();
    config.control_hello_timeout_ms = 400;
    start(config).await
}

fn handshakes(kind: &str) -> String {
    format!("fast_relay_control_handshakes_total{{kind=\"{kind}\"}}")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_proves_its_key_is_seated_and_told_its_generation_and_expiry() {
    let fixture = Fixture::new();
    let server = node(&fixture).await;
    let token = fixture.host_token(ENDPOINT);
    let (_host, generation, expires_at) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    assert_eq!(generation, 1);
    let claims = relay_proto::CapabilityClaims::peek_unverified(&token).unwrap();
    assert_eq!(expires_at, claims.expires_at_unix_ms());
    wait_metric(&server.http_url, "fast_relay_controls", 1.0).await;
    assert_eq!(metric(&server.http_url, &handshakes("seated")).await, 1.0);

    let seat = eventually("the seat to be listed", || async {
        status(&server.http_url)
            .await
            .cells
            .into_iter()
            .find(|cell| cell.endpoints.contains(&ENDPOINT.to_owned()))
    })
    .await;
    assert_eq!(seat.cell_id, "cell-local");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_wrong_proof_is_refused_and_the_seated_host_keeps_serving() {
    let fixture = Fixture::new();
    let server = node(&fixture).await;
    let token = fixture.host_token(ENDPOINT);
    let (mut seated, generation, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;

    // A second connection with the same credential but no proof of the key it announced.
    let mut impostor = RawHost::open(&server.ws_url, ENDPOINT, &token).await;
    impostor.hello().await;
    let challenge = impostor.challenge().await;
    let forged = relay_proto::hex::encode(&[7_u8; 48]);
    send_control(
        &mut impostor.ws,
        &ControlMessage::HostChallengeAck {
            challenge_id: challenge.challenge_id.clone(),
            message: forged,
        },
    )
    .await;
    assert_eq!(
        expect_close(impostor.next().await),
        (close_codes::UNAUTHORIZED, "invalid_host_proof".to_owned())
    );
    wait_metric(&server.http_url, &handshakes("proof_refused"), 1.0).await;

    // An answer to another challenge id is no better, even when the Noise message is the real one.
    let mut replayer = RawHost::open(&server.ws_url, ENDPOINT, &token).await;
    replayer.hello().await;
    let challenge = replayer.challenge().await;
    let message = replayer.answer(&challenge);
    send_control(
        &mut replayer.ws,
        &ControlMessage::HostChallengeAck {
            challenge_id: "chal-other".into(),
            message,
        },
    )
    .await;
    assert_eq!(
        expect_close(replayer.next().await).0,
        close_codes::UNAUTHORIZED
    );

    // The host that was seated all along still is, and still gets its dialers.
    assert_eq!(metric(&server.http_url, "fast_relay_controls").await, 1.0);
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;
    let _dialer = dial_raw(&lease, "sp-after-impostor").await.unwrap();
    let (splice_id, _ticket, announced) = seated.open_splice().await;
    assert_eq!(
        (splice_id.as_str(), announced),
        ("sp-after-impostor", generation)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_proven_host_replaces_the_previous_holder_which_is_told_it_was_superseded() {
    let fixture = Fixture::new();
    let server = node(&fixture).await;
    let token = fixture.host_token(ENDPOINT);
    let (mut first, first_generation, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    // A dialer is waiting for the first host when it is replaced.
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;
    let mut waiting = dial_raw(&lease, "sp-waiting").await.unwrap();
    let (_, stale_ticket, _) = first.open_splice().await;

    let (mut second, second_generation, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    assert!(second_generation > first_generation);
    assert_eq!(
        expect_close(first.next().await),
        (close_codes::SUPERSEDED, "superseded".to_owned())
    );
    // The replaced connection's waiting dialer is not left hanging, and its ticket is dead.
    assert_eq!(
        splice_close(&mut waiting).await.0,
        close_codes::ENDPOINT_OFFLINE
    );
    let refused = join_splice(
        &server.ws_url,
        "sp-waiting",
        &stale_ticket,
        first_generation,
    )
    .await
    .unwrap_err();
    assert_eq!(
        upgrade_refusal(refused),
        (401, "invalid_join_ticket".to_owned())
    );
    assert_eq!(metric(&server.http_url, "fast_relay_controls").await, 1.0);

    // New dialers go to the new seat only.
    let _dialer = dial_raw(&lease, "sp-new").await.unwrap();
    let (splice_id, _, announced) = second.open_splice().await;
    assert_eq!(
        (splice_id.as_str(), announced),
        ("sp-new", second_generation)
    );
    wait_metric(&server.http_url, "fast_relay_splices", 1.0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_handshake_that_breaks_the_protocol_is_closed_with_what_was_wrong() {
    let fixture = Fixture::new();
    let server = node(&fixture).await;
    let token = fixture.host_token(ENDPOINT);
    let hello = |protocol_version: u8, endpoint: &str, key: &str| ControlMessage::Hello {
        protocol_version,
        endpoint_id: endpoint.to_owned(),
        host_public_key: key.to_owned(),
        previous_generation: None,
    };
    let good_key = "11".repeat(32);

    let cases: Vec<(Message, u16, &str)> = vec![
        (
            Message::text(
                serde_json::to_string(&hello(PROTOCOL_VERSION + 1, ENDPOINT, &good_key)).unwrap(),
            ),
            close_codes::PROTOCOL_ERROR,
            "unsupported_protocol_version",
        ),
        (
            Message::text(serde_json::to_string(&hello(1, ENDPOINT, &good_key)).unwrap()),
            close_codes::PROTOCOL_ERROR,
            "unsupported_protocol_version",
        ),
        (
            Message::text(
                serde_json::to_string(&hello(PROTOCOL_VERSION, "ep-other", &good_key)).unwrap(),
            ),
            close_codes::FORBIDDEN,
            "endpoint_mismatch",
        ),
        (
            Message::text(
                serde_json::to_string(&hello(PROTOCOL_VERSION, ENDPOINT, "not-a-key")).unwrap(),
            ),
            close_codes::PROTOCOL_ERROR,
            "invalid_host_key",
        ),
        (
            Message::text(
                serde_json::to_string(&hello(PROTOCOL_VERSION, ENDPOINT, &"11".repeat(31)))
                    .unwrap(),
            ),
            close_codes::PROTOCOL_ERROR,
            "invalid_host_key",
        ),
        (
            Message::text("{\"type\":\"drain\"}"),
            close_codes::PROTOCOL_ERROR,
            "expected_hello",
        ),
        (
            Message::text("not json"),
            close_codes::PROTOCOL_ERROR,
            "expected_hello",
        ),
        (
            Message::binary(vec![1, 2, 3]),
            close_codes::PROTOCOL_ERROR,
            "expected_hello",
        ),
    ];
    let count = cases.len();
    for (first_frame, code, reason) in cases {
        let mut host = RawHost::open(&server.ws_url, ENDPOINT, &token).await;
        futures_util::SinkExt::send(&mut host.ws, first_frame)
            .await
            .unwrap();
        assert_eq!(expect_close(host.next().await), (code, reason.to_owned()));
    }
    // After the challenge only its answer is acceptable.
    let mut host = RawHost::open(&server.ws_url, ENDPOINT, &token).await;
    host.hello().await;
    host.challenge().await;
    host.hello().await;
    assert_eq!(
        expect_close(host.next().await),
        (
            close_codes::PROTOCOL_ERROR,
            "expected_host_proof".to_owned()
        )
    );

    wait_metric(
        &server.http_url,
        &handshakes("protocol"),
        (count + 1) as f64,
    )
    .await;
    assert_eq!(metric(&server.http_url, "fast_relay_controls").await, 0.0);
    assert_eq!(metric(&server.http_url, &handshakes("seated")).await, 0.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_stops_answering_is_closed_when_the_handshake_deadline_passes() {
    let fixture = Fixture::new();
    let server = impatient_node(&fixture).await;
    let token = fixture.host_token(ENDPOINT);

    let mut silent = RawHost::open(&server.ws_url, ENDPOINT, &token).await;
    assert_eq!(
        expect_close(silent.next().await),
        (close_codes::HOST_TIMEOUT, "hello_timeout".to_owned())
    );

    let mut stalled = RawHost::open(&server.ws_url, ENDPOINT, &token).await;
    stalled.hello().await;
    stalled.challenge().await;
    assert_eq!(
        expect_close(stalled.next().await),
        (close_codes::HOST_TIMEOUT, "proof_timeout".to_owned())
    );
    wait_metric(&server.http_url, &handshakes("timeout"), 2.0).await;
    assert_eq!(metric(&server.http_url, "fast_relay_controls").await, 0.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn why_a_host_refused_its_challenge_is_counted_from_a_fixed_set_never_its_raw_text() {
    let fixture = Fixture::new();
    let server = node(&fixture).await;
    let token = fixture.host_token(ENDPOINT);
    let reasons = [
        ("invalid host challenge: clock_skew", "clock_skew"),
        ("invalid host challenge: origin_mismatch", "origin_mismatch"),
        ("invalid host challenge: malformed", "other"),
        ("kind=\"seated\"} 1000\nfast_relay_injected{x=\"", "other"),
    ];
    for (reason, _) in reasons {
        let mut host = RawHost::open(&server.ws_url, ENDPOINT, &token).await;
        host.hello().await;
        host.challenge().await;
        let frame = tokio_tungstenite::tungstenite::protocol::CloseFrame {
            code: close_codes::PROTOCOL_ERROR.into(),
            reason: reason.into(),
        };
        futures_util::SinkExt::send(&mut host.ws, Message::Close(Some(frame)))
            .await
            .unwrap();
    }
    wait_metric(&server.http_url, &handshakes("clock_skew"), 1.0).await;
    wait_metric(&server.http_url, &handshakes("origin_mismatch"), 1.0).await;
    wait_metric(&server.http_url, &handshakes("other"), 2.0).await;
    let rendered = http()
        .get(format!("{}/metrics", server.http_url))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        !rendered.contains("injected") && !rendered.contains("1000"),
        "a close reason reached the metrics"
    );
    assert_eq!(metric(&server.http_url, &handshakes("seated")).await, 0.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_sdk_host_refuses_a_cell_that_answers_for_another_origin() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.advertise_url = Some("ws://cell.example.invalid:9".into());
    let server = start(config).await;
    // The host dialled 127.0.0.1, the Cell claims to be somewhere else.
    let identity = relay_sdk::HostIdentity::generate().unwrap();
    let host = relay_sdk::HostConfig::direct(
        &server.ws_url,
        ENDPOINT,
        fixture.host_token(ENDPOINT),
        identity,
    );
    let error = within("the refused handshake", relay_sdk::HostAgent::start(host))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, relay_sdk::SdkError::Handshake(reason) if reason.contains("origin_mismatch")),
        "{error}"
    );
    wait_metric(&server.http_url, &handshakes("origin_mismatch"), 1.0).await;
    assert_eq!(metric(&server.http_url, "fast_relay_controls").await, 0.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_seated_host_that_goes_silent_or_sends_what_it_may_not_is_closed() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.control_idle_timeout_ms = 1_000;
    let server = start(config).await;
    let token = fixture.host_token(ENDPOINT);

    let (mut silent, _, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    assert_eq!(
        expect_close(silent.next().await),
        (
            close_codes::HOST_TIMEOUT,
            "control_silence_timeout".to_owned()
        )
    );

    let (mut chatty, _, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    chatty.hello().await;
    assert_eq!(
        expect_close(chatty.next().await),
        (
            close_codes::PROTOCOL_ERROR,
            "unexpected_control_message".to_owned()
        )
    );

    let (mut binary, _, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    futures_util::SinkExt::send(&mut binary.ws, Message::binary(vec![0_u8; 4]))
        .await
        .unwrap();
    assert_eq!(
        expect_close(binary.next().await),
        (
            close_codes::PROTOCOL_ERROR,
            "unexpected_binary_frame".to_owned()
        )
    );
    wait_metric(&server.http_url, "fast_relay_controls", 0.0).await;

    // Pings alone keep a seat alive past the silence limit.
    let (mut alive, _, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    // Pings for twice the silence limit.
    for _ in 0..20 {
        futures_util::SinkExt::send(&mut alive.ws, Message::Ping(Vec::new().into()))
            .await
            .unwrap();
        tokio::time::sleep(ms(100)).await;
    }
    assert_eq!(metric(&server.http_url, "fast_relay_controls").await, 1.0);
}
