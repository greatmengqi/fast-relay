//! WebSocket transport, splice handshakes and the encrypted stream built on them.

use std::sync::{Arc, Once};
use std::time::Duration;

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt as _, StreamExt as _};
use relay_proto::protocol::MAX_PLAINTEXT_CHUNK_BYTES;
use relay_proto::{HandshakeFrame, HandshakeMode};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::{self, Message};
use tokio_tungstenite::{
    Connector, MaybeTlsStream, WebSocketStream, connect_async_tls_with_config,
};

use crate::e2ee::{
    DialerHandshake, E2eeSession, HostHandshake, HostIdentity, HostIdentityPin, RecordReceiver,
    RecordSender,
};
use crate::error::SdkError;

/// Concrete WebSocket stream type used by the SDK.
pub type WsStream = WebSocketStream<MaybeTlsStream<TcpStream>>;

static CRYPTO_INIT: Once = Once::new();

/// Installs the rustls crypto provider once, before any TLS client is built.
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

/// Turns a refused upgrade into [`SdkError::HttpStatus`]; everything else stays a transport error.
pub(crate) fn map_ws_error(error: tungstenite::Error) -> SdkError {
    let tungstenite::Error::Http(response) = &error else {
        return SdkError::Ws(Box::new(error));
    };
    let retry_after = response
        .headers()
        .get("retry-after")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    SdkError::HttpStatus {
        status: response.status().as_u16(),
        body: response
            .body()
            .as_deref()
            .map(error_summary_bytes)
            .unwrap_or_default(),
        retry_after,
    }
}

fn error_summary_bytes(body: &[u8]) -> String {
    error_summary(&String::from_utf8_lossy(body))
}

/// `code: message` of a JSON error body, or the body itself.
pub(crate) fn error_summary(body: &str) -> String {
    let parsed: Option<relay_proto::ErrorResponse> = serde_json::from_str(body).ok();
    parsed.map_or_else(
        || body.to_owned(),
        |error| format!("{}: {}", error.error, error.message),
    )
}

/// Parses a PEM bundle of extra root certificates. A bundle that holds no
/// certificate is an error: silently trusting nothing extra would only surface
/// later as an unexplained TLS failure.
pub(crate) fn parse_ca_bundle(pem: &[u8]) -> Result<Vec<CertificateDer<'static>>, SdkError> {
    let certificates = CertificateDer::pem_slice_iter(pem)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| SdkError::Config(format!("invalid CA certificate: {error}")))?;
    if certificates.is_empty() {
        return Err(SdkError::Config("CA PEM contains no certificate".into()));
    }
    Ok(certificates)
}

fn tls_connector(ca_cert_pem: Option<&[u8]>) -> Result<Option<Connector>, SdkError> {
    let Some(pem) = ca_cert_pem else {
        return Ok(None);
    };
    let invalid = |error: &dyn std::fmt::Display| {
        SdkError::Config(format!("invalid CA certificate: {error}"))
    };
    let mut roots = rustls::RootCertStore::empty();
    for certificate in parse_ca_bundle(pem)? {
        roots.add(certificate).map_err(|error| invalid(&error))?;
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| invalid(&error))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Some(Connector::Rustls(Arc::new(config))))
}

/// What to present when opening a WebSocket.
pub(crate) struct WsRequest<'a> {
    pub url: &'a str,
    pub bearer: Option<&'a str>,
    pub headers: &'a [(&'static str, String)],
    pub ca_cert_pem: Option<&'a [u8]>,
}

/// Opens a WebSocket. `timeout` covers the whole establishment: TCP connect,
/// TLS handshake and the HTTP upgrade. A peer that accepts the connection and
/// then says nothing is given up on, not waited for.
pub(crate) async fn connect_ws(
    request: WsRequest<'_>,
    timeout: Duration,
) -> Result<WsStream, SdkError> {
    init_crypto_provider();
    let header = |value: &str| {
        HeaderValue::from_str(value)
            .map_err(|error| SdkError::Config(format!("invalid header value: {error}")))
    };
    let mut upgrade = request.url.into_client_request().map_err(map_ws_error)?;
    if let Some(token) = request.bearer {
        upgrade
            .headers_mut()
            .insert("authorization", header(&format!("Bearer {token}"))?);
    }
    for (name, value) in request.headers {
        upgrade
            .headers_mut()
            .insert(HeaderName::from_static(name), header(value)?);
    }
    let connector = tls_connector(request.ca_cert_pem)?;
    match tokio::time::timeout(
        timeout,
        connect_async_tls_with_config(upgrade, None, true, connector),
    )
    .await
    {
        Ok(Ok((stream, _response))) => Ok(stream),
        Ok(Err(error)) => Err(map_ws_error(error)),
        Err(_) => Err(SdkError::Timeout("websocket connect")),
    }
}

