//! Host-side SDK: keeps an outbound Control connection to a Cell and splices
//! incoming leases to a local TCP target with E2EE.

use std::sync::Arc;
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable};
use futures_util::{SinkExt, StreamExt};
use std::sync::Mutex as StdMutex;

use relay_proto::HandshakeMode;
use relay_proto::mux::{DEFAULT_MAX_CONCURRENT_STREAMS, ResetCode};
use relay_proto::protocol::{
    AssignRequest, AssignResponse, ControlMessage, PROTOCOL_VERSION, validate_ws_url,
};
use tokio::net::TcpStream;
use tokio::sync::Notify;
use tokio::time::MissedTickBehavior;
use tokio_tungstenite::tungstenite::Message;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::e2ee::HostIdentity;
use crate::error::SdkError;
use crate::mux::{MuxConfig, MuxSession, bridge_mux_stream_tcp};
use crate::transport::{
    WsStream, bridge_secure_tcp, connect_ws, host_handshake, init_crypto_provider, map_ws_error,
};

/// Default timeout for the Control `Hello`/`HelloAck` exchange.
pub const DEFAULT_CONTROL_TIMEOUT: Duration = Duration::from_secs(10);
/// Default timeout for the host side of the E2EE handshake.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// Default interval between Control WebSocket pings.
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(10);
/// Default minimum delay between Control reconnect attempts.
pub const DEFAULT_RECONNECT_MIN_DELAY: Duration = Duration::from_millis(100);
/// Default maximum delay between Control reconnect attempts.
pub const DEFAULT_RECONNECT_MAX_DELAY: Duration = Duration::from_secs(2);

/// Configuration for [`HostAgent`].
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Optional Director base URL used for HA assignment. When set, the host
    /// obtains Cell assignments and short-lived tokens from `POST /v1/assign`
    /// and automatically migrates when a Cell drains or fails.
    pub director_url: Option<String>,
    /// Base WebSocket URL of the Cell (for example `ws://127.0.0.1:9000`).
    /// Ignored when [`Self::director_url`] is configured.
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
    /// Static host identity used for Noise XX authentication. Generated on
    /// startup when absent.
    pub identity: Option<HostIdentity>,
    /// Optional custom trust root CA in PEM format for WSS connections.
    pub ca_cert_pem: Option<Vec<u8>>,
    /// Minimum reconnect backoff delay.
    pub reconnect_min_delay: Duration,
    /// Maximum reconnect backoff delay.
    pub reconnect_max_delay: Duration,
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
            director_url: None,
            cell_ws_url: cell_ws_url.into(),
            token: token.into(),
            endpoint_id: endpoint_id.into(),
            target_addr: target_addr.into(),
            control_timeout: DEFAULT_CONTROL_TIMEOUT,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            ping_interval: DEFAULT_PING_INTERVAL,
            max_concurrent_streams: DEFAULT_MAX_CONCURRENT_STREAMS,
            identity: None,
            ca_cert_pem: None,
            reconnect_min_delay: DEFAULT_RECONNECT_MIN_DELAY,
            reconnect_max_delay: DEFAULT_RECONNECT_MAX_DELAY,
        }
    }

    /// Creates an HA config that obtains Cell assignments from a Director LB URL.
    #[must_use]
    pub fn new_ha(
        director_url: impl Into<String>,
        token: impl Into<String>,
        endpoint_id: impl Into<String>,
        target_addr: impl Into<String>,
    ) -> Self {
        Self::new("", token, endpoint_id, target_addr).with_director_url(director_url)
    }

    /// Creates an HA config that obtains Cell assignments from a Director LB URL.
    #[must_use]
    pub fn for_director(
        director_url: impl Into<String>,
        token: impl Into<String>,
        endpoint_id: impl Into<String>,
        target_addr: impl Into<String>,
    ) -> Self {
        Self::new_ha(director_url, token, endpoint_id, target_addr)
    }

    /// Enables Director-driven HA assignment through a single Director/LB URL.
    #[must_use]
    pub fn with_director_url(mut self, director_url: impl Into<String>) -> Self {
        self.director_url = Some(director_url.into());
        self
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

    /// Sets the static host identity used for Noise XX authentication.
    #[must_use]
    pub fn with_identity(mut self, identity: HostIdentity) -> Self {
        self.identity = Some(identity);
        self
    }

    /// Sets the static host identity (alias for [`Self::with_identity`]).
    #[must_use]
    pub fn with_host_identity(self, identity: HostIdentity) -> Self {
        self.with_identity(identity)
    }

    /// Configures a custom trust root CA (PEM) for WSS connections.
    #[must_use]
    pub fn with_ca_cert_pem(mut self, pem: impl Into<Vec<u8>>) -> Self {
        self.ca_cert_pem = Some(pem.into());
        self
    }

    /// Sets the reconnect backoff bounds.
    #[must_use]
    pub const fn with_reconnect_delays(mut self, min: Duration, max: Duration) -> Self {
        self.reconnect_min_delay = min;
        self.reconnect_max_delay = max;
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
    current_cell: Arc<StdMutex<String>>,
    identity_public_key: [u8; 32],
    control_cancel: CancellationToken,
    splice_cancel: CancellationToken,
    control_closed: Arc<Notify>,
    tracker: TaskTracker,
}

impl std::fmt::Debug for HostHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HostHandle")
            .field("registration", &self.registration)
            .field("identity_public_key", &self.public_key_hex())
            .finish_non_exhaustive()
    }
}

