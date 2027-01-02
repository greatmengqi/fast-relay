#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;

use super::*;

fn cells(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| (*id).to_owned()).collect()
}

fn membership(
    existing_only: &[&str],
    migration_only: &[&str],
    general: &[&str],
) -> AdmissionMembership {
    AdmissionMembership {
        existing_only: cells(existing_only),
        migration_only: cells(migration_only),
        general: cells(general),
    }
}

fn base() -> AdmissionMembership {
    membership(&[], &[], &["c1", "c2", "c3"])
}

fn initial() -> AdmissionMembership {
    membership(&["c1"], &["c2"], &["c3"])
}

fn selector(generation: u64, attempt: Option<&str>, membership: AdmissionMembership) -> Selector {
    Selector {
        generation,
        attempt_id: attempt.map(str::to_owned),
        membership,
    }
}

fn change(
    attempt: &str,
    expected: u64,
    fingerprinted: Option<&AdmissionMembership>,
    next: AdmissionMembership,
) -> AdmissionChange {
    AdmissionChange {
        attempt_id: attempt.to_owned(),
        expected_generation: expected,
        expected_membership_sha256: fingerprinted.map(fingerprint),
        membership: next,
    }
}

fn admitted(membership: &AdmissionMembership) -> Vec<(String, CellAdmissionState)> {
    let mut states = states_of(membership);
    states.sort_by(|a, b| a.0.cmp(&b.0));
    states
}

#[test]
fn canonical_text_and_fingerprint_ignore_order_and_duplicates() {
    let scrambled = membership(&[], &[], &["c3", "c1", "c2", "c1"]);
    assert_eq!(
        encode(&scrambled),
        r#"{"existing_only":[],"migration_only":[],"general":["c1","c2","c3"]}"#
    );
    assert_eq!(fingerprint(&scrambled), fingerprint(&base()));
    assert_eq!(decode(&encode(&initial())), Some(initial()));
    assert_eq!(membership_of(&admitted(&initial())), initial());
    assert_eq!(fingerprint(&base()).len(), 64);
}

#[test]
fn rejects_a_generation_zero_membership_change_between_intent_and_commit() {
    let inspected = base();
    let proposed = change("cutover_race_001", 0, Some(&inspected), initial());
    validate_change(&proposed).unwrap();
    let known = cells(&["c1", "c2", "c3"]);
    let intent = decide_intent(
        &known,
        &selector(0, None, inspected.clone()),
        None,
        &proposed,
    )
    .unwrap();
    assert!(intent.is_some());

    // Between the two transactions someone else changed the membership at generation 0.
    let changed = membership(&["c2"], &[], &["c1", "c3"]);
    let moved = selector(0, None, changed.clone());
    assert_eq!(
        decide_apply(&admitted(&changed), &moved, &proposed),
        Err(AdmissionError::MembershipMismatch)
    );
    assert_eq!(
        decide_intent(&known, &moved, None, &proposed),
        Err(AdmissionError::MembershipMismatch)
    );
    let unfingerprinted = change("cutover_race_001", 0, None, initial());
    assert_eq!(
        validate_change(&unfingerprinted),
        Err(AdmissionError::FingerprintRequired)
    );
}

#[test]
fn allows_only_one_compare_and_set_and_never_reopens_retired_cells() {
    let first = change("cutover_006", 0, Some(&base()), initial());
    let applied = decide_apply(&admitted(&base()), &selector(0, None, base()), &first)
        .unwrap()
        .unwrap();
    assert_eq!(applied, selector(1, Some("cutover_006"), initial()));
    // The same attempt again is a no-op, not a second change.
    assert_eq!(
        decide_apply(&admitted(&initial()), &applied, &first),
        Ok(None)
    );

    let next = membership(&["c1"], &[], &["c2", "c3"]);
    let winner = decide_apply(
        &admitted(&initial()),
        &applied,
        &change("promote_001", 1, None, next.clone()),
    )
    .unwrap()
    .unwrap();
    assert_eq!(winner.generation, 2);
    assert_eq!(
        decide_apply(
            &admitted(&next),
            &winner,
            &change("promote_002", 1, None, next.clone())
        ),
        Err(AdmissionError::GenerationMismatch)
    );
    assert_eq!(
        decide_apply(
            &admitted(&next),
            &winner,
            &change("reenable_001", 2, None, base())
        ),
        Err(AdmissionError::LegacyReenable)
    );
}

