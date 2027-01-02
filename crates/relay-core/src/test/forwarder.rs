#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::sync::Mutex;
use std::sync::atomic::AtomicUsize;

use pretty_assertions::assert_eq;

use super::*;

const LIMITS: ForwardLimits = ForwardLimits {
    queue_frames: 4,
    queue_bytes: 64 * 1_024,
    max_frame_bytes: 32 * 1_024 + 16,
    wedged_timeout: Duration::from_secs(10),
    min_drain_bytes_per_sec: 65_536,
};

/// A source fed by the test, counting how many frames were taken from it.
struct Fed {
    events: mpsc::UnboundedReceiver<SourceEvent>,
    taken: Arc<AtomicUsize>,
}

impl FrameSource for Fed {
    async fn next(&mut self) -> SourceEvent {
        match self.events.recv().await {
            Some(event) => {
                if matches!(event, SourceEvent::Frame(_)) {
                    self.taken.fetch_add(1, Ordering::SeqCst);
                }
                event
            }
            None => std::future::pending().await,
        }
    }
}

fn source() -> (mpsc::UnboundedSender<SourceEvent>, Fed, Arc<AtomicUsize>) {
    let (feed, events) = mpsc::unbounded_channel();
    let taken = Arc::new(AtomicUsize::new(0));
    (
        feed,
        Fed {
            events,
            taken: Arc::clone(&taken),
        },
        taken,
    )
}

/// How a sink treats each frame it is given.
enum Pace {
    Immediate,
    /// Each write waits for a permit the test hands out.
    Gated(Arc<Semaphore>),
    Every(Duration),
    Never,
    Failing,
}

struct Sink {
    pace: Pace,
    written: Arc<Mutex<Vec<Bytes>>>,
}

impl FrameSink for Sink {
    async fn send(&mut self, frame: Bytes) -> Result<(), ()> {
        match &self.pace {
            Pace::Immediate => {}
            Pace::Gated(gate) => gate.acquire().await.map_err(|_| ())?.forget(),
            Pace::Every(wait) => tokio::time::sleep(*wait).await,
            Pace::Never => std::future::pending().await,
            Pace::Failing => return Err(()),
        }
        self.written.lock().unwrap().push(frame);
        Ok(())
    }
}

fn sink(pace: Pace) -> (Sink, Arc<Mutex<Vec<Bytes>>>) {
    let written = Arc::new(Mutex::new(Vec::new()));
    (
        Sink {
            pace,
            written: Arc::clone(&written),
        },
        written,
    )
}

fn frame(len: usize, fill: u8) -> Bytes {
    Bytes::from(vec![fill; len])
}

fn normal_close() -> SourceEvent {
    SourceEvent::Closed(Some((1000, "done".to_owned())))
}

#[tokio::test(start_paused = true)]
async fn frames_leave_in_order_unchanged_and_the_source_close_is_reported_after_them() {
    let (feed, mut from, _) = source();
    let (mut to, written) = sink(Pace::Immediate);
    let budget = ProcessQueuedByteBudget::new(1_048_576);
    let seen = Mutex::new(Vec::new());
    for index in 0..20_u8 {
        feed.send(SourceEvent::Frame(frame(usize::from(index) * 100, index)))
            .unwrap();
    }
    feed.send(normal_close()).unwrap();

    let end = forward(&mut from, &mut to, &LIMITS, &budget, &|bytes: &[u8]| {
        seen.lock().unwrap().push(bytes.len())
    })
    .await;
    assert_eq!(
        end,
        ForwardEnd::SourceClosed(Some((1000, "done".to_owned())))
    );
    let written = written.lock().unwrap();
    assert_eq!(written.len(), 20);
    for (index, frame) in written.iter().enumerate() {
        assert!(
            frame.len() == index * 100 && frame.iter().all(|byte| usize::from(*byte) == index),
            "frame {index} changed"
        );
    }
    assert_eq!(
        *seen.lock().unwrap(),
        (0..20).map(|index| index * 100).collect::<Vec<_>>()
    );
    assert_eq!(budget.queued(), 0, "queued bytes were not given back");
}