impl Drop for HostHandle {
    fn drop(&mut self) {
        self.control_cancel.cancel();
        self.splice_cancel.cancel();
        self.tracker.close();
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

    /// Cell that accepted this host at startup.
    #[must_use]
    pub fn cell_id(&self) -> &str {
        &self.registration.cell_id
    }

    /// Returns the currently assigned Cell id, updated after HA failover.
    #[must_use]
    pub fn current_cell_id(&self) -> String {
        self.current_cell.lock().map_or_else(
            |poisoned| poisoned.into_inner().clone(),
            |guard| guard.clone(),
        )
    }

    /// Returns the 32-byte host static public key used by Noise XX.
    #[must_use]
    pub const fn public_key_bytes(&self) -> [u8; 32] {
        self.identity_public_key
    }

    /// Returns the lowercase hex host static public key.
    #[must_use]
    pub fn public_key_hex(&self) -> String {
        relay_proto::hex::encode(&self.identity_public_key)
    }

    /// Cancels all background tasks and waits briefly for them to finish.
    ///
    /// The Control WebSocket is closed first so the Cell can unregister the
    /// endpoint and cancel active splices with the endpoint-offline code before
    /// local splice tasks are torn down.
    pub async fn shutdown(self) {
        self.control_cancel.cancel();
        if tokio::time::timeout(Duration::from_secs(1), self.control_closed.notified())
            .await
            .is_err()
        {
            tracing::warn!("host control connection did not close before shutdown timeout");
        }
        self.splice_cancel.cancel();
        self.tracker.close();
        if tokio::time::timeout(Duration::from_secs(5), self.tracker.wait())
            .await
            .is_err()
        {
            tracing::warn!("host agent background tasks did not stop before shutdown timeout");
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
    pub async fn start(mut config: HostConfig) -> Result<HostHandle, SdkError> {
        init_crypto_provider();
        if config.max_concurrent_streams == 0 {
            return Err(SdkError::Mux(
                "max_concurrent_streams must be greater than zero".to_owned(),
            ));
        }
        let identity = match config.identity.clone() {
            Some(identity) => identity,
            None => HostIdentity::generate()?,
        };
        config.identity = Some(identity.clone());
        let base_token = config.token.clone();
        let http = build_http_client(&config)?;
        if config.director_url.is_some() {
            let assignment = request_assignment(&config, &base_token, &http).await?;
            apply_assignment(&mut config, &assignment);
        }
        let (ws, registration) = connect_control(&config).await?;
        let control_cancel = CancellationToken::new();
        let splice_cancel = CancellationToken::new();
        let control_closed = Arc::new(Notify::new());
        let tracker = TaskTracker::new();
        let current_cell = Arc::new(StdMutex::new(registration.cell_id.clone()));
        let task_config = config;
        let task_control_cancel = control_cancel.clone();
        let task_splice_cancel = splice_cancel.clone();
        let task_closed = Arc::clone(&control_closed);
        let task_tracker = tracker.clone();
        let task_shared = LifecycleShared {
            base_token,
            http,
            current_cell: Arc::clone(&current_cell),
        };
        tracker.spawn(async move {
            run_control_lifecycle(
                task_config,
                task_shared,
                ws,
                task_control_cancel,
                task_splice_cancel,
                task_tracker,
            )
            .await;
            task_closed.notify_one();
        });
        Ok(HostHandle {
            registration,
            current_cell,
            identity_public_key: identity.public_key_bytes(),
            control_cancel,
            splice_cancel,
            control_closed,
            tracker,
        })
    }
}

fn build_http_client(config: &HostConfig) -> Result<reqwest::Client, SdkError> {
    let timeout = config.control_timeout.max(Duration::from_secs(2));
    let mut builder = reqwest::Client::builder().timeout(timeout);
    if let Some(pem) = &config.ca_cert_pem {
        builder = builder.add_root_certificate(reqwest::Certificate::from_pem(pem)?);
    }
    Ok(builder.build()?)
}

async fn request_assignment(
    config: &HostConfig,
    base_token: &str,
    http: &reqwest::Client,
) -> Result<AssignResponse, SdkError> {
    let Some(director_url) = config.director_url.as_deref() else {
        return Err(SdkError::Handshake(
            "director_url is not configured for host assignment".to_owned(),
        ));
    };
    let url = format!("{}/v1/assign", director_url.trim_end_matches('/'));
    let request = AssignRequest {
        endpoint_id: config.endpoint_id.clone(),
    };
    let response = http
        .post(url)
        .bearer_auth(base_token)
        .json(&request)
        .send()
        .await?;
    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        return Err(SdkError::HttpStatus {
            status: status.as_u16(),
            body: crate::client::error_summary_public(&body),
        });
    }
    let assignment: AssignResponse = serde_json::from_str(&body)?;
    if assignment.endpoint_id != config.endpoint_id {
        return Err(SdkError::Handshake(format!(
            "director assigned endpoint {:?} but host requested {:?}",
            assignment.endpoint_id, config.endpoint_id
        )));
    }
    validate_ws_url(assignment.cell_ws_url.trim_end_matches('/'))?;
    Ok(assignment)
}

fn apply_assignment(config: &mut HostConfig, assignment: &AssignResponse) {
    config.cell_ws_url = assignment.cell_ws_url.clone();
    config.token = assignment.token.clone();
}

fn update_current_cell(current_cell: &StdMutex<String>, cell_id: &str) {
    match current_cell.lock() {
        Ok(mut guard) => *guard = cell_id.to_owned(),
        Err(poisoned) => *poisoned.into_inner() = cell_id.to_owned(),
    }
}

fn control_url(config: &HostConfig) -> Result<String, SdkError> {
    let base = config.cell_ws_url.trim_end_matches('/');
    validate_ws_url(base)?;
    Ok(format!("{base}/v1/control?endpoint={}", config.endpoint_id))
}

async fn connect_control(config: &HostConfig) -> Result<(WsStream, HostRegistration), SdkError> {
    let url = control_url(config)?;
    let mut ws = connect_ws(&url, &config.token, config.ca_cert_pem.as_deref()).await?;
    let hello = ControlMessage::Hello {
        protocol_version: PROTOCOL_VERSION,
        endpoint_id: config.endpoint_id.clone(),
    };
    let text = serde_json::to_string(&hello)?;
    ws.send(Message::text(text)).await.map_err(map_ws_error)?;
    let registration = wait_for_hello_ack(&mut ws, config).await?;
    Ok((ws, registration))
}

fn is_permanent_auth_error(err: &SdkError) -> bool {
    match err {
        SdkError::HttpStatus { status, .. } => matches!(*status, 401 | 403),
        SdkError::Closed { code, .. } => matches!(*code, 4401 | 4403),
        SdkError::Remote { code, .. } => matches!(code.as_str(), "unauthorized" | "forbidden"),
        SdkError::Proto(_)
        | SdkError::Ws(_)
        | SdkError::Http(_)
        | SdkError::Json(_)
        | SdkError::Io(_)
        | SdkError::Crypto(_)
        | SdkError::Handshake(_)
        | SdkError::HostKeyMismatch { .. }
        | SdkError::Timeout(_)
        | SdkError::UnexpectedFrame(_)
        | SdkError::Join(_)
        | SdkError::Mux(_)
        | SdkError::StreamLimitExceeded { .. } => false,
    }
}

async fn wait_for_hello_ack(
    ws: &mut WsStream,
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

async fn reconnect_control(
    config: &HostConfig,
    cancel: &CancellationToken,
) -> Option<Result<(WsStream, HostRegistration), SdkError>> {
    let backoff = ExponentialBuilder::default()
        .with_min_delay(config.reconnect_min_delay)
        .with_max_delay(config.reconnect_max_delay)
        .with_factor(2.0)
        .with_jitter()
        .with_max_times(usize::MAX);
    let retry = || async {
        if cancel.is_cancelled() {
            return Err(SdkError::Join("host agent cancelled".to_owned()));
        }
        connect_control(config).await
    };
    let future = retry
        .retry(backoff)
        .when(|err| !cancel.is_cancelled() && !is_permanent_auth_error(err))
        .notify(|err, delay| {
            tracing::warn!(
                error = %err,
                delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                "control reconnect failed; retrying with backoff"
            );
        });
    tokio::select! {
        () = cancel.cancelled() => None,
        result = future => Some(result),
    }
}

async fn reconnect_assigned(
    config: &HostConfig,
    base_token: &str,
    http: &reqwest::Client,
    cancel: &CancellationToken,
) -> Option<Result<(HostConfig, WsStream, HostRegistration), SdkError>> {
    let backoff = ExponentialBuilder::default()
        .with_min_delay(config.reconnect_min_delay)
        .with_max_delay(config.reconnect_max_delay)
        .with_factor(2.0)
        .with_jitter()
        .with_max_times(usize::MAX);
    let retry = || async {
        if cancel.is_cancelled() {
            return Err(SdkError::Join("host agent cancelled".to_owned()));
        }
        let attempt = async {
            let assignment = request_assignment(config, base_token, http).await?;
            let mut next = config.clone();
            apply_assignment(&mut next, &assignment);
            let (ws, registration) = connect_control(&next).await?;
            Ok((next, ws, registration))
        };
        tokio::select! {
            () = cancel.cancelled() => Err(SdkError::Join("host agent cancelled".to_owned())),
            result = attempt => result,
        }
    };
    let future = retry
        .retry(backoff)
        .when(|err| !cancel.is_cancelled() && !is_permanent_auth_error(err))
        .notify(|err, delay| {
            tracing::warn!(
                error = %err,
                delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                "host reassign/reconnect failed; retrying with backoff"
            );
        });
    tokio::select! {
        () = cancel.cancelled() => None,
        result = future => Some(result),
    }
}

struct LifecycleShared {
    base_token: String,
    http: reqwest::Client,
    current_cell: Arc<StdMutex<String>>,
}

async fn run_control_lifecycle(
    mut config: HostConfig,
    shared: LifecycleShared,
    mut ws: WsStream,
    control_cancel: CancellationToken,
    splice_cancel: CancellationToken,
    tracker: TaskTracker,
) {
    loop {
        let outcome =
            run_control_session(&config, &mut ws, &control_cancel, &splice_cancel, &tracker).await;
        let wait_for_peer = outcome == SessionOutcome::Shutdown && control_cancel.is_cancelled();
        close_control_socket(&mut ws, wait_for_peer).await;
        if control_cancel.is_cancelled() || outcome == SessionOutcome::Shutdown {
            break;
        }
        if let SessionOutcome::Disconnected { auth_failure } = outcome
            && auth_failure
        {
            tracing::warn!("control connection rejected with auth failure; not reconnecting");
            break;
        }
        tracing::info!("control connection lost; reconnecting with backoff");
        if config.director_url.is_some() {
            let Some(result) =
                reconnect_assigned(&config, &shared.base_token, &shared.http, &control_cancel)
                    .await
            else {
                break;
            };
            match result {
                Ok((next_config, new_ws, registration)) => {
                    update_current_cell(&shared.current_cell, &registration.cell_id);
                    config = next_config;
                    ws = new_ws;
                    tracing::info!(
                        endpoint = %config.endpoint_id,
                        cell_id = %registration.cell_id,
                        "host control connection re-established on assigned cell"
                    );
                }
                Err(err) => {
                    tracing::warn!(error = %err, "host agent reassign stopped");
                    break;
                }
            }
        } else {
            let Some(result) = reconnect_control(&config, &control_cancel).await else {
                break;
            };
            match result {
                Ok((new_ws, registration)) => {
                    update_current_cell(&shared.current_cell, &registration.cell_id);
                    ws = new_ws;
                    tracing::info!(
                        endpoint = %config.endpoint_id,
                        "control connection re-established"
                    );
                }
                Err(err) => {
                    tracing::warn!(error = %err, "host agent reconnect stopped");
                    break;
                }
            }
        }
    }
}

async fn close_control_socket(ws: &mut WsStream, wait_for_peer: bool) {
    if let Err(err) = ws.close(None).await {
        tracing::debug!(error = %err, "failed to close control websocket");
        return;
    }
    if !wait_for_peer {
        return;
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
    while let Ok(Some(Ok(Message::Ping(_) | Message::Pong(_)))) =
        tokio::time::timeout_at(deadline, ws.next()).await
    {}
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionOutcome {
    Shutdown,
    Disconnected { auth_failure: bool },
}

async fn run_control_session(
    config: &HostConfig,
    ws: &mut WsStream,
    cancel: &CancellationToken,
    splice_cancel: &CancellationToken,
    tracker: &TaskTracker,
) -> SessionOutcome {
    let ping_interval = config.ping_interval.max(Duration::from_millis(100));
    let mut ping = tokio::time::interval(ping_interval);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ping.tick().await;
    loop {
        tokio::select! {
            () = cancel.cancelled() => return SessionOutcome::Shutdown,
            _ = ping.tick() => {
                if let Err(err) = ws.send(Message::Ping(Vec::new().into())).await {
                    tracing::debug!(error = %err, "control ping failed");
                    return SessionOutcome::Disconnected { auth_failure: false };
                }
            }
            incoming = ws.next() => {
                match incoming {
                    Some(Ok(Message::Text(text))) => handle_control_text(config, &text, splice_cancel, tracker),
                    Some(Ok(Message::Close(frame))) => {
                        tracing::debug!(?frame, "control connection closed by cell");
                        let code = frame.map_or(1005, |frame| u16::from(frame.code));
                        return SessionOutcome::Disconnected {
                            auth_failure: matches!(code, 4401 | 4403),
                        };
                    }
                    Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                    Some(Ok(_)) => {}
                    Some(Err(err)) => {
                        tracing::debug!(error = %err, "control socket error");
                        let auth_failure = is_permanent_auth_error(&map_ws_error(err));
                        return SessionOutcome::Disconnected { auth_failure };
                    }
                    None => return SessionOutcome::Disconnected { auth_failure: false },
                }
            }
        }
    }
}

fn handle_control_text(
    config: &HostConfig,
    text: &str,
    splice_cancel: &CancellationToken,
    tracker: &TaskTracker,
) {
    match serde_json::from_str::<ControlMessage>(text) {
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
                return;
            }
            let task_config = config.clone();
            let task_cancel = splice_cancel.child_token();
            let finished_cancel = task_cancel.clone();
            let task_tracker = tracker.clone();
            tracker.spawn(async move {
                let result = tokio::select! {
                    () = finished_cancel.cancelled() => Ok(()),
                    result = run_host_splice(
                        task_config,
                        &splice_id,
                        &lease_id,
                        &task_cancel,
                        task_tracker,
                    ) => result,
                };
                if let Err(err) = result {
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

async fn run_host_splice(
    config: HostConfig,
    splice_id: &str,
    lease_id: &str,
    cancel: &CancellationToken,
    tracker: TaskTracker,
) -> Result<(), SdkError> {
    let identity = config
        .identity
        .as_ref()
        .ok_or_else(|| SdkError::Handshake("host identity missing".to_owned()))?;
    let base = config.cell_ws_url.trim_end_matches('/');
    let url = format!(
        "{base}/v1/splice/host?splice_id={splice_id}&endpoint={}",
        config.endpoint_id
    );
    let ws = connect_ws(&url, &config.token, config.ca_cert_pem.as_deref()).await?;
    let secure = host_handshake(ws, splice_id, config.handshake_timeout, identity).await?;
    match secure.mode() {
        HandshakeMode::Raw => {
            let tcp = TcpStream::connect(&config.target_addr).await?;
            tracing::debug!(splice_id = %splice_id, lease_id = %lease_id, "host raw splice established");
            tokio::select! {
                () = cancel.cancelled() => Ok(()),
                result = bridge_secure_tcp(secure, tcp) => result,
            }
        }
        HandshakeMode::MuxV1 => {
            tracing::debug!(splice_id = %splice_id, lease_id = %lease_id, "host mux splice established");
            run_host_mux(config, secure, splice_id, lease_id, cancel, tracker).await
        }
    }
}

async fn run_host_mux(
    config: HostConfig,
    secure: crate::transport::SecureStream,
    splice_id: &str,
    lease_id: &str,
    cancel: &CancellationToken,
    tracker: TaskTracker,
) -> Result<(), SdkError> {
    let mux_config =
        MuxConfig::default().with_max_concurrent_streams(config.max_concurrent_streams);
    let mut session = MuxSession::host(secure, mux_config)?;
    let streams_cancel = cancel.child_token();
    loop {
        let next = tokio::select! {
            () = cancel.cancelled() => break,
            next = session.accept_stream() => next,
        };
        let Some(mut stream) = next else {
            break;
        };
        let target = config.target_addr.clone();
        let stream_id = stream.id();
        let splice = splice_id.to_owned();
        let stream_cancel = streams_cancel.clone();
        tracker.spawn(async move {
            match TcpStream::connect(&target).await {
                Ok(tcp) => {
                    let result = tokio::select! {
                        () = stream_cancel.cancelled() => Ok(()),
                        result = bridge_mux_stream_tcp(stream, tcp) => result,
                    };
                    if let Err(err) = result {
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
    streams_cancel.cancel();
    tracing::debug!(splice_id = %splice_id, lease_id = %lease_id, "host mux session ended");
    Ok(())
}
