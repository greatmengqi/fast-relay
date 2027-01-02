#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use pretty_assertions::assert_eq;

fn transcript() -> HostProofTranscript<'static> {
    HostProofTranscript {
        cell_origin: "wss://cell.example.test",
        cell_id: "cell-1",
        challenge_nonce: [4; HOST_PROOF_NONCE_BYTES],
        challenge_id: "challenge-1",
        issued_at_unix_ms: 1_700_000_000_000,
        expires_at_unix_ms: 1_700_000_010_000,
        subject: "host-1",
        endpoint_id: "demo@host",
        host_public_key: [2; 32],
        route_epoch: Some(7),
        previous_generation: Some(6),
    }
}

#[test]
fn locks_the_complete_host_key_possession_transcript() {
    assert_eq!(
        URL_SAFE_NO_PAD.encode(transcript().encode()),
        "AAAACHByb3RvY29sAAAAGGZhc3QtcmVsYXktaG9zdC1wcm9vZi92MQAAAAd2ZXJzaW9uAAAAAQEAAAAKY2VsbE9yaWdpbgAAABd3c3M6Ly9jZWxsLmV4YW1wbGUudGVzdAAAAAZjZWxsSWQAAAAGY2VsbC0xAAAADmNoYWxsZW5nZU5vbmNlAAAAGAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAAAAAtjaGFsbGVuZ2VJZAAAAAtjaGFsbGVuZ2UtMQAAAAhpc3N1ZWRBdAAAAAgAAAGLz-VoAAAAAAlleHBpcmVzQXQAAAAIAAABi8_ljxAAAAAHc3ViamVjdAAAAAZob3N0LTEAAAAKZW5kcG9pbnRJZAAAAAlkZW1vQGhvc3QAAAANaG9zdFB1YmxpY0tleQAAACACAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgAAAApyb3V0ZUVwb2NoAAAACAAAAAAAAAAHAAAAEnByZXZpb3VzR2VuZXJhdGlvbgAAAAgAAAAAAAAABg"
    );
}

#[test]
fn absent_optional_fields_are_encoded_as_empty_not_omitted() {
    let direct = HostProofTranscript {
        route_epoch: None,
        previous_generation: None,
        ..transcript()
    };
    assert_eq!(
        URL_SAFE_NO_PAD.encode(direct.encode()),
        "AAAACHByb3RvY29sAAAAGGZhc3QtcmVsYXktaG9zdC1wcm9vZi92MQAAAAd2ZXJzaW9uAAAAAQEAAAAKY2VsbE9yaWdpbgAAABd3c3M6Ly9jZWxsLmV4YW1wbGUudGVzdAAAAAZjZWxsSWQAAAAGY2VsbC0xAAAADmNoYWxsZW5nZU5vbmNlAAAAGAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAAAAAtjaGFsbGVuZ2VJZAAAAAtjaGFsbGVuZ2UtMQAAAAhpc3N1ZWRBdAAAAAgAAAGLz-VoAAAAAAlleHBpcmVzQXQAAAAIAAABi8_ljxAAAAAHc3ViamVjdAAAAAZob3N0LTEAAAAKZW5kcG9pbnRJZAAAAAlkZW1vQGhvc3QAAAANaG9zdFB1YmxpY0tleQAAACACAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgAAAApyb3V0ZUVwb2NoAAAAAAAAABJwcmV2aW91c0dlbmVyYXRpb24AAAAA"
    );
    // An absent epoch is not the same proof as epoch zero.
    assert_ne!(
        direct.encode(),
        HostProofTranscript {
            route_epoch: Some(0),
            ..direct.clone()
        }
        .encode()
    );
}

#[test]
fn every_bound_field_changes_the_transcript() {
    let base = transcript();
    let variants = [
        HostProofTranscript {
            cell_origin: "wss://other.example.test",
            ..base.clone()
        },
        HostProofTranscript {
            cell_id: "cell-2",
            ..base.clone()
        },
        HostProofTranscript {
            challenge_nonce: [5; HOST_PROOF_NONCE_BYTES],
            ..base.clone()
        },
        HostProofTranscript {
            challenge_id: "challenge-2",
            ..base.clone()
        },
        HostProofTranscript {
            issued_at_unix_ms: 1,
            ..base.clone()
        },
        HostProofTranscript {
            expires_at_unix_ms: 1,
            ..base.clone()
        },
        HostProofTranscript {
            subject: "host-2",
            ..base.clone()
        },
        HostProofTranscript {
            endpoint_id: "other@host",
            ..base.clone()
        },
        HostProofTranscript {
            host_public_key: [3; 32],
            ..base.clone()
        },
        HostProofTranscript {
            route_epoch: Some(8),
            ..base.clone()
        },
        HostProofTranscript {
            previous_generation: Some(7),
            ..base.clone()
        },
    ];
    for variant in variants {
        assert_ne!(variant.encode(), base.encode(), "{variant:?}");
    }
}

#[test]
fn field_boundaries_cannot_be_shifted_between_neighbours() {
    let base = transcript();
    let shifted = HostProofTranscript {
        subject: "host-1d",
        endpoint_id: "emo@host",
        ..base.clone()
    };
    assert_ne!(shifted.encode(), base.encode());
}