#[tokio::test(start_paused = true)]
async fn a_slow_sink_stops_the_source_from_being_read() {
    let (feed, mut from, taken) = source();
    let gate = Arc::new(Semaphore::new(0));
    let (mut to, written) = sink(Pace::Gated(Arc::clone(&gate)));
    let budget = ProcessQueuedByteBudget::new(64 * 1_048_576);
    for _ in 0..100 {
        feed.send(SourceEvent::Frame(frame(1_024, 1))).unwrap();
    }
    feed.send(normal_close()).unwrap();
    let forwarding = {
        let budget = Arc::clone(&budget);
        tokio::spawn(
            async move { forward(&mut from, &mut to, &LIMITS, &budget, &|_: &[u8]| {}).await },
        )
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    // One frame is at the sink, a queue's worth behind it, one more waiting for room.
    assert!(
        taken.load(Ordering::SeqCst) <= LIMITS.queue_frames + 2,
        "{} frames were read past a blocked sink",
        taken.load(Ordering::SeqCst)
    );
    assert!(
        budget.queued() <= (LIMITS.queue_frames as u64 + 2) * (1_024 + QUEUED_FRAME_OVERHEAD_BYTES)
    );
    assert!(written.lock().unwrap().is_empty());

    gate.add_permits(100);
    assert_eq!(
        forwarding.await.unwrap(),
        ForwardEnd::SourceClosed(Some((1000, "done".to_owned())))
    );
    assert_eq!(written.lock().unwrap().len(), 100);
    assert_eq!(budget.queued(), 0);
}

#[tokio::test(start_paused = true)]
async fn the_byte_window_of_a_direction_holds_back_large_frames_before_the_frame_count_does() {
    let limits = ForwardLimits {
        queue_frames: 64,
        queue_bytes: 64 * 1_024,
        ..LIMITS
    };
    let (feed, mut from, taken) = source();
    let gate = Arc::new(Semaphore::new(0));
    let (mut to, _written) = sink(Pace::Gated(Arc::clone(&gate)));
    let budget = ProcessQueuedByteBudget::new(64 * 1_048_576);
    for _ in 0..40 {
        feed.send(SourceEvent::Frame(frame(16 * 1_024, 1))).unwrap();
    }
    let forwarding = {
        let budget = Arc::clone(&budget);
        tokio::spawn(
            async move { forward(&mut from, &mut to, &limits, &budget, &|_: &[u8]| {}).await },
        )
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    // 64 KiB of window is four 16 KiB frames; one more is held while it waits for room.
    assert!(
        taken.load(Ordering::SeqCst) <= 5,
        "{} large frames were read",
        taken.load(Ordering::SeqCst)
    );
    assert!(budget.queued() <= 5 * (16 * 1_024 + QUEUED_FRAME_OVERHEAD_BYTES));
    forwarding.abort();
}

#[tokio::test(start_paused = true)]
async fn a_sink_that_stops_is_closed_as_wedged_after_the_timeout() {
    let (feed, mut from, _) = source();
    let (mut to, _) = sink(Pace::Never);
    let budget = ProcessQueuedByteBudget::new(1_048_576);
    feed.send(SourceEvent::Frame(frame(100, 1))).unwrap();
    let started = tokio::time::Instant::now();
    let end = forward(&mut from, &mut to, &LIMITS, &budget, &|_: &[u8]| {}).await;
    assert_eq!(end, ForwardEnd::Wedged);
    assert_eq!(started.elapsed(), LIMITS.wedged_timeout);
    assert_eq!(budget.queued(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_large_frame_over_a_slow_link_is_given_the_time_its_size_needs() {
    let limits = ForwardLimits {
        max_frame_bytes: 4 * 1_048_576,
        queue_bytes: 8 * 1_048_576,
        ..LIMITS
    };
    // 2 MiB at the slowest tolerated rate of 64 KiB/s is 32 s, more than the 10 s wedge timeout.
    assert_eq!(
        limits.write_deadline(2 * 1_048_576),
        Duration::from_secs(32)
    );
    assert_eq!(limits.write_deadline(1_024), limits.wedged_timeout);
    assert_eq!(limits.write_deadline(0), limits.wedged_timeout);

    let budget = ProcessQueuedByteBudget::new(64 * 1_048_576);
    let (feed, mut from, _) = source();
    let (mut to, written) = sink(Pace::Every(Duration::from_secs(30)));
    feed.send(SourceEvent::Frame(frame(2 * 1_048_576, 1)))
        .unwrap();
    feed.send(normal_close()).unwrap();
    assert!(matches!(
        forward(&mut from, &mut to, &limits, &budget, &|_: &[u8]| {}).await,
        ForwardEnd::SourceClosed(_)
    ));
    assert_eq!(written.lock().unwrap().len(), 1);

    // The same link trickling a small frame is closed.
    let (feed, mut from, _) = source();
    let (mut to, _) = sink(Pace::Every(Duration::from_secs(30)));
    feed.send(SourceEvent::Frame(frame(1_024, 1))).unwrap();
    assert_eq!(
        forward(&mut from, &mut to, &limits, &budget, &|_: &[u8]| {}).await,
        ForwardEnd::Wedged
    );
}

#[tokio::test(start_paused = true)]
async fn the_process_budget_refuses_frames_past_its_cap_and_gets_every_byte_back() {
    let budget = ProcessQueuedByteBudget::new(3 * (1_024 + QUEUED_FRAME_OVERHEAD_BYTES));
    let (feed, mut from, _) = source();
    let (mut to, _) = sink(Pace::Never);
    for _ in 0..10 {
        feed.send(SourceEvent::Frame(frame(1_024, 1))).unwrap();
    }
    assert_eq!(
        forward(&mut from, &mut to, &LIMITS, &budget, &|_: &[u8]| {}).await,
        ForwardEnd::QueueLimit
    );
    assert_eq!(budget.queued(), 0);

    // Another splice had used the budget up: this one is refused its first frame.
    let held = budget
        .try_reserve(3 * (1_024 + QUEUED_FRAME_OVERHEAD_BYTES))
        .unwrap();
    let (feed, mut from, _) = source();
    let (mut to, written) = sink(Pace::Immediate);
    feed.send(SourceEvent::Frame(frame(1, 1))).unwrap();
    assert_eq!(
        forward(&mut from, &mut to, &LIMITS, &budget, &|_: &[u8]| {}).await,
        ForwardEnd::QueueLimit
    );
    assert!(written.lock().unwrap().is_empty());
    drop(held);
    assert_eq!(budget.queued(), 0);
}

#[test]
fn a_reservation_is_all_or_nothing_and_released_when_dropped() {
    let budget = ProcessQueuedByteBudget::new(100);
    let first = budget.try_reserve(60).unwrap();
    assert!(budget.try_reserve(41).is_none());
    assert_eq!(
        budget.queued(),
        60,
        "a refused reservation was partly counted"
    );
    let second = budget.try_reserve(40).unwrap();
    assert!(budget.try_reserve(1).is_none());
    drop(first);
    assert_eq!(budget.queued(), 40);
    drop(second);
    assert_eq!(budget.queued(), 0);
    assert!(budget.try_reserve(u64::MAX).is_none());
}

#[tokio::test(start_paused = true)]
async fn what_ends_a_direction_is_told_apart() {
    let budget = ProcessQueuedByteBudget::new(1_048_576);
    let run = |events: Vec<SourceEvent>, pace: Pace| {
        let budget = Arc::clone(&budget);
        async move {
            let (feed, mut from, _) = source();
            let (mut to, written) = sink(pace);
            for event in events {
                feed.send(event).unwrap();
            }
            let end = forward(&mut from, &mut to, &LIMITS, &budget, &|_: &[u8]| {}).await;
            let count = written.lock().unwrap().len();
            (end, count)
        }
    };
    let small = || SourceEvent::Frame(frame(10, 1));

    assert_eq!(
        run(vec![small(), SourceEvent::Failed], Pace::Immediate).await,
        (ForwardEnd::SourceFailed, 1)
    );
    assert_eq!(
        run(vec![small(), SourceEvent::Closed(None)], Pace::Immediate).await,
        (ForwardEnd::SourceClosed(None), 1)
    );
    // A fault ends the direction at once; nothing after it is ever written.
    let (end, written) = run(
        vec![
            small(),
            SourceEvent::Violation("text frame on a splice"),
            small(),
        ],
        Pace::Immediate,
    )
    .await;
    assert_eq!(end, ForwardEnd::Violation("text frame on a splice"));
    assert!(written <= 1);
    let oversized = SourceEvent::Frame(frame(LIMITS.max_frame_bytes + 1, 1));
    let (end, written) = run(vec![small(), oversized, small()], Pace::Immediate).await;
    assert_eq!(end, ForwardEnd::Violation("frame too large"));
    assert!(written <= 1);
    assert_eq!(
        run(vec![small()], Pace::Failing).await,
        (ForwardEnd::SinkFailed, 0)
    );
    assert_eq!(budget.queued(), 0);

    let labels = [
        ForwardEnd::SourceClosed(None),
        ForwardEnd::SourceFailed,
        ForwardEnd::SinkFailed,
        ForwardEnd::Violation("x"),
        ForwardEnd::QueueLimit,
        ForwardEnd::Wedged,
    ]
    .map(|end| end.label());
    assert_eq!(
        labels,
        [
            "peer_closed",
            "transport_error",
            "transport_error",
            "protocol_violation",
            "queue_limit",
            "wedged"
        ]
    );
}
