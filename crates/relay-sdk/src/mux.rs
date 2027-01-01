//! Lightweight multiplexing layer carried inside an E2EE `SecureStream`.
//!
//! The Cell remains completely blind: every mux frame is serialized, sealed as
//! one E2EE record and forwarded as opaque ciphertext. Logical streams share a
//! single splice and enforce independent per-stream flow-control windows.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard};
use std::task::{Context, Poll, Waker};
use std::time::Duration;

use relay_proto::HandshakeMode;
use relay_proto::mux::{
    DEFAULT_MAX_CONCURRENT_STREAMS, INITIAL_STREAM_WINDOW_BYTES, MAX_MUX_DATA_PAYLOAD_BYTES,
    MuxFrame, ResetCode, WINDOW_UPDATE_THRESHOLD_BYTES,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

use crate::error::SdkError;
use crate::transport::{SecureReceiver, SecureSender, SecureStream};

const SESSION_CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const PROTOCOL_ERROR_CLOSE_CODE: u16 = 1002;

/// Configuration for a [`MuxSession`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MuxConfig {
    /// Maximum number of concurrently open logical streams.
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
    /// Overrides the concurrent stream limit.
    #[must_use]
    pub const fn with_max_concurrent_streams(mut self, max: usize) -> Self {
        self.max_concurrent_streams = max;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MuxRole {
    Client,
    Host,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SessionEnd {
    code: u16,
    reason: String,
}

impl SessionEnd {
    fn new(code: u16, reason: impl Into<String>) -> Self {
        Self {
            code,
            reason: reason.into(),
        }
    }

    fn local_closed() -> Self {
        Self::new(1000, "session_closed")
    }

    fn from_error(err: &SdkError) -> Self {
        match err {
            SdkError::Closed { code, reason } => Self::new(*code, reason.clone()),
            SdkError::Proto(_)
            | SdkError::Ws(_)
            | SdkError::Http(_)
            | SdkError::Json(_)
            | SdkError::Io(_)
            | SdkError::Crypto(_)
            | SdkError::Handshake(_)
            | SdkError::HttpStatus { .. }
            | SdkError::Timeout(_)
            | SdkError::UnexpectedFrame(_)
            | SdkError::Remote { .. }
            | SdkError::Join(_)
            | SdkError::Mux(_)
            | SdkError::StreamLimitExceeded { .. } => {
                Self::new(PROTOCOL_ERROR_CLOSE_CODE, err.to_string())
            }
        }
    }

    fn to_io_error(&self) -> io::Error {
        io::Error::new(
            io::ErrorKind::ConnectionAborted,
            format!(
                "mux session closed: code={} reason={}",
                self.code, self.reason
            ),
        )
    }
}

enum WriterMsg {
    Frame(Vec<u8>),
    Close,
}

struct Registry {
    streams: HashMap<u32, Arc<StreamEntry>>,
    next_stream_id: u32,
    last_peer_stream_id: u32,
    peer_goaway_received: bool,
    goaway_sent: bool,
}

impl Registry {
    fn new() -> Self {
        Self {
            streams: HashMap::new(),
            next_stream_id: 1,
            last_peer_stream_id: 0,
            peer_goaway_received: false,
            goaway_sent: false,
        }
    }
}

struct SessionInner {
    role: MuxRole,
    config: MuxConfig,
    outbound_tx: mpsc::UnboundedSender<WriterMsg>,
    registry: Mutex<Registry>,
    end_state: Mutex<Option<SessionEnd>>,
    closed_tx: watch::Sender<bool>,
    shutdown_tx: watch::Sender<bool>,
    tasks: Mutex<Vec<JoinHandle<()>>>,
    accept_tx: Option<mpsc::Sender<MuxStream>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(poisoned) => poisoned.into_inner(),
    }
}

impl SessionInner {
    fn end_state(&self) -> Option<SessionEnd> {
        lock(&self.end_state).clone()
    }

    fn is_closed(&self) -> bool {
        lock(&self.end_state).is_some()
    }

    fn send_frame(&self, frame: MuxFrame) -> Result<(), SdkError> {
        if let Some(end) = self.end_state() {
            return Err(SdkError::Closed {
                code: end.code,
                reason: end.reason,
            });
        }
        let bytes = frame.encode()?;
        self.outbound_tx
            .send(WriterMsg::Frame(bytes))
            .map_err(|_| SdkError::Mux("mux writer task is not running".to_owned()))
    }

    fn send_frame_best_effort(&self, frame: MuxFrame, context: &'static str) {
        if let Err(err) = self.send_frame(frame) {
            tracing::debug!(error = %err, context, "failed to send mux frame");
        }
    }

    fn send_reset(&self, stream_id: u32, code: ResetCode) {
        self.send_frame_best_effort(MuxFrame::Reset { stream_id, code }, "stream reset");
    }

    fn send_window_update(&self, stream_id: u32, increment: u32) {
        self.send_frame_best_effort(
            MuxFrame::WindowUpdate {
                stream_id,
                increment,
            },
            "window update",
        );
    }

    fn stream(&self, stream_id: u32) -> Option<Arc<StreamEntry>> {
        lock(&self.registry).streams.get(&stream_id).cloned()
    }

    fn remove_stream(&self, stream_id: u32, entry: &Arc<StreamEntry>) {
        let mut registry = lock(&self.registry);
        let matches = registry
            .streams
            .get(&stream_id)
            .is_some_and(|existing| Arc::ptr_eq(existing, entry));
        if matches {
            registry.streams.remove(&stream_id);
        }
    }

    fn open_stream(self: &Arc<Self>) -> Result<MuxStream, SdkError> {
        let end_guard = lock(&self.end_state);
        if let Some(end) = end_guard.as_ref() {
            return Err(SdkError::Closed {
                code: end.code,
                reason: end.reason.clone(),
            });
        }
        if self.role != MuxRole::Client {
            return Err(SdkError::Mux(
                "only the client role can open logical streams".to_owned(),
            ));
        }
        let entry = {
            let mut registry = lock(&self.registry);
            if registry.peer_goaway_received || registry.goaway_sent {
                return Err(SdkError::Mux(
                    "mux session is draining after goaway".to_owned(),
                ));
            }
            if registry.streams.len() >= self.config.max_concurrent_streams {
                return Err(SdkError::StreamLimitExceeded {
                    limit: self.config.max_concurrent_streams,
                });
            }
            let stream_id = registry.next_stream_id;
            registry.next_stream_id = stream_id
                .checked_add(2)
                .ok_or_else(|| SdkError::Mux("mux client stream id space exhausted".to_owned()))?;
            let entry = Arc::new(StreamEntry::new(stream_id));
            registry.streams.insert(stream_id, Arc::clone(&entry));
            entry
        };
        drop(end_guard);
        if let Err(err) = self.send_frame(MuxFrame::Open {
            stream_id: entry.id,
        }) {
            self.remove_stream(entry.id, &entry);
            return Err(err);
        }
        Ok(MuxStream::new(Arc::clone(self), entry))
    }

    fn register_host_stream(self: &Arc<Self>, stream_id: u32) -> Result<MuxStream, ResetCode> {
        let end_guard = lock(&self.end_state);
        if end_guard.is_some() {
            return Err(ResetCode::SessionClosed);
        }
        let mut registry = lock(&self.registry);
        if registry.goaway_sent {
            return Err(ResetCode::SessionClosed);
        }
        if stream_id.is_multiple_of(2) {
            return Err(ResetCode::ProtocolError);
        }
        if stream_id <= registry.last_peer_stream_id {
            return Err(ResetCode::ProtocolError);
        }
        registry.last_peer_stream_id = stream_id;
        if registry.streams.len() >= self.config.max_concurrent_streams {
            return Err(ResetCode::StreamLimitExceeded);
        }
        let entry = Arc::new(StreamEntry::new(stream_id));
        registry.streams.insert(stream_id, Arc::clone(&entry));
        drop(registry);
        drop(end_guard);
        Ok(MuxStream::new(Arc::clone(self), entry))
    }

    fn set_closed(&self, end: SessionEnd) {
        let newly_closed = {
            let mut guard = lock(&self.end_state);
            if guard.is_some() {
                false
            } else {
                *guard = Some(end.clone());
                true
            }
        };
        if !newly_closed {
            return;
        }
        self.closed_tx.send_replace(true);
        let entries: Vec<Arc<StreamEntry>> = {
            let mut registry = lock(&self.registry);
            registry.streams.drain().map(|(_id, entry)| entry).collect()
        };
        for entry in entries {
            entry.mark_session_end(&end);
        }
    }

    fn fail_session(&self, end: SessionEnd) {
        self.set_closed(end);
        self.signal_shutdown();
    }

    fn signal_shutdown(&self) {
        self.shutdown_tx.send_replace(true);
    }

    async fn wait_tasks(&self, timeout: Duration) {
        let handles: Vec<JoinHandle<()>> = {
            let mut tasks = lock(&self.tasks);
            tasks.drain(..).collect()
        };
        let deadline = tokio::time::Instant::now() + timeout;
        for mut handle in handles {
            match tokio::time::timeout_at(deadline, &mut handle).await {
                Ok(Ok(())) => {}
                Ok(Err(err)) => tracing::debug!(error = %err, "mux background task join error"),
                Err(_) => {
                    handle.abort();
                    if let Err(err) = handle.await {
                        tracing::debug!(error = %err, "mux background task failed after abort");
                    }
                }
            }
        }
    }

    fn abort_tasks(&self) {
        let handles: Vec<JoinHandle<()>> = {
            let mut tasks = lock(&self.tasks);
            tasks.drain(..).collect()
        };
        for handle in handles {
            handle.abort();
        }
    }
}

/// Session-level multiplexer over one E2EE encrypted splice.
pub struct MuxSession {
    inner: Arc<SessionInner>,
    accept_rx: Option<mpsc::Receiver<MuxStream>>,
}

impl std::fmt::Debug for MuxSession {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuxSession")
            .field("alive", &self.is_alive())
            .finish_non_exhaustive()
    }
}

impl MuxSession {
    /// Starts a client-side mux session over a `mux_v1` encrypted stream.
    ///
    /// # Errors
    /// Returns [`SdkError::Handshake`] when the stream did not negotiate
    /// `mux_v1`, or [`SdkError::Mux`] when the stream limit is zero.
    pub fn client(stream: SecureStream, config: MuxConfig) -> Result<Self, SdkError> {
        let inner = build_session(MuxRole::Client, stream, config, None)?;
        Ok(Self {
            inner,
            accept_rx: None,
        })
    }

    /// Starts a host-side mux session that accepts client-opened streams.
    ///
    /// # Errors
    /// Returns [`SdkError::Handshake`] when the stream did not negotiate
    /// `mux_v1`, or [`SdkError::Mux`] when the stream limit is zero.
    pub fn host(stream: SecureStream, config: MuxConfig) -> Result<Self, SdkError> {
        if config.max_concurrent_streams == 0 {
            return Err(SdkError::Mux(
                "max_concurrent_streams must be greater than zero".to_owned(),
            ));
        }
        let (accept_tx, accept_rx) = mpsc::channel(config.max_concurrent_streams);
        let inner = build_session(MuxRole::Host, stream, config, Some(accept_tx))?;
        Ok(Self {
            inner,
            accept_rx: Some(accept_rx),
        })
    }

    /// Returns whether the underlying splice is still open.
    #[must_use]
    pub fn is_alive(&self) -> bool {
        !self.inner.is_closed()
    }

    /// Returns the WebSocket close code that ended the session, if closed.
    #[must_use]
    pub fn closed_code(&self) -> Option<u16> {
        self.inner.end_state().map(|end| end.code)
    }

    /// Opens a new client logical stream.
    ///
    /// # Errors
    /// Returns an error when the session is closed or draining, when the
    /// concurrent stream limit is reached, or when the open frame cannot be sent.
    pub async fn open_stream(&self) -> Result<MuxStream, SdkError> {
        self.inner.open_stream()
    }

    /// Accepts the next client-opened stream on a host session.
    pub async fn accept_stream(&mut self) -> Option<MuxStream> {
        let rx = self.accept_rx.as_mut()?;
        let mut closed_rx = self.inner.closed_tx.subscribe();
        if *closed_rx.borrow() {
            return None;
        }
        tokio::select! {
            biased;
            stream = rx.recv() => stream,
            result = closed_rx.wait_for(|closed| *closed) => {
                if let Err(err) = result {
                    tracing::debug!(error = %err, "mux closed watch dropped");
                }
                None
            }
        }
    }

    /// Sends `GoAway`, terminates active streams and closes the splice.
    pub async fn close(&self) {
        if !self.inner.is_closed() {
            let last_stream_id = lock(&self.inner.registry).last_peer_stream_id;
            self.inner
                .send_frame_best_effort(MuxFrame::GoAway { last_stream_id }, "goaway");
            if let Err(err) = self.inner.outbound_tx.send(WriterMsg::Close) {
                tracing::debug!(error = %err, "mux writer channel closed during close");
            }
            self.inner.set_closed(SessionEnd::local_closed());
        }
        self.inner.wait_tasks(SESSION_CLOSE_TIMEOUT).await;
    }
}

impl Drop for MuxSession {
    fn drop(&mut self) {
        self.inner.fail_session(SessionEnd::local_closed());
        self.inner.abort_tasks();
    }
}

fn build_session(
    role: MuxRole,
    stream: SecureStream,
    config: MuxConfig,
    accept_tx: Option<mpsc::Sender<MuxStream>>,
) -> Result<Arc<SessionInner>, SdkError> {
    if stream.mode() != HandshakeMode::MuxV1 {
        return Err(SdkError::Handshake(format!(
            "mux session requires mux_v1, negotiated {:?}",
            stream.mode()
        )));
    }
    if config.max_concurrent_streams == 0 {
        return Err(SdkError::Mux(
            "max_concurrent_streams must be greater than zero".to_owned(),
        ));
    }
    let (outbound_tx, outbound_rx) = mpsc::unbounded_channel();
    let (closed_tx, _closed_rx) = watch::channel(false);
    let (shutdown_tx, _shutdown_rx) = watch::channel(false);
    let inner = Arc::new(SessionInner {
        role,
        config,
        outbound_tx,
        registry: Mutex::new(Registry::new()),
        end_state: Mutex::new(None),
        closed_tx,
        shutdown_tx,
        tasks: Mutex::new(Vec::new()),
        accept_tx,
    });
    let (sender, receiver) = stream.split();
    let reader = tokio::spawn(run_reader(Arc::clone(&inner), receiver));
    let writer = tokio::spawn(run_writer(Arc::clone(&inner), sender, outbound_rx));
    lock(&inner.tasks).extend([reader, writer]);
    Ok(inner)
}

async fn wait_for_shutdown(rx: &mut watch::Receiver<bool>) {
    if *rx.borrow() {
        return;
    }
    match rx.wait_for(|stopped| *stopped).await {
        Ok(_) => {}
        Err(err) => tracing::debug!(error = %err, "mux shutdown watch dropped"),
    }
}

async fn run_writer(
    inner: Arc<SessionInner>,
    mut sender: SecureSender,
    mut rx: mpsc::UnboundedReceiver<WriterMsg>,
) {
    let mut shutdown = inner.shutdown_tx.subscribe();
    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            biased;
            () = wait_for_shutdown(&mut shutdown) => break,
            msg = rx.recv() => match msg {
                Some(WriterMsg::Frame(bytes)) => {
                    if let Err(err) = sender.send(&bytes).await {
                        tracing::debug!(error = %err, "mux writer send failed");
                        inner.fail_session(SessionEnd::from_error(&err));
                        break;
                    }
                }
                Some(WriterMsg::Close) | None => {
                    if let Err(err) = sender.close().await {
                        tracing::debug!(error = %err, "mux writer close failed");
                    }
                    break;
                }
            }
        }
    }
    inner.signal_shutdown();
}

