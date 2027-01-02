//! Pure rules of the Cell admission selector.
//!
//! The selector names, for every known Cell, which hosts it may be given. It
//! changes only through compare-and-set on its generation, each change is
//! recorded under an attempt id so a caller that lost the answer can find out
//! what happened, and a Cell retired to `existing_only` after the first
//! operator change is never opened again.

use std::collections::BTreeSet;

use relay_proto::{AdmissionMembership, AdmissionSelectorView, CellAdmissionState};
use sha2::{Digest, Sha256};

use crate::models::{AdmissionChange, IntentState};

/// Why a selector operation was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AdmissionError {
    /// The attempt id is not 8..=128 characters of `[A-Za-z0-9_-]`.
    #[error("invalid_admission_selector_attempt")]
    InvalidAttempt,
    /// A change at generation 0 must name the membership it read.
    #[error("admission_selector_membership_fingerprint_required")]
    FingerprintRequired,
    /// The selector no longer has the membership the caller read.
    #[error("admission_selector_membership_mismatch")]
    MembershipMismatch,
    /// The selector is at another generation.
    #[error("admission_selector_generation_mismatch")]
    GenerationMismatch,
    /// The attempt id was already used for a different change.
    #[error("admission_selector_attempt_mismatch")]
    AttemptMismatch,
    /// The membership does not list exactly the known Cells.
    #[error("admission_selector_incomplete_membership")]
    IncompleteMembership,
    /// The change would reopen a Cell retired to `existing_only`.
    #[error("admission_selector_legacy_reenable")]
    LegacyReenable,
    /// The selector and the Cells' admission states disagree.
    #[error("admission_selector_membership_drift")]
    MembershipDrift,
    /// Per-Cell admission can no longer be set directly.
    #[error("admission_selector_boundary_active")]
    BoundaryActive,
    /// Cells can be added this way only after the first operator change.
    #[error("admission_selector_boundary_required")]
    BoundaryRequired,
    /// A Cell to add is already known.
    #[error("admission_selector_cell_exists")]
    CellExists,
    /// No such Cell.
    #[error("cell_not_found")]
    CellNotFound,
}

/// The selector row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selector {
    /// Number of committed operator changes.
    pub generation: u64,
    /// Attempt that produced this generation.
    pub attempt_id: Option<String>,
    /// Membership in force.
    pub membership: AdmissionMembership,
}

impl Selector {
    /// Wire view of the selector.
    #[must_use]
    pub fn view(&self) -> AdmissionSelectorView {
        AdmissionSelectorView {
            generation: self.generation,
            attempt_id: self.attempt_id.clone(),
            membership_sha256: fingerprint(&self.membership),
            membership: self.membership.clone(),
        }
    }
}

/// A recorded attempt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Intent {
    /// Idempotency key.
    pub attempt_id: String,
    /// Generation the attempt read.
    pub expected_generation: u64,
    /// Membership the attempt read.
    pub previous_membership: AdmissionMembership,
    /// Membership the attempt installs.
    pub membership: AdmissionMembership,
    /// `true` for an attempt that adds Cells.
    pub adds_cells: bool,
}

/// Sorts and de-duplicates every list of a membership.
#[must_use]
pub fn normalize(membership: &AdmissionMembership) -> AdmissionMembership {
    let sorted = |cells: &[String]| -> Vec<String> {
        cells
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    };
    AdmissionMembership {
        existing_only: sorted(&membership.existing_only),
        migration_only: sorted(&membership.migration_only),
        general: sorted(&membership.general),
    }
}

/// Canonical text of a membership, used for storage and fingerprints.
#[must_use]
pub fn encode(membership: &AdmissionMembership) -> String {
    let normalized = normalize(membership);
    let list = |cells: &[String]| {
        cells
            .iter()
            .map(|cell| format!("\"{cell}\""))
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "{{\"existing_only\":[{}],\"migration_only\":[{}],\"general\":[{}]}}",
        list(&normalized.existing_only),
        list(&normalized.migration_only),
        list(&normalized.general)
    )
}

/// Parses the canonical text of a membership.
#[must_use]
pub fn decode(encoded: &str) -> Option<AdmissionMembership> {
    serde_json::from_str(encoded)
        .ok()
        .map(|membership| normalize(&membership))
}

