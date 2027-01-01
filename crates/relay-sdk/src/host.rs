//! Host-side SDK: keeps an outbound Control connection to a Cell and splices
//! incoming leases to a local TCP target with E2EE.

use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use relay_proto::HandshakeMode;
use relay_proto::mux::{DEFAULT_MAX_CONCURRENT_STREAMS, ResetCode};
use relay_proto::protocol::{ControlMessage, PROTOCOL_VERSION, validate_ws_url};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;
use tokio_tungstenite::tungstenite::Message;

use crate::error::SdkError;
use crate::mux::{MuxConfig, MuxSession, bridge_mux_stream_tcp};
use crate::transport::{
    bridge_secure_tcp, connect_ws, host_handshake, init_crypto_provider, map_ws_error,
};

/// Default timeout for the Control `Hello`/`HelloAck` exchange.
pub const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
/// Default timeout for the host side of the E2EE handshake.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default interval between Control WebSocket pings.
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(10);

/// Configuration for [`HostAgent`].
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Base WebSocket URL of the Cell (for example `ws://127.0.0.1:9000`).
    pub cell_ws_url: String,
    /// Host capability token with the `host_control` scope bound to `endpoint_id`.
    pub token: String,
    /// Endpoint identifier registered on the Cell.
    pub endpoint_id: String,
    /// Local TCP target (`host:port`) that spliced streams are bridged to.
    pub target_addr: String,
    /// Timeout for `HelloAck`.
    pub control_timeout: Duration,
    /// Timeout waiting for a dialer's `ClientHello`.
    pub handshake_timeout: Duration,
    /// Interval between keepalive pings on the Control WebSocket.
    pub ping_interval: Duration,
    /// Maximum concurrent logical streams accepted on one mux splice.
    pub max_concurrent_streams: usize,
}

impl HostConfig {
    /// Creates a config with default timeouts.
    #[must_use]
    pub fn new(
        cell_ws_url: impl Into<String>,
        token: impl Into<String>,
        endpoint_id: impl Into<String>,
        target_addr: impl Into<String>,
    ) -> Self {
        Self {
            cell_ws_url: cell_ws_url.into(),
            token: token.into(),
            endpoint_id: endpoint_id.into(),
            target_addr: target_addr.into(),
            control_timeout: DEFAULT_CONTROL_TIMEOUT,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            ping_interval: DEFAULT_PING_INTERVAL,
            max_concurrent_streams: DEFAULT_MAX_CONCURRENT_STREAMS,
        }
    }

    /// Sets the control handshake timeout.
    #[must_use]
    pub const fn with_control_timeout(mut self, timeout: Duration) -> Self {
        self.control_timeout = timeout;
        self
    }

    /// Sets the E2EE handshake timeout.
    #[must_use]
    pub const fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout;
        self
    }

    /// Sets the keepalive ping interval.
    #[must_use]
    pub const fn with_ping_interval(mut self, interval: Duration) -> Self {
        self.ping_interval = interval;
        self
    }

    /// Sets the maximum concurrent logical streams per mux splice.
    #[must_use]
    pub const fn with_max_concurrent_streams(mut self, max: usize) -> Self {
        self.max_concurrent_streams = max;
        self
    }
}

/// Details from the Cell's `HelloAck`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostRegistration {
    /// Negotiated protocol version.
    pub protocol_version: u8,
    /// Cell that accepted the registration.
    pub cell_id: String,
    /// Registered endpoint.
    pub endpoint_id: String,
    /// Cell's suggested heartbeat interval.
    pub heartbeat_interval_ms: u64,
}

/// Handle to a running [`HostAgent`] background task.
pub struct HostHandle {
    registration: HostRegistration,
    shutdown_tx: watch::Sender<bool>,
    task: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for HostHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostHandle")
            .field("registration", &self.registration)
            .finish_non_exhaustive()
    }
}

impl HostHandle {
    /// Returns the registration details from `HelloAck`.
    #[must_use]
    pub fn registration(&self) -> &HostRegistration {
        &self.registration
    }

    /// Endpoint registered by this host.
    #[must_use]
    pub fn endpoint_id(&self) -> &str {
        &self.registration.endpoint_id
    }

    /// Cell that accepted this host.
    #[must_use]
    pub fn cell_id(&self) -> &str {
        &self.registration.cell_id
    }

