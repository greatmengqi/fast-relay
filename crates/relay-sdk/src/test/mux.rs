#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use pretty_assertions::assert_eq;

fn poll_ready<T>(poll: Poll<T>) -> T {
    match poll {
        Poll::Ready(value) => value,
        Poll::Pending => panic!("expected ready poll"),
    }
}

fn noop_cx() -> Context<'static> {
    Context::from_waker(Waker::noop())
}

fn test_inner(
    role: MuxRole,
    max: usize,
) -> (Arc<SessionInner>, mpsc::UnboundedReceiver<WriterMsg>) {
    let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();
    let (closed_tx, _closed_rx) = watch::channel(false);
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let inner = Arc::new(SessionInner {
        role,
        config: MuxConfig::default().with_max_concurrent_streams(max),
        outbound_tx,
        registry: Mutex::new(Registry::new()),
        end_state: Mutex::new(None),
        closed_tx,
        shutdown_tx,
        tasks: Mutex::new(Vec::new()),
        accept_tx: None,
    });
    (inner, outbound_rx)
}

#[test]
fn state_defaults_match_protocol_constants() {
    let entry = StreamEntry::new(1);
    let send = lock(&entry.send);
    assert_eq!(send.window, INITIAL_STREAM_WINDOW_BYTES);
    drop(send);
    let recv = lock(&entry.recv);
    assert!(recv.buffer.is_empty());
    assert!(!recv.fin_received);
    drop(recv);
    assert_eq!(MuxConfig::default().max_concurrent_streams, 128);
}

#[test]
fn send_window_blocks_and_resumes_without_overflow() {
    let entry = StreamEntry::new(1);
    let cx = noop_cx();
    let max_chunk = MAX_MUX_DATA_PAYLOAD_BYTES;
    let mut written = 0_usize;
    loop {
        match entry.poll_write(&cx, max_chunk) {
            Poll::Ready(Ok(0)) => break,
            Poll::Ready(Ok(n)) => written += n,
            Poll::Ready(Err(err)) => panic!("unexpected write error: {err}"),
            Poll::Pending => break,
        }
    }
    assert!(
        written <= usize::try_from(INITIAL_STREAM_WINDOW_BYTES).expect("window fits usize"),
        "written {written} should not exceed initial window"
    );
    // Window is exhausted once a full window has been queued.
    while let Poll::Ready(Ok(n)) = entry.poll_write(&cx, max_chunk) {
        if n == 0 {
            break;
        }
        written += n;
    }
    assert_eq!(
        written,
        usize::try_from(INITIAL_STREAM_WINDOW_BYTES).expect("window")
    );
    assert!(matches!(entry.poll_write(&cx, 16), Poll::Pending));

    // A window update resumes writes, but exceeding the initial window is a
    // flow-control violation.
    entry
        .on_window_update(WINDOW_UPDATE_THRESHOLD_BYTES)
        .expect("threshold update");
    assert!(matches!(entry.poll_write(&cx, 16), Poll::Ready(Ok(16))));
    let remaining = INITIAL_STREAM_WINDOW_BYTES - (WINDOW_UPDATE_THRESHOLD_BYTES - 16);
    entry
        .on_window_update(remaining)
        .expect("fill window back to initial");
    assert_eq!(entry.on_window_update(1), Err(ResetCode::FlowControlError));
}

#[test]
fn receive_buffer_enforces_window_and_emits_updates() {
    let entry = StreamEntry::new(1);
    let cx = noop_cx();
    let window = usize::try_from(INITIAL_STREAM_WINDOW_BYTES).expect("window fits usize");
    let chunk = vec![7_u8; 4096];
    let mut queued = 0_usize;
    while queued + chunk.len() <= window {
        entry.on_data(&chunk).expect("data fits window");
        queued += chunk.len();
    }
    if queued < window {
        entry
            .on_data(&vec![1_u8; window - queued])
            .expect("fill exact window");
    }
    assert_eq!(entry.on_data(&[1_u8]), Err(ResetCode::FlowControlError));

    // Consume half a window and observe a WindowUpdate decision.
    let threshold = usize::try_from(WINDOW_UPDATE_THRESHOLD_BYTES).expect("threshold");
    let mut dst = vec![0_u8; threshold];
    match poll_ready(entry.poll_read(&cx, &mut dst)) {
        ReadAction::Data {
            bytes,
            window_update,
        } => {
            assert_eq!(bytes, threshold);
            assert_eq!(
                window_update,
                Some(WINDOW_UPDATE_THRESHOLD_BYTES),
                "consuming half the window must trigger an update"
            );
            assert!(dst.iter().all(|byte| *byte == 7));
        }
        ReadAction::Eof | ReadAction::Error(_) => panic!("expected data read"),
    }
    let mut small = [0_u8; 8];
    match poll_ready(entry.poll_read(&cx, &mut small)) {
        ReadAction::Data {
            bytes,
            window_update,
        } => {
            assert_eq!(bytes, 8);
            assert_eq!(window_update, None);
        }
        ReadAction::Eof | ReadAction::Error(_) => panic!("expected small data read"),
    }
}

