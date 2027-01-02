#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! A peer that stops reading cannot make the relay hold unbounded data or keep
//! a dead splice open.

mod support;

use relay_proto::close_codes;
use support::*;
use tokio_tungstenite::tungstenite::Message;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_host_that_stops_reading_is_cut_off_and_the_relay_never_queues_more_than_its_window() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.splice_wedged_timeout_ms = 400;
    config.splice_queue_bytes = 262_144;
    config.splice_queue_frames = std::num::NonZeroU32::new(64).unwrap();
    config.process_queued_bytes = 1_048_576;
    let server = start(config).await;
    let (mut host, _, _) =
        RawHost::seat(&server.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;
    let mut dialer = dial_raw(&lease, "sp-wedged").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    // The host joins and then never reads from its side of the splice.
    let host_side = join_splice(&server.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();

    let metrics_url = server.http_url.clone();
    let watching = tokio::spawn(async move {
        let mut peak = 0.0_f64;
        for _ in 0..40 {
            peak = peak.max(metric(&metrics_url, "fast_relay_splice_queued_bytes").await);
            tokio::time::sleep(ms(25)).await;
        }
        peak
    });
    // The dialer sends far more than the socket buffers and the relay's window can hold.
    let frame = vec![9_u8; 32 * 1_024];
    let flooding = tokio::spawn(async move {
        let mut sent = 0_u64;
        for _ in 0..4_096 {
            if futures_util::SinkExt::send(&mut dialer, Message::binary(frame.clone()))
                .await
                .is_err()
            {
                break;
            }
            sent += 1;
        }
        (dialer, sent)
    });

    let (mut dialer, sent) = within("the flood to be stopped", flooding).await.unwrap();
    let (code, reason) = splice_close(&mut dialer).await;
    assert_eq!(
        (code, reason.as_str()),
        (close_codes::LIMIT_EXCEEDED, "wedged_relay_link"),
        "after {sent} frames"
    );
    assert!(
        sent < 4_096,
        "the relay took all 128 MiB from a splice whose other side was not reading"
    );

    // What the relay held at any moment: one direction's window, plus the frame being written.
    let peak = watching.await.unwrap();
    assert!(peak > 0.0, "the stall was never observed");
    assert!(
        peak <= 262_144.0 + 2.0 * 33_000.0,
        "the relay queued {peak} bytes"
    );
    wait_metric(&server.http_url, "fast_relay_splices", 0.0).await;
    wait_metric(&server.http_url, "fast_relay_splice_queued_bytes", 0.0).await;
    assert_eq!(
        metric(
            &server.http_url,
            "fast_relay_splice_ends_total{kind=\"wedged\"}"
        )
        .await,
        1.0
    );
    drop(host_side);

    // The seat is untouched: the next dialer is served.
    let mut next = dial_raw(&lease, "sp-next").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let mut host_side = join_splice(&server.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    futures_util::SinkExt::send(&mut next, Message::binary(vec![1_u8; 64]))
        .await
        .unwrap();
    assert!(matches!(
        within(
            "a forwarded frame",
            futures_util::StreamExt::next(&mut host_side)
        )
        .await,
        Some(Ok(Message::Binary(_)))
    ));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn what_a_dialer_sends_before_the_host_joins_is_held_in_order_and_bounded() {
    let fixture = Fixture::new();
    let mut config = fixture.combined();
    config.splice_queue_bytes = 131_072;
    let server = start(config).await;
    let (mut host, _, _) =
        RawHost::seat(&server.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let lease = lease(&fixture, &server.http_url, ENDPOINT).await;
    let mut dialer = dial_raw(&lease, "sp-early").await.unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    // The dialer starts its handshake before the host is there.
    for index in 0..5_u8 {
        futures_util::SinkExt::send(&mut dialer, Message::binary(vec![index; 100]))
            .await
            .unwrap();
    }
    tokio::time::sleep(ms(200)).await;
    let mut host_side = join_splice(&server.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    for index in 0..5_u8 {
        let Some(Ok(Message::Binary(frame))) = within(
            "an early frame",
            futures_util::StreamExt::next(&mut host_side),
        )
        .await
        else {
            panic!("frame {index} did not arrive as a binary frame");
        };
        assert!(
            frame.len() == 100 && frame.iter().all(|byte| *byte == index),
            "frame {index} arrived changed or out of order"
        );
    }
}
