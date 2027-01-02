#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Quotas, capacity, rate limits and size limits: each refuses exactly what is
//! over it, and says so in a way a client can act on.

mod support;

use std::num::NonZeroU32;

use relay_proto::close_codes;
use support::*;
use tokio_tungstenite::tungstenite::Message;

fn nz(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_endpoint_at_its_splice_quota_refuses_the_next_dial_and_other_endpoints_are_unaffected()
{
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.max_splices_per_endpoint = nz(2);
    let server = start(config).await;
    let (_host, _, _) =
        RawHost::seat(&server.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let (_other, _, _) =
        RawHost::seat(&server.ws_url, "ep-other", &fixture.host_token("ep-other")).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;

    let _first = dial_raw(&lease, "sp-1").await.unwrap();
    let mut second = dial_raw(&lease, "sp-2").await.unwrap();
    assert_eq!(
        upgrade_refusal(dial_raw(&lease, "sp-3").await.unwrap_err()),
        (429, "quota_exceeded".to_owned())
    );
    // A splice id already in use is refused as such, not as a quota problem.
    futures_util::SinkExt::close(&mut second).await.unwrap();
    wait_metric(&server.http_url, "fast_relay_splices", 1.0).await;
    assert_eq!(
        upgrade_refusal(dial_raw(&lease, "sp-1").await.unwrap_err()),
        (409, "splice_exists".to_owned())
    );

    let other_lease = self::lease(&fixture, &server.http_url, "ep-other").await;
    assert!(dial_raw(&other_lease, "sp-other").await.is_ok());
    assert!(
        dial_raw(&lease, "sp-3").await.is_ok(),
        "a freed slot was not usable"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_cell_at_capacity_refuses_dials_and_a_full_cell_refuses_new_hosts() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.cell_capacity = nz(2);
    config.cell_max_hosts = nz(2);
    config.max_splices_per_endpoint = nz(8);
    let server = start(config).await;
    let token = fixture.host_token(ENDPOINT);
    let (_host, _, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;
    let _a = dial_raw(&lease, "sp-a").await.unwrap();
    let _b = dial_raw(&lease, "sp-b").await.unwrap();
    assert_eq!(
        upgrade_refusal(dial_raw(&lease, "sp-c").await.unwrap_err()),
        (429, "cell_at_capacity".to_owned())
    );

    let (_second, _, _) = RawHost::seat(&server.ws_url, "ep-2", &fixture.host_token("ep-2")).await;
    // The third host proves its key and is then told the Cell is full.
    let mut third = RawHost::open(&server.ws_url, "ep-3", &fixture.host_token("ep-3")).await;
    third.hello().await;
    let challenge = third.challenge().await;
    let message = third.answer(&challenge);
    send_control(
        &mut third.ws,
        &relay_proto::ControlMessage::HostChallengeAck {
            challenge_id: challenge.challenge_id,
            message,
        },
    )
    .await;
    assert_eq!(
        expect_close(third.next().await),
        (close_codes::LIMIT_EXCEEDED, "cell_full".to_owned())
    );
    // A host that already holds a seat may replace its own connection even when the Cell is full.
    let (_again, generation, _) = RawHost::seat(&server.ws_url, ENDPOINT, &token).await;
    assert!(generation > 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn requests_over_the_rate_limit_get_429_and_probes_and_internal_calls_are_never_limited() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.rate_limit_enabled = true;
    config.rate_limit_per_ip_per_second = nz(1);
    config.rate_limit_per_ip_burst = nz(3);
    let server = start(config).await;
    let client = http();

    let started = std::time::Instant::now();
    let mut answers = Vec::new();
    for _ in 0..10 {
        answers.push(
            resolve(&fixture, &server.http_url, ENDPOINT)
                .await
                .status()
                .as_u16(),
        );
    }
    // The burst, plus one token for each second the ten requests took.
    let passed = answers.iter().filter(|status| **status != 429).count();
    let refilled = usize::try_from(started.elapsed().as_secs()).unwrap() + 1;
    assert!((3..=3 + refilled).contains(&passed), "{answers:?}");
    // Asked faster than the bucket refills, a client is soon refused, in the documented shape.
    let limited = eventually("a limited request", || async {
        let response = resolve(&fixture, &server.http_url, ENDPOINT).await;
        (response.status().as_u16() == 429).then_some(response)
    })
    .await;
    assert_eq!(refusal(limited).await, (429, "rate_limited".to_owned()));
    assert!(
        metric(
            &server.http_url,
            "fast_relay_rate_limited_total{kind=\"ip\"}"
        )
        .await
            >= 1.0
    );

    // Liveness, readiness, metrics, keys and Cell-to-Director calls keep working while a client is limited.
    for path in ["/healthz", "/readyz", "/metrics", "/v1/jwks.json"] {
        for _ in 0..10 {
            assert_eq!(
                client
                    .get(format!("{}{path}", server.http_url))
                    .send()
                    .await
                    .unwrap()
                    .status()
                    .as_u16(),
                200,
                "{path}"
            );
        }
    }
    for _ in 0..10 {
        let check = client
            .post(format!("{}/v1/internal/tokens/check", server.http_url))
            .header(relay_proto::headers::INTERNAL_SECRET, INTERNAL_SECRET)
            .json(&relay_proto::TokenCheckRequest {
                jti: "tok-1".into(),
            })
            .send()
            .await
            .unwrap();
        assert_eq!(check.status().as_u16(), 200);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_client_behind_a_trusted_proxy_is_limited_by_its_own_address_not_the_proxys() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.rate_limit_enabled = true;
    config.rate_limit_per_ip_per_second = nz(1);
    config.rate_limit_per_ip_burst = nz(2);
    config.trusted_proxies = relay_core::List(vec!["127.0.0.1".into()]);
    let server = start(config).await;
    let ask = |forwarded: &'static str| {
        let request = http()
            .post(format!("{}/v1/resolve", server.http_url))
            .bearer_auth(fixture.client_token(ENDPOINT))
            .header("x-forwarded-for", forwarded)
            .json(&relay_proto::ResolveRequest {
                endpoint_id: ENDPOINT.to_owned(),
            });
        async move { request.send().await.unwrap().status().as_u16() }
    };
    // One client uses up its allowance, writing junk on the left of the chain as it goes.
    let noisy = [
        ask("x, 203.0.113.9").await,
        ask("1.2.3.4, 203.0.113.9").await,
        ask("203.0.113.9").await,
        ask("junk, 203.0.113.9").await,
    ];
    // Four requests against a burst of two: at least one is limited however slowly they were sent.
    let limited = noisy.iter().filter(|status| **status == 429).count();
    assert!((1..=2).contains(&limited), "{noisy:?}");
    // Another client behind the same proxy still has all of its own.
    assert_ne!(ask("198.51.100.20").await, 429);
    assert_ne!(ask("198.51.100.20").await, 429);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn oversized_bodies_and_frames_are_refused() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.max_request_body_bytes = 2_048;
    let server = start(config).await;
    let huge = relay_proto::ResolveRequest {
        endpoint_id: "e".repeat(10_000),
    };
    let response = http()
        .post(format!("{}/v1/resolve", server.http_url))
        .bearer_auth(fixture.client_token(ENDPOINT))
        .json(&huge)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status().as_u16(), 413);

    // A splice frame larger than one encrypted record ends the splice for both sides.
    let (mut host, _, _) =
        RawHost::seat(&server.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;
    let mut dialer = dial_raw(&lease, "sp-big").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut host_side = join_splice(&server.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    let largest = vec![7_u8; relay_proto::MAX_SPLICE_FRAME_BYTES];
    futures_util::SinkExt::send(&mut dialer, Message::binary(largest.clone()))
        .await
        .unwrap();
    let Some(Ok(Message::Binary(frame))) = within(
        "the largest allowed frame",
        futures_util::StreamExt::next(&mut host_side),
    )
    .await
    else {
        panic!("the largest allowed frame was not forwarded");
    };
    assert_eq!(frame.len(), largest.len());
    // One byte more is refused by the server's frame limit; neither side is left hanging.
    if futures_util::SinkExt::send(
        &mut dialer,
        Message::binary(vec![7_u8; relay_proto::MAX_SPLICE_FRAME_BYTES + 1]),
    )
    .await
    .is_ok()
    {
        let (code, _) = splice_close(&mut host_side).await;
        assert!(
            matches!(
                code,
                close_codes::PROTOCOL_ERROR | close_codes::HOST_TIMEOUT
            ),
            "code {code}"
        );
    }
    wait_metric(&server.http_url, "fast_relay_splices", 0.0).await;

    // A text frame on a splice is a protocol violation.
    let mut dialer = dial_raw(&lease, "sp-text").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut host_side = join_splice(&server.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    futures_util::SinkExt::send(&mut dialer, Message::text("plaintext"))
        .await
        .unwrap();
    assert_eq!(
        splice_close(&mut host_side).await.0,
        close_codes::PROTOCOL_ERROR
    );
    assert_eq!(
        splice_close(&mut dialer).await.0,
        close_codes::PROTOCOL_ERROR
    );
    wait_metric(
        &server.http_url,
        "fast_relay_splice_ends_total{kind=\"protocol_violation\"}",
        1.0,
    )
    .await;
    wait_metric(&server.http_url, "fast_relay_splices", 0.0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_heartbeat_larger_than_an_ordinary_request_is_accepted_up_to_its_own_limit() {
    let fixture = Fixture::new();
    let mut config = fixture.director();
    config.max_request_body_bytes = 2_048;
    config.heartbeat_body_bytes = 262_144;
    let director = start(config).await;
    let leases: Vec<relay_proto::ActiveLease> = (0..1_500)
        .map(|index| relay_proto::ActiveLease {
            lease_id: format!("lease-{index:08}"),
            endpoint_id: format!("ep-{index}"),
            issued_at_unix_ms: 1,
        })
        .collect();
    let heartbeat = |active_leases: Vec<relay_proto::ActiveLease>| relay_proto::HeartbeatRequest {
        protocol_version: relay_proto::PROTOCOL_VERSION,
        cell_id: "cell-big".into(),
        advertise_url: "ws://127.0.0.1:9".into(),
        internal_url: "http://127.0.0.1:9".into(),
        capacity: 10_000,
        max_hosts: 10_000,
        active_splices: 1_500,
        ready: true,
        seats: relay_proto::SeatFeed {
            incarnation: "inc-1".into(),
            seq: 0,
            full: Some(Vec::new()),
            changes: Vec::new(),
        },
        active_leases,
    };
    let post = |body: relay_proto::HeartbeatRequest| {
        let request = http()
            .post(format!("{}/v1/cells/heartbeat", director.http_url))
            .header(relay_proto::headers::INTERNAL_SECRET, INTERNAL_SECRET)
            .json(&body);
        async move { request.send().await.unwrap().status().as_u16() }
    };
    // About 100 KiB: far over the ordinary limit, well inside the heartbeat's own.
    assert_eq!(post(heartbeat(leases.clone())).await, 200);
    // More leases than one heartbeat may carry is a malformed heartbeat, not a bigger body.
    let too_many: Vec<_> = leases
        .iter()
        .cycle()
        .take(relay_proto::MAX_HEARTBEAT_ACTIVE_LEASES + 1)
        .cloned()
        .collect();
    assert_eq!(post(heartbeat(too_many)).await, 400);
    assert_eq!(
        metric(
            &director.http_url,
            "fast_relay_heartbeats_total{role=\"director\"}"
        )
        .await,
        1.0
    );
}
