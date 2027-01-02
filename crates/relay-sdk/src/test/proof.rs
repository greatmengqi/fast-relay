#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;

use super::*;

const ORIGIN: &str = "wss://cell-1.relay.example";
const NOW: u64 = 1_700_000_000_000;

/// What a Cell binds into a challenge, as the Cell sees it.
#[derive(Clone)]
struct CellView {
    origin: String,
    cell_id: String,
    challenge_id: String,
    nonce: [u8; HOST_PROOF_NONCE_BYTES],
    issued_at: u64,
    expires_at: u64,
    subject: String,
    endpoint_id: String,
    route_epoch: Option<u64>,
    previous_generation: Option<u64>,
}

impl CellView {
    fn new() -> Self {
        Self {
            origin: ORIGIN.to_owned(),
            cell_id: "cell-1".to_owned(),
            challenge_id: "challenge-1".to_owned(),
            nonce: [9; HOST_PROOF_NONCE_BYTES],
            issued_at: NOW,
            expires_at: NOW + 10_000,
            subject: "host-subject".to_owned(),
            endpoint_id: "ep-1".to_owned(),
            route_epoch: Some(3),
            previous_generation: None,
        }
    }

    /// Opens the Noise exchange the way a Cell does and returns its state with message 1.
    fn challenge(&self, host_public_key: [u8; 32]) -> (snow::HandshakeState, String) {
        let transcript = HostProofTranscript {
            cell_origin: &self.origin,
            cell_id: &self.cell_id,
            challenge_nonce: self.nonce,
            challenge_id: &self.challenge_id,
            issued_at_unix_ms: self.issued_at,
            expires_at_unix_ms: self.expires_at,
            subject: &self.subject,
            endpoint_id: &self.endpoint_id,
            host_public_key,
            route_epoch: self.route_epoch,
            previous_generation: self.previous_generation,
        }
        .encode();
        let mut state = snow::Builder::new(HOST_PROOF_NOISE_PATTERN.parse().unwrap())
            .remote_public_key(&host_public_key)
            .unwrap()
            .prologue(&transcript)
            .unwrap()
            .build_initiator()
            .unwrap();
        let mut buffer = [0_u8; MAX_PROOF_MESSAGE_BYTES];
        let written = state.write_message(&[], &mut buffer).unwrap();
        (state, hex::encode(&buffer[..written]))
    }
}

/// What the host knows on its own, next to what it was sent.
fn received<'a>(
    host: &'a CellView,
    sent: &'a CellView,
    message_hex: &'a str,
    nonce_hex: &'a str,
) -> Challenge<'a> {
    Challenge {
        dialled_origin: &host.origin,
        claimed_origin: &sent.origin,
        cell_id: &sent.cell_id,
        challenge_id: &sent.challenge_id,
        nonce_hex,
        issued_at_unix_ms: sent.issued_at,
        expires_at_unix_ms: sent.expires_at,
        message_hex,
        subject: &host.subject,
        endpoint_id: &host.endpoint_id,
        route_epoch: host.route_epoch,
        previous_generation: host.previous_generation,
    }
}

fn answer_to(
    cell: &CellView,
    host: &CellView,
    now: u64,
) -> (Result<String, ChallengeRefusal>, snow::HandshakeState) {
    let identity = HostIdentity::generate().unwrap();
    let (state, message) = cell.challenge(identity.public_key_bytes());
    let nonce = hex::encode(&cell.nonce);
    (
        answer(&identity, &received(host, cell, &message, &nonce), now),
        state,
    )
}

fn cell_accepts(mut state: snow::HandshakeState, answer_hex: &str) -> bool {
    let mut buffer = [0_u8; MAX_PROOF_MESSAGE_BYTES];
    state
        .read_message(&hex::decode(answer_hex).unwrap(), &mut buffer)
        .is_ok()
}

#[test]
fn a_host_that_holds_the_key_answers_a_challenge_the_cell_accepts() {
    let cell = CellView::new();
    let (answered, state) = answer_to(&cell, &cell, NOW + 1);
    assert!(cell_accepts(state, &answered.unwrap()));

    // The same exchange answered with another key proves nothing to the Cell.
    let identity = HostIdentity::generate().unwrap();
    let impostor = HostIdentity::generate().unwrap();
    let (state, message) = cell.challenge(identity.public_key_bytes());
    let nonce = hex::encode(&cell.nonce);
    match answer(&impostor, &received(&cell, &cell, &message, &nonce), NOW) {
        Ok(forged) => assert!(!cell_accepts(state, &forged)),
        Err(refusal) => assert_eq!(refusal, ChallengeRefusal::Malformed),
    }
}