async fn run_reader(inner: Arc<SessionInner>, mut receiver: SecureReceiver) {
    let mut shutdown = inner.shutdown_tx.subscribe();
    loop {
        if *shutdown.borrow() {
            break;
        }
        tokio::select! {
            biased;
            () = wait_for_shutdown(&mut shutdown) => break,
            incoming = receiver.recv() => match incoming {
                Ok(Some(bytes)) => {
                    if let Err(err) = process_frame(&inner, &bytes) {
                        tracing::debug!(error = %err, "mux session protocol error");
                        inner.fail_session(SessionEnd::from_error(&err));
                        break;
                    }
                }
                Ok(None) => {
                    inner.fail_session(SessionEnd::new(1000, "session_closed"));
                    break;
                }
                Err(err) => {
                    tracing::debug!(error = %err, "mux receiver closed");
                    inner.fail_session(SessionEnd::from_error(&err));
                    break;
                }
            }
        }
    }
    inner.signal_shutdown();
}

fn process_frame(inner: &Arc<SessionInner>, bytes: &[u8]) -> Result<(), SdkError> {
    let frame = MuxFrame::decode(bytes)
        .map_err(|err| SdkError::Mux(format!("invalid mux frame: {err}")))?;
    match frame {
        MuxFrame::Open { stream_id } => match inner.role {
            MuxRole::Client => Err(SdkError::Mux(format!(
                "host attempted to open stream {stream_id} on a client session"
            ))),
            MuxRole::Host => accept_opened_stream(inner, stream_id),
        },
        MuxFrame::Data { stream_id, payload } => {
            if let Some(entry) = inner.stream(stream_id) {
                if let Err(code) = entry.on_data(&payload) {
                    entry.mark_reset(code);
                    inner.send_reset(stream_id, code);
                }
            } else {
                tracing::debug!(stream_id, "ignoring mux data for unknown stream");
            }
            Ok(())
        }
        MuxFrame::Fin { stream_id } => {
            if let Some(entry) = inner.stream(stream_id) {
                if let Err(code) = entry.on_fin() {
                    entry.mark_reset(code);
                    inner.send_reset(stream_id, code);
                }
            } else {
                tracing::debug!(stream_id, "ignoring mux fin for unknown stream");
            }
            Ok(())
        }
        MuxFrame::Reset { stream_id, code } => {
            if let Some(entry) = inner.stream(stream_id) {
                entry.mark_reset(code);
            } else {
                tracing::debug!(stream_id, "ignoring mux reset for unknown stream");
            }
            Ok(())
        }
        MuxFrame::WindowUpdate {
            stream_id,
            increment,
        } => {
            if let Some(entry) = inner.stream(stream_id) {
                if let Err(code) = entry.on_window_update(increment) {
                    entry.mark_reset(code);
                    inner.send_reset(stream_id, code);
                }
            } else {
                tracing::debug!(stream_id, "ignoring mux window update for unknown stream");
            }
            Ok(())
        }
        MuxFrame::GoAway { last_stream_id } => {
            lock(&inner.registry).peer_goaway_received = true;
            tracing::debug!(last_stream_id, "mux goaway received");
            Ok(())
        }
    }
}

