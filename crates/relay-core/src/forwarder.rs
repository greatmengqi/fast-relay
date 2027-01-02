//! Blind forwarding of one splice direction, with bounded memory.
//!
//! A direction reads frames from its source into a bounded queue and writes
//! them to its sink. When the sink is slow the queue fills and the source is
//! simply not read, so TCP pushes back on the sender. A frame gets as long to
//! leave as the minimum drain rate allows for its size, and never less than
//! the wedge timeout: a large frame over a slow link is fine, a link that has
//! stopped or only trickles is closed. A process-wide budget caps the bytes
//! queued across every splice.

use std::future::Future;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use axum::body::Bytes;
use tokio::sync::{Semaphore, mpsc};

/// Bookkeeping charged per queued frame, so empty frames still count.
pub const QUEUED_FRAME_OVERHEAD_BYTES: u64 = 64;

/// Cap on ciphertext queued across every splice of the process.
#[derive(Debug)]
pub struct ProcessQueuedByteBudget {
    limit: u64,
    queued: AtomicU64,
}

/// Bytes reserved from a [`ProcessQueuedByteBudget`]; given back on drop.
#[derive(Debug)]
pub struct QueuedBytes {
    budget: Arc<ProcessQueuedByteBudget>,
    bytes: u64,
}

impl Drop for QueuedBytes {
    fn drop(&mut self) {
        self.budget.queued.fetch_sub(self.bytes, Ordering::AcqRel);
    }
}

impl ProcessQueuedByteBudget {
    /// A budget of `limit` bytes.
    #[must_use]
    pub fn new(limit: u64) -> Arc<Self> {
        Arc::new(Self {
            limit,
            queued: AtomicU64::new(0),
        })
    }

    /// Reserves `bytes`, or returns `None` when the process is at its cap.
    #[must_use]
    pub fn try_reserve(self: &Arc<Self>, bytes: u64) -> Option<QueuedBytes> {
        self.queued
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |queued| {
                queued
                    .checked_add(bytes)
                    .filter(|total| *total <= self.limit)
            })
            .ok()
            .map(|_| QueuedBytes {
                budget: Arc::clone(self),
                bytes,
            })
    }

    /// Bytes currently queued.
    #[must_use]
    pub fn queued(&self) -> u64 {
        self.queued.load(Ordering::Acquire)
    }
}

/// Limits of one splice direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ForwardLimits {
    /// Frames queued before the source stops being read.
    pub queue_frames: usize,
    /// Bytes queued before the source stops being read.
    pub queue_bytes: u64,
    /// Largest accepted frame.
    pub max_frame_bytes: usize,
    /// Shortest time any frame is given to leave.
    pub wedged_timeout: Duration,
    /// Slowest drain rate tolerated while backpressured.
    pub min_drain_bytes_per_sec: u64,
}

impl ForwardLimits {
    /// How long a frame of `bytes` may take to be written.
    #[must_use]
    pub fn write_deadline(&self, bytes: u64) -> Duration {
        let by_rate = Duration::from_millis(
            bytes.saturating_mul(1_000) / self.min_drain_bytes_per_sec.max(1),
        );
        self.wedged_timeout.max(by_rate)
    }
}

/// What a source produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceEvent {
    /// One opaque frame.
    Frame(Bytes),
    /// The peer closed, with its close code and reason if it sent them.
    Closed(Option<(u16, String)>),
    /// The transport failed.
    Failed,
    /// The peer sent something that is not a splice frame.
    Violation(&'static str),
}

/// Where frames come from.
pub trait FrameSource: Send {
    /// Waits for the next event.
    fn next(&mut self) -> impl Future<Output = SourceEvent> + Send;
}

/// Where frames go.
pub trait FrameSink: Send {
    /// Writes one frame completely.
    fn send(&mut self, frame: Bytes) -> impl Future<Output = Result<(), ()>> + Send;
}

/// Why a direction stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForwardEnd {
    /// The source closed; everything it sent before was written.
    SourceClosed(Option<(u16, String)>),
    /// The source's transport failed.
    SourceFailed,
    /// The sink's transport failed.
    SinkFailed,
    /// The source broke the framing rules.
    Violation(&'static str),
    /// The process-wide queue budget is exhausted.
    QueueLimit,
    /// The sink made no acceptable progress.
    Wedged,
}

impl ForwardEnd {
    /// Bounded label for metrics and logs.
    #[must_use]
    pub const fn label(&self) -> &'static str {
        match self {
            Self::SourceClosed(_) => "peer_closed",
            Self::SourceFailed | Self::SinkFailed => "transport_error",
            Self::Violation(_) => "protocol_violation",
            Self::QueueLimit => "queue_limit",
            Self::Wedged => "wedged",
        }
    }
}