#[test]
fn half_close_preserves_read_direction() {
    let entry = StreamEntry::new(3);
    let cx = noop_cx();
    entry.on_data(b"response-body").expect("data before fin");
    assert!(matches!(
        entry.begin_shutdown(),
        Ok(ShutdownAction::SendFin)
    ));
    assert!(matches!(
        entry.begin_shutdown(),
        Ok(ShutdownAction::AlreadySent)
    ));
    let err = poll_ready(entry.poll_write(&cx, 4)).expect_err("write after shutdown");
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe);

    entry.on_fin().expect("peer fin");
    assert_eq!(entry.on_fin(), Err(ResetCode::ProtocolError));
    assert_eq!(entry.on_data(b"late"), Err(ResetCode::ProtocolError));

    let mut dst = vec![0_u8; 64];
    match poll_ready(entry.poll_read(&cx, &mut dst)) {
        ReadAction::Data { bytes, .. } => {
            assert_eq!(&dst[..bytes], b"response-body");
        }
        ReadAction::Eof | ReadAction::Error(_) => panic!("expected buffered body"),
    }
    assert!(matches!(
        poll_ready(entry.poll_read(&cx, &mut dst)),
        ReadAction::Eof
    ));
    assert!(!entry.should_reset_on_drop());
}

#[test]
fn reset_and_session_end_propagate_errors_to_both_directions() {
    let entry = StreamEntry::new(5);
    let cx = noop_cx();
    entry.mark_reset(ResetCode::Cancelled);
    assert!(!entry.should_reset_on_drop());
    let mut dst = [0_u8; 8];
    match poll_ready(entry.poll_read(&cx, &mut dst)) {
        ReadAction::Error(err) => {
            assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
            assert!(err.to_string().contains("Cancelled"));
        }
        ReadAction::Data { .. } | ReadAction::Eof => panic!("expected reset read error"),
    }
    let write_err = poll_ready(entry.poll_write(&cx, 1)).expect_err("reset write");
    assert_eq!(write_err.kind(), io::ErrorKind::ConnectionReset);

    let entry2 = StreamEntry::new(7);
    entry2.mark_session_end(&SessionEnd::new(4001, "revoked"));
    match poll_ready(entry2.poll_read(&cx, &mut dst)) {
        ReadAction::Error(err) => {
            assert!(err.to_string().contains("4001"));
            assert!(err.to_string().contains("revoked"));
        }
        ReadAction::Data { .. } | ReadAction::Eof => panic!("expected session end read error"),
    }
    let write_err = poll_ready(entry2.poll_write(&cx, 1)).expect_err("session end write");
    assert!(write_err.to_string().contains("4001"));
    assert!(!entry2.should_reset_on_drop());
}

#[test]
fn client_stream_limit_rejects_extra_streams_and_releases_slots() {
    let (inner, _rx) = test_inner(MuxRole::Client, 2);
    let first = inner.open_stream().expect("stream 1");
    let second = inner.open_stream().expect("stream 2");
    assert_eq!(first.id(), 1);
    assert_eq!(second.id(), 3);
    let err = inner
        .open_stream()
        .expect_err("third stream must be rejected");
    assert!(matches!(err, SdkError::StreamLimitExceeded { limit: 2 }));
    drop(first);
    let third = inner.open_stream().expect("slot released");
    assert_eq!(third.id(), 5);
    drop(second);
    drop(third);
}

#[test]
fn host_rejects_even_duplicate_and_overflow_stream_ids() {
    let (inner, _rx) = test_inner(MuxRole::Host, 2);
    let s1 = inner.register_host_stream(1).expect("stream 1");
    assert_eq!(s1.id(), 1);
    assert!(matches!(
        inner.register_host_stream(2),
        Err(ResetCode::ProtocolError)
    ));
    assert!(matches!(
        inner.register_host_stream(1),
        Err(ResetCode::ProtocolError)
    ));
    let s3 = inner.register_host_stream(3).expect("stream 3");
    assert!(matches!(
        inner.register_host_stream(5),
        Err(ResetCode::StreamLimitExceeded)
    ));
    drop(s1);
    drop(s3);
    let s7 = inner.register_host_stream(7).expect("slot released");
    assert_eq!(s7.id(), 7);
}

#[test]
fn malformed_and_role_invalid_frames_are_rejected() {
    let (client, _rx) = test_inner(MuxRole::Client, 4);
    let err = process_frame(&client, b"not-a-mux-frame").expect_err("malformed frame");
    assert!(matches!(err, SdkError::Mux(_)));

    let open = MuxFrame::Open { stream_id: 1 }
        .encode()
        .expect("encode open");
    let err = process_frame(&client, &open).expect_err("client must reject host open");
    assert!(matches!(err, SdkError::Mux(_)));

    let (host, mut rx) = test_inner(MuxRole::Host, 4);
    let even_open = MuxFrame::Open { stream_id: 2 }.encode().expect("encode");
    process_frame(&host, &even_open).expect("reject stream without killing session");
    let Ok(WriterMsg::Frame(bytes)) = rx.try_recv() else {
        panic!("expected reset frame");
    };
    let reset = MuxFrame::decode(&bytes).expect("decode reset");
    assert_eq!(
        reset,
        MuxFrame::Reset {
            stream_id: 2,
            code: ResetCode::ProtocolError,
        }
    );
}
