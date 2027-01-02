//! Multiplexed logical streams inside one encrypted splice (`mux_v1`).
//!
//! A session carries any number of independent byte streams over a single
//! [`SecureStream`]. Each stream has its own flow-control window, can be closed
//! in one direction while the other keeps flowing, and can be reset without
//! touching its neighbours. The relay sees one ciphertext stream and nothing of
//! this structure.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use relay_proto::HandshakeMode;
use relay_proto::mux::{
    DEFAULT_MAX_CONCURRENT_STREAMS, INITIAL_STREAM_WINDOW_BYTES, MAX_MUX_DATA_PAYLOAD_BYTES,
    MuxFrame, ResetCode, WINDOW_UPDATE_THRESHOLD_BYTES,
};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt as _, ReadBuf};
use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::error::SdkError;
use crate::transport::{SecureReceiver, SecureSender, SecureStream};

/// How long closing a session waits for its tasks.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
/// WebSocket close code for a protocol violation.
const PROTOCOL_ERROR_CLOSE: u16 = 1002;

/// Settings of a mux session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MuxConfig {
    /// Maximum logical streams open at once.
    pub max_concurrent_streams: usize,
}

impl Default for MuxConfig {
    fn default() -> Self {
        Self {
            max_concurrent_streams: DEFAULT_MAX_CONCURRENT_STREAMS,
        }
    }
}

impl MuxConfig {
    /// Sets the concurrent stream limit.
    #[must_use]
    pub const fn with_max_concurrent_streams(mut self, max: usize) -> Self {
        self.max_concurrent_streams = max;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Side {
    Dialer,
    Host,
}

/// Why a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionEnd {
    code: u16,
    reason: String,
}

enum Outgoing {
    Frame(MuxFrame),
    Close(SessionEnd),
}

#[derive(Default)]
struct StreamState {
    inbound: VecDeque<Vec<u8>>,
    /// Bytes of the front chunk already handed to the reader.
    front_offset: usize,
    /// Bytes the peer may still send before it needs a window update.
    inbound_credit: u32,
    /// Bytes consumed since the last window update was sent.
    consumed: u32,
    /// Bytes this side may still send.
    outbound_credit: u32,
    remote_fin: bool,
    local_fin: bool,
    reset: Option<ResetCode>,
    ended: Option<SessionEnd>,
    read_waker: Option<Waker>,
    write_waker: Option<Waker>,
}

struct StreamEntry {
    id: u32,
    state: Mutex<StreamState>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl StreamEntry {
    fn new(id: u32) -> Arc<Self> {
        Arc::new(Self {
            id,
            state: Mutex::new(StreamState {
                inbound_credit: INITIAL_STREAM_WINDOW_BYTES,
                outbound_credit: INITIAL_STREAM_WINDOW_BYTES,
                ..StreamState::default()
            }),
        })
    }

    fn wake_all(state: &mut StreamState) {
        for waker in [state.read_waker.take(), state.write_waker.take()]
            .into_iter()
            .flatten()
        {
            waker.wake();
        }
    }

    fn fail(&self, reset: Option<ResetCode>, ended: Option<&SessionEnd>) {
        let mut state = lock(&self.state);
        state.reset = state.reset.or(reset);
        if state.ended.is_none() {
            state.ended = ended.cloned();
        }
        Self::wake_all(&mut state);
    }
}

fn failure(id: u32, state: &StreamState) -> Option<io::Error> {
    if let Some(code) = state.reset {
        return Some(io::Error::new(
            io::ErrorKind::ConnectionReset,
            format!("mux stream {id} reset: {code:?}"),
        ));
    }
    state.ended.as_ref().map(|end| {
        io::Error::new(
            io::ErrorKind::ConnectionAborted,
            format!(
                "mux session closed: code={} reason={}",
                end.code, end.reason
            ),
        )
    })
}

struct Registry {
    streams: HashMap<u32, Arc<StreamEntry>>,
    next_local_id: u32,
    highest_peer_id: u32,
    going_away: bool,
    end: Option<SessionEnd>,
}

struct Shared {
    side: Side,
    limit: usize,
    registry: Mutex<Registry>,
    outgoing: mpsc::UnboundedSender<Outgoing>,
    stop: CancellationToken,
}

impl Shared {
    fn send(&self, frame: MuxFrame) {
        // The writer is gone only once the session has ended; its streams already know.
        if self.outgoing.send(Outgoing::Frame(frame)).is_err() {
            tracing::trace!("mux frame dropped after the session ended");
        }
    }

