#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use base64::Engine;

const MAX: usize = 4096;

fn b64(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

#[test]
fn decodes_bounded_base64url_headers_and_rejects_malformed_or_oversized_payloads() {
    let json = br#"{"type":"e2ee_hello","v":2}"#;
    assert_eq!(
        decode_base64url_bounded(Some(&b64(json)), MAX).as_deref(),
        Some(&json[..])
    );
    assert_eq!(decode_base64url_bounded(None, MAX), None);
    assert_eq!(decode_base64url_bounded(Some(""), MAX), None);
    assert_eq!(
        decode_base64url_bounded(Some("not+valid/base64url="), MAX),
        None
    );
    assert_eq!(decode_base64url_bounded(Some("a"), MAX), None);
    let oversized = b64(&vec![0x61; MAX + 1]);
    assert_eq!(decode_base64url_bounded(Some(&oversized), MAX), None);
    assert!(decode_base64url_bounded(Some(&b64(&vec![0x61; MAX])), MAX).is_some());
}

#[test]
fn bearer_header_is_case_insensitive_and_requires_a_token() {
    let token = "A".repeat(43);
    assert_eq!(
        bearer_token(Some(&format!("Bearer {token}"))),
        Some(token.as_str())
    );
    assert_eq!(
        bearer_token(Some(&format!("bearer {token}"))),
        Some(token.as_str())
    );
    assert_eq!(
        bearer_token(Some(&format!("  Bearer   {token} "))),
        Some(token.as_str())
    );
    assert_eq!(bearer_token(Some(&token)), None);
    assert_eq!(bearer_token(Some("Bearer ")), None);
    assert_eq!(bearer_token(Some("Basic abc")), None);
    assert_eq!(bearer_token(Some("Bearer a b")), None);
    assert_eq!(bearer_token(None), None);
}

#[test]
fn tickets_are_random_round_trip_and_never_print_their_bytes() {
    let ticket = ConnTicket::generate();
    assert_ne!(ticket, ConnTicket::generate());
    let encoded = ticket.encode();
    assert_eq!(encoded.len(), 43);
    assert_eq!(ConnTicket::parse(&encoded), Some(ticket.clone()));
    assert_eq!(format!("{ticket:?}"), "ConnTicket(..)");
    let json = serde_json::to_string(&ticket).unwrap();
    assert_eq!(serde_json::from_str::<ConnTicket>(&json).unwrap(), ticket);
}

#[test]
fn tickets_of_the_wrong_size_or_alphabet_are_rejected() {
    assert_eq!(ConnTicket::parse(&b64(&[1; 31])), None);
    assert_eq!(ConnTicket::parse(&b64(&[1; 33])), None);
    assert_eq!(ConnTicket::parse(&format!("{}=", b64(&[1; 32]))), None);
    assert!(serde_json::from_str::<ConnTicket>("\"short\"").is_err());
}