fn accept_opened_stream(inner: &Arc<SessionInner>, stream_id: u32) -> Result<(), SdkError> {
    let stream = match inner.register_host_stream(stream_id) {
        Ok(stream) => stream,
        Err(code) => {
            inner.send_reset(stream_id, code);
            return Ok(());
        }
    };
    let Some(accept_tx) = &inner.accept_tx else {
        tracing::warn!(stream_id, "host mux session missing accept channel");
        return Err(SdkError::Mux(
            "host mux session has no accept channel".to_owned(),
        ));
    };
    match accept_tx.try_send(stream) {
        Ok(()) => Ok(()),
        Err(err) => {
            let mut stream = match err {
                mpsc::error::TrySendError::Full(stream) => {
                    tracing::debug!(stream_id, "mux accept queue full; rejecting stream");
                    stream
                }
                mpsc::error::TrySendError::Closed(stream) => {
                    tracing::debug!(stream_id, "mux accept queue closed; rejecting stream");
                    stream
                }
            };
            stream.reset(ResetCode::StreamLimitExceeded);
            Ok(())
        }
    }
}

#[derive(Debug, Clone)]
struct RecvState {
    buffer: VecDeque<u8>,
    fin_received: bool,
    reset: Option<ResetCode>,
    session_end: Option<SessionEnd>,
    consumed_since_update: u32,
    waker: Option<Waker>,
}

