//! Identifier validation and random id generation.

use crate::ProtoError;
use rand_core::{OsRng, RngCore};

/// Maximum accepted length for cell, endpoint and resource identifiers.
pub const MAX_ID_LEN: usize = 128;

/// Validates an endpoint identifier: 1..=128 chars from `[A-Za-z0-9._:@-]`.
///
/// # Errors
/// Returns [`ProtoError::InvalidIdentifier`] when the identifier is empty, too
/// long or contains unsupported characters.
pub fn validate_endpoint_id(endpoint_id: &str) -> Result<(), ProtoError> {
    validate_identifier("endpoint_id", endpoint_id)
}

/// Validates a cell identifier with the same rules as endpoint identifiers.
///
/// # Errors
/// Returns [`ProtoError::InvalidIdentifier`] when the identifier is invalid.
pub fn validate_cell_id(cell_id: &str) -> Result<(), ProtoError> {
    validate_identifier("cell_id", cell_id)
}

/// Validates a generic resource identifier (splice id, lease id, subject).
///
/// # Errors
/// Returns [`ProtoError::InvalidIdentifier`] when the identifier is invalid.
pub fn validate_resource_id(kind: &str, value: &str) -> Result<(), ProtoError> {
    validate_identifier(kind, value)
}

fn validate_identifier(kind: &str, value: &str) -> Result<(), ProtoError> {
    if value.is_empty() || value.len() > MAX_ID_LEN {
        return Err(ProtoError::InvalidIdentifier {
            kind: kind.to_owned(),
            value: value.to_owned(),
            reason: format!("length must be between 1 and {MAX_ID_LEN}"),
        });
    }
    let valid = value
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-' | b':' | b'@'));
    if !valid {
        return Err(ProtoError::InvalidIdentifier {
            kind: kind.to_owned(),
            value: value.to_owned(),
            reason: "only [A-Za-z0-9._:@-] are allowed".into(),
        });
    }
    Ok(())
}

/// Generates a random resource id such as `splice_3f2a...`.
#[must_use]
pub fn random_id(prefix: &str) -> String {
    let mut bytes = [0_u8; 16];
    OsRng.fill_bytes(&mut bytes);
    format!("{prefix}_{}", crate::hex::encode(&bytes))
}

#[cfg(test)]
#[path = "test/ids.rs"]
mod tests;