/// SHA-256 (lowercase hex) of a membership's canonical text.
#[must_use]
pub fn fingerprint(membership: &AdmissionMembership) -> String {
    relay_proto::hex::encode(&Sha256::digest(encode(membership).as_bytes()))
}

/// Builds the membership implied by each Cell's own admission state.
#[must_use]
pub fn membership_of(cells: &[(String, CellAdmissionState)]) -> AdmissionMembership {
    let mut membership = AdmissionMembership::default();
    for (cell_id, state) in cells {
        match state {
            CellAdmissionState::General => membership.general.push(cell_id.clone()),
            CellAdmissionState::ExistingOnly => membership.existing_only.push(cell_id.clone()),
            CellAdmissionState::MigrationOnly => membership.migration_only.push(cell_id.clone()),
        }
    }
    normalize(&membership)
}

/// Every (Cell, state) pair a membership assigns.
#[must_use]
pub fn states_of(membership: &AdmissionMembership) -> Vec<(String, CellAdmissionState)> {
    [
        (&membership.existing_only, CellAdmissionState::ExistingOnly),
        (
            &membership.migration_only,
            CellAdmissionState::MigrationOnly,
        ),
        (&membership.general, CellAdmissionState::General),
    ]
    .into_iter()
    .flat_map(|(cells, state)| cells.iter().map(move |cell| (cell.clone(), state)))
    .collect()
}

/// Validates the caller-supplied parts of a change.
///
/// # Errors
/// Returns [`AdmissionError::InvalidAttempt`] or [`AdmissionError::FingerprintRequired`].
pub fn validate_change(change: &AdmissionChange) -> Result<(), AdmissionError> {
    validate_attempt(&change.attempt_id)?;
    if change.expected_generation == 0 && change.expected_membership_sha256.is_none() {
        return Err(AdmissionError::FingerprintRequired);
    }
    Ok(())
}

/// Validates an attempt id.
///
/// # Errors
/// Returns [`AdmissionError::InvalidAttempt`].
pub fn validate_attempt(attempt_id: &str) -> Result<(), AdmissionError> {
    let valid = (8..=128).contains(&attempt_id.len())
        && attempt_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'));
    if valid {
        Ok(())
    } else {
        Err(AdmissionError::InvalidAttempt)
    }
}

fn require_exact(
    known_cells: &[String],
    membership: &AdmissionMembership,
) -> Result<(), AdmissionError> {
    let mut listed: Vec<&String> = membership
        .existing_only
        .iter()
        .chain(&membership.migration_only)
        .chain(&membership.general)
        .collect();
    listed.sort();
    let mut known: Vec<&String> = known_cells.iter().collect();
    known.sort();
    if listed == known {
        Ok(())
    } else {
        Err(AdmissionError::IncompleteMembership)
    }
}

fn require_fingerprint(selector: &Selector, expected: Option<&str>) -> Result<(), AdmissionError> {
    match expected {
        Some(expected) if fingerprint(&selector.membership) != expected => {
            Err(AdmissionError::MembershipMismatch)
        }
        Some(_) | None => Ok(()),
    }
}

/// Decides whether an attempt may be recorded.
///
/// Returns `Ok(Some(intent))` for a new attempt and `Ok(None)` when the same
/// attempt was recorded before.
///
/// # Errors
/// Returns why the attempt may not be recorded.
pub fn decide_intent(
    known_cells: &[String],
    selector: &Selector,
    existing: Option<&Intent>,
    change: &AdmissionChange,
) -> Result<Option<Intent>, AdmissionError> {
    let membership = normalize(&change.membership);
    require_exact(known_cells, &membership)?;
    if let Some(existing) = existing {
        let same = !existing.adds_cells
            && existing.expected_generation == change.expected_generation
            && existing.membership == membership
            && change
                .expected_membership_sha256
                .as_deref()
                .is_none_or(|expected| fingerprint(&existing.previous_membership) == expected);
        return if same {
            Ok(None)
        } else {
            Err(AdmissionError::AttemptMismatch)
        };
    }
    require_fingerprint(selector, change.expected_membership_sha256.as_deref())?;
    Ok(Some(Intent {
        attempt_id: change.attempt_id.clone(),
        expected_generation: change.expected_generation,
        previous_membership: selector.membership.clone(),
        membership,
        adds_cells: false,
    }))
}