    fn end_with(&self, end: SessionEnd) {
        let streams: Vec<Arc<StreamEntry>> = {
            let mut registry = lock(&self.registry);
            if registry.end.is_some() {
                return;
            }
            registry.end = Some(end.clone());
            registry.streams.drain().map(|(_, stream)| stream).collect()
        };
        for stream in streams {
            stream.fail(None, Some(&end));
        }
        if self.outgoing.send(Outgoing::Close(end)).is_err() {
            tracing::trace!("mux writer already stopped");
        }
    }

    fn release(&self, entry: &StreamEntry) {
        let mut registry = lock(&self.registry);
        if registry
            .streams
            .get(&entry.id)
            .is_some_and(|current| std::ptr::eq(Arc::as_ptr(current), entry))
        {
            registry.streams.remove(&entry.id);
        }
    }

    fn open(self: &Arc<Self>) -> Result<MuxStream, SdkError> {
        if self.side != Side::Dialer {
            return Err(SdkError::Mux("only the dialer opens streams".into()));
        }
        let entry = {
            let mut registry = lock(&self.registry);
            if let Some(end) = &registry.end {
                return Err(SdkError::Closed {
                    code: end.code,
                    reason: end.reason.clone(),
                });
            }
            if registry.going_away {
                return Err(SdkError::Mux("the peer is closing this session".into()));
            }
            if registry.streams.len() >= self.limit {
                return Err(SdkError::StreamLimitExceeded { limit: self.limit });
            }
            let id = registry.next_local_id;
            registry.next_local_id = id
                .checked_add(1)
                .ok_or_else(|| SdkError::Mux("stream ids exhausted".into()))?;
            let entry = StreamEntry::new(id);
            registry.streams.insert(id, Arc::clone(&entry));
            entry
        };
        self.send(MuxFrame::Open {
            stream_id: entry.id,
        });
        Ok(MuxStream::new(Arc::clone(self), entry))
    }

    /// Handles one decoded frame. An error ends the whole session.
    fn handle(
        self: &Arc<Self>,
        frame: MuxFrame,
        accepted: &mpsc::UnboundedSender<MuxStream>,
    ) -> Result<(), SdkError> {
        match frame {
            MuxFrame::Open { stream_id } => {
                if self.side != Side::Host {
                    return Err(SdkError::Mux("the host may not open streams".into()));
                }
                let entry = {
                    let mut registry = lock(&self.registry);
                    if stream_id <= registry.highest_peer_id {
                        return Err(SdkError::Mux(format!("stream id {stream_id} was reused")));
                    }
                    registry.highest_peer_id = stream_id;
                    if registry.streams.len() >= self.limit {
                        None
                    } else {
                        let entry = StreamEntry::new(stream_id);
                        registry.streams.insert(stream_id, Arc::clone(&entry));
                        Some(entry)
                    }
                };
                match entry {
                    Some(entry) => {
                        if accepted
                            .send(MuxStream::new(Arc::clone(self), entry))
                            .is_err()
                        {
                            tracing::debug!(
                                stream_id,
                                "stream arrived after the session stopped accepting"
                            );
                        }
                    }
                    // Over the limit: only this stream is refused.
                    None => self.send(MuxFrame::Reset {
                        stream_id,
                        code: ResetCode::StreamLimitExceeded,
                    }),
                }
            }
            MuxFrame::Data { stream_id, payload } => {
                // A frame for a stream that was released is not another stream's data: it reaches no one.
                let Some(entry) = self.stream(stream_id) else {
                    return Ok(());
                };
                let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
                let mut state = lock(&entry.state);
                if state.remote_fin || len > state.inbound_credit {
                    drop(state);
                    self.reset(&entry, ResetCode::FlowControlError);
                    return Ok(());
                }
                state.inbound_credit -= len;
                state.inbound.push_back(payload);
                if let Some(waker) = state.read_waker.take() {
                    waker.wake();
                }
            }
            MuxFrame::Fin { stream_id } => {
                if let Some(entry) = self.stream(stream_id) {
                    let mut state = lock(&entry.state);
                    state.remote_fin = true;
                    if let Some(waker) = state.read_waker.take() {
                        waker.wake();
                    }
                }
            }
            MuxFrame::Reset { stream_id, code } => {
                if let Some(entry) = self.stream(stream_id) {
                    entry.fail(Some(code), None);
                    self.release(&entry);
                }
            }
            MuxFrame::WindowUpdate {
                stream_id,
                increment,
            } => {
                if let Some(entry) = self.stream(stream_id) {
                    let mut state = lock(&entry.state);
                    match state.outbound_credit.checked_add(increment) {
                        Some(credit) => state.outbound_credit = credit,
                        None => {
                            drop(state);
                            self.reset(&entry, ResetCode::FlowControlError);
                            return Ok(());
                        }
                    }
                    if let Some(waker) = state.write_waker.take() {
                        waker.wake();
                    }
                }
            }
            MuxFrame::GoAway { .. } => lock(&self.registry).going_away = true,
        }
        Ok(())
    }

