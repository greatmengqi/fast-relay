#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! A seat's authorization over time: renewed in place, drained when it lapses,
//! closed when the grace is over or the renewal is for someone else.

mod support;

use relay_proto::{
    AuthRefreshOutcome, CapabilityClaims, ControlMessage, SeatState, TOKEN_ISSUER, TokenScope,
    close_codes, now_unix_ms,
};
use support::*;

/// A host credential that expires `lifetime_secs` from now.
fn short_lived(
    fixture: &Fixture,
    subject: &str,
    endpoint: &str,
    lifetime_secs: u64,
) -> (String, u64) {
    let now = now_unix_ms() / 1_000;
    let claims = CapabilityClaims {
        iss: TOKEN_ISSUER.into(),
        sub: subject.into(),
        iat: now,
        exp: now + lifetime_secs,
        jti: relay_proto::ids::random_id("tok"),
        scope: TokenScope::HostBase {
            endpoint: endpoint.into(),
        },
    };
    (fixture.sign(&claims), claims.expires_at_unix_ms())
}

async fn node(fixture: &Fixture, grace_ms: u64) -> relay_core::RunningServer {
    let mut config = fixture.combined();
    config.expired_auth_grace_ms = grace_ms;
    start(config).await
}

async fn refresh(host: &mut RawHost, token: String) -> Received {
    send_control(&mut host.ws, &ControlMessage::AuthRefresh { token }).await;
    host.next().await
}

/// `(outcome, expiry, seat state)` of a refresh acknowledgement.
fn ack(received: Received) -> (AuthRefreshOutcome, u64, SeatState) {
    let Received::Message(ControlMessage::AuthRefreshAck {
        outcome,
        auth_expires_at_unix_ms,
        state,
    }) = received
    else {
        panic!("expected a refresh ack, got {received:?}");
    };
    (outcome, auth_expires_at_unix_ms, state)
}