impl RecvState {
    fn new() -> Self {
        Self {
            buffer: VecDeque::new(),
            fin_received: false,
            reset: None,
            session_end: None,
            consumed_since_update: 0,
            waker: None,
        }
    }
}

#[derive(Debug, Clone)]
struct SendState {
    window: u32,
    fin_sent: bool,
    reset: Option<ResetCode>,
    session_end: Option<SessionEnd>,
    waker: Option<Waker>,
}

impl SendState {
    fn new() -> Self {
        Self {
            window: INITIAL_STREAM_WINDOW_BYTES,
            fin_sent: false,
            reset: None,
            session_end: None,
            waker: None,
        }
    }
}

struct StreamEntry {
    id: u32,
    recv: Mutex<RecvState>,
    send: Mutex<SendState>,
}

impl std::fmt::Debug for StreamEntry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StreamEntry").field("id", &self.id).finish()
    }
}

enum ReadAction {
    Data {
        bytes: usize,
        window_update: Option<u32>,
    },
    Eof,
    Error(io::Error),
}

enum ShutdownAction {
    AlreadySent,
    SendFin,
}

fn reset_io_error(stream_id: u32, code: ResetCode) -> io::Error {
    io::Error::new(
        io::ErrorKind::ConnectionReset,
        format!("mux stream {stream_id} reset: code={code:?}"),
    )
}

