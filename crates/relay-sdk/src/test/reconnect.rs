#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;

use super::*;

/// The highest jitter: every wait lands on its cap, the worst case a host sees.
const MOST: Jitter = Jitter(u16::MAX);
const LEAST: Jitter = Jitter(0);

fn millis(wait: Duration) -> u64 {
    u64::try_from(wait.as_millis()).unwrap()
}

fn status(status: u16, body: &str, retry_after_secs: Option<u64>) -> SdkError {
    SdkError::HttpStatus {
        status,
        body: body.to_owned(),
        retry_after: retry_after_secs.map(Duration::from_secs),
    }
}

fn closed(code: u16, reason: &str) -> SdkError {
    SdkError::Closed {
        code,
        reason: reason.to_owned(),
    }
}

/// A pacing whose last connection lived for `lived`.
fn lost_after(pacing: &mut Pacing, lived: Duration, loss: Loss, jitter: Jitter) -> u64 {
    let connected = Instant::now();
    pacing.connected(connected);
    millis(pacing.begin(loss, connected + lived, jitter))
}

#[tokio::test(start_paused = true)]
async fn waits_a_jittered_spread_before_asking_again_after_each_kind_of_loss() {
    for (loss, cap_ms) in [
        (Loss::Dropped, 3_000),
        (Loss::Draining, 10_000),
        (Loss::TicketRefused, 2_000),
    ] {
        assert_eq!(
            lost_after(&mut Pacing::new(), Duration::from_secs(120), loss, MOST),
            cap_ms,
            "{loss:?}"
        );
        assert_eq!(
            lost_after(&mut Pacing::new(), Duration::from_secs(120), loss, LEAST),
            0,
            "{loss:?}"
        );
        let middle = lost_after(
            &mut Pacing::new(),
            Duration::from_secs(120),
            loss,
            Jitter(u16::MAX / 2),
        );
        assert!(
            middle > cap_ms / 3 && middle < cap_ms * 2 / 3,
            "{loss:?}: {middle}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn keeps_backing_off_across_short_lived_connections_capped_and_resets_after_a_stable_one() {
    let mut pacing = Pacing::new();
    let spreads: Vec<u64> = (0..8)
        .map(|_| lost_after(&mut pacing, Duration::from_secs(1), Loss::Dropped, MOST))
        .collect();
    assert_eq!(
        spreads,
        [3_000, 3_000, 4_000, 8_000, 16_000, 32_000, 60_000, 60_000]
    );

    assert_eq!(
        lost_after(&mut pacing, Duration::from_secs(60), Loss::Dropped, MOST),
        3_000
    );
}

#[tokio::test(start_paused = true)]
async fn failed_attempts_climb_to_the_ceiling_and_no_further() {
    let mut pacing = Pacing::new();
    let now = Instant::now();
    pacing.connected(now);
    let first = millis(pacing.begin(Loss::Dropped, now + Duration::from_secs(120), MOST));
    assert_eq!(first, 3_000);
    let waits: Vec<u64> = (0..10)
        .map(|_| millis(pacing.retry(Loss::Dropped, None, now, MOST)))
        .collect();
    // The highest jitter is just under one, so a wait is its cap less at most a few milliseconds.
    let caps = [
        2_000, 4_000, 8_000, 16_000, 32_000, 64_000, 128_000, 256_000, 300_000, 300_000,
    ];
    for (wait, cap) in waits.iter().zip(caps) {
        assert!(
            *wait <= cap && cap - *wait <= 5,
            "{wait} against a cap of {cap}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn never_dials_ahead_of_a_retry_after_and_jitter_lands_on_top_of_it() {
    let now = Instant::now();
    let asked = Some(Duration::from_secs(120));

    let mut pacing = Pacing::new();
    pacing.connected(now);
    pacing.begin(Loss::Draining, now, LEAST);
    // Hosts that were told the same Retry-After do not come back in the same instant.
    assert_eq!(
        millis(pacing.retry(Loss::Dropped, asked, now, LEAST)),
        120_000
    );
    let mut pacing = Pacing::new();
    pacing.connected(now);
    pacing.begin(Loss::Draining, now, LEAST);
    assert_eq!(
        millis(pacing.retry(Loss::Dropped, asked, now, MOST)),
        130_000
    );
}

#[tokio::test(start_paused = true)]
async fn a_later_failure_without_retry_after_keeps_the_earlier_deadline() {
    let now = Instant::now();
    let mut pacing = Pacing::new();
    pacing.retry(Loss::Dropped, Some(Duration::from_secs(120)), now, LEAST);

    let later = now + Duration::from_secs(10);
    assert_eq!(
        millis(pacing.retry(Loss::Dropped, None, later, LEAST)),
        110_000
    );
    // Every way a new episode can start is held to it as well.
    for loss in [
        Loss::Dropped,
        Loss::Draining,
        Loss::TicketRefused,
        Loss::Superseded,
    ] {
        pacing.connected(later);
        assert!(
            millis(pacing.begin(loss, later, LEAST)) >= 110_000,
            "{loss:?}"
        );
    }
    // Once the deadline has passed it holds nothing back.
    let after = now + Duration::from_secs(121);
    pacing.connected(after);
    assert_eq!(
        millis(pacing.begin(Loss::Dropped, after + Duration::from_secs(60), LEAST)),
        0
    );
}

#[tokio::test(start_paused = true)]
async fn a_host_that_lost_its_seat_to_another_waits_long_enough_not_to_fight_it() {
    let mut pacing = Pacing::new();
    let first = lost_after(
        &mut pacing,
        Duration::from_secs(120),
        Loss::Superseded,
        LEAST,
    );
    assert_eq!(first, 30_000);
    let now = Instant::now();
    assert!(millis(pacing.retry(Loss::Superseded, None, now, LEAST)) >= 30_000);
}

#[test]
fn only_the_issuer_of_a_credential_can_refuse_it_for_good() {
    for error in [
        status(401, "unauthorized: unknown kid", None),
        status(403, "forbidden: wrong cell", None),
        closed(4401, "authorization_expired"),
        closed(4403, "endpoint_mismatch"),
    ] {
        // A Cell shown a ticket the Director issued: a new ticket may be accepted.
        assert_eq!(
            judge(&error, Peer::AssignedCell),
            Verdict::Retry {
                loss: Loss::TicketRefused,
                retry_after: None
            },
            "{error}"
        );
        // The host's own credential, refused by whoever it was issued for.
        for peer in [Peer::Director, Peer::ConfiguredCell] {
            assert!(
                matches!(
                    judge(&error, peer),
                    Verdict::Stop(TerminationReason::CredentialRefused { .. })
                ),
                "{error} from {peer:?}"
            );
        }
    }
}

#[test]
fn a_timeout_or_a_dropped_connection_is_never_a_refusal() {
    let not_refusals = [
        SdkError::Timeout("hello_ack"),
        SdkError::Timeout("any frame on the control connection"),
        closed(1006, "control connection ended"),
        closed(1001, "server_shutdown"),
        closed(4408, "control_silence_timeout"),
        closed(4409, "epoch_stale"),
        SdkError::Handshake("invalid host challenge: clock_skew".into()),
        status(500, "internal", None),
        status(502, "bad gateway", None),
    ];
    for error in not_refusals {
        for peer in [Peer::Director, Peer::AssignedCell, Peer::ConfiguredCell] {
            assert_eq!(
                judge(&error, peer),
                Verdict::Retry {
                    loss: Loss::Dropped,
                    retry_after: None
                },
                "{error} from {peer:?}"
            );
        }
    }
}

#[test]
fn a_drain_a_supersession_and_a_retry_after_are_told_apart() {
    assert_eq!(
        judge(&closed(4002, "cell_draining"), Peer::AssignedCell),
        Verdict::Retry {
            loss: Loss::Draining,
            retry_after: None
        }
    );
    assert_eq!(
        judge(
            &status(503, "cell_draining: cell is draining", Some(1)),
            Peer::AssignedCell
        ),
        Verdict::Retry {
            loss: Loss::Draining,
            retry_after: Some(Duration::from_secs(1))
        }
    );
    assert_eq!(
        judge(&closed(4009, "superseded"), Peer::ConfiguredCell),
        Verdict::Retry {
            loss: Loss::Superseded,
            retry_after: None
        }
    );
    assert_eq!(
        judge(
            &status(429, "rate_limited: slow down", Some(30)),
            Peer::Director
        ),
        Verdict::Retry {
            loss: Loss::Dropped,
            retry_after: Some(Duration::from_secs(30))
        }
    );
    assert_eq!(
        judge(
            &status(503, "no_cell_available: no healthy cell", Some(2)),
            Peer::Director
        ),
        Verdict::Retry {
            loss: Loss::Dropped,
            retry_after: Some(Duration::from_secs(2))
        }
    );
}

#[test]
fn a_request_the_director_cannot_accept_stops_the_agent_with_the_answer() {
    let verdict = judge(
        &status(400, "invalid_request: bad endpoint id", None),
        Peer::Director,
    );
    let Verdict::Stop(TerminationReason::Rejected { detail }) = &verdict else {
        panic!("unexpected verdict: {verdict:?}");
    };
    assert!(detail.contains("bad endpoint id"), "{detail}");
    // The same status from a Cell is not about the host's configuration.
    assert_eq!(
        judge(&status(404, "not found", None), Peer::AssignedCell),
        Verdict::Retry {
            loss: Loss::Dropped,
            retry_after: None
        }
    );
}

#[test]
fn termination_reasons_read_as_sentences() {
    assert_eq!(TerminationReason::Shutdown.to_string(), "shut down");
    assert_eq!(
        TerminationReason::CredentialRefused {
            detail: "http status 401".into()
        }
        .to_string(),
        "credential refused: http status 401"
    );
}