fn seat_state(status: &relay_proto::AdminStatusResponse) -> Option<SeatState> {
    status
        .routes
        .iter()
        .find(|route| route.endpoint_id == ENDPOINT)
        .and_then(|route| route.seat_state)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_renewal_for_the_same_host_extends_the_seat_without_a_reconnect() {
    let fixture = Fixture::new();
    let server = node(&fixture, 300).await;
    let (first, first_expiry) = short_lived(&fixture, "host-subject", ENDPOINT, 3);
    let (mut host, generation, expires_at) = RawHost::seat(&server.ws_url, ENDPOINT, &first).await;
    assert_eq!(expires_at, first_expiry);

    let (second, second_expiry) = short_lived(&fixture, "host-subject", ENDPOINT, 3_600);
    assert_eq!(
        ack(refresh(&mut host, second.clone()).await),
        (
            AuthRefreshOutcome::Accepted,
            second_expiry,
            SeatState::Active
        )
    );
    // Replaying it, or presenting the older credential again, changes nothing.
    for token in [second, first] {
        let (outcome, auth_expires_at_unix_ms, _) = ack(refresh(&mut host, token).await);
        assert_eq!(
            (outcome, auth_expires_at_unix_ms),
            (AuthRefreshOutcome::Accepted, second_expiry)
        );
    }

    // Long after the first credential expired the seat is the same one, and takes dialers.
    tokio::time::sleep(ms(first_expiry.saturating_sub(now_unix_ms()) + 800)).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;
    let _dialer = dial_raw(&lease, "sp-after-renewal").await.unwrap();
    let (_, _, announced) = host.open_splice().await;
    assert_eq!(announced, generation);
    assert_eq!(
        metric(
            &server.http_url,
            "fast_relay_control_handshakes_total{kind=\"seated\"}"
        )
        .await,
        1.0
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_expired_seat_keeps_its_splices_takes_no_new_ones_and_is_closed_after_the_grace() {
    let fixture = Fixture::new();
    let server = node(&fixture, 1_500).await;
    let (token, expires_at) = short_lived(&fixture, "host-subject", ENDPOINT, 4);
    let (mut host, _, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;
    let mut running = dial_raw(&lease, "sp-running").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut host_side = join_splice(&server.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();

    // Past expiry, inside the grace: the seat only drains.
    tokio::time::sleep(ms(expires_at.saturating_sub(now_unix_ms()) + 400)).await;
    assert_eq!(
        upgrade_refusal(dial_raw(&lease, "sp-late").await.unwrap_err()),
        (503, "host_not_accepting".to_owned())
    );
    eventually("the director to see the seat draining", || async {
        (seat_state(&status(&server.http_url).await) == Some(SeatState::DrainOnly)).then_some(())
    })
    .await;
    // The splice that was running is untouched.
    futures_util::SinkExt::send(
        &mut running,
        tokio_tungstenite::tungstenite::Message::binary(vec![1_u8; 16]),
    )
    .await
    .unwrap();
    assert!(matches!(
        within(
            "a forwarded frame",
            futures_util::StreamExt::next(&mut host_side)
        )
        .await,
        Some(Ok(tokio_tungstenite::tungstenite::Message::Binary(_)))
    ));

    // The grace ends: the Control connection is closed for expiry, and the relay
    // closed it, so the running splice is still not cut.
    assert_eq!(
        expect_close(host.next().await),
        (
            close_codes::UNAUTHORIZED,
            "authorization_expired".to_owned()
        )
    );
    assert!(now_unix_ms() >= expires_at + 1_500);
    wait_metric(
        &server.http_url,
        "fast_relay_control_auth_expiry_total{kind=\"never\"}",
        1.0,
    )
    .await;
    wait_metric(&server.http_url, "fast_relay_controls", 0.0).await;
    assert_eq!(metric(&server.http_url, "fast_relay_splices").await, 1.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_renewal_during_the_grace_puts_the_seat_back_to_work() {
    let fixture = Fixture::new();
    let server = node(&fixture, 5_000).await;
    let (token, expires_at) = short_lived(&fixture, "host-subject", ENDPOINT, 3);
    let (mut host, _, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;
    tokio::time::sleep(ms(expires_at.saturating_sub(now_unix_ms()) + 300)).await;
    assert_eq!(
        upgrade_refusal(dial_raw(&lease, "sp-refused").await.unwrap_err()).0,
        503
    );

    let (renewed, renewed_expiry) = short_lived(&fixture, "host-subject", ENDPOINT, 3_600);
    assert_eq!(
        ack(refresh(&mut host, renewed).await),
        (
            AuthRefreshOutcome::Accepted,
            renewed_expiry,
            SeatState::Active
        )
    );
    let fresh = self::lease(&fixture, &server.http_url, ENDPOINT).await;
    assert!(dial_raw(&fresh, "sp-accepted").await.is_ok());
    eventually("the director to see the seat active again", || async {
        (seat_state(&status(&server.http_url).await) == Some(SeatState::Active)).then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_renewal_that_is_invalid_or_bound_to_someone_else_closes_the_seat_at_once() {
    let fixture = Fixture::new();
    let server = node(&fixture, 60_000).await;
    let token = fixture.host_token(ENDPOINT);
    let other_issuer = Fixture::new();
    let (already_expired, _) = {
        let now = now_unix_ms() / 1_000;
        let claims = CapabilityClaims {
            iss: TOKEN_ISSUER.into(),
            sub: "host-subject".into(),
            iat: now - 100,
            exp: now - 10,
            jti: "tok-old".into(),
            scope: TokenScope::HostBase {
                endpoint: ENDPOINT.into(),
            },
        };
        (fixture.sign(&claims), 0)
    };
    let refused = [
        short_lived(&fixture, "another-subject", ENDPOINT, 3_600).0,
        short_lived(&fixture, "host-subject", "ep-other", 3_600).0,
        fixture.token(
            TokenScope::HostAssigned {
                endpoint: ENDPOINT.into(),
                cell_id: "cell-local".into(),
                route_epoch: 1,
            },
            "host-subject",
            3_600,
        ),
        fixture.client_token(ENDPOINT),
        other_issuer.host_token(ENDPOINT),
        already_expired,
        "garbage".to_owned(),
    ];
    for renewal in refused {
        let (mut host, _, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
        assert_eq!(
            expect_close(refresh(&mut host, renewal.clone()).await),
            (
                close_codes::UNAUTHORIZED,
                "refresh_identity_changed".to_owned()
            ),
            "{renewal}"
        );
    }
    wait_metric(&server.http_url, "fast_relay_controls", 0.0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_renewal_with_a_revoked_credential_is_refused() {
    let fixture = Fixture::new();
    let server = node(&fixture, 60_000).await;
    let (token, claims) = fixture
        .authority
        .issue(
            TokenScope::HostBase {
                endpoint: ENDPOINT.into(),
            },
            "host-subject",
            3_600,
        )
        .unwrap();
    let (mut host, _, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    let revoke = relay_proto::TokenRevokeRequest {
        jti: claims.jti,
        expires_at_unix_secs: claims.exp,
        reason: "test".into(),
    };
    assert!(
        admin_post(&server.http_url, "/v1/admin/tokens/revoke", &revoke)
            .await
            .status()
            .is_success()
    );
    assert_eq!(
        expect_close(refresh(&mut host, token).await).0,
        close_codes::UNAUTHORIZED
    );
}
