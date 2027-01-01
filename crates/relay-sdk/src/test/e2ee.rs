#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;

use super::*;

fn handshake(splice_id: &str) -> (E2eeSession, E2eeSession) {
    let client_key = EphemeralKey::generate();
    let server_key = EphemeralKey::generate();
    let client_hello = client_key.client_hello(splice_id);
    let server_hello = HandshakeFrame::ServerHello {
        version: E2EE_VERSION,
        splice_id: splice_id.to_owned(),
        public_key: server_key.public_hex(),
    };
    let client = client_key
        .derive_dialer(&server_hello, splice_id)
        .expect("client session");
    let server = server_key
        .derive_host(&client_hello, splice_id)
        .expect("host session");
    (client, server)
}

#[test]
fn round_trip_both_directions() {
    let (mut client, mut server) = handshake("splice_test_1");
    assert_eq!(client.splice_id(), "splice_test_1");
    for i in 0_u32..8 {
        let message = format!("client message {i}");
        let record = client.seal(message.as_bytes()).expect("seal");
        assert_ne!(record, message.as_bytes());
        let opened = server.open(&record).expect("open");
        assert_eq!(opened, message.as_bytes());

        let reply = format!("server reply {i}");
        let record = server.seal(reply.as_bytes()).expect("seal reply");
        let opened = client.open(&record).expect("open reply");
        assert_eq!(opened, reply.as_bytes());
    }
}

#[test]
fn tampered_ciphertext_is_rejected_without_advancing_counter() {
    let (mut client, mut server) = handshake("splice_tamper");
    let record = client.seal(b"first").expect("seal");
    let mut tampered = record.clone();
    tampered[0] ^= 0xff;
    assert!(matches!(server.open(&tampered), Err(SdkError::Crypto(_))));
    let opened = server.open(&record).expect("valid record still opens");
    assert_eq!(opened, b"first");
}

#[test]
fn out_of_order_records_fail() {
    let (mut client, mut server) = handshake("splice_order");
    let first = client.seal(b"one").expect("seal one");
    let second = client.seal(b"two").expect("seal two");
    assert!(matches!(server.open(&second), Err(SdkError::Crypto(_))));
    assert_eq!(server.open(&first).expect("first"), b"one");
    assert_eq!(server.open(&second).expect("second"), b"two");
}

#[test]
fn splice_id_mismatch_is_rejected() {
    let client_key = EphemeralKey::generate();
    let server_key = EphemeralKey::generate();
    let client_hello = client_key.client_hello("splice_a");
    let error = server_key
        .derive_host(&client_hello, "splice_b")
        .expect_err("mismatch must fail");
    assert!(matches!(error, SdkError::Handshake(_)));

    let server_hello = HandshakeFrame::ServerHello {
        version: E2EE_VERSION,
        splice_id: "splice_b".to_owned(),
        public_key: EphemeralKey::generate().public_hex(),
    };
    let error = client_key
        .derive_dialer(&server_hello, "splice_a")
        .expect_err("mismatch must fail");
    assert!(matches!(error, SdkError::Handshake(_)));
}

#[test]
fn wrong_frame_kind_is_rejected() {
    let client_key = EphemeralKey::generate();
    let wrong = HandshakeFrame::ClientHello {
        version: E2EE_VERSION,
        splice_id: "splice_wrong".to_owned(),
        public_key: client_key.public_hex(),
    };
    let error = client_key
        .derive_dialer(&wrong, "splice_wrong")
        .expect_err("client hello is not server hello");
    assert!(matches!(error, SdkError::Handshake(_)));
}

#[test]
fn low_order_public_key_is_rejected() {
    let client_key = EphemeralKey::generate();
    let all_zero = HandshakeFrame::ServerHello {
        version: E2EE_VERSION,
        splice_id: "splice_zero".to_owned(),
        public_key: "0".repeat(64),
    };
    let error = client_key
        .derive_dialer(&all_zero, "splice_zero")
        .expect_err("low-order point must fail");
    assert!(matches!(error, SdkError::Crypto(_)));
}

#[test]
fn oversized_plaintext_is_rejected() {
    let (mut client, _server) = handshake("splice_size");
    let oversized = vec![0_u8; MAX_PLAINTEXT_CHUNK_BYTES + 1];
    assert!(matches!(client.seal(&oversized), Err(SdkError::Crypto(_))));
    let empty: &[u8] = &[];
    assert!(matches!(client.seal(empty), Err(SdkError::Crypto(_))));
}

#[test]
fn handshake_frames_serialize_on_the_wire() {
    let key = EphemeralKey::generate();
    let frame = key.client_hello("splice_wire");
    let encoded = frame.encode().expect("encode");
    let decoded = HandshakeFrame::decode(&encoded).expect("decode");
    assert_eq!(decoded, frame);
    assert_eq!(decoded.splice_id(), "splice_wire");
    assert_eq!(
        decoded.public_key_bytes().expect("key"),
        key.public.as_bytes().to_owned()
    );
    if let HandshakeFrame::ClientHello { public_key, .. } = decoded {
        assert_eq!(public_key, key.public_hex());
    } else {
        panic!("expected ClientHello");
    }
}