    fn stream(&self, stream_id: u32) -> Option<Arc<StreamEntry>> {
        lock(&self.registry).streams.get(&stream_id).cloned()
    }

    fn reset(&self, entry: &StreamEntry, code: ResetCode) {
        entry.fail(Some(code), None);
        self.release(entry);
        self.send(MuxFrame::Reset {
            stream_id: entry.id,
            code,
        });
    }
}

async fn run_writer(
    mut sender: SecureSender,
    mut outgoing: mpsc::UnboundedReceiver<Outgoing>,
    shared: Arc<Shared>,
) {
    while let Some(message) = outgoing.recv().await {
        let sent = match message {
            Outgoing::Frame(frame) => match frame.encode() {
                Ok(bytes) => sender.send(&bytes).await,
                Err(error) => Err(error.into()),
            },
            Outgoing::Close(end) => {
                if let Err(error) = sender.close_with(end.code, &end.reason).await {
                    tracing::debug!(error = %error, "mux close frame was not delivered");
                }
                return;
            }
        };
        if let Err(error) = sent {
            shared.end_with(SessionEnd {
                code: 1006,
                reason: format!("send failed: {error}"),
            });
            return;
        }
    }
}

async fn run_reader(
    mut receiver: SecureReceiver,
    accepted: mpsc::UnboundedSender<MuxStream>,
    shared: Arc<Shared>,
) {
    let end = loop {
        let received = tokio::select! {
            () = shared.stop.cancelled() => return,
            received = receiver.recv() => received,
        };
        let handled = match received {
            Ok(Some(bytes)) => MuxFrame::decode(&bytes)
                .map_err(SdkError::from)
                .and_then(|frame| shared.handle(frame, &accepted)),
            Ok(None) => {
                break SessionEnd {
                    code: 1000,
                    reason: "peer closed the session".into(),
                };
            }
            Err(SdkError::Closed { code, reason }) => break SessionEnd { code, reason },
            Err(error) => {
                break SessionEnd {
                    code: 1006,
                    reason: error.to_string(),
                };
            }
        };
        if let Err(error) = handled {
            break SessionEnd {
                code: PROTOCOL_ERROR_CLOSE,
                reason: error.to_string(),
            };
        }
    };
    shared.end_with(end);
}

/// A multiplexed session over one splice.
pub struct MuxSession {
    shared: Arc<Shared>,
    accepted: mpsc::UnboundedReceiver<MuxStream>,
    tracker: TaskTracker,
}

impl std::fmt::Debug for MuxSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuxSession")
            .field("side", &self.shared.side)
            .finish_non_exhaustive()
    }
}

