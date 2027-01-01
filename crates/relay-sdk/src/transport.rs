//! WebSocket transport, E2EE handshake glue and secure stream halves.

use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use relay_proto::protocol::MAX_PLAINTEXT_CHUNK_BYTES;
use relay_proto::{HandshakeFrame, HandshakeMode};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use crate::e2ee::{E2eeSession, EphemeralKey, RecordReceiver, RecordSender};
use crate::error::SdkError;

/// Concrete WebSocket stream type used by the SDK.
pub type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

static CRYPTO_INIT: std::sync::Once = std::sync::Once::new();

/// Installs the rustls crypto provider once before any TLS client is built.
pub fn init_crypto_provider() {
    CRYPTO_INIT.call_once(|| {
        if rustls::crypto::aws_lc_rs::default_provider()
            .install_default()
            .is_err()
        {
            tracing::debug!("rustls crypto provider was already installed");
        }
    });
}

/// Maps a tungstenite error into the SDK error type, extracting HTTP failures.
pub(crate) fn map_ws_error(err: tungstenite::Error) -> SdkError {
    match err {
        tungstenite::Error::Http(response) => {
            let status = response.status().as_u16();
            let body = response
                .body()
                .as_deref()
                .map(|bytes| String::from_utf8_lossy(bytes).into_owned())
                .unwrap_or_default();
            SdkError::HttpStatus { status, body }
        }
        tungstenite::Error::ConnectionClosed
        | tungstenite::Error::AlreadyClosed
        | tungstenite::Error::Io(_)
        | tungstenite::Error::Tls(_)
        | tungstenite::Error::Capacity(_)
        | tungstenite::Error::Protocol(_)
        | tungstenite::Error::WriteBufferFull(_)
        | tungstenite::Error::Utf8(_)
        | tungstenite::Error::AttackAttempt
        | tungstenite::Error::Url(_)
        | tungstenite::Error::HttpFormat(_) => SdkError::Ws(err),
    }
}

fn header_value(value: &str) -> Result<HeaderValue, SdkError> {
    HeaderValue::from_str(value)
        .map_err(|err| SdkError::Handshake(format!("invalid header value: {err}")))
}

/// Opens a WebSocket connection with an `Authorization: Bearer` header.
pub(crate) async fn connect_ws(url: &str, token: &str) -> Result<WsStream, SdkError> {
    init_crypto_provider();
    let mut request = url.into_client_request().map_err(map_ws_error)?;
    request
        .headers_mut()
        .insert("authorization", header_value(&format!("Bearer {token}"))?);
    let (stream, _response) = connect_async(request).await.map_err(map_ws_error)?;
    Ok(stream)
}

fn close_parts(frame: Option<tungstenite::protocol::CloseFrame>) -> (u16, String) {
    match frame {
        Some(frame) => (u16::from(frame.code), frame.reason.to_string()),
        None => (1005, String::new()),
    }
}

async fn recv_binary_frame(
    ws: &mut WsStream,
    timeout: Duration,
    what: &'static str,
) -> Result<Vec<u8>, SdkError> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let message = tokio::time::timeout_at(deadline, ws.next())
            .await
            .map_err(|_| SdkError::Timeout(what))?;
        match message {
            Some(Ok(Message::Binary(data))) => return Ok(data.to_vec()),
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(Message::Close(frame))) => {
                let (code, reason) = close_parts(frame);
                return Err(SdkError::Closed { code, reason });
            }
            Some(Ok(Message::Text(text))) => {
                return Err(SdkError::UnexpectedFrame(format!("text frame: {text}")));
            }
            Some(Ok(_)) => {}
            Some(Err(err)) => return Err(map_ws_error(err)),
            None => {
                return Err(SdkError::Closed {
                    code: 1006,
                    reason: "connection ended before handshake completed".to_owned(),
                });
            }
        }
    }
}

/// A bidirectional encrypted stream over a spliced WebSocket.
pub struct SecureStream {
    sender: SecureSender,
    receiver: SecureReceiver,
    mode: HandshakeMode,
}

impl std::fmt::Debug for SecureStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecureStream").finish_non_exhaustive()
    }
}