fn sdk_to_io_error(err: &SdkError) -> io::Error {
    match err {
        SdkError::Closed { code, reason } => io::Error::new(
            io::ErrorKind::ConnectionAborted,
            format!("mux session closed: code={code} reason={reason}"),
        ),
        SdkError::Proto(_)
        | SdkError::Ws(_)
        | SdkError::Http(_)
        | SdkError::Json(_)
        | SdkError::Io(_)
        | SdkError::Crypto(_)
        | SdkError::Handshake(_)
        | SdkError::HttpStatus { .. }
        | SdkError::Timeout(_)
        | SdkError::UnexpectedFrame(_)
        | SdkError::Remote { .. }
        | SdkError::Join(_)
        | SdkError::Mux(_)
        | SdkError::StreamLimitExceeded { .. } => {
            io::Error::other(format!("mux write failed: {err}"))
        }
    }
}

impl StreamEntry {
    fn new(id: u32) -> Self {
        Self {
            id,
            recv: Mutex::new(RecvState::new()),
            send: Mutex::new(SendState::new()),
        }
    }

    fn on_data(&self, payload: &[u8]) -> Result<(), ResetCode> {
        let mut recv = lock(&self.recv);
        if recv.reset.is_some() || recv.session_end.is_some() {
            return Ok(());
        }
        if payload.is_empty() || recv.fin_received {
            return Err(ResetCode::ProtocolError);
        }
        let next_len = recv.buffer.len().saturating_add(payload.len());
        let window_bytes = usize::try_from(INITIAL_STREAM_WINDOW_BYTES)
            .map_err(|_| ResetCode::FlowControlError)?;
        if next_len > window_bytes {
            return Err(ResetCode::FlowControlError);
        }
        recv.buffer.extend(payload);
        if let Some(waker) = recv.waker.take() {
            waker.wake();
        }
        Ok(())
    }

