#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;

use super::*;

const NO_JITTER: Jitter = Jitter(0);
const MOST_JITTER: Jitter = Jitter(u16::MAX);

#[test]
fn a_ticket_is_renewed_two_thirds_into_what_is_left_of_its_life_however_long_that_is() {
    // One hour, one minute, ten seconds: always well before expiry.
    assert_eq!(
        renew_wait(3_600_000, NO_JITTER),
        Duration::from_millis(2_376_000)
    );
    assert_eq!(renew_wait(60_000, NO_JITTER), Duration::from_millis(39_600));
    assert_eq!(renew_wait(10_000, NO_JITTER), Duration::from_millis(6_600));
    for remaining_ms in [2_000_u64, 10_000, 60_000, 3_600_000, 86_400_000] {
        for jitter in [NO_JITTER, Jitter(u16::MAX / 2), MOST_JITTER] {
            let wait = renew_wait(remaining_ms, jitter);
            assert!(
                wait < Duration::from_millis(remaining_ms),
                "{remaining_ms} ms left, renewing after {wait:?}"
            );
        }
    }
}

#[test]
fn renewals_of_tickets_issued_together_are_spread_and_never_busy_loop() {
    let (earliest, latest) = (
        renew_wait(3_600_000, MOST_JITTER),
        renew_wait(3_600_000, NO_JITTER),
    );
    // Up to a tenth earlier, never later.
    assert!(earliest < latest);
    assert!(latest - earliest <= latest / 10);
    // An expired or nearly expired ticket is still not renewed in a tight loop.
    assert_eq!(renew_wait(0, NO_JITTER), MIN_RENEW_WAIT);
    assert_eq!(renew_wait(500, MOST_JITTER), MIN_RENEW_WAIT);
}

#[test]
fn a_configuration_that_cannot_work_is_refused_before_anything_is_dialled() {
    let config = |edit: fn(HostConfig) -> HostConfig| {
        edit(HostConfig::direct(
            "ws://cell.example",
            "ep-1",
            "token",
            HostIdentity::generate().unwrap(),
        ))
        .validate()
    };
    config(|config| config).unwrap();
    assert!(matches!(
        config(|config| config.with_liveness(Duration::from_secs(5), Duration::from_secs(5))),
        Err(SdkError::Config(_))
    ));
    assert!(matches!(
        config(|config| config.with_liveness(Duration::ZERO, Duration::from_secs(5))),
        Err(SdkError::Config(_))
    ));
    assert!(matches!(
        config(|config| config.with_timeouts(Duration::ZERO, Duration::from_secs(5))),
        Err(SdkError::Config(_))
    ));
    let identity = || HostIdentity::generate().unwrap();
    assert!(
        HostConfig::direct("http://not-websocket.example", "ep-1", "token", identity())
            .validate()
            .is_err()
    );
    assert!(
        HostConfig::assigned("ws://not-http.example", "ep-1", "token", identity())
            .validate()
            .is_err()
    );
    assert!(
        HostConfig::direct("ws://cell.example", "bad id", "token", identity())
            .validate()
            .is_err()
    );
}
