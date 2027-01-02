#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use pretty_assertions::assert_eq;

fn hello(splice_id: &str) -> HandshakeFrame {
    HandshakeFrame::ClientHello {
        version: E2EE_VERSION,
        splice_id: splice_id.to_owned(),
        public_key: "00ff".to_owned(),
        mode: HandshakeMode::MuxV1,
    }
}

#[test]
fn locks_the_splice_handshake_transcripts() {
    assert_eq!(
        hex::encode(&handshake_prologue("splice_abc", HandshakeMode::MuxV1)),
        "666173742d72656c61792d6e6f6973652d78782d760101000a73706c6963655f616263"
    );
    assert_eq!(
        hex::encode(&handshake_payload("splice_abc", HandshakeMode::Raw)),
        "666173742d72656c61792d68616e647368616b652d760100000a73706c6963655f616263"
    );
}

#[test]
fn transcripts_differ_by_splice_mode_and_domain() {
    let base = handshake_prologue("splice_a", HandshakeMode::Raw);
    assert_ne!(base, handshake_prologue("splice_b", HandshakeMode::Raw));
    assert_ne!(base, handshake_prologue("splice_a", HandshakeMode::MuxV1));
    assert_ne!(base, handshake_payload("splice_a", HandshakeMode::Raw));
}

#[test]
fn frames_round_trip_and_default_to_raw_when_mode_is_absent() {
    let frame = hello("splice_a");
    assert_eq!(
        HandshakeFrame::decode(&frame.encode().unwrap()).unwrap(),
        frame
    );
    let legacy = br#"{"type":"server_hello","version":1,"splice_id":"s","public_key":"00"}"#;
    assert_eq!(
        HandshakeFrame::decode(legacy).unwrap().mode(),
        HandshakeMode::Raw
    );
}

#[test]
fn validate_rejects_other_versions_splices_and_empty_messages() {
    hello("splice_a").validate("splice_a").unwrap();
    assert!(hello("splice_a").validate("splice_b").is_err());
    let wrong_version = HandshakeFrame::ClientHello {
        version: E2EE_VERSION + 1,
        splice_id: "s".into(),
        public_key: "00".into(),
        mode: HandshakeMode::Raw,
    };
    assert!(matches!(
        wrong_version.validate("s"),
        Err(ProtoError::UnsupportedVersion { .. })
    ));
    let empty = HandshakeFrame::ClientFinish {
        version: E2EE_VERSION,
        splice_id: "s".into(),
        public_key: String::new(),
        mode: HandshakeMode::Raw,
    };
    assert!(empty.validate("s").is_err());
    assert!(HandshakeFrame::decode(b"not json").is_err());
}
