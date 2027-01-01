#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use pretty_assertions::assert_eq;

#[test]
fn accepts_valid_identifiers() {
    assert!(validate_endpoint_id("echo@dev").is_ok());
    assert!(validate_endpoint_id("svc.local-1_a:b").is_ok());
    assert!(validate_cell_id("cell-1").is_ok());
}

#[test]
fn rejects_invalid_identifiers() {
    assert!(validate_endpoint_id("").is_err());
    assert!(validate_endpoint_id("has space").is_err());
    assert!(validate_endpoint_id("slash/not/allowed").is_err());
    assert!(validate_endpoint_id(&"a".repeat(MAX_ID_LEN + 1)).is_err());
}

#[test]
fn ids_are_prefixed_and_unique() {
    let a = random_id("splice");
    let b = random_id("splice");
    assert!(a.starts_with("splice_"));
    assert_eq!(a.len(), "splice_".len() + 32);
    assert_ne!(a, b);
}