#[test]
fn a_change_must_list_exactly_the_known_cells_and_match_their_states() {
    let known = admitted(&base());
    let current = selector(0, None, base());
    for incomplete in [
        membership(&[], &[], &["c1", "c2"]),
        membership(&[], &["c9"], &["c1", "c2", "c3"]),
    ] {
        assert_eq!(
            decide_apply(
                &known,
                &current,
                &change("attempt_0001", 0, Some(&base()), incomplete)
            ),
            Err(AdmissionError::IncompleteMembership)
        );
    }
    let drifted = admitted(&membership(&["c1"], &[], &["c2", "c3"]));
    assert_eq!(
        decide_apply(
            &drifted,
            &current,
            &change("attempt_0001", 0, Some(&base()), initial())
        ),
        Err(AdmissionError::MembershipDrift)
    );
}

#[test]
fn an_attempt_id_is_bound_to_the_change_it_first_recorded() {
    let known = cells(&["c1", "c2", "c3"]);
    let current = selector(0, None, base());
    let first = change("cutover_009", 0, Some(&base()), initial());
    let recorded = decide_intent(&known, &current, None, &first)
        .unwrap()
        .unwrap();
    assert_eq!(
        decide_intent(&known, &current, Some(&recorded), &first),
        Ok(None)
    );
    let other = change(
        "cutover_009",
        0,
        Some(&base()),
        membership(&["c2"], &[], &["c1", "c3"]),
    );
    assert_eq!(
        decide_intent(&known, &current, Some(&recorded), &other),
        Err(AdmissionError::AttemptMismatch)
    );
    for bad in ["short", "has space!", &"x".repeat(129)] {
        assert_eq!(validate_attempt(bad), Err(AdmissionError::InvalidAttempt));
    }
}

#[test]
fn adds_exact_migration_only_cells_after_the_boundary_and_only_once() {
    let known = cells(&["c1", "c2", "c3"]);
    let current = selector(1, Some("cutover_008"), initial());
    let added = decide_add_cells(
        &known,
        &current,
        None,
        "add_cells_001",
        1,
        &cells(&["c5", "c4"]),
    )
    .unwrap()
    .unwrap();
    assert_eq!(
        added,
        selector(
            2,
            Some("add_cells_001"),
            membership(&["c1"], &["c2", "c4", "c5"], &["c3"])
        )
    );

    let recorded = Intent {
        attempt_id: "add_cells_001".into(),
        expected_generation: 1,
        previous_membership: initial(),
        membership: added.membership.clone(),
        adds_cells: true,
    };
    let after = cells(&["c1", "c2", "c3", "c4", "c5"]);
    assert_eq!(
        decide_add_cells(
            &after,
            &added,
            Some(&recorded),
            "add_cells_001",
            1,
            &cells(&["c4", "c5"])
        ),
        Ok(None)
    );
    assert_eq!(
        decide_add_cells(
            &after,
            &added,
            Some(&recorded),
            "add_cells_001",
            1,
            &cells(&["c6"])
        ),
        Err(AdmissionError::AttemptMismatch)
    );
    assert_eq!(
        decide_add_cells(
            &known,
            &selector(0, None, base()),
            None,
            "add_cells_002",
            0,
            &cells(&["c4"])
        ),
        Err(AdmissionError::BoundaryRequired)
    );
    assert_eq!(
        decide_add_cells(&known, &current, None, "add_cells_002", 1, &cells(&["c2"])),
        Err(AdmissionError::CellExists)
    );
    assert_eq!(
        decide_add_cells(&known, &current, None, "add_cells_002", 7, &cells(&["c4"])),
        Err(AdmissionError::GenerationMismatch)
    );
}

#[test]
fn an_attempt_reads_back_as_unchanged_committed_or_diverged() {
    let intent = Intent {
        attempt_id: "cutover_010".into(),
        expected_generation: 0,
        previous_membership: base(),
        membership: initial(),
        adds_cells: false,
    };
    assert_eq!(
        intent_state(&selector(0, None, base()), &intent),
        IntentState::Unchanged
    );
    assert_eq!(
        intent_state(&selector(1, Some("cutover_010"), initial()), &intent),
        IntentState::Committed
    );
    assert_eq!(
        intent_state(&selector(1, Some("someone_else"), initial()), &intent),
        IntentState::Diverged
    );
    assert_eq!(
        intent_state(
            &selector(0, None, membership(&["c2"], &[], &["c1", "c3"])),
            &intent
        ),
        IntentState::Diverged
    );
}
