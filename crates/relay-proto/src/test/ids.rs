#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;

#[test]
fn accepts_documented_alphabet() {
    validate_endpoint_id("demo@host-1.example:443_a").unwrap();
    validate_cell_id("cell-1").unwrap();
}

#[test]
fn rejects_empty_oversized_and_foreign_characters() {
    assert!(validate_endpoint_id("").is_err());
    assert!(validate_endpoint_id(&"a".repeat(MAX_ID_LEN + 1)).is_err());
    for bad in ["a b", "a/b", "a?b", "é", "a\nb"] {
        assert!(validate_resource_id("splice_id", bad).is_err(), "{bad:?}");
    }
}

#[test]
fn random_ids_are_prefixed_unique_and_valid() {
    let (a, b) = (random_id("splice"), random_id("splice"));
    assert!(a.starts_with("splice_"));
    assert_ne!(a, b);
    validate_resource_id("splice_id", &a).unwrap();
}
