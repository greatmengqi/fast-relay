#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use pretty_assertions::assert_eq;

fn key_hex() -> String {
    hex::encode(&[7_u8; X25519_PUBLIC_KEY_BYTES])
}

#[test]
fn handshake_frames_roundtrip() {
    let client = HandshakeFrame::ClientHello {
        version: E2EE_VERSION,
        splice_id: "splice_1".into(),
        public_key: key_hex(),
        mode: HandshakeMode::Raw,
    };
    let bytes = client.encode().unwrap();
    let decoded = HandshakeFrame::decode(&bytes).unwrap();
    assert_eq!(decoded, client);
    decoded.validate("splice_1").unwrap();
    assert_eq!(
        decoded.public_key_bytes().unwrap(),
        [7_u8; X25519_PUBLIC_KEY_BYTES]
    );

    let server = HandshakeFrame::ServerHello {
        version: E2EE_VERSION,
        splice_id: "splice_1".into(),
        public_key: key_hex(),
        mode: HandshakeMode::Raw,
    };
    let roundtrip = HandshakeFrame::decode(&server.encode().unwrap()).unwrap();
    assert_eq!(roundtrip, server);
    assert_eq!(roundtrip.splice_id(), "splice_1");
}

#[test]
fn rejects_bad_handshake_frames() {
    let wrong_version = HandshakeFrame::ClientHello {
        version: 2,
        splice_id: "splice_1".into(),
        public_key: key_hex(),
        mode: HandshakeMode::Raw,
    };
    assert!(wrong_version.validate("splice_1").is_err());

    let wrong_splice = HandshakeFrame::ServerHello {
        version: E2EE_VERSION,
        splice_id: "other".into(),
        public_key: key_hex(),
        mode: HandshakeMode::Raw,
    };
    assert!(wrong_splice.validate("splice_1").is_err());

    let empty_message = HandshakeFrame::ClientHello {
        version: E2EE_VERSION,
        splice_id: "splice_1".into(),
        public_key: String::new(),
        mode: HandshakeMode::Raw,
    };
    assert!(empty_message.validate("splice_1").is_err());

    let bad_hex = HandshakeFrame::ClientHello {
        version: E2EE_VERSION,
        splice_id: "splice_1".into(),
        public_key: "zzzz".into(),
        mode: HandshakeMode::Raw,
    };
    assert!(bad_hex.validate("splice_1").is_err());

    assert!(HandshakeFrame::decode(b"not json").is_err());
    assert!(HandshakeFrame::decode(br#"{"type":"nope"}"#).is_err());
}

#[test]
fn json_tags_are_stable() {
    let value = serde_json::to_value(HandshakeFrame::ClientHello {
        version: E2EE_VERSION,
        splice_id: "s".into(),
        public_key: key_hex(),
        mode: HandshakeMode::MuxV1,
    })
    .unwrap();
    assert_eq!(value["type"], "client_hello");
    assert_eq!(value["version"], 1);
    assert_eq!(value["mode"], "mux_v1");
}

#[test]
fn legacy_handshake_without_mode_defaults_to_raw() {
    let legacy = br#"{"type":"client_hello","version":1,"splice_id":"splice_old","public_key":"0707070707070707070707070707070707070707070707070707070707070707"}"#;
    let decoded = HandshakeFrame::decode(legacy).unwrap();
    assert_eq!(decoded.mode(), HandshakeMode::Raw);
    assert_eq!(decoded.splice_id(), "splice_old");
    decoded.validate("splice_old").unwrap();

    let mux = HandshakeFrame::ServerHello {
        version: E2EE_VERSION,
        splice_id: "splice_old".into(),
        public_key: key_hex(),
        mode: HandshakeMode::MuxV1,
    };
    assert_eq!(mux.mode(), HandshakeMode::MuxV1);
    assert_ne!(HandshakeMode::Raw.tag(), HandshakeMode::MuxV1.tag());
}

#[test]
fn client_finish_and_prologue_roundtrip() {
    let finish = HandshakeFrame::ClientFinish {
        version: E2EE_VERSION,
        splice_id: "splice_1".into(),
        public_key: key_hex(),
        mode: HandshakeMode::MuxV1,
    };
    let decoded = HandshakeFrame::decode(&finish.encode().unwrap()).unwrap();
    assert_eq!(decoded, finish);
    decoded.validate("splice_1").unwrap();
    assert_eq!(decoded.mode(), HandshakeMode::MuxV1);

    let raw = handshake_prologue("splice_1", HandshakeMode::Raw);
    let mux = handshake_prologue("splice_1", HandshakeMode::MuxV1);
    let other = handshake_prologue("splice_2", HandshakeMode::Raw);
    assert_ne!(raw, mux);
    assert_ne!(raw, other);
    assert!(raw.windows(8).any(|window| window == b"splice_1"));
    assert_ne!(
        handshake_payload("splice_1", HandshakeMode::Raw),
        handshake_payload("splice_1", HandshakeMode::MuxV1)
    );
}