pub(crate) fn close_parts(frame: Option<tungstenite::protocol::CloseFrame>) -> (u16, String) {
    frame.map_or((1005, String::new()), |frame| {
        (u16::from(frame.code), frame.reason.to_string())
    })
}

async fn recv_handshake_frame(
    ws: &mut WsStream,
    deadline: tokio::time::Instant,
    what: &'static str,
) -> Result<HandshakeFrame, SdkError> {
    loop {
        let message = tokio::time::timeout_at(deadline, ws.next())
            .await
            .map_err(|_| SdkError::Timeout(what))?;
        match message {
            Some(Ok(Message::Binary(data))) => return Ok(HandshakeFrame::decode(&data)?),
            Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
            Some(Ok(Message::Text(text))) => {
                return Err(SdkError::UnexpectedFrame(format!("text frame: {text}")));
            }
            Some(Ok(Message::Close(frame))) => {
                let (code, reason) = close_parts(frame);
                return Err(SdkError::Closed { code, reason });
            }
            Some(Err(error)) => return Err(map_ws_error(error)),
            None => {
                return Err(SdkError::Closed {
                    code: 1006,
                    reason: "connection ended during the handshake".into(),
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
        f.debug_struct("SecureStream")
            .field("mode", &self.mode)
            .finish_non_exhaustive()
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

    /// Framing mode negotiated by the handshake.
    #[must_use]
    pub const fn mode(&self) -> HandshakeMode {
        self.mode
    }

    /// Encrypts and sends `plaintext`, in as many records as it needs.
    ///
    /// # Errors
    /// Returns a transport or crypto error.
    pub async fn send(&mut self, plaintext: &[u8]) -> Result<(), SdkError> {
        self.sender.send(plaintext).await
    }

    /// Receives the next decrypted chunk, or `Ok(None)` after a normal close.
    ///
    /// # Errors
    /// Returns [`SdkError::Closed`] for any other close code (for example 4001
    /// after a revocation), or a crypto or transport error.
    pub async fn recv(&mut self) -> Result<Option<Vec<u8>>, SdkError> {
        self.receiver.recv().await
    }

    /// Splits the stream into its two halves.
    #[must_use]
    pub fn split(self) -> (SecureSender, SecureReceiver) {
        (self.sender, self.receiver)
    }

    /// Closes the stream normally.
    pub async fn close(mut self) {
        if let Err(error) = self.sender.close().await {
            tracing::debug!(error = %error, "secure stream close frame was not delivered");
        }
    }
}

/// Sending half of a [`SecureStream`].
pub struct SecureSender {
    sink: SplitSink<WsStream, Message>,
    records: RecordSender,
}

impl std::fmt::Debug for SecureSender {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecureSender").finish_non_exhaustive()
    }
}

impl SecureSender {
    /// Encrypts and sends `plaintext`, split into records of at most 32 KiB.
    ///
    /// # Errors
    /// Returns a crypto or transport error.
    pub async fn send(&mut self, plaintext: &[u8]) -> Result<(), SdkError> {
        for chunk in plaintext.chunks(MAX_PLAINTEXT_CHUNK_BYTES) {
            let record = self.records.seal(chunk)?;
            self.sink
                .send(Message::binary(record))
                .await
                .map_err(map_ws_error)?;
        }
        Ok(())
    }

    /// Sends a normal close frame.
    ///
    /// # Errors
    /// Returns a transport error when the frame cannot be sent.
    pub async fn close(&mut self) -> Result<(), SdkError> {
        self.close_with(1000, "").await
    }

    /// Sends a close frame with `code`.
    ///
    /// # Errors
    /// Returns a transport error when the frame cannot be sent.
    pub async fn close_with(&mut self, code: u16, reason: &str) -> Result<(), SdkError> {
        let frame = tungstenite::protocol::CloseFrame {
            code: code.into(),
            reason: reason.into(),
        };
        self.sink
            .send(Message::Close(Some(frame)))
            .await
            .map_err(map_ws_error)
    }
}

/// Receiving half of a [`SecureStream`].
pub struct SecureReceiver {
    stream: SplitStream<WsStream>,
    records: RecordReceiver,
}

impl std::fmt::Debug for SecureReceiver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecureReceiver").finish_non_exhaustive()
    }
}

impl SecureReceiver {
    /// Receives and decrypts the next chunk, or `Ok(None)` after a normal close.
    ///
    /// # Errors
    /// Returns [`SdkError::Closed`] for any other close code, or a crypto or
    /// transport error.
    pub async fn recv(&mut self) -> Result<Option<Vec<u8>>, SdkError> {
        loop {
            match self.stream.next().await {
                Some(Ok(Message::Binary(data))) => return self.records.open(&data).map(Some),
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
                Some(Ok(Message::Text(text))) => {
                    return Err(SdkError::UnexpectedFrame(format!("text frame: {text}")));
                }
                Some(Ok(Message::Close(frame))) => {
                    let (code, reason) = close_parts(frame);
                    return if code == 1000 {
                        Ok(None)
                    } else {
                        Err(SdkError::Closed { code, reason })
                    };
                }
                Some(Err(error)) => return Err(map_ws_error(error)),
                None => return Ok(None),
            }
        }
    }
}

/// Runs the dialer side of the splice handshake.
pub(crate) async fn client_handshake(
    mut ws: WsStream,
    splice_id: &str,
    timeout: Duration,
    mode: HandshakeMode,
    pin: &HostIdentityPin,
) -> Result<SecureStream, SdkError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let (handshake, hello) = DialerHandshake::start(splice_id, mode)?;
    ws.send(Message::binary(hello.encode()?))
        .await
        .map_err(map_ws_error)?;
    let server_hello = recv_handshake_frame(&mut ws, deadline, "server_hello").await?;
    let (handshake, finish) = handshake.handle_server_hello(&server_hello, pin)?;
    ws.send(Message::binary(finish.encode()?))
        .await
        .map_err(map_ws_error)?;
    Ok(SecureStream::new(ws, handshake.into_session()?))
}

/// Runs the host side of the splice handshake. The framing mode is the
/// dialer's choice; it is bound into the handshake, so it cannot be altered in transit.
pub(crate) async fn host_handshake(
    mut ws: WsStream,
    splice_id: &str,
    timeout: Duration,
    identity: &HostIdentity,
) -> Result<SecureStream, SdkError> {
    let deadline = tokio::time::Instant::now() + timeout;
    let hello = recv_handshake_frame(&mut ws, deadline, "client_hello").await?;
    let (handshake, reply) = HostHandshake::start(identity, &hello, splice_id)?;
    ws.send(Message::binary(reply.encode()?))
        .await
        .map_err(map_ws_error)?;
    let finish = recv_handshake_frame(&mut ws, deadline, "client_finish").await?;
    Ok(SecureStream::new(
        ws,
        handshake.handle_client_finish(&finish)?,
    ))
}

async fn pump_tcp_to_secure(
    mut reader: OwnedReadHalf,
    mut sender: SecureSender,
) -> Result<(), SdkError> {
    let mut buffer = vec![0_u8; MAX_PLAINTEXT_CHUNK_BYTES];
    loop {
        let read = reader.read(&mut buffer).await?;
        let Some(chunk) = buffer.get(..read).filter(|chunk| !chunk.is_empty()) else {
            // Local end of stream: everything sent so far is delivered, then the splice closes.
            return sender.close().await;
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
    writer.shutdown().await?;
    Ok(())
}

/// Bridges a raw encrypted splice with a local TCP connection.
///
/// A raw splice is one WebSocket, which has no half-close: when either side
/// reaches the end of its stream, the bytes it already sent are delivered and
/// the splice ends for both directions. Use a mux session for protocols that
/// keep reading after they finished writing.
///
/// # Errors
/// Returns the first transport, IO or crypto error of either direction.
pub async fn bridge_secure_tcp(stream: SecureStream, tcp: TcpStream) -> Result<(), SdkError> {
    let (sender, receiver) = stream.split();
    let (reader, writer) = tcp.into_split();
    tokio::select! {
        result = pump_tcp_to_secure(reader, sender) => result,
        result = pump_secure_to_tcp(receiver, writer) => result,
    }
}

#[cfg(test)]
#[path = "test/transport.rs"]
mod tests;