/// Decides the compare-and-set itself.
///
/// Returns `Ok(None)` when this attempt is already in force, otherwise the
/// selector to install.
///
/// # Errors
/// Returns why the selector may not change.
pub fn decide_apply(
    known_cells: &[(String, CellAdmissionState)],
    selector: &Selector,
    change: &AdmissionChange,
) -> Result<Option<Selector>, AdmissionError> {
    let membership = normalize(&change.membership);
    let cell_ids: Vec<String> = known_cells.iter().map(|(cell, _)| cell.clone()).collect();
    require_exact(&cell_ids, &membership)?;
    let intended = change.expected_generation.saturating_add(1);
    if selector.generation == intended
        && selector.attempt_id.as_deref() == Some(change.attempt_id.as_str())
        && selector.membership == membership
    {
        return Ok(None);
    }
    if selector.generation != change.expected_generation {
        return Err(AdmissionError::GenerationMismatch);
    }
    require_fingerprint(selector, change.expected_membership_sha256.as_deref())?;
    if membership_of(known_cells) != selector.membership {
        return Err(AdmissionError::MembershipDrift);
    }
    if selector.generation > 0 {
        let reopened: BTreeSet<&String> = membership
            .migration_only
            .iter()
            .chain(&membership.general)
            .collect();
        if selector
            .membership
            .existing_only
            .iter()
            .any(|cell| reopened.contains(cell))
        {
            return Err(AdmissionError::LegacyReenable);
        }
    }
    Ok(Some(Selector {
        generation: intended,
        attempt_id: Some(change.attempt_id.clone()),
        membership,
    }))
}

/// Decides the selector after admitting new `migration_only` Cells.
///
/// Returns `Ok(None)` when `recorded` shows this attempt already ran.
///
/// # Errors
/// Returns why the Cells may not be added.
pub fn decide_add_cells(
    known_cells: &[String],
    selector: &Selector,
    recorded: Option<&Intent>,
    attempt_id: &str,
    expected_generation: u64,
    new_cells: &[String],
) -> Result<Option<Selector>, AdmissionError> {
    validate_attempt(attempt_id)?;
    let mut membership = selector.membership.clone();
    membership.migration_only.extend(new_cells.iter().cloned());
    let membership = normalize(&membership);
    if let Some(recorded) = recorded {
        let wanted: BTreeSet<&String> = new_cells.iter().collect();
        let added: BTreeSet<&String> = recorded
            .membership
            .migration_only
            .iter()
            .filter(|cell| !recorded.previous_membership.migration_only.contains(cell))
            .collect();
        let same = recorded.adds_cells
            && recorded.expected_generation == expected_generation
            && added == wanted;
        return if same {
            Ok(None)
        } else {
            Err(AdmissionError::AttemptMismatch)
        };
    }
    if selector.generation == 0 {
        return Err(AdmissionError::BoundaryRequired);
    }
    if selector.generation != expected_generation {
        return Err(AdmissionError::GenerationMismatch);
    }
    if new_cells.is_empty() || new_cells.iter().any(|cell| known_cells.contains(cell)) {
        return Err(AdmissionError::CellExists);
    }
    Ok(Some(Selector {
        generation: expected_generation.saturating_add(1),
        attempt_id: Some(attempt_id.to_owned()),
        membership,
    }))
}

/// Where a recorded attempt stands against the current selector.
#[must_use]
pub fn intent_state(selector: &Selector, intent: &Intent) -> IntentState {
    let committed = selector.generation == intent.expected_generation.saturating_add(1)
        && selector.attempt_id.as_deref() == Some(intent.attempt_id.as_str())
        && selector.membership == intent.membership;
    let unchanged = selector.generation == intent.expected_generation
        && selector.membership == intent.previous_membership;
    match (committed, unchanged) {
        (true, _) => IntentState::Committed,
        (false, true) => IntentState::Unchanged,
        (false, false) => IntentState::Diverged,
    }
}

#[cfg(test)]
#[path = "test/admission.rs"]
mod tests;