struct Queued {
    frame: Bytes,
    _process: QueuedBytes,
    _direction: tokio::sync::OwnedSemaphorePermit,
}

fn frame_len(frame: &Bytes) -> u64 {
    u64::try_from(frame.len()).unwrap_or(u64::MAX)
}

async fn read_into_queue<S: FrameSource>(
    source: &mut S,
    queue: mpsc::Sender<Queued>,
    limits: &ForwardLimits,
    budget: &Arc<ProcessQueuedByteBudget>,
) -> ForwardEnd {
    // The per-direction window is counted in KiB so it fits a semaphore on every platform.
    let window_kib = u32::try_from(limits.queue_bytes.div_ceil(1_024))
        .unwrap_or(u32::MAX)
        .max(1);
    let window = Arc::new(Semaphore::new(
        usize::try_from(window_kib).unwrap_or(usize::MAX),
    ));
    loop {
        let frame = match source.next().await {
            SourceEvent::Frame(frame) => frame,
            SourceEvent::Closed(close) => return ForwardEnd::SourceClosed(close),
            SourceEvent::Failed => return ForwardEnd::SourceFailed,
            SourceEvent::Violation(what) => return ForwardEnd::Violation(what),
        };
        if frame.len() > limits.max_frame_bytes {
            return ForwardEnd::Violation("frame too large");
        }
        let bytes = frame_len(&frame);
        let Some(process) = budget.try_reserve(bytes.saturating_add(QUEUED_FRAME_OVERHEAD_BYTES))
        else {
            return ForwardEnd::QueueLimit;
        };
        // Waiting here is the backpressure: nothing more is read until the sink drains.
        let kib = u32::try_from(bytes.div_ceil(1_024))
            .unwrap_or(u32::MAX)
            .clamp(1, window_kib);
        let Ok(direction) = Arc::clone(&window).acquire_many_owned(kib).await else {
            return ForwardEnd::SinkFailed;
        };
        if queue
            .send(Queued {
                frame,
                _process: process,
                _direction: direction,
            })
            .await
            .is_err()
        {
            return ForwardEnd::SinkFailed;
        }
    }
}

async fn write_from_queue<K: FrameSink>(
    sink: &mut K,
    queue: &mut mpsc::Receiver<Queued>,
    limits: &ForwardLimits,
    on_forwarded: &(impl Fn(&[u8]) + Sync),
) -> Option<ForwardEnd> {
    while let Some(queued) = queue.recv().await {
        let deadline = limits.write_deadline(frame_len(&queued.frame));
        on_forwarded(&queued.frame);
        match tokio::time::timeout(deadline, sink.send(queued.frame.clone())).await {
            Ok(Ok(())) => {}
            Ok(Err(())) => return Some(ForwardEnd::SinkFailed),
            Err(_) => return Some(ForwardEnd::Wedged),
        }
    }
    None
}

/// Forwards one direction until it ends. `on_forwarded` sees every frame as it
/// is handed to the sink.
pub async fn forward<S: FrameSource, K: FrameSink>(
    source: &mut S,
    sink: &mut K,
    limits: &ForwardLimits,
    budget: &Arc<ProcessQueuedByteBudget>,
    on_forwarded: &(impl Fn(&[u8]) + Sync),
) -> ForwardEnd {
    let (queue, mut queued) = mpsc::channel(limits.queue_frames.max(1));
    let read = read_into_queue(source, queue, limits, budget);
    let write = write_from_queue(sink, &mut queued, limits, on_forwarded);
    tokio::pin!(read, write);
    let read_end = tokio::select! {
        biased;
        // The writer only returns while the reader lives when the sink failed or wedged.
        write_end = &mut write => return write_end.unwrap_or(ForwardEnd::SinkFailed),
        read_end = &mut read => read_end,
    };
    match read_end {
        // The source is done; what it already sent still goes out before the direction ends.
        ForwardEnd::SourceClosed(_) | ForwardEnd::SourceFailed => write.await.unwrap_or(read_end),
        // The splice is being closed for a fault: waiting on the sink would only
        // delay that, and a stuck sink would replace the reason with its own.
        ForwardEnd::Violation(_)
        | ForwardEnd::QueueLimit
        | ForwardEnd::SinkFailed
        | ForwardEnd::Wedged => read_end,
    }
}

#[cfg(test)]
#[path = "test/forwarder.rs"]
mod tests;