impl SecureStream {
    fn new(ws: WsStream, session: E2eeSession) -> Self {
        let mode = session.mode();
        let (sink, stream) = ws.split();
        let (send, recv) = session.into_halves();
        Self {
            sender: SecureSender {
                sink,
                records: send,
            },
            receiver: SecureReceiver {
                stream,
                records: recv,
            },
            mode,
        }
    }

    /// Returns the data-plane framing mode negotiated by the handshake.
    #[must_use]
    pub fn mode(&self) -> HandshakeMode {
        self.mode
    }

    /// Sends plaintext, splitting it into max-size encrypted records if needed.
    ///
    /// # Errors
    /// Returns a transport or crypto error when the frame cannot be sealed or sent.
    pub async fn send(&mut self, plaintext: &[u8]) -> Result<(), SdkError> {
        self.sender.send(plaintext).await
    }

    /// Receives the next decrypted chunk, or `Ok(None)` on a normal close.
    ///
    /// # Errors
    /// Returns [`SdkError::Closed`] for abnormal close codes (for example 4001
    /// after a revoke) and crypto/transport errors otherwise.
    pub async fn recv(&mut self) -> Result<Option<Vec<u8>>, SdkError> {
        self.receiver.recv().await
    }

    /// Splits the stream into independent send and receive halves.
    #[must_use]
    pub fn split(self) -> (SecureSender, SecureReceiver) {
        (self.sender, self.receiver)
    }

    /// Sends a normal WebSocket close frame.
    pub async fn close(mut self) {
        if let Err(err) = self.sender.close().await {
            tracing::debug!(error = %err, "failed to send secure stream close frame");
        }
    }
}

/// Sending half of a [`SecureStream`].
pub struct SecureSender {
    sink: SplitSink<WsStream, Message>,
    records: RecordSender,
}

impl SecureSender {
    /// Encrypts and sends plaintext, chunked to `MAX_PLAINTEXT_CHUNK_BYTES`.
    ///
    /// # Errors
    /// Returns a crypto or transport error when sealing or sending fails.
    pub async fn send(&mut self, plaintext: &[u8]) -> Result<(), SdkError> {
        if plaintext.is_empty() {
            return Ok(());
        }
        for chunk in plaintext.chunks(MAX_PLAINTEXT_CHUNK_BYTES) {
            let record = self.records.seal(chunk)?;
            self.sink
                .send(Message::binary(record))
                .await
                .map_err(map_ws_error)?;
        }
        Ok(())
    }

    /// Sends a close frame and closes the sink.
    ///
    /// # Errors
    /// Returns a transport error when sending the close frame fails.
    pub async fn close(&mut self) -> Result<(), SdkError> {
        self.sink
            .send(Message::Close(None))
            .await
            .map_err(map_ws_error)?;
        if let Err(err) = self.sink.close().await {
            tracing::debug!(error = %err, "failed to close websocket sink");
        }
        Ok(())
    }
}

/// Receiving half of a [`SecureStream`].
pub struct SecureReceiver {
    stream: SplitStream<WsStream>,
    records: RecordReceiver,
}

impl SecureReceiver {
    /// Receives and decrypts the next chunk, or `Ok(None)` on a clean close.
    ///
    /// # Errors
    /// Returns [`SdkError::Closed`] for non-normal close codes, or a
    /// crypto/transport error on decryption or framing failure.
    pub async fn recv(&mut self) -> Result<Option<Vec<u8>>, SdkError> {
        loop {
            match self.stream.next().await {
                Some(Ok(Message::Binary(data))) => {
                    let plaintext = self.records.open(&data)?;
                    return Ok(Some(plaintext));
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Close(frame))) => {
                    let (code, reason) = close_parts(frame);
                    if code == 1000 {
                        return Ok(None);
                    }
                    return Err(SdkError::Closed { code, reason });
                }
                Some(Ok(Message::Text(text))) => {
                    return Err(SdkError::UnexpectedFrame(format!("text frame: {text}")));
                }
                Some(Ok(_)) => {}
                Some(Err(err)) => return Err(map_ws_error(err)),
                None => return Ok(None),
            }
        }
    }
}

