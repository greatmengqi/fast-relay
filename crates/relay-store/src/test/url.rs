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
fn accepts_the_documented_schemes_and_plain_paths() {
    assert_eq!(
        DatabaseTarget::parse("postgres://relay:pw@db/fast_relay").unwrap(),
        DatabaseTarget::Postgres("postgres://relay:pw@db/fast_relay".into())
    );
    assert!(
        DatabaseTarget::parse(" postgresql://db/x ")
            .unwrap()
            .is_shared()
    );
    assert_eq!(
        DatabaseTarget::parse("sqlite:///var/lib/relay.sqlite").unwrap(),
        DatabaseTarget::Sqlite("/var/lib/relay.sqlite".into())
    );
    assert_eq!(
        DatabaseTarget::parse("data/relay.sqlite").unwrap(),
        DatabaseTarget::Sqlite("data/relay.sqlite".into())
    );
}

#[test]
fn a_misspelled_scheme_is_an_error_that_never_shows_the_password() {
    let error = DatabaseTarget::parse("postgress://relay:s3cret@db/fast_relay").unwrap_err();
    let message = error.to_string();
    assert!(matches!(error, StoreError::Config(_)));
    assert!(
        message.contains("postgress://relay:***@db/fast_relay"),
        "{message}"
    );
    assert!(!message.contains("s3cret"), "{message}");
}

#[test]
fn empty_locations_are_rejected() {
    assert!(DatabaseTarget::parse("").is_err());
    assert!(DatabaseTarget::parse("sqlite://").is_err());
}

#[test]
fn redaction_keeps_everything_but_the_password() {
    assert_eq!(
        redact_database_url("postgres://relay:p@ss:word@db.internal:5432/x?sslmode=require"),
        "postgres://relay:***@db.internal:5432/x?sslmode=require"
    );
    assert_eq!(redact_database_url("postgres://db/x"), "postgres://db/x");
    assert_eq!(
        redact_database_url("postgres://relay@db/x"),
        "postgres://relay:***@db/x"
    );
    assert_eq!(redact_database_url("relay.sqlite"), "relay.sqlite");
}