    /// Signals shutdown and waits briefly for the background task to finish.
    pub async fn shutdown(mut self) {
        if self.shutdown_tx.send(true).is_err() {
            tracing::debug!("host agent task already stopped before shutdown");
        }
        if let Some(mut task) = self.task.take()
            && tokio::time::timeout(Duration::from_secs(2), &mut task)
                .await
                .is_err()
        {
            task.abort();
            if let Err(err) = task.await {
                tracing::debug!(error = %err, "host agent task failed after abort");
            }
        }
    }
}

/// Host agent that exposes a local TCP target through a Cell.
#[derive(Debug)]
pub struct HostAgent;

impl HostAgent {
    /// Connects the Control WebSocket, performs the `Hello`/`HelloAck`
    /// handshake and returns once the endpoint is registered on the Cell.
    ///
    /// # Errors
    /// Returns an HTTP status error when the Cell rejects the host token, a
    /// handshake error when `HelloAck` is invalid, or a transport error.
    pub async fn start(config: HostConfig) -> Result<HostHandle, SdkError> {
        init_crypto_provider();
        if config.max_concurrent_streams == 0 {
            return Err(SdkError::Mux(
                "max_concurrent_streams must be greater than zero".to_owned(),
            ));
        }
        let base = config.cell_ws_url.trim_end_matches('/');
        validate_ws_url(base)?;
        let control_url = format!("{base}/v1/control?endpoint={}", config.endpoint_id);
        let mut ws = connect_ws(&control_url, &config.token).await?;
        let hello = ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            endpoint_id: config.endpoint_id.clone(),
        };
        let text = serde_json::to_string(&hello)?;
        ws.send(Message::text(text)).await.map_err(map_ws_error)?;
        let registration = wait_for_hello_ack(&mut ws, &config).await?;
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let task = tokio::spawn(run_agent(config, ws, shutdown_rx));
        Ok(HostHandle {
            registration,
            shutdown_tx,
            task: Some(task),
        })
    }
}

async fn wait_for_hello_ack(
    ws: &mut crate::transport::WsStream,
    config: &HostConfig,
) -> Result<HostRegistration, SdkError> {
    let deadline = tokio::time::Instant::now() + config.control_timeout;
    loop {
        let incoming = tokio::time::timeout_at(deadline, ws.next())
            .await
            .map_err(|_| SdkError::Timeout("hello_ack"))?;
        match incoming {
            Some(Ok(Message::Text(text))) => {
                let message: ControlMessage = serde_json::from_str(&text)?;
                match message {
                    ControlMessage::HelloAck {
                        protocol_version,
                        cell_id,
                        endpoint_id,
                        heartbeat_interval_ms,
                    } => {
                        if protocol_version != PROTOCOL_VERSION {
                            return Err(SdkError::Handshake(format!(
                                "cell uses protocol version {protocol_version}, expected {PROTOCOL_VERSION}"
                            )));
                        }
                        if endpoint_id != config.endpoint_id {
                            return Err(SdkError::Handshake(format!(
                                "cell acked endpoint {endpoint_id:?}, expected {:?}",
                                config.endpoint_id
                            )));
                        }
                        return Ok(HostRegistration {
                            protocol_version,
                            cell_id,
                            endpoint_id,
                            heartbeat_interval_ms,
                        });
                    }
                    ControlMessage::Error { code, message } => {
                        return Err(SdkError::Remote { code, message });
                    }
                    other @ ControlMessage::Hello { .. }
                    | other @ ControlMessage::OpenSplice { .. }
                    | other @ ControlMessage::Revoke { .. } => {
                        return Err(SdkError::UnexpectedFrame(format!(
                            "expected HelloAck, got {other:?}"
                        )));
                    }
                }
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(Message::Close(frame))) => {
                let (code, reason) = match frame {
                    Some(frame) => (u16::from(frame.code), frame.reason.to_string()),
                    None => (1005, String::new()),
                };
                return Err(SdkError::Closed { code, reason });
            }
            Some(Ok(other)) => {
                return Err(SdkError::UnexpectedFrame(format!(
                    "expected HelloAck text frame, got {other:?}"
                )));
            }
            Some(Err(err)) => return Err(map_ws_error(err)),
            None => {
                return Err(SdkError::Closed {
                    code: 1006,
                    reason: "control socket closed before HelloAck".to_owned(),
                });
            }
        }
    }
}