#[test]
fn still_rejects_challenges_outside_the_allowed_skew_window() {
    let cell = CellView::new();
    let too_far_behind = cell.issued_at - MAX_CLOCK_SKEW_MS - 1;
    assert_eq!(
        answer_to(&cell, &cell, too_far_behind).0,
        Err(ChallengeRefusal::ClockSkew)
    );
    let too_far_ahead = cell.expires_at + MAX_CLOCK_SKEW_MS + 1;
    assert_eq!(
        answer_to(&cell, &cell, too_far_ahead).0,
        Err(ChallengeRefusal::ClockSkew)
    );

    // The edges of the window are still inside it.
    assert!(
        answer_to(&cell, &cell, cell.issued_at - MAX_CLOCK_SKEW_MS)
            .0
            .is_ok()
    );
    assert!(
        answer_to(&cell, &cell, cell.expires_at + MAX_CLOCK_SKEW_MS)
            .0
            .is_ok()
    );
}

#[test]
fn rejects_a_challenge_that_expires_before_it_is_issued() {
    let cell = CellView {
        expires_at: NOW - 1,
        ..CellView::new()
    };
    assert_eq!(
        answer_to(&cell, &cell, NOW).0,
        Err(ChallengeRefusal::Malformed)
    );
}

#[test]
fn refuses_a_challenge_that_names_an_origin_the_host_did_not_dial() {
    let cell = CellView {
        origin: "wss://cell-2.relay.example".to_owned(),
        ..CellView::new()
    };
    let host = CellView::new();
    assert_eq!(
        answer_to(&cell, &host, NOW).0,
        Err(ChallengeRefusal::OriginMismatch)
    );

    // A trailing slash is the same origin.
    let cell = CellView::new();
    let host = CellView {
        origin: format!("{ORIGIN}/"),
        ..CellView::new()
    };
    let (answered, state) = answer_to(&cell, &host, NOW);
    assert!(cell_accepts(state, &answered.unwrap()));
}

#[test]
fn a_challenge_relayed_from_another_cell_gets_no_usable_answer() {
    // A relay between the host and cell-1 forwards a challenge cell-2 issued,
    // with the origin rewritten to the one the host dialled.
    let other_cell = CellView {
        origin: "wss://cell-2.relay.example".to_owned(),
        ..CellView::new()
    };
    let identity = HostIdentity::generate().unwrap();
    let (state, message) = other_cell.challenge(identity.public_key_bytes());
    let host = CellView::new();
    let rewritten = CellView {
        origin: ORIGIN.to_owned(),
        ..other_cell.clone()
    };
    let nonce = hex::encode(&rewritten.nonce);
    match answer(
        &identity,
        &received(&host, &rewritten, &message, &nonce),
        NOW,
    ) {
        Ok(relayed) => assert!(!cell_accepts(state, &relayed)),
        Err(refusal) => assert_eq!(refusal, ChallengeRefusal::Malformed),
    }
}

#[test]
fn the_answer_is_bound_to_everything_the_host_knows_about_the_connection() {
    let cell = CellView::new();
    let differing = [
        CellView {
            subject: "another-subject".to_owned(),
            ..CellView::new()
        },
        CellView {
            endpoint_id: "ep-2".to_owned(),
            ..CellView::new()
        },
        CellView {
            route_epoch: Some(4),
            ..CellView::new()
        },
        CellView {
            route_epoch: None,
            ..CellView::new()
        },
        CellView {
            previous_generation: Some(1),
            ..CellView::new()
        },
    ];
    for host in differing {
        match answer_to(&cell, &host, NOW) {
            (Ok(answered), state) => assert!(!cell_accepts(state, &answered)),
            (Err(refusal), _) => assert_eq!(refusal, ChallengeRefusal::Malformed),
        }
    }
}

#[test]
fn a_malformed_nonce_or_message_is_refused_as_malformed() {
    let cell = CellView::new();
    let identity = HostIdentity::generate().unwrap();
    let (_state, message) = cell.challenge(identity.public_key_bytes());
    let nonce = hex::encode(&cell.nonce);
    for (message_hex, nonce_hex) in [
        ("zz", nonce.as_str()),
        (message.as_str(), "abcd"),
        ("", nonce.as_str()),
        (message.as_str(), ""),
    ] {
        assert_eq!(
            answer(
                &identity,
                &received(&cell, &cell, message_hex, nonce_hex),
                NOW
            ),
            Err(ChallengeRefusal::Malformed)
        );
    }
}

#[test]
fn each_refusal_has_the_reason_the_cell_counts() {
    assert_eq!(
        ChallengeRefusal::OriginMismatch.reason(),
        "invalid host challenge: origin_mismatch"
    );
    assert_eq!(
        ChallengeRefusal::ClockSkew.reason(),
        "invalid host challenge: clock_skew"
    );
    assert_eq!(
        ChallengeRefusal::Malformed.reason(),
        "invalid host challenge: malformed"
    );
}