impl MuxSession {
    fn start(stream: SecureStream, config: MuxConfig, side: Side) -> Result<Self, SdkError> {
        if stream.mode() != HandshakeMode::MuxV1 {
            return Err(SdkError::Mux(
                "the splice was not negotiated for mux_v1".into(),
            ));
        }
        if config.max_concurrent_streams == 0 {
            return Err(SdkError::Config(
                "max_concurrent_streams must be greater than zero".into(),
            ));
        }
        let (outgoing, outgoing_rx) = mpsc::unbounded_channel();
        let (accepted_tx, accepted) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared {
            side,
            limit: config.max_concurrent_streams,
            registry: Mutex::new(Registry {
                streams: HashMap::new(),
                next_local_id: 1,
                highest_peer_id: 0,
                going_away: false,
                end: None,
            }),
            outgoing,
            stop: CancellationToken::new(),
        });
        let (sender, receiver) = stream.split();
        let tracker = TaskTracker::new();
        tracker.spawn(run_writer(sender, outgoing_rx, Arc::clone(&shared)));
        tracker.spawn(run_reader(receiver, accepted_tx, Arc::clone(&shared)));
        tracker.close();
        Ok(Self {
            shared,
            accepted,
            tracker,
        })
    }

    /// Starts the dialer side, which opens streams.
    ///
    /// # Errors
    /// Returns [`SdkError`] when the splice was not negotiated for mux.
    pub fn client(stream: SecureStream, config: MuxConfig) -> Result<Self, SdkError> {
        Self::start(stream, config, Side::Dialer)
    }

    /// Starts the host side, which accepts streams.
    ///
    /// # Errors
    /// Returns [`SdkError`] when the splice was not negotiated for mux.
    pub fn host(stream: SecureStream, config: MuxConfig) -> Result<Self, SdkError> {
        Self::start(stream, config, Side::Host)
    }

    /// Whether the session can still carry streams.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        lock(&self.shared.registry).end.is_none()
    }

    /// Close code the session ended with, once it has ended.
    #[must_use]
    pub fn closed_code(&self) -> Option<u16> {
        lock(&self.shared.registry).end.as_ref().map(|end| end.code)
    }

    /// Opens a logical stream.
    ///
    /// # Errors
    /// Returns [`SdkError::StreamLimitExceeded`] at the concurrent stream limit,
    /// or [`SdkError::Closed`] once the session has ended.
    pub async fn open_stream(&self) -> Result<MuxStream, SdkError> {
        self.shared.open()
    }

    /// Waits for the next stream the peer opens; `None` once the session has ended.
    pub async fn accept_stream(&mut self) -> Option<MuxStream> {
        self.accepted.recv().await
    }

    /// Ends the session: every stream fails, then the splice is closed.
    pub async fn close(&self) {
        self.shared.send(MuxFrame::GoAway {
            last_stream_id: lock(&self.shared.registry).highest_peer_id,
        });
        self.shared.end_with(SessionEnd {
            code: 1000,
            reason: "session closed".into(),
        });
        self.shared.stop.cancel();
        if tokio::time::timeout(CLOSE_TIMEOUT, self.tracker.wait())
            .await
            .is_err()
        {
            tracing::debug!("mux session tasks did not stop in time");
        }
    }
}

impl Drop for MuxSession {
    fn drop(&mut self) {
        self.shared.end_with(SessionEnd {
            code: 1000,
            reason: "session dropped".into(),
        });
        self.shared.stop.cancel();
    }
}

/// Resets a stream that is dropped before both directions finished cleanly.
struct StreamHandle {
    shared: Arc<Shared>,
    entry: Arc<StreamEntry>,
}

impl Drop for StreamHandle {
    fn drop(&mut self) {
        let unfinished = {
            let state = lock(&self.entry.state);
            state.reset.is_none() && state.ended.is_none() && !(state.local_fin && state.remote_fin)
        };
        self.shared.release(&self.entry);
        if unfinished {
            self.shared.send(MuxFrame::Reset {
                stream_id: self.entry.id,
                code: ResetCode::Cancelled,
            });
        }
    }
}

impl StreamHandle {
    fn poll_read(&self, cx: &Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        let mut state = lock(&self.entry.state);
        let mut copied = 0_usize;
        while buf.remaining() > 0 {
            let offset = state.front_offset;
            let Some(front) = state.inbound.front() else {
                break;
            };
            let chunk = front.get(offset..).unwrap_or_default();
            let take = chunk.len().min(buf.remaining());
            buf.put_slice(chunk.get(..take).unwrap_or_default());
            copied += take;
            if take == chunk.len() {
                state.inbound.pop_front();
                state.front_offset = 0;
            } else {
                state.front_offset = offset + take;
            }
        }
        if copied > 0 {
            state.consumed = state
                .consumed
                .saturating_add(u32::try_from(copied).unwrap_or(u32::MAX));
            if state.consumed >= WINDOW_UPDATE_THRESHOLD_BYTES && !state.remote_fin {
                let increment = std::mem::take(&mut state.consumed);
                state.inbound_credit = state.inbound_credit.saturating_add(increment);
                drop(state);
                self.shared.send(MuxFrame::WindowUpdate {
                    stream_id: self.entry.id,
                    increment,
                });
            }
            return Poll::Ready(Ok(()));
        }
        if let Some(error) = failure(self.entry.id, &state) {
            return Poll::Ready(Err(error));
        }
        if state.remote_fin {
            return Poll::Ready(Ok(()));
        }
        state.read_waker = Some(cx.waker().clone());
        Poll::Pending
    }

