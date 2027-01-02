#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;

use super::*;

const EXP: u64 = 1_000_000;
const LIMITS: AuthLimits = AuthLimits {
    expired_grace_ms: 60_000,
    keys_unavailable_grace_ms: 1_800_000,
};
/// Last instant of the ordinary grace.
const GRACE_END: u64 = EXP + LIMITS.expired_grace_ms;
/// Last instant of a hold granted without jitter.
const HOLD_END: u64 = GRACE_END + LIMITS.keys_unavailable_grace_ms;

fn identity() -> SeatIdentity {
    SeatIdentity {
        subject: "host-1".into(),
        endpoint_id: "ep-1".into(),
        route_epoch: Some(3),
    }
}

fn seat() -> ControlAuth {
    ControlAuth::new(identity(), EXP)
}

fn verified(expires_at_ms: u64) -> RefreshVerdict {
    RefreshVerdict::Verified {
        identity: identity(),
        expires_at_ms,
    }
}

fn phase(seat: &mut ControlAuth, now_ms: u64) -> AuthPhase {
    seat.check(now_ms, LIMITS, 0).0
}

/// A seat whose refresh went unjudged and that was then held past its grace.
fn held_seat() -> ControlAuth {
    let mut seat = seat();
    assert_eq!(
        seat.refresh(RefreshVerdict::KeysUnavailable, EXP - 1_000),
        (RefreshEffect::Unjudged, None)
    );
    assert_eq!(
        seat.check(GRACE_END + 1, LIMITS, 0),
        (AuthPhase::DrainOnly, Some(HoldEvent::Held))
    );
    seat
}

#[test]
fn without_an_unjudged_refresh_expiry_past_its_grace_still_closes() {
    let mut seat = seat();
    assert_eq!(phase(&mut seat, EXP), AuthPhase::Active);
    assert!(seat.is_active(EXP));
    // Expired: existing splices continue, nothing new starts.
    assert_eq!(phase(&mut seat, EXP + 1), AuthPhase::DrainOnly);
    assert!(!seat.is_active(EXP + 1));
    assert_eq!(phase(&mut seat, GRACE_END), AuthPhase::DrainOnly);
    assert_eq!(
        seat.check(GRACE_END + 1, LIMITS, 0),
        (AuthPhase::Expired(ExpiryLabel::Never), None)
    );
    assert_eq!(seat.close_at_ms(LIMITS), GRACE_END);
}

#[test]
fn a_keys_unavailable_refresh_keeps_the_control_open_past_exp_and_grace_within_the_bound() {
    let mut seat = held_seat();
    assert_eq!(seat.close_at_ms(LIMITS), HOLD_END);
    // Held, but dialers already see the seat as expired.
    assert!(!seat.is_active(GRACE_END + 1));
    assert_eq!(
        seat.check(GRACE_END + 2, LIMITS, 0),
        (AuthPhase::DrainOnly, None),
        "the hold is reported once"
    );
    assert_eq!(phase(&mut seat, HOLD_END), AuthPhase::DrainOnly);

    // Jitter only ever shortens a hold, and by no more than the hold itself.
    let mut jittered = seat_with_unjudged_refresh();
    jittered.check(GRACE_END + 1, LIMITS, 300_000);
    assert_eq!(jittered.close_at_ms(LIMITS), HOLD_END - 300_000);
    let mut overshoot = seat_with_unjudged_refresh();
    assert_eq!(
        overshoot.check(GRACE_END + 1, LIMITS, u64::MAX).0,
        AuthPhase::Expired(ExpiryLabel::KeysUnavailable)
    );
}

fn seat_with_unjudged_refresh() -> ControlAuth {
    let mut seat = seat();
    seat.refresh(RefreshVerdict::KeysUnavailable, EXP - 1_000);
    seat
}

#[test]
fn when_the_hold_runs_out_the_control_closes_labelled_keys_unavailable() {
    let mut seat = held_seat();
    assert_eq!(
        seat.check(HOLD_END + 1, LIMITS, 0),
        (AuthPhase::Expired(ExpiryLabel::KeysUnavailable), None)
    );
    // It stays closed however often it is asked.
    assert_eq!(
        seat.check(HOLD_END + 2, LIMITS, 0),
        (AuthPhase::Expired(ExpiryLabel::KeysUnavailable), None)
    );
}

#[test]
fn an_invalid_refresh_closes_at_once_and_the_closing_seat_is_never_held() {
    let mut seat = seat_with_unjudged_refresh();
    assert_eq!(
        seat.refresh(RefreshVerdict::Invalid, EXP - 500),
        (RefreshEffect::Rejected, None)
    );
    // The earlier unjudged refresh no longer earns a hold.
    assert_eq!(
        seat.check(GRACE_END + 1, LIMITS, 0),
        (AuthPhase::Expired(ExpiryLabel::Never), None)
    );

    let mut held = held_seat();
    assert_eq!(
        held.refresh(RefreshVerdict::Invalid, GRACE_END + 10),
        (RefreshEffect::Rejected, None)
    );
    assert_eq!(held.close_at_ms(LIMITS), GRACE_END);
    assert!(matches!(
        phase(&mut held, GRACE_END + 11),
        AuthPhase::Expired(_)
    ));
}