    fn on_fin(&self) -> Result<(), ResetCode> {
        let mut recv = lock(&self.recv);
        if recv.reset.is_some() || recv.session_end.is_some() {
            return Ok(());
        }
        if recv.fin_received {
            return Err(ResetCode::ProtocolError);
        }
        recv.fin_received = true;
        if let Some(waker) = recv.waker.take() {
            waker.wake();
        }
        Ok(())
    }

    fn on_window_update(&self, increment: u32) -> Result<(), ResetCode> {
        let mut send = lock(&self.send);
        if send.reset.is_some() || send.session_end.is_some() || send.fin_sent {
            return Ok(());
        }
        let next = send
            .window
            .checked_add(increment)
            .ok_or(ResetCode::FlowControlError)?;
        if next > INITIAL_STREAM_WINDOW_BYTES {
            return Err(ResetCode::FlowControlError);
        }
        send.window = next;
        if let Some(waker) = send.waker.take() {
            waker.wake();
        }
        Ok(())
    }

    fn mark_reset(&self, code: ResetCode) {
        {
            let mut recv = lock(&self.recv);
            if recv.reset.is_none() {
                recv.reset = Some(code);
            }
            recv.buffer.clear();
            recv.consumed_since_update = 0;
            if let Some(waker) = recv.waker.take() {
                waker.wake();
            }
        }
        {
            let mut send = lock(&self.send);
            if send.reset.is_none() {
                send.reset = Some(code);
            }
            if let Some(waker) = send.waker.take() {
                waker.wake();
            }
        }
    }

    fn mark_session_end(&self, end: &SessionEnd) {
        {
            let mut recv = lock(&self.recv);
            if recv.session_end.is_none() {
                recv.session_end = Some(end.clone());
            }
            if let Some(waker) = recv.waker.take() {
                waker.wake();
            }
        }
        {
            let mut send = lock(&self.send);
            if send.session_end.is_none() {
                send.session_end = Some(end.clone());
            }
            if let Some(waker) = send.waker.take() {
                waker.wake();
            }
        }
    }

    fn poll_read(&self, cx: &Context<'_>, dst: &mut [u8]) -> Poll<ReadAction> {
        let mut recv = lock(&self.recv);
        if let Some(code) = recv.reset {
            return Poll::Ready(ReadAction::Error(reset_io_error(self.id, code)));
        }
        if !recv.buffer.is_empty() {
            let take = recv.buffer.len().min(dst.len());
            if take > 0 {
                {
                    let mut drained = recv.buffer.drain(..take);
                    for (slot, byte) in dst.iter_mut().zip(drained.by_ref()) {
                        *slot = byte;
                    }
                }
                let Ok(taken) = u32::try_from(take) else {
                    return Poll::Ready(ReadAction::Error(io::Error::other(
                        "mux read size exceeds u32",
                    )));
                };
                recv.consumed_since_update = recv.consumed_since_update.saturating_add(taken);
                let window_update = if recv.consumed_since_update >= WINDOW_UPDATE_THRESHOLD_BYTES {
                    let delta = recv.consumed_since_update;
                    recv.consumed_since_update = 0;
                    Some(delta)
                } else {
                    None
                };
                return Poll::Ready(ReadAction::Data {
                    bytes: take,
                    window_update,
                });
            }
        }
        if recv.fin_received {
            return Poll::Ready(ReadAction::Eof);
        }
        if let Some(end) = &recv.session_end {
            return Poll::Ready(ReadAction::Error(end.to_io_error()));
        }
        recv.waker = Some(cx.waker().clone());
        Poll::Pending
    }

