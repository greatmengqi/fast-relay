#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;
use relay_proto::protocol::MAX_PLAINTEXT_CHUNK_BYTES;

use super::*;

const SPLICE: &str = "sp-1";

fn handshake(
    mode: HandshakeMode,
    pin: &HostIdentityPin,
    identity: &HostIdentity,
) -> Result<(E2eeSession, E2eeSession), SdkError> {
    let (dialer, hello) = DialerHandshake::start(SPLICE, mode)?;
    let (host, server_hello) = HostHandshake::start(identity, &hello, SPLICE)?;
    let (dialer, finish) = dialer.handle_server_hello(&server_hello, pin)?;
    Ok((dialer.into_session()?, host.handle_client_finish(&finish)?))
}

fn sessions(mode: HandshakeMode) -> (E2eeSession, E2eeSession) {
    let identity = HostIdentity::generate().unwrap();
    handshake(
        mode,
        &HostIdentityPin::Pinned(identity.public_key_bytes()),
        &identity,
    )
    .unwrap()
}

#[test]
fn both_sides_agree_on_keys_mode_and_splice_and_carry_data_both_ways() {
    for mode in [HandshakeMode::Raw, HandshakeMode::MuxV1] {
        let (mut dialer, mut host) = sessions(mode);
        assert_eq!((dialer.mode(), host.mode()), (mode, mode));
        assert_eq!((dialer.splice_id(), host.splice_id()), (SPLICE, SPLICE));
        let sealed = dialer.seal(b"to the host").unwrap();
        assert!(
            !sealed.windows(11).any(|window| window == b"to the host"),
            "ciphertext shows the plaintext"
        );
        assert_eq!(host.open(&sealed).unwrap(), b"to the host");
        let sealed = host.seal(b"to the dialer").unwrap();
        assert_eq!(dialer.open(&sealed).unwrap(), b"to the dialer");
    }
}

#[test]
fn a_pinned_dialer_refuses_any_other_host_key() {
    let identity = HostIdentity::generate().unwrap();
    let impostor = HostIdentity::generate().unwrap();
    let pin = HostIdentityPin::Pinned(identity.public_key_bytes());
    let error = handshake(HandshakeMode::Raw, &pin, &impostor).unwrap_err();
    let SdkError::HostKeyMismatch { expected, actual } = &error else {
        panic!("unexpected error: {error}");
    };
    assert_eq!(
        (expected.clone(), actual.clone()),
        (identity.public_key_hex(), impostor.public_key_hex())
    );
    // Without a pin the same impostor is accepted: that is what pinning is for.
    handshake(HandshakeMode::Raw, &HostIdentityPin::Unpinned, &impostor).unwrap();
}

#[test]
fn a_malformed_saved_host_key_is_rejected_before_any_connection() {
    for malformed in [
        "",
        "zz",
        "abcd",
        &"0".repeat(63),
        &"0".repeat(66),
        &format!("{}g", "0".repeat(63)),
    ] {
        assert!(
            matches!(
                HostIdentityPin::from_hex(malformed),
                Err(SdkError::Crypto(_))
            ),
            "{malformed:?}"
        );
    }
    let identity = HostIdentity::generate().unwrap();
    let pin = HostIdentityPin::from_hex(&format!(" {}\n", identity.public_key_hex())).unwrap();
    assert_eq!(pin, HostIdentityPin::Pinned(identity.public_key_bytes()));
}

#[test]
fn a_handshake_moved_to_another_splice_or_mode_fails() {
    let identity = HostIdentity::generate().unwrap();
    let (_dialer, hello) = DialerHandshake::start(SPLICE, HandshakeMode::Raw).unwrap();
    assert!(matches!(
        HostHandshake::start(&identity, &hello, "sp-2"),
        Err(SdkError::Handshake(_))
    ));

    // A relay that rewrites the mode label cannot make the two sides disagree:
    // the mode is part of the Noise prologue, so the transcript no longer matches.
    let (dialer, hello) = DialerHandshake::start(SPLICE, HandshakeMode::Raw).unwrap();
    let HandshakeFrame::ClientHello {
        version,
        splice_id,
        public_key,
        ..
    } = hello
    else {
        panic!("unexpected frame: {hello:?}");
    };
    let relabelled = HandshakeFrame::ClientHello {
        version,
        splice_id,
        public_key,
        mode: HandshakeMode::MuxV1,
    };
    let failed =
        HostHandshake::start(&identity, &relabelled, SPLICE).and_then(|(host, server_hello)| {
            let (dialer, finish) =
                dialer.handle_server_hello(&server_hello, &HostIdentityPin::Unpinned)?;
            dialer.into_session()?;
            host.handle_client_finish(&finish)
        });
    assert!(failed.is_err());
}