async fn run_agent(
    config: HostConfig,
    mut ws: crate::transport::WsStream,
    mut shutdown: watch::Receiver<bool>,
) {
    let ping_interval = config.ping_interval.max(Duration::from_millis(100));
    let mut ping = tokio::time::interval(ping_interval);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ping.tick().await;
    loop {
        tokio::select! {
            changed = shutdown.changed() => {
                if changed.is_err() || *shutdown.borrow() {
                    break;
                }
            }
            _ = ping.tick() => {
                if let Err(err) = ws.send(Message::Ping(Vec::new().into())).await {
                    tracing::debug!(error = %err, "control ping failed");
                    break;
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => {
                        match serde_json::from_str::<ControlMessage>(&text) {
                            Ok(ControlMessage::OpenSplice {
                                splice_id,
                                endpoint_id,
                                lease_id,
                                ..
                            }) => {
                                if endpoint_id != config.endpoint_id {
                                    tracing::warn!(
                                        endpoint_id = %endpoint_id,
                                        expected = %config.endpoint_id,
                                        "ignoring OpenSplice for another endpoint"
                                    );
                                    continue;
                                }
                                let task_config = config.clone();
                                tokio::spawn(async move {
                                    if let Err(err) = run_host_splice(task_config, &splice_id, &lease_id).await {
                                        tracing::debug!(
                                            error = %err,
                                            splice_id = %splice_id,
                                            lease_id = %lease_id,
                                            "host splice ended with error"
                                        );
                                    }
                                });
                            }
                            Ok(ControlMessage::Revoke { reason, .. }) => {
                                tracing::info!(reason = %reason, "control revoke notice");
                            }
                            Ok(ControlMessage::Error { code, message }) => {
                                tracing::warn!(code = %code, message = %message, "control error");
                            }
                            Ok(ControlMessage::Hello { .. } | ControlMessage::HelloAck { .. }) => {
                                tracing::debug!("ignoring unexpected control message on established host connection");
                            }
                            Err(err) => {
                                tracing::warn!(error = %err, "invalid control message");
                            }
                        }
                    }
                    Some(Ok(Message::Close(frame))) => {
                        tracing::debug!(?frame, "control connection closed by cell");
                        break;
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(_)) => {}
                    Some(Err(err)) => {
                        tracing::debug!(error = %err, "control socket error");
                        break;
                    }
                    None => break,
                }
            }
        }
    }
    if let Err(err) = ws.close(None).await {
        tracing::debug!(error = %err, "failed to close control websocket");
    }
}

async fn run_host_splice(
    config: HostConfig,
    splice_id: &str,
    lease_id: &str,
) -> Result<(), SdkError> {
    let base = config.cell_ws_url.trim_end_matches('/');
    let url = format!(
        "{base}/v1/splice/host?splice_id={splice_id}&endpoint={}",
        config.endpoint_id
    );
    let ws = connect_ws(&url, &config.token).await?;
    let secure = host_handshake(ws, splice_id, config.handshake_timeout).await?;
    match secure.mode() {
        HandshakeMode::Raw => {
            let tcp = TcpStream::connect(&config.target_addr).await?;
            tracing::debug!(splice_id = %splice_id, lease_id = %lease_id, "host raw splice established");
            bridge_secure_tcp(secure, tcp).await
        }
        HandshakeMode::MuxV1 => {
            tracing::debug!(splice_id = %splice_id, lease_id = %lease_id, "host mux splice established");
            run_host_mux(config, secure, splice_id, lease_id).await
        }
    }
}

async fn run_host_mux(
    config: HostConfig,
    secure: crate::transport::SecureStream,
    splice_id: &str,
    lease_id: &str,
) -> Result<(), SdkError> {
    let mux_config =
        MuxConfig::default().with_max_concurrent_streams(config.max_concurrent_streams);
    let mut session = MuxSession::host(secure, mux_config)?;
    while let Some(mut stream) = session.accept_stream().await {
        let target = config.target_addr.clone();
        let stream_id = stream.id();
        let splice = splice_id.to_owned();
        tokio::spawn(async move {
            match TcpStream::connect(&target).await {
                Ok(tcp) => {
                    if let Err(err) = bridge_mux_stream_tcp(stream, tcp).await {
                        tracing::debug!(
                            stream_id,
                            splice_id = %splice,
                            error = %err,
                            "host mux stream bridge ended"
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(
                        stream_id,
                        splice_id = %splice,
                        error = %err,
                        "host mux target connect failed"
                    );
                    stream.reset(ResetCode::InternalError);
                }
            }
        });
    }
    tracing::debug!(splice_id = %splice_id, lease_id = %lease_id, "host mux session ended");
    Ok(())
}
