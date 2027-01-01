#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;

use super::*;

fn handshake(splice_id: &str, mode: HandshakeMode) -> (E2eeSession, E2eeSession, HostIdentity) {
    let identity = HostIdentity::generate().expect("identity");
    let (dialer, hello) = DialerHandshake::start(splice_id, mode).expect("dialer start");
    let (host, reply) = HostHandshake::start(&identity, &hello, splice_id).expect("host start");
    let (dialer, finish) = dialer
        .handle_server_hello(&reply, &HostIdentityPin::Unpinned)
        .expect("server hello");
    let server = host.handle_client_finish(&finish).expect("client finish");
    let client = dialer.into_session().expect("client session");
    (client, server, identity)
}

#[test]
fn round_trip_both_directions() {
    let (mut client, mut server, _identity) = handshake("splice_test_1", HandshakeMode::Raw);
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
    let (mut client, mut server, _identity) = handshake("splice_tamper", HandshakeMode::Raw);
    let record = client.seal(b"first").expect("seal");
    let mut tampered = record.clone();
    tampered[0] ^= 0xff;
    assert!(matches!(server.open(&tampered), Err(SdkError::Crypto(_))));
    let opened = server.open(&record).expect("valid record still opens");
    assert_eq!(opened, b"first");
}

#[test]
fn out_of_order_records_fail() {
    let (mut client, mut server, _identity) = handshake("splice_order", HandshakeMode::Raw);
    let first = client.seal(b"one").expect("seal one");
    let second = client.seal(b"two").expect("seal two");
    assert!(matches!(server.open(&second), Err(SdkError::Crypto(_))));
    assert_eq!(server.open(&first).expect("first"), b"one");
    assert_eq!(server.open(&second).expect("second"), b"two");
}

#[test]
fn pinned_host_key_success_and_mismatch() {
    let identity = HostIdentity::generate().expect("identity");
    let other = HostIdentity::generate().expect("other identity");
    let splice_id = "splice_pin";
    let (dialer, hello) = DialerHandshake::start(splice_id, HandshakeMode::MuxV1).expect("start");
    let (host, reply) = HostHandshake::start(&identity, &hello, splice_id).expect("host");
    let good_pin = HostIdentityPin::Pinned(identity.public_key_bytes());
    let (dialer, finish) = dialer
        .handle_server_hello(&reply, &good_pin)
        .expect("matching pin accepts");
    let _server = host.handle_client_finish(&finish).expect("finish");
    let _client = dialer.into_session().expect("session");

    let (dialer, hello) = DialerHandshake::start(splice_id, HandshakeMode::Raw).expect("start");
    let (host, reply) = HostHandshake::start(&identity, &hello, splice_id).expect("host");
    let wrong_pin = HostIdentityPin::Pinned(other.public_key_bytes());
    let error = dialer
        .handle_server_hello(&reply, &wrong_pin)
        .expect_err("mismatched pin must fail");
    assert!(matches!(error, SdkError::HostKeyMismatch { .. }));
    drop(host);
}

#[test]
fn splice_id_and_frame_kind_mismatch_are_rejected() {
    let identity = HostIdentity::generate().expect("identity");
    let (dialer, hello) = DialerHandshake::start("splice_a", HandshakeMode::Raw).expect("start");
    let error = HostHandshake::start(&identity, &hello, "splice_b").expect_err("mismatch");
    assert!(matches!(error, SdkError::Handshake(_)));

    let (host, mut reply) = HostHandshake::start(&identity, &hello, "splice_a").expect("host");
    match &mut reply {
        HandshakeFrame::ServerHello { splice_id, .. } => *splice_id = "splice_b".to_owned(),
        HandshakeFrame::ClientHello { .. } | HandshakeFrame::ClientFinish { .. } => {
            panic!("expected ServerHello")
        }
    }
    let error = dialer
        .handle_server_hello(&reply, &HostIdentityPin::Unpinned)
        .expect_err("mismatch must fail");
    assert!(matches!(error, SdkError::Handshake(_)));
    drop(host);
}

#[test]
fn wrong_frame_kind_is_rejected() {
    let (dialer, hello) =
        DialerHandshake::start("splice_wrong", HandshakeMode::Raw).expect("start");
    let error = dialer
        .handle_server_hello(&hello, &HostIdentityPin::Unpinned)
        .expect_err("client hello is not server hello");
    assert!(matches!(error, SdkError::Handshake(_)));
}

#[test]
fn oversized_and_empty_plaintext_are_rejected() {
    let (mut client, _server, _identity) = handshake("splice_size", HandshakeMode::Raw);
    let oversized = vec![0_u8; MAX_PLAINTEXT_CHUNK_BYTES + 1];
    assert!(matches!(client.seal(&oversized), Err(SdkError::Crypto(_))));
    let empty: &[u8] = &[];
    assert!(matches!(client.seal(empty), Err(SdkError::Crypto(_))));
}

#[test]
fn max_size_chunk_fits_frame_bound() {
    let (mut client, mut server, _identity) = handshake("splice_max", HandshakeMode::MuxV1);
    let payload = vec![0x5a_u8; MAX_PLAINTEXT_CHUNK_BYTES];
    let record = client.seal(&payload).expect("seal max chunk");
    assert!(record.len() <= MAX_SPLICE_FRAME_BYTES);
    assert_eq!(
        server.open(&record).expect("open max chunk").len(),
        payload.len()
    );
}

#[test]
fn handshake_frames_serialize_on_the_wire() {
    let (_dialer, hello) =
        DialerHandshake::start("splice_wire", HandshakeMode::MuxV1).expect("start");
    let encoded = hello.encode().expect("encode");
    let decoded = HandshakeFrame::decode(&encoded).expect("decode");
    assert_eq!(decoded, hello);
    assert_eq!(decoded.splice_id(), "splice_wire");
    assert_eq!(decoded.mode(), HandshakeMode::MuxV1);
    assert!(
        decoded.message_bytes().expect("message").len()
            > relay_proto::e2ee::X25519_PUBLIC_KEY_BYTES
    );
}

#[test]
fn identity_file_roundtrip() {
    let path = std::env::temp_dir().join(format!(
        "fast-relay-identity-{}.key",
        relay_proto::ids::random_id("test")
    ));
    let first = HostIdentity::load_or_create(&path).expect("create identity");
    let second = HostIdentity::load_or_create(&path).expect("load identity");
    assert_eq!(first.public_key_bytes(), second.public_key_bytes());
    assert_eq!(first.public_key_hex().len(), 64);
    assert_eq!(
        HostIdentityPin::from_hex(&first.public_key_hex()).expect("pin"),
        HostIdentityPin::Pinned(first.public_key_bytes())
    );
    std::fs::remove_file(path).expect("cleanup");
}