/// Performs the dialer side of the E2EE handshake over a fresh splice socket.
pub(crate) async fn client_handshake(
    mut ws: WsStream,
    splice_id: &str,
    timeout: Duration,
    mode: HandshakeMode,
) -> Result<SecureStream, SdkError> {
    let key = EphemeralKey::generate();
    let hello = key.client_hello_with_mode(splice_id, mode);
    ws.send(Message::binary(hello.encode()?))
        .await
        .map_err(map_ws_error)?;
    let bytes = recv_binary_frame(&mut ws, timeout, "server_hello").await?;
    let frame = HandshakeFrame::decode(&bytes)?;
    let selected = frame.mode();
    if selected != mode {
        return Err(SdkError::Handshake(format!(
            "host selected framing mode {selected:?}, but dialer requested {mode:?}"
        )));
    }
    let session = key.derive_dialer(&frame, splice_id)?;
    Ok(SecureStream::new(ws, session))
}

/// Performs the host side of the E2EE handshake over a fresh splice socket.
///
/// The host supports both `raw` and `mux_v1`; the selected mode echoes the
/// dialer's `ClientHello` mode so it is bound into the transcript salt.
pub(crate) async fn host_handshake(
    mut ws: WsStream,
    splice_id: &str,
    timeout: Duration,
) -> Result<SecureStream, SdkError> {
    let bytes = recv_binary_frame(&mut ws, timeout, "client_hello").await?;
    let frame = HandshakeFrame::decode(&bytes)?;
    let selected = frame.mode();
    let key = EphemeralKey::generate();
    let public_key = key.public_hex();
    let session = key.derive_host(&frame, splice_id)?;
    let reply = HandshakeFrame::ServerHello {
        version: relay_proto::E2EE_VERSION,
        splice_id: splice_id.to_owned(),
        public_key,
        mode: selected,
    };
    ws.send(Message::binary(reply.encode()?))
        .await
        .map_err(map_ws_error)?;
    Ok(SecureStream::new(ws, session))
}

fn join_error(err: tokio::task::JoinError) -> SdkError {
    SdkError::Join(err.to_string())
}

async fn pump_tcp_to_secure(
    mut reader: OwnedReadHalf,
    mut sender: SecureSender,
) -> Result<(), SdkError> {
    let mut buf = vec![0_u8; MAX_PLAINTEXT_CHUNK_BYTES];
    loop {
        let read = reader.read(&mut buf).await?;
        if read == 0 {
            if let Err(err) = sender.close().await {
                tracing::debug!(error = %err, "failed to close secure sender after EOF");
            }
            return Ok(());
        }
        let Some(chunk) = buf.get(..read) else {
            return Err(SdkError::Handshake(format!(
                "tcp read returned {read} bytes beyond buffer size {}",
                buf.len()
            )));
        };
        sender.send(chunk).await?;
    }
}

async fn pump_secure_to_tcp(
    mut receiver: SecureReceiver,
    mut writer: OwnedWriteHalf,
) -> Result<(), SdkError> {
    while let Some(data) = receiver.recv().await? {
        writer.write_all(&data).await?;
    }
    if let Err(err) = writer.shutdown().await {
        tracing::debug!(error = %err, "failed to shutdown tcp writer");
    }
    Ok(())
}

/// Bridges an encrypted splice stream with a local TCP connection until either
/// side closes.
///
/// # Errors
/// Returns the first transport, IO or crypto error observed in either direction.
pub async fn bridge_secure_tcp(stream: SecureStream, tcp: TcpStream) -> Result<(), SdkError> {
    let (sender, receiver) = stream.split();
    let (reader, writer) = tcp.into_split();
    let mut to_remote = tokio::spawn(pump_tcp_to_secure(reader, sender));
    let mut to_local = tokio::spawn(pump_secure_to_tcp(receiver, writer));
    tokio::select! {
        result = &mut to_remote => {
            to_local.abort();
            if let Err(err) = to_local.await {
                tracing::debug!(error = %err, "failed to join aborted tcp writer task");
            }
            result.map_err(join_error)??;
        }
        result = &mut to_local => {
            to_remote.abort();
            if let Err(err) = to_remote.await {
                tracing::debug!(error = %err, "failed to join aborted tcp reader task");
            }
            result.map_err(join_error)??;
        }
    }
    Ok(())
}