#[test]
fn a_verified_refresh_ends_the_hold_an_extended_token_runs_on_an_unextended_one_closes_on_its_own_expiry()
 {
    let mut extended = held_seat();
    let later = HOLD_END + 3_600_000;
    assert_eq!(
        extended.refresh(verified(later), GRACE_END + 10),
        (RefreshEffect::Extended, Some(HoldEvent::Rescued))
    );
    assert_eq!(extended.expires_at_ms(), later);
    assert_eq!(phase(&mut extended, GRACE_END + 11), AuthPhase::Active);
    assert_eq!(
        extended.close_at_ms(LIMITS),
        later + LIMITS.expired_grace_ms
    );
    // Next time it expires it is a seat that refreshed before.
    assert_eq!(
        extended.check(later + LIMITS.expired_grace_ms + 1, LIMITS, 0),
        (AuthPhase::Expired(ExpiryLabel::Refreshed), None)
    );

    let mut unextended = held_seat();
    assert_eq!(
        unextended.refresh(verified(EXP), GRACE_END + 10),
        (RefreshEffect::Unextended, Some(HoldEvent::Ended))
    );
    assert_eq!(unextended.expires_at_ms(), EXP);
    assert_eq!(unextended.close_at_ms(LIMITS), GRACE_END);
    assert!(matches!(
        phase(&mut unextended, GRACE_END + 11),
        AuthPhase::Expired(_)
    ));
}

#[test]
fn a_token_is_held_at_most_once_an_unjudged_refresh_after_an_ended_hold_does_not_hold_it_again() {
    let mut seat = held_seat();
    seat.refresh(verified(EXP), GRACE_END + 10);
    assert_eq!(
        seat.refresh(RefreshVerdict::KeysUnavailable, GRACE_END + 20),
        (RefreshEffect::Unjudged, None)
    );
    assert_eq!(
        seat.check(GRACE_END + 21, LIMITS, 0),
        (AuthPhase::Expired(ExpiryLabel::Never), None)
    );

    // A later credential is a new one and may be held once itself.
    let mut renewed = held_seat();
    let later = HOLD_END + 1_000;
    renewed.refresh(verified(later), GRACE_END + 10);
    renewed.refresh(RefreshVerdict::KeysUnavailable, later - 1);
    let past_grace = later + LIMITS.expired_grace_ms + 1;
    assert_eq!(
        renewed.check(past_grace, LIMITS, 0),
        (AuthPhase::DrainOnly, Some(HoldEvent::Held))
    );
}

#[test]
fn an_unjudged_refresh_older_than_the_last_verified_one_earns_no_hold() {
    let mut seat = seat();
    seat.refresh(RefreshVerdict::KeysUnavailable, EXP - 2_000);
    let later = EXP + 10_000;
    assert_eq!(
        seat.refresh(verified(later), EXP - 1_000),
        (RefreshEffect::Extended, None)
    );
    assert_eq!(
        seat.check(later + LIMITS.expired_grace_ms + 1, LIMITS, 0),
        (AuthPhase::Expired(ExpiryLabel::Refreshed), None)
    );
}

#[test]
fn only_a_credential_bound_to_the_same_subject_endpoint_and_epoch_renews_a_seat() {
    let later = EXP + 3_600_000;
    let others = [
        SeatIdentity {
            subject: "host-2".into(),
            ..identity()
        },
        SeatIdentity {
            endpoint_id: "ep-2".into(),
            ..identity()
        },
        SeatIdentity {
            route_epoch: Some(4),
            ..identity()
        },
        SeatIdentity {
            route_epoch: None,
            ..identity()
        },
    ];
    for other in others {
        let mut seat = seat();
        let verdict = RefreshVerdict::Verified {
            identity: other.clone(),
            expires_at_ms: later,
        };
        assert_eq!(
            seat.refresh(verdict, EXP - 1_000),
            (RefreshEffect::Rejected, None),
            "{other:?}"
        );
        assert_eq!(
            seat.expires_at_ms(),
            EXP,
            "a credential for {other:?} extended the seat"
        );
    }
    let mut seat = seat();
    assert_eq!(
        seat.refresh(verified(later), EXP - 1_000),
        (RefreshEffect::Extended, None)
    );
    assert_eq!(seat.identity(), &identity());
}

#[test]
fn replaying_a_renewal_changes_nothing_and_an_older_credential_never_shortens_a_seat() {
    let later = EXP + 3_600_000;
    let mut seat = seat();
    assert_eq!(
        seat.refresh(verified(later), EXP - 1_000).0,
        RefreshEffect::Extended
    );
    let settled = seat.clone();
    // The same credential again, then the one it replaced.
    assert_eq!(
        seat.refresh(verified(later), EXP - 900),
        (RefreshEffect::Unextended, None)
    );
    assert_eq!(
        seat.refresh(verified(EXP), EXP - 800),
        (RefreshEffect::Unextended, None)
    );
    assert_eq!(seat, settled);
}

#[test]
fn expiry_labels_are_a_fixed_set() {
    let labels = [
        ExpiryLabel::Never,
        ExpiryLabel::Refreshed,
        ExpiryLabel::KeysUnavailable,
    ]
    .map(ExpiryLabel::as_str);
    assert_eq!(labels, ["never", "refreshed", "keys_unavailable"]);
}