    fn poll_write(&self, cx: &Context<'_>, max_len: usize) -> Poll<io::Result<usize>> {
        let mut send = lock(&self.send);
        if let Some(code) = send.reset {
            return Poll::Ready(Err(reset_io_error(self.id, code)));
        }
        if let Some(end) = &send.session_end {
            return Poll::Ready(Err(end.to_io_error()));
        }
        if send.fin_sent {
            return Poll::Ready(Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                format!("mux stream {} write half is closed", self.id),
            )));
        }
        if send.window == 0 {
            send.waker = Some(cx.waker().clone());
            return Poll::Pending;
        }
        let window = match usize::try_from(send.window) {
            Ok(value) => value,
            Err(_) => {
                return Poll::Ready(Err(io::Error::other(
                    "mux send window exceeds platform usize",
                )));
            }
        };
        let take = max_len.min(window).min(MAX_MUX_DATA_PAYLOAD_BYTES);
        if take == 0 {
            return Poll::Ready(Ok(0));
        }
        let Ok(taken) = u32::try_from(take) else {
            return Poll::Ready(Err(io::Error::other("mux write size exceeds u32")));
        };
        send.window = send.window.saturating_sub(taken);
        send.waker = None;
        Poll::Ready(Ok(take))
    }

    fn begin_shutdown(&self) -> Result<ShutdownAction, io::Error> {
        let mut send = lock(&self.send);
        if let Some(code) = send.reset {
            return Err(reset_io_error(self.id, code));
        }
        if let Some(end) = &send.session_end {
            return Err(end.to_io_error());
        }
        if send.fin_sent {
            return Ok(ShutdownAction::AlreadySent);
        }
        send.fin_sent = true;
        send.waker = None;
        Ok(ShutdownAction::SendFin)
    }

    fn should_reset_on_drop(&self) -> bool {
        let recv_open = {
            let recv = lock(&self.recv);
            recv.reset.is_none() && recv.session_end.is_none() && !recv.fin_received
        };
        let send_open = {
            let send = lock(&self.send);
            send.reset.is_none() && send.session_end.is_none() && !send.fin_sent
        };
        recv_open || send_open
    }
}

struct StreamCloser {
    inner: Arc<SessionInner>,
    entry: Arc<StreamEntry>,
}

impl Drop for StreamCloser {
    fn drop(&mut self) {
        if self.entry.should_reset_on_drop() {
            self.inner.send_reset(self.entry.id, ResetCode::Cancelled);
        }
        self.inner.remove_stream(self.entry.id, &self.entry);
    }
}

/// One bidirectional logical stream multiplexed over a [`MuxSession`].
pub struct MuxStream {
    closer: Arc<StreamCloser>,
}

impl std::fmt::Debug for MuxStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MuxStream")
            .field("id", &self.id())
            .finish_non_exhaustive()
    }
}

impl MuxStream {
    fn new(inner: Arc<SessionInner>, entry: Arc<StreamEntry>) -> Self {
        Self {
            closer: Arc::new(StreamCloser { inner, entry }),
        }
    }

    /// Logical stream identifier.
    #[must_use]
    pub fn id(&self) -> u32 {
        self.closer.entry.id
    }

    /// Immediately resets this stream without affecting other streams.
    pub fn reset(&mut self, code: ResetCode) {
        self.closer.entry.mark_reset(code);
        self.closer.inner.send_reset(self.id(), code);
    }

    /// Splits into independent read and write halves.
    #[must_use]
    pub fn into_split(self) -> (MuxStreamReader, MuxStreamWriter) {
        let closer = self.closer;
        (
            MuxStreamReader {
                closer: Arc::clone(&closer),
            },
            MuxStreamWriter { closer },
        )
    }

    fn poll_read_inner(&self, cx: &mut Context<'_>, buf: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        poll_stream_read(&self.closer, cx, buf)
    }

    fn poll_write_inner(&self, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        poll_stream_write(&self.closer, cx, buf)
    }

    fn poll_shutdown_inner(&self, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        poll_stream_shutdown(&self.closer)
    }
}

fn poll_stream_read(
    closer: &StreamCloser,
    cx: &mut Context<'_>,
    buf: &mut ReadBuf<'_>,
) -> Poll<io::Result<()>> {
    if buf.remaining() == 0 {
        return Poll::Ready(Ok(()));
    }
    match closer.entry.poll_read(cx, buf.initialize_unfilled()) {
        Poll::Pending => Poll::Pending,
        Poll::Ready(ReadAction::Eof) => Poll::Ready(Ok(())),
        Poll::Ready(ReadAction::Error(err)) => Poll::Ready(Err(err)),
        Poll::Ready(ReadAction::Data {
            bytes,
            window_update,
        }) => {
            buf.advance(bytes);
            if let Some(increment) = window_update {
                closer.inner.send_window_update(closer.entry.id, increment);
            }
            Poll::Ready(Ok(()))
        }
    }
}

fn poll_stream_write(
    closer: &StreamCloser,
    cx: &mut Context<'_>,
    buf: &[u8],
) -> Poll<io::Result<usize>> {
    if buf.is_empty() {
        return Poll::Ready(Ok(0));
    }
    match closer.entry.poll_write(cx, buf.len()) {
        Poll::Pending => Poll::Pending,
        Poll::Ready(Err(err)) => Poll::Ready(Err(err)),
        Poll::Ready(Ok(take)) => {
            let Some(payload) = buf.get(..take) else {
                return Poll::Ready(Err(io::Error::other(
                    "mux write slice exceeds caller buffer",
                )));
            };
            let frame = MuxFrame::Data {
                stream_id: closer.entry.id,
                payload: payload.to_vec(),
            };
            match closer.inner.send_frame(frame) {
                Ok(()) => Poll::Ready(Ok(take)),
                Err(err) => Poll::Ready(Err(sdk_to_io_error(&err))),
            }
        }
    }
}