    fn poll_write(&self, cx: &Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        let mut state = lock(&self.entry.state);
        if let Some(error) = failure(self.entry.id, &state) {
            return Poll::Ready(Err(error));
        }
        if state.local_fin {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "mux stream write half is closed",
            )));
        }
        if buf.is_empty() {
            return Poll::Ready(Ok(0));
        }
        let credit = usize::try_from(state.outbound_credit).unwrap_or(usize::MAX);
        let take = buf.len().min(credit).min(MAX_MUX_DATA_PAYLOAD_BYTES);
        let Some(payload) = buf.get(..take).filter(|payload| !payload.is_empty()) else {
            state.write_waker = Some(cx.waker().clone());
            return Poll::Pending;
        };
        state.outbound_credit -= u32::try_from(take).unwrap_or(u32::MAX);
        drop(state);
        self.shared.send(MuxFrame::Data {
            stream_id: self.entry.id,
            payload: payload.to_vec(),
        });
        Poll::Ready(Ok(take))
    }

    fn poll_shutdown(&self) -> Poll<io::Result<()>> {
        let mut state = lock(&self.entry.state);
        if failure(self.entry.id, &state).is_none() && !state.local_fin {
            state.local_fin = true;
            drop(state);
            self.shared.send(MuxFrame::Fin {
                stream_id: self.entry.id,
            });
        }
        Poll::Ready(Ok(()))
    }
}

/// One logical stream of a [`MuxSession`].
pub struct MuxStream {
    handle: Arc<StreamHandle>,
}

impl std::fmt::Debug for MuxStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuxStream")
            .field("id", &self.id())
            .finish_non_exhaustive()
    }
}

impl MuxStream {
    fn new(shared: Arc<Shared>, entry: Arc<StreamEntry>) -> Self {
        Self {
            handle: Arc::new(StreamHandle { shared, entry }),
        }
    }

    /// Identifier of this stream within its session.
    #[must_use]
    pub fn id(&self) -> u32 {
        self.handle.entry.id
    }

    /// Aborts this stream without affecting the others.
    pub fn reset(&mut self, code: ResetCode) {
        self.handle.shared.reset(&self.handle.entry, code);
    }

    /// Splits the stream into independently owned halves.
    #[must_use]
    pub fn into_split(self) -> (MuxStreamReader, MuxStreamWriter) {
        (
            MuxStreamReader {
                handle: Arc::clone(&self.handle),
            },
            MuxStreamWriter {
                handle: self.handle,
            },
        )
    }
}

impl AsyncRead for MuxStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.handle.poll_read(cx, buf)
    }
}

impl AsyncWrite for MuxStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.handle.poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.handle.poll_shutdown()
    }
}

/// Read half of a [`MuxStream`].
pub struct MuxStreamReader {
    handle: Arc<StreamHandle>,
}

impl AsyncRead for MuxStreamReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.handle.poll_read(cx, buf)
    }
}

/// Write half of a [`MuxStream`].
pub struct MuxStreamWriter {
    handle: Arc<StreamHandle>,
}

impl AsyncWrite for MuxStreamWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.handle.poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.handle.poll_shutdown()
    }
}

/// Bridges a logical stream with a TCP connection. Each direction is closed on
/// its own: the end of one side's data is passed on as a half-close while the
/// other direction keeps flowing until it ends too.
///
/// # Errors
/// Returns the first IO error of either direction.
pub async fn bridge_mux_stream_tcp(stream: MuxStream, tcp: TcpStream) -> Result<(), SdkError> {
    let (mut mux_read, mut mux_write) = stream.into_split();
    let (mut tcp_read, mut tcp_write) = tcp.into_split();
    let outbound = async {
        tokio::io::copy(&mut tcp_read, &mut mux_write).await?;
        mux_write.shutdown().await
    };
    let inbound = async {
        tokio::io::copy(&mut mux_read, &mut tcp_write).await?;
        tcp_write.shutdown().await
    };
    tokio::try_join!(outbound, inbound)?;
    Ok(())
}

#[cfg(test)]
#[path = "test/mux.rs"]
mod tests;