#[test]
fn frames_out_of_turn_are_refused() {
    let identity = HostIdentity::generate().unwrap();
    let (dialer, hello) = DialerHandshake::start(SPLICE, HandshakeMode::Raw).unwrap();
    let (host, server_hello) = HostHandshake::start(&identity, &hello, SPLICE).unwrap();
    assert!(matches!(
        HostHandshake::start(&identity, &server_hello, SPLICE),
        Err(SdkError::Handshake(_))
    ));
    assert!(matches!(
        dialer.handle_server_hello(&hello, &HostIdentityPin::Unpinned),
        Err(SdkError::Handshake(_))
    ));
    assert!(matches!(
        host.handle_client_finish(&hello),
        Err(SdkError::Handshake(_))
    ));
}

#[test]
fn a_record_that_was_altered_replayed_or_reordered_does_not_open() {
    let (mut dialer, mut host) = sessions(HandshakeMode::Raw);
    let mut altered = dialer.seal(b"first").unwrap();
    altered[0] ^= 1;
    assert!(
        host.open(&altered).is_err(),
        "an altered record was accepted"
    );

    let (mut dialer, mut host) = sessions(HandshakeMode::Raw);
    let first = dialer.seal(b"first").unwrap();
    let second = dialer.seal(b"second").unwrap();
    assert!(
        host.open(&second).is_err(),
        "a record was accepted ahead of its turn"
    );
    drop(first);

    let (mut dialer, mut host) = sessions(HandshakeMode::Raw);
    let record = dialer.seal(b"once").unwrap();
    assert_eq!(host.open(&record).unwrap(), b"once");
    assert!(
        host.open(&record).is_err(),
        "a replayed record was accepted"
    );

    let (mut other_dialer, _) = sessions(HandshakeMode::Raw);
    let foreign = other_dialer.seal(b"foreign").unwrap();
    let (_, mut host) = sessions(HandshakeMode::Raw);
    assert!(
        host.open(&foreign).is_err(),
        "a record from another session was accepted"
    );
}

#[test]
fn records_are_bounded_in_both_directions() {
    let (mut dialer, mut host) = sessions(HandshakeMode::Raw);
    let largest = vec![7_u8; MAX_PLAINTEXT_CHUNK_BYTES];
    let sealed = dialer.seal(&largest).unwrap();
    assert_eq!(host.open(&sealed).unwrap(), largest);
    assert!(
        dialer
            .seal(&vec![7_u8; MAX_PLAINTEXT_CHUNK_BYTES + 1])
            .is_err()
    );
    assert!(
        host.open(&vec![0_u8; relay_proto::MAX_SPLICE_FRAME_BYTES + 1])
            .is_err()
    );
    assert!(host.open(&[]).is_err());
}

#[test]
fn the_two_halves_of_a_session_work_independently() {
    let (dialer, host) = sessions(HandshakeMode::MuxV1);
    let (mut dialer_send, mut dialer_recv) = dialer.into_halves();
    let (mut host_send, mut host_recv) = host.into_halves();
    for round in 0..3_u8 {
        assert_eq!(
            host_recv
                .open(&dialer_send.seal(&[round]).unwrap())
                .unwrap(),
            [round]
        );
        assert_eq!(
            dialer_recv
                .open(&host_send.seal(&[round, round]).unwrap())
                .unwrap(),
            [round, round]
        );
    }
}

#[test]
fn an_identity_file_is_created_private_and_read_back_unchanged() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("nested").join("host.key");
    let created = HostIdentity::load_or_create(&path).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let loaded = HostIdentity::load_or_create(&path).unwrap();
    assert_eq!(loaded.public_key_hex(), created.public_key_hex());
    assert_eq!(loaded.secret_bytes(), created.secret_bytes());
    assert!(
        !format!("{created:?}").contains(&hex::encode(created.secret_bytes())),
        "debug output shows the secret"
    );
}

#[test]
fn a_damaged_identity_file_is_an_error_and_is_never_replaced() {
    let dir = tempfile::tempdir().unwrap();
    for damaged in ["", "\n\n", "v0\nabc\ndef\n", "v1\nnot-hex\nnot-hex\n"] {
        let path = dir.path().join("host.key");
        std::fs::write(&path, damaged).unwrap();
        assert!(
            matches!(
                HostIdentity::load_or_create(&path),
                Err(SdkError::Crypto(_))
            ),
            "{damaged:?}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            damaged,
            "the damaged file was overwritten"
        );
    }
}
