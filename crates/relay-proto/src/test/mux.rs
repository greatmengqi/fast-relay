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
fn every_frame_kind_round_trips() {
    for frame in [
        MuxFrame::Open { stream_id: 1 },
        MuxFrame::Data {
            stream_id: 3,
            payload: vec![1, 2, 3],
        },
        MuxFrame::Data {
            stream_id: 3,
            payload: vec![9; MAX_MUX_DATA_PAYLOAD_BYTES],
        },
        MuxFrame::Fin { stream_id: 5 },
        MuxFrame::Reset {
            stream_id: 7,
            code: ResetCode::StreamLimitExceeded,
        },
        MuxFrame::WindowUpdate {
            stream_id: 9,
            increment: 4096,
        },
        MuxFrame::GoAway { last_stream_id: 11 },
    ] {
        let bytes = frame.encode().unwrap();
        assert!(bytes.len() <= MAX_MUX_FRAME_BYTES);
        assert_eq!(MuxFrame::decode(&bytes).unwrap(), frame);
    }
}

#[test]
fn encode_rejects_frames_that_break_an_invariant() {
    assert!(MuxFrame::Open { stream_id: 0 }.encode().is_err());
    assert!(
        MuxFrame::Data {
            stream_id: 1,
            payload: Vec::new()
        }
        .encode()
        .is_err()
    );
    assert!(
        MuxFrame::Data {
            stream_id: 1,
            payload: vec![0; MAX_MUX_DATA_PAYLOAD_BYTES + 1]
        }
        .encode()
        .is_err()
    );
    assert!(
        MuxFrame::WindowUpdate {
            stream_id: 1,
            increment: 0
        }
        .encode()
        .is_err()
    );
}

fn raw(kind: u8, stream_id: u32, arg: u32, declared: u32, payload: &[u8]) -> Vec<u8> {
    let mut bytes = vec![kind];
    bytes.extend_from_slice(&stream_id.to_be_bytes());
    bytes.extend_from_slice(&arg.to_be_bytes());
    bytes.extend_from_slice(&declared.to_be_bytes());
    bytes.extend_from_slice(payload);
    bytes
}

#[test]
fn decode_rejects_truncated_oversized_and_inconsistent_frames() {
    assert!(MuxFrame::decode(&[]).is_err());
    assert!(MuxFrame::decode(&[KIND_OPEN; MUX_HEADER_BYTES - 1]).is_err());
    assert!(MuxFrame::decode(&vec![KIND_DATA; MAX_MUX_FRAME_BYTES + 1]).is_err());
    assert!(MuxFrame::decode(&raw(KIND_DATA, 1, 0, 5, b"abc")).is_err());
    assert!(MuxFrame::decode(&raw(KIND_DATA, 1, 0, 3, b"abcd")).is_err());
    assert!(MuxFrame::decode(&raw(99, 1, 0, 0, b"")).is_err());
    assert!(MuxFrame::decode(&raw(KIND_OPEN, 1, 1, 0, b"")).is_err());
    assert!(MuxFrame::decode(&raw(KIND_FIN, 1, 0, 1, b"x")).is_err());
    assert!(MuxFrame::decode(&raw(KIND_RESET, 1, 42, 0, b"")).is_err());
    assert!(MuxFrame::decode(&raw(KIND_GOAWAY, 1, 0, 0, b"")).is_err());
    assert!(MuxFrame::decode(&raw(KIND_DATA, 0, 0, 1, b"x")).is_err());
    assert!(MuxFrame::decode(&raw(KIND_DATA, 1, 7, 1, b"x")).is_err());
}

#[test]
fn reset_codes_map_both_ways() {
    for code in [
        ResetCode::Cancelled,
        ResetCode::ProtocolError,
        ResetCode::FlowControlError,
        ResetCode::StreamLimitExceeded,
        ResetCode::SessionClosed,
        ResetCode::InternalError,
    ] {
        assert_eq!(ResetCode::from_u32(code.as_u32()).unwrap(), code);
    }
    assert!(ResetCode::from_u32(6).is_err());
}