fn poll_stream_shutdown(closer: &StreamCloser) -> Poll<io::Result<()>> {
    match closer.entry.begin_shutdown() {
        Ok(ShutdownAction::AlreadySent) => Poll::Ready(Ok(())),
        Ok(ShutdownAction::SendFin) => match closer.inner.send_frame(MuxFrame::Fin {
            stream_id: closer.entry.id,
        }) {
            Ok(()) => Poll::Ready(Ok(())),
            Err(err) => Poll::Ready(Err(sdk_to_io_error(&err))),
        },
        Err(err) => Poll::Ready(Err(err)),
    }
}

impl AsyncRead for MuxStream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.poll_read_inner(cx, buf)
    }
}

impl AsyncWrite for MuxStream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.poll_write_inner(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_shutdown_inner(cx)
    }
}

/// Read half of a split [`MuxStream`].
pub struct MuxStreamReader {
    closer: Arc<StreamCloser>,
}

impl AsyncRead for MuxStreamReader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        poll_stream_read(&self.closer, cx, buf)
    }
}

/// Write half of a split [`MuxStream`].
pub struct MuxStreamWriter {
    closer: Arc<StreamCloser>,
}

impl AsyncWrite for MuxStreamWriter {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        poll_stream_write(&self.closer, cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        poll_stream_shutdown(&self.closer)
    }
}

async fn pump_tcp_to_mux(
    mut reader: OwnedReadHalf,
    mut writer: MuxStreamWriter,
) -> Result<(), SdkError> {
    let mut buf = vec![0_u8; MAX_MUX_DATA_PAYLOAD_BYTES];
    loop {
        let read = reader.read(&mut buf).await?;
        if read == 0 {
            writer.shutdown().await?;
            return Ok(());
        }
        let Some(chunk) = buf.get(..read) else {
            return Err(SdkError::Mux(format!(
                "tcp read returned {read} bytes beyond buffer size {}",
                buf.len()
            )));
        };
        writer.write_all(chunk).await?;
    }
}

async fn pump_mux_to_tcp(
    mut reader: MuxStreamReader,
    mut writer: OwnedWriteHalf,
) -> Result<(), SdkError> {
    let mut buf = vec![0_u8; MAX_MUX_DATA_PAYLOAD_BYTES];
    loop {
        let read = reader.read(&mut buf).await?;
        if read == 0 {
            writer.shutdown().await?;
            return Ok(());
        }
        let Some(chunk) = buf.get(..read) else {
            return Err(SdkError::Mux(format!(
                "mux read returned {read} bytes beyond buffer size {}",
                buf.len()
            )));
        };
        writer.write_all(chunk).await?;
    }
}

/// Bridges one logical mux stream with a local TCP connection, preserving
/// half-close (EOF in one direction does not tear down the other).
///
/// # Errors
/// Returns the first transport, IO or mux error observed in either direction.
pub async fn bridge_mux_stream_tcp(stream: MuxStream, tcp: TcpStream) -> Result<(), SdkError> {
    let (mux_reader, mux_writer) = stream.into_split();
    let (tcp_reader, tcp_writer) = tcp.into_split();
    let mut to_remote = tokio::spawn(pump_tcp_to_mux(tcp_reader, mux_writer));
    let mut to_local = tokio::spawn(pump_mux_to_tcp(mux_reader, tcp_writer));
    let mut remote_done = false;
    let mut local_done = false;
    let mut failure: Option<SdkError> = None;
    while !remote_done || !local_done {
        tokio::select! {
            result = &mut to_remote, if !remote_done => {
                remote_done = true;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        failure = Some(err);
                        break;
                    }
                    Err(err) => {
                        failure = Some(SdkError::Join(err.to_string()));
                        break;
                    }
                }
            }
            result = &mut to_local, if !local_done => {
                local_done = true;
                match result {
                    Ok(Ok(())) => {}
                    Ok(Err(err)) => {
                        failure = Some(err);
                        break;
                    }
                    Err(err) => {
                        failure = Some(SdkError::Join(err.to_string()));
                        break;
                    }
                }
            }
        }
    }
    if failure.is_some() {
        if !remote_done {
            to_remote.abort();
            if let Err(err) = to_remote.await {
                tracing::debug!(error = %err, "aborted tcp->mux pump task failed");
            }
        }
        if !local_done {
            to_local.abort();
            if let Err(err) = to_local.await {
                tracing::debug!(error = %err, "aborted mux->tcp pump task failed");
            }
        }
    }
    match failure {
        Some(err) => Err(err),
        None => Ok(()),
    }
}

#[cfg(test)]
#[path = "test/mux.rs"]
mod tests;
