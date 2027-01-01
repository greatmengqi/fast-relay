#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use pretty_assertions::assert_eq;

fn all_frames() -> Vec<MuxFrame> {
    vec![
        MuxFrame::Open { stream_id: 1 },
        MuxFrame::Data {
            stream_id: 3,
            payload: b"hello-mux".to_vec(),
        },
        MuxFrame::Fin { stream_id: 5 },
        MuxFrame::Reset {
            stream_id: 7,
            code: ResetCode::FlowControlError,
        },
        MuxFrame::WindowUpdate {
            stream_id: 9,
            increment: 4096,
        },
        MuxFrame::GoAway { last_stream_id: 11 },
    ]
}

#[test]
fn frames_roundtrip() {
    for frame in all_frames() {
        let encoded = frame.encode().expect("encode");
        assert!(encoded.len() <= MAX_MUX_FRAME_BYTES);
        let decoded = MuxFrame::decode(&encoded).expect("decode");
        assert_eq!(decoded, frame);
    }
}

#[test]
fn data_payload_boundary_fits_max_frame() {
    let max_payload = vec![7_u8; MAX_MUX_DATA_PAYLOAD_BYTES];
    let frame = MuxFrame::Data {
        stream_id: 1,
        payload: max_payload.clone(),
    };
    let encoded = frame.encode().expect("max payload encodes");
    assert_eq!(encoded.len(), MAX_MUX_FRAME_BYTES);
    assert_eq!(MuxFrame::decode(&encoded).expect("decode max"), frame);

    let oversized = MuxFrame::Data {
        stream_id: 1,
        payload: vec![0_u8; MAX_MUX_DATA_PAYLOAD_BYTES + 1],
    };
    assert!(oversized.encode().is_err());
}

#[test]
fn malformed_frames_are_rejected() {
    assert!(MuxFrame::decode(&[]).is_err());
    assert!(MuxFrame::decode(&[KIND_OPEN; MUX_HEADER_BYTES - 1]).is_err());
    assert!(MuxFrame::decode(&[99_u8; MUX_HEADER_BYTES]).is_err());

    let mut trailing = MuxFrame::Fin { stream_id: 1 }.encode().expect("fin");
    trailing.push(0);
    assert!(MuxFrame::decode(&trailing).is_err());

    let mut wrong_len = MuxFrame::Data {
        stream_id: 1,
        payload: b"abc".to_vec(),
    }
    .encode()
    .expect("data");
    wrong_len[12] ^= 0xff;
    assert!(MuxFrame::decode(&wrong_len).is_err());

    let mut zero_stream = Vec::new();
    zero_stream.push(KIND_FIN);
    zero_stream.extend_from_slice(&0_u32.to_be_bytes());
    zero_stream.extend_from_slice(&0_u32.to_be_bytes());
    zero_stream.extend_from_slice(&0_u32.to_be_bytes());
    assert!(MuxFrame::decode(&zero_stream).is_err());

    let mut zero_window = Vec::new();
    zero_window.push(KIND_WINDOW_UPDATE);
    zero_window.extend_from_slice(&1_u32.to_be_bytes());
    zero_window.extend_from_slice(&0_u32.to_be_bytes());
    zero_window.extend_from_slice(&0_u32.to_be_bytes());
    assert!(MuxFrame::decode(&zero_window).is_err());

    let mut bad_reset = Vec::new();
    bad_reset.push(KIND_RESET);
    bad_reset.extend_from_slice(&1_u32.to_be_bytes());
    bad_reset.extend_from_slice(&99_u32.to_be_bytes());
    bad_reset.extend_from_slice(&0_u32.to_be_bytes());
    assert!(MuxFrame::decode(&bad_reset).is_err());

    let empty_data = MuxFrame::Data {
        stream_id: 1,
        payload: Vec::new(),
    };
    assert!(empty_data.encode().is_err());

    let goaway_with_payload = {
        let mut bytes = MuxFrame::GoAway { last_stream_id: 1 }
            .encode()
            .expect("goaway");
        bytes.extend_from_slice(b"x");
        bytes
    };
    assert!(MuxFrame::decode(&goaway_with_payload).is_err());
}

#[test]
fn reset_codes_roundtrip() {
    for code in [
        ResetCode::Cancelled,
        ResetCode::ProtocolError,
        ResetCode::FlowControlError,
        ResetCode::StreamLimitExceeded,
        ResetCode::SessionClosed,
        ResetCode::InternalError,
    ] {
        assert_eq!(ResetCode::from_u32(code.as_u32()).expect("code"), code);
    }
    assert!(ResetCode::from_u32(42).is_err());
}

#[test]
fn oversized_frame_is_rejected() {
    let mut bytes = vec![0_u8; MAX_MUX_FRAME_BYTES + 1];
    bytes[0] = KIND_FIN;
    assert!(MuxFrame::decode(&bytes).is_err());
}
