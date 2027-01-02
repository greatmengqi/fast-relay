//! Host side: hold a Control seat on a Cell, prove the host key, join the
//! splices the Cell announces, and move when the seat is lost.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use relay_proto::{
    AssignRequest, AssignResponse, AuthRefreshOutcome, CapabilityClaims, ConnTicket,
    ControlMessage, DeviceRole, PROTOCOL_VERSION, SeatState, TokenScope, close_codes, headers,
    now_unix_ms, validate_endpoint_id, validate_http_url, validate_ws_url,
};
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::client::{DEFAULT_CONNECT_TIMEOUT, DEFAULT_HANDSHAKE_TIMEOUT, checked, http_client};
use crate::e2ee::{HostIdentity, HostIdentityPin};
use crate::error::SdkError;
use crate::profile::{ProfileSession, with_profile_token};
use crate::proof::{self, Challenge};
use crate::reconnect::{Jitter, Loss, Pacing, Peer, TerminationReason, Verdict, judge};
use crate::transport::{
    SecureStream, WsRequest, WsStream, close_parts, connect_ws, host_handshake, map_ws_error,
};

/// Default interval between keepalive pings on the Control connection.
pub const DEFAULT_PING_INTERVAL: Duration = Duration::from_secs(10);
/// Default time without any frame from the Cell after which the seat is considered lost.
pub const DEFAULT_CONTROL_SILENCE_TIMEOUT: Duration = Duration::from_secs(30);
/// Splices handed to the application but not yet accepted.
const INCOMING_BACKLOG: usize = 64;
/// How long shutting down waits for the agent's tasks.
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(2);
/// A ticket is renewed once this share of its remaining life has passed.
const RENEW_AFTER_PERCENT: u64 = 66;
/// A renewal is never scheduled sooner than this.
const MIN_RENEW_WAIT: Duration = Duration::from_secs(1);
/// First wait before a failed renewal is tried again; it doubles up to the ticket's life.
const RENEW_RETRY_BASE: Duration = Duration::from_secs(5);

/// Where a host finds its Cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostTarget {
    /// One fixed Cell, shown the host's own credential.
    Cell {
        /// WebSocket base URL of the Cell, exactly as the Cell advertises it.
        ws_url: String,
    },
    /// A Director that places the host on a Cell and moves it when needed.
    Director {
        /// HTTP(S) base URL of the Director.
        url: String,
    },
}

/// Configuration of a host agent.
#[derive(Debug, Clone)]
pub struct HostConfig {
    /// Where the host finds its Cell.
    pub target: HostTarget,
    /// Endpoint to expose.
    pub endpoint_id: String,
    /// `host_base` token for that endpoint.
    pub token: String,
    /// Static key dialers pin.
    pub identity: Arc<HostIdentity>,
    /// Bound on each connection establishment (TCP, TLS and the HTTP exchange).
    pub connect_timeout: Duration,
    /// Bound on the Control hello and on each splice handshake.
    pub handshake_timeout: Duration,
    /// Interval between keepalive pings.
    pub ping_interval: Duration,
    /// Time without any frame from the Cell after which the host moves on.
    pub control_silence_timeout: Duration,
    /// Extra root certificate (PEM) trusted for the Director and Cells.
    pub ca_cert_pem: Option<Vec<u8>>,
    /// Paired-device profile that supplies short-lived JWTs.
    pub profile: Option<Arc<ProfileSession>>,
}

impl HostConfig {
    fn new(target: HostTarget, endpoint_id: String, token: String, identity: HostIdentity) -> Self {
        Self {
            target,
            endpoint_id,
            token,
            identity: Arc::new(identity),
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            ping_interval: DEFAULT_PING_INTERVAL,
            control_silence_timeout: DEFAULT_CONTROL_SILENCE_TIMEOUT,
            ca_cert_pem: None,
            profile: None,
        }
    }

    /// A host that registers with one fixed Cell.
    #[must_use]
    pub fn direct(
        cell_ws_url: impl Into<String>,
        endpoint_id: impl Into<String>,
        token: impl Into<String>,
        identity: HostIdentity,
    ) -> Self {
        Self::new(
            HostTarget::Cell {
                ws_url: cell_ws_url.into(),
            },
            endpoint_id.into(),
            token.into(),
            identity,
        )
    }

    /// A host that lets a Director place it.
    #[must_use]
    pub fn assigned(
        director_url: impl Into<String>,
        endpoint_id: impl Into<String>,
        token: impl Into<String>,
        identity: HostIdentity,
    ) -> Self {
        Self::new(
            HostTarget::Director {
                url: director_url.into(),
            },
            endpoint_id.into(),
            token.into(),
            identity,
        )
    }

    /// Sets the connect and handshake bounds.
    #[must_use]
    pub const fn with_timeouts(mut self, connect: Duration, handshake: Duration) -> Self {
        self.connect_timeout = connect;
        self.handshake_timeout = handshake;
        self
    }

    /// Sets the keepalive interval and the silence after which the seat counts as lost.
    #[must_use]
    pub const fn with_liveness(
        mut self,
        ping_interval: Duration,
        control_silence_timeout: Duration,
    ) -> Self {
        self.ping_interval = ping_interval;
        self.control_silence_timeout = control_silence_timeout;
        self
    }

    /// Trusts an extra root certificate.
    #[must_use]
    pub fn with_ca_cert_pem(mut self, pem: Vec<u8>) -> Self {
        self.ca_cert_pem = Some(pem);
        self
    }

    /// Uses a paired-device profile for Director credentials.
    #[must_use]
    pub fn with_profile(mut self, profile: Arc<ProfileSession>) -> Self {
        self.profile = Some(profile);
        self
    }

    fn validate(&self) -> Result<(), SdkError> {
        validate_endpoint_id(&self.endpoint_id)?;
        match &self.target {
            HostTarget::Cell { ws_url } => validate_ws_url(ws_url)?,
            HostTarget::Director { url } => validate_http_url(url)?,
        }
        if self.ping_interval.is_zero() || self.control_silence_timeout <= self.ping_interval {
            return Err(SdkError::Config(
                "control_silence_timeout must be longer than a non-zero ping_interval".into(),
            ));
        }
        if self.connect_timeout.is_zero() || self.handshake_timeout.is_zero() {
            return Err(SdkError::Config(
                "connect_timeout and handshake_timeout must be greater than zero".into(),
            ));
        }
        if let Some(profile) = &self.profile {
            let HostTarget::Director { url } = &self.target else {
                return Err(SdkError::Config(
                    "a paired host profile requires a Director target, not a fixed Cell".into(),
                ));
            };
            profile.ensure_matches(DeviceRole::Host, &self.endpoint_id, url)?;
            match profile.host_pin() {
                HostIdentityPin::Pinned(expected)
                    if expected == self.identity.public_key_bytes() => {}
                HostIdentityPin::Pinned(_) => {
                    return Err(SdkError::Config(
                        "host identity does not match the profile's pinned host public key".into(),
                    ));
                }
                HostIdentityPin::Unpinned => {
                    return Err(SdkError::Config(
                        "host profile has no pinned host public key".into(),
                    ));
                }
            }
        }
        Ok(())
    }
}

/// What a host agent is doing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostStatus {
    /// Holding a Control seat.
    Registered {
        /// Cell holding the seat.
        cell_id: String,
        /// Generation of the seat on that Cell.
        generation: u64,
    },
    /// The seat was lost; the agent is getting another.
    Reconnecting,
    /// The agent stopped for good.
    Terminated(TerminationReason),
}

/// An encrypted splice a dialer opened to this host.
#[derive(Debug)]
pub struct IncomingSplice {
    /// Splice identifier chosen by the dialer.
    pub splice_id: String,
    /// Lease the dialer was admitted under.
    pub lease_id: String,
    /// The end-to-end encrypted stream.
    pub stream: SecureStream,
}

/// A failure, and who produced it.
struct Failure {
    error: SdkError,
    peer: Peer,
}

/// A Cell to seat at, and the credential to show it.
struct Placement {
    ws_url: String,
    token: String,
    peer: Peer,
    /// `(cell_id, route_epoch)` of a placement the Director made.
    assigned: Option<(String, u64)>,
}

impl Placement {
    fn from_assignment(assignment: AssignResponse) -> Self {
        Self {
            ws_url: assignment.cell_ws_url,
            token: assignment.token,
            peer: Peer::AssignedCell,
            assigned: Some((assignment.cell_id, assignment.route_epoch)),
        }
    }
}

struct Session {
    ws: WsStream,
    placement: Placement,
    generation: u64,
    auth_expires_at_unix_ms: u64,
}

enum SessionEnd {
    Shutdown,
    /// The connection ended or a renewal was refused; `Failure` says by whom.
    Lost(Failure),
    /// The Cell announced a drain and another Cell can take the host.
    Draining,
    /// A renewal found the host placed elsewhere.
    Moved(Placement),
}

/// Whether a session still looks after the seat, or only finishes what it carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Duty {
    Seated,
    /// The Cell is draining and the host already has a seat elsewhere.
    LameDuck,
}

type Renewal = Pin<Box<dyn Future<Output = Result<AssignResponse, SdkError>> + Send>>;

struct Agent {
    config: HostConfig,
    http: reqwest::Client,
    incoming: mpsc::Sender<IncomingSplice>,
    status: watch::Sender<HostStatus>,
    cancel: CancellationToken,
    tracker: TaskTracker,
}

/// Entry point of the host side.
#[derive(Debug, Clone, Copy)]
pub struct HostAgent;

impl HostAgent {
    /// Seats the host and keeps it seated in the background.
    ///
    /// The first seat is taken before this returns, within the configured
    /// timeouts, so a wrong URL or a refused credential is an error here and
    /// not a log line later.
    ///
    /// # Errors
    /// Returns [`SdkError`] when the configuration is invalid or the first seat
    /// cannot be taken.
    pub async fn start(config: HostConfig) -> Result<HostHandle, SdkError> {
        config.validate()?;
        let http = http_client(config.connect_timeout, config.ca_cert_pem.as_deref())?;
        let (incoming_tx, incoming) = mpsc::channel(INCOMING_BACKLOG);
        let (status_tx, status) = watch::channel(HostStatus::Reconnecting);
        let cancel = CancellationToken::new();
        let tracker = TaskTracker::new();
        let agent = Arc::new(Agent {
            config,
            http,
            incoming: incoming_tx,
            status: status_tx,
            cancel: cancel.clone(),
            tracker: tracker.clone(),
        });
        let session = match agent.place(true).await {
            Ok(placement) => agent.seat(placement, None).await,
            Err(failure) => Err(failure),
        }
        .map_err(|failure| failure.error)?;
        tracker.spawn(Arc::clone(&agent).run(session));
        Ok(HostHandle {
            incoming,
            status,
            cancel,
            tracker,
        })
    }
}

/// Handle to a running host agent.
#[derive(Debug)]
pub struct HostHandle {
    incoming: mpsc::Receiver<IncomingSplice>,
    status: watch::Receiver<HostStatus>,
    cancel: CancellationToken,
    tracker: TaskTracker,
}

impl HostHandle {
    /// Waits for the next splice; `None` once the agent has stopped.
    pub async fn accept(&mut self) -> Option<IncomingSplice> {
        self.incoming.recv().await
    }

    /// What the agent is doing right now.
    #[must_use]
    pub fn status(&self) -> HostStatus {
        self.status.borrow().clone()
    }

    /// Cell currently holding the seat, if the host is seated.
    #[must_use]
    pub fn current_cell_id(&self) -> Option<String> {
        match &*self.status.borrow() {
            HostStatus::Registered { cell_id, .. } => Some(cell_id.clone()),
            HostStatus::Reconnecting | HostStatus::Terminated(_) => None,
        }
    }

    /// Resolves once the agent has stopped for good, with the reason.
    ///
    /// An agent that loses its seat keeps trying on its own; this resolves only
    /// when trying again cannot help, or after [`HostHandle::shutdown`]. The
    /// future borrows nothing, so it can be awaited next to [`HostHandle::accept`].
    pub fn wait_terminated(&self) -> impl Future<Output = TerminationReason> + Send + 'static {
        let mut status = self.status.clone();
        async move {
            let ended = status
                .wait_for(|status| matches!(status, HostStatus::Terminated(_)))
                .await;
            match ended.as_deref() {
                Ok(HostStatus::Terminated(reason)) => reason.clone(),
                Ok(HostStatus::Registered { .. } | HostStatus::Reconnecting) | Err(_) => {
                    TerminationReason::Failed {
                        detail: "the agent task ended without reporting why".into(),
                    }
                }
            }
        }
    }

    /// Stops the agent and waits briefly for its tasks.
    pub async fn shutdown(self) {
        self.cancel.cancel();
        self.tracker.close();
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, self.tracker.wait())
            .await
            .is_err()
        {
            tracing::warn!("host agent tasks did not stop in time");
        }
    }
}

impl Drop for HostHandle {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn control_url(ws_url: &str, endpoint_id: &str) -> String {
    format!(
        "{}/v1/control?endpoint={endpoint_id}",
        ws_url.trim_end_matches('/')
    )
}

async fn send(ws: &mut WsStream, message: &ControlMessage) -> Result<(), SdkError> {
    ws.send(Message::text(serde_json::to_string(message)?))
        .await
        .map_err(map_ws_error)
}

async fn close(ws: &mut WsStream, code: u16, reason: &str) {
    let frame = CloseFrame {
        code: code.into(),
        reason: reason.into(),
    };
    if let Err(error) = ws.close(Some(frame)).await {
        tracing::debug!(error = %error, "control close frame was not delivered");
    }
}

/// Reads the next Control message, skipping keepalives.
async fn receive(
    ws: &mut WsStream,
    deadline: Instant,
    what: &'static str,
) -> Result<ControlMessage, SdkError> {
    loop {
        let incoming = tokio::time::timeout_at(deadline, ws.next())
            .await
            .map_err(|_| SdkError::Timeout(what))?;
        match incoming {
            Some(Ok(Message::Text(text))) => return Ok(serde_json::from_str(&text)?),
            Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => {}
            Some(Ok(Message::Binary(_))) => {
                return Err(SdkError::UnexpectedFrame("binary frame on control".into()));
            }
            Some(Ok(Message::Close(frame))) => {
                let (code, reason) = close_parts(frame);
                return Err(SdkError::Closed { code, reason });
            }
            Some(Err(error)) => return Err(map_ws_error(error)),
            None => {
                return Err(SdkError::Closed {
                    code: 1006,
                    reason: "control connection ended".into(),
                });
            }
        }
    }
}

fn unexpected(expected: &str, message: &ControlMessage) -> SdkError {
    match message {
        ControlMessage::Error { code, message } => SdkError::Remote {
            code: code.clone(),
            message: message.clone(),
        },
        ControlMessage::Hello { .. }
        | ControlMessage::HostChallenge { .. }
        | ControlMessage::HostChallengeAck { .. }
        | ControlMessage::HelloAck { .. }
        | ControlMessage::OpenSplice { .. }
        | ControlMessage::AuthRefresh { .. }
        | ControlMessage::AuthRefreshAck { .. }
        | ControlMessage::Drain { .. }
        | ControlMessage::Revoke { .. } => {
            SdkError::UnexpectedFrame(format!("expected {expected}, got {message:?}"))
        }
    }
}

/// How long to wait before renewing a ticket with `remaining_ms` left to live.
///
/// Two thirds of what is left, whatever the ticket's lifetime, so a short
/// ticket is renewed before it expires just like a long one.
fn renew_wait(remaining_ms: u64, jitter: Jitter) -> Duration {
    let wait_ms = remaining_ms / 100 * RENEW_AFTER_PERCENT;
    // Hosts seated by one event hold tickets that expire together; up to a tenth earlier spreads their renewals.
    let early_ms = (wait_ms / 10).saturating_mul(u64::from(jitter.0)) >> 16;
    Duration::from_millis(wait_ms - early_ms).max(MIN_RENEW_WAIT)
}

/// When to renew a ticket that expires at `expires_at_unix_ms`.
fn renew_at(expires_at_unix_ms: u64, jitter: Jitter) -> Instant {
    Instant::now() + renew_wait(expires_at_unix_ms.saturating_sub(now_unix_ms()), jitter)
}

impl Agent {
    async fn assign(
        http: reqwest::Client,
        director_url: String,
        token: String,
        profile: Option<Arc<ProfileSession>>,
        endpoint_id: String,
        reconnect: bool,
    ) -> Result<AssignResponse, SdkError> {
        let url = format!("{}/v1/assign", director_url.trim_end_matches('/'));
        with_profile_token(profile.as_ref(), &token, |bearer| {
            let http = http.clone();
            let url = url.clone();
            let endpoint_id = endpoint_id.clone();
            async move {
                let response = http
                    .post(url)
                    .bearer_auth(bearer)
                    .json(&AssignRequest {
                        endpoint_id,
                        reconnect,
                    })
                    .send()
                    .await?;
                Ok(checked(response).await?.json().await?)
            }
        })
        .await
    }

    /// The Director call that renews a ticket without moving a seated host.
    fn renewal(&self) -> Option<Renewal> {
        match &self.config.target {
            HostTarget::Cell { .. } => None,
            HostTarget::Director { url } => Some(Box::pin(Self::assign(
                self.http.clone(),
                url.clone(),
                self.config.token.clone(),
                self.config.profile.clone(),
                self.config.endpoint_id.clone(),
                false,
            ))),
        }
    }

    /// Finds the Cell to seat at.
    async fn place(&self, reconnect: bool) -> Result<Placement, Failure> {
        match &self.config.target {
            HostTarget::Cell { ws_url } => Ok(Placement {
                ws_url: ws_url.clone(),
                token: self.config.token.clone(),
                peer: Peer::ConfiguredCell,
                assigned: None,
            }),
            HostTarget::Director { url } => Self::assign(
                self.http.clone(),
                url.clone(),
                self.config.token.clone(),
                self.config.profile.clone(),
                self.config.endpoint_id.clone(),
                reconnect,
            )
            .await
            .map(Placement::from_assignment)
            .map_err(|error| Failure {
                error,
                peer: Peer::Director,
            }),
        }
    }

    /// Takes the seat: hello, key-possession proof, acknowledgement.
    async fn seat(
        &self,
        placement: Placement,
        previous_generation: Option<u64>,
    ) -> Result<Session, Failure> {
        let peer = placement.peer;
        let seated = async {
            let url = control_url(&placement.ws_url, &self.config.endpoint_id);
            let request = WsRequest {
                url: &url,
                bearer: Some(&placement.token),
                headers: &[],
                ca_cert_pem: self.config.ca_cert_pem.as_deref(),
            };
            let mut ws = connect_ws(request, self.config.connect_timeout).await?;
            let deadline = Instant::now() + self.config.handshake_timeout;
            let hello = ControlMessage::Hello {
                protocol_version: PROTOCOL_VERSION,
                endpoint_id: self.config.endpoint_id.clone(),
                host_public_key: self.config.identity.public_key_hex(),
                previous_generation,
            };
            send(&mut ws, &hello).await?;
            self.prove(&mut ws, &placement, previous_generation, deadline)
                .await?;
            let received = receive(&mut ws, deadline, "hello_ack").await?;
            let ControlMessage::HelloAck {
                protocol_version,
                generation,
                auth_expires_at_unix_ms,
                cell_id,
                ..
            } = received
            else {
                return Err(unexpected("hello_ack", &received));
            };
            if protocol_version != PROTOCOL_VERSION {
                return Err(SdkError::Proto(
                    relay_proto::ProtoError::UnsupportedVersion {
                        expected: PROTOCOL_VERSION,
                        got: protocol_version,
                    },
                ));
            }
            self.status.send_replace(HostStatus::Registered {
                cell_id,
                generation,
            });
            Ok((ws, generation, auth_expires_at_unix_ms))
        };
        match seated.await {
            Ok((ws, generation, auth_expires_at_unix_ms)) => Ok(Session {
                ws,
                placement,
                generation,
                auth_expires_at_unix_ms,
            }),
            Err(error) => Err(Failure { error, peer }),
        }
    }

    /// Answers the Cell's key-possession challenge, or refuses it with a reason.
    async fn prove(
        &self,
        ws: &mut WsStream,
        placement: &Placement,
        previous_generation: Option<u64>,
        deadline: Instant,
    ) -> Result<(), SdkError> {
        let received = receive(ws, deadline, "host_challenge").await?;
        let ControlMessage::HostChallenge {
            challenge_id,
            cell_id,
            cell_origin,
            nonce,
            issued_at_unix_ms,
            expires_at_unix_ms,
            message,
        } = received
        else {
            return Err(unexpected("host_challenge", &received));
        };
        // The proof binds what this host's own credential says, which is what the Cell reads from it.
        let claims = CapabilityClaims::peek_unverified(&placement.token).ok_or_else(|| {
            SdkError::Config("the host credential is not a fast-relay token".into())
        })?;
        let route_epoch = match &claims.scope {
            TokenScope::HostAssigned { route_epoch, .. } => Some(*route_epoch),
            TokenScope::HostBase { .. }
            | TokenScope::ClientConnect { .. }
            | TokenScope::DialerLease { .. }
            | TokenScope::Admin => None,
        };
        let challenge = Challenge {
            dialled_origin: &placement.ws_url,
            claimed_origin: &cell_origin,
            cell_id: &cell_id,
            challenge_id: &challenge_id,
            nonce_hex: &nonce,
            issued_at_unix_ms,
            expires_at_unix_ms,
            message_hex: &message,
            subject: &claims.sub,
            endpoint_id: &self.config.endpoint_id,
            route_epoch,
            previous_generation,
        };
        match proof::answer(&self.config.identity, &challenge, now_unix_ms()) {
            Ok(message) => {
                send(
                    ws,
                    &ControlMessage::HostChallengeAck {
                        challenge_id,
                        message,
                    },
                )
                .await
            }
            Err(refusal) => {
                close(ws, close_codes::PROTOCOL_ERROR, refusal.reason()).await;
                Err(SdkError::Handshake(refusal.reason().to_owned()))
            }
        }
    }

    /// Joins a splice the Cell announced and hands it to the application.
    async fn join(
        self: Arc<Self>,
        ws_url: String,
        splice_id: String,
        lease_id: String,
        ticket: ConnTicket,
        generation: u64,
        expires_at_unix_ms: u64,
    ) {
        let joined = async {
            let url = format!(
                "{}/v1/splice/host?splice_id={splice_id}",
                ws_url.trim_end_matches('/')
            );
            let join_headers = [
                (headers::CONN_TICKET, ticket.encode()),
                (headers::CONTROL_GENERATION, generation.to_string()),
            ];
            let request = WsRequest {
                url: &url,
                bearer: None,
                headers: &join_headers,
                ca_cert_pem: self.config.ca_cert_pem.as_deref(),
            };
            // The dialer stops waiting at the deadline the Cell named; joining later is wasted work.
            let wait = Duration::from_millis(expires_at_unix_ms.saturating_sub(now_unix_ms()))
                .min(self.config.connect_timeout);
            let ws = connect_ws(request, wait).await?;
            host_handshake(
                ws,
                &splice_id,
                self.config.handshake_timeout,
                &self.config.identity,
            )
            .await
        };
        let stream = tokio::select! {
            () = self.cancel.cancelled() => return,
            joined = joined => match joined {
                Ok(stream) => stream,
                Err(error) => return tracing::warn!(splice_id, error = %error, "could not join a splice"),
            },
        };
        tokio::select! {
            () = self.cancel.cancelled() => {}
            sent = self.incoming.send(IncomingSplice { splice_id: splice_id.clone(), lease_id, stream }) => {
                if sent.is_err() {
                    tracing::warn!(splice_id, "a splice arrived after the application stopped accepting");
                }
            }
        }
    }

    /// Decides what a renewal answer means for the session that asked.
    async fn apply_renewal(
        &self,
        session: &mut Session,
        answer: Result<AssignResponse, SdkError>,
    ) -> Result<Option<SessionEnd>, Failure> {
        let assignment = match answer {
            Ok(assignment) => assignment,
            Err(error) => {
                return match judge(&error, Peer::Director) {
                    // The Director refuses the host's own credential: the seat cannot be kept.
                    Verdict::Stop(_) => Err(Failure {
                        error,
                        peer: Peer::Director,
                    }),
                    Verdict::Retry { .. } => {
                        tracing::warn!(error = %error, "could not renew the control ticket; trying again");
                        Ok(None)
                    }
                };
            }
        };
        let unchanged = session
            .placement
            .assigned
            .as_ref()
            .is_some_and(|(cell, epoch)| {
                *cell == assignment.cell_id && *epoch == assignment.route_epoch
            });
        if !unchanged {
            return Ok(Some(SessionEnd::Moved(Placement::from_assignment(
                assignment,
            ))));
        }
        let refresh = ControlMessage::AuthRefresh {
            token: assignment.token,
        };
        match send(&mut session.ws, &refresh).await {
            Ok(()) => Ok(None),
            Err(error) => Err(Failure {
                error,
                peer: session.placement.peer,
            }),
        }
    }

    /// Runs one Control connection until it ends.
    async fn serve(self: &Arc<Self>, session: &mut Session, duty: Duty) -> SessionEnd {
        let mut ping = tokio::time::interval(self.config.ping_interval);
        ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut last_heard = Instant::now();
        let mut renewal: Option<Renewal> = None;
        let mut renew_retry = RENEW_RETRY_BASE;
        let mut renew_due = renew_at(session.auth_expires_at_unix_ms, Jitter::draw());
        let renews = duty == Duty::Seated && session.placement.assigned.is_some();
        let peer = session.placement.peer;
        let lost = |error: SdkError| SessionEnd::Lost(Failure { error, peer });
        loop {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => {
                    close(&mut session.ws, 1000, "host_shutdown").await;
                    return SessionEnd::Shutdown;
                }
                _ = ping.tick() => {
                    if let Err(error) = session.ws.send(Message::Ping(Vec::new().into())).await {
                        return lost(map_ws_error(error));
                    }
                }
                // A Cell that vanished without closing the connection never
                // fails a write; only the absence of anything to read shows it.
                () = tokio::time::sleep_until(last_heard + self.config.control_silence_timeout) => {
                    return lost(SdkError::Timeout("any frame on the control connection"));
                }
                () = tokio::time::sleep_until(renew_due), if renews && renewal.is_none() => {
                    renewal = self.renewal();
                    renew_due = Instant::now() + renew_retry;
                    renew_retry = (renew_retry * 2).min(Duration::from_secs(300));
                }
                answer = async { match renewal.as_mut() { Some(call) => call.await, None => std::future::pending().await } } => {
                    renewal = None;
                    match self.apply_renewal(session, answer).await {
                        Ok(None) => {}
                        Ok(Some(end)) => return end,
                        Err(failure) => return SessionEnd::Lost(failure),
                    }
                }
                incoming = session.ws.next() => {
                    last_heard = Instant::now();
                    let message = match incoming {
                        Some(Ok(Message::Text(text))) => match serde_json::from_str::<ControlMessage>(&text) {
                            Ok(message) => message,
                            Err(error) => return lost(error.into()),
                        },
                        Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
                        Some(Ok(Message::Binary(_))) => return lost(SdkError::UnexpectedFrame("binary frame on control".into())),
                        Some(Ok(Message::Close(frame))) => {
                            let (code, reason) = close_parts(frame);
                            return lost(SdkError::Closed { code, reason });
                        }
                        Some(Err(error)) => return lost(map_ws_error(error)),
                        None => return lost(SdkError::Closed { code: 1006, reason: "control connection ended".into() }),
                    };
                    match message {
                        ControlMessage::OpenSplice { splice_id, lease_id, expires_at_unix_ms, conn_ticket, generation, .. } => {
                            let ws_url = session.placement.ws_url.clone();
                            self.tracker.spawn(Arc::clone(self).join(ws_url, splice_id, lease_id, conn_ticket, generation, expires_at_unix_ms));
                        }
                        ControlMessage::AuthRefreshAck { outcome, auth_expires_at_unix_ms, state } => {
                            session.auth_expires_at_unix_ms = auth_expires_at_unix_ms;
                            match (outcome, state) {
                                (AuthRefreshOutcome::Accepted, SeatState::Active) => {
                                    renew_retry = RENEW_RETRY_BASE;
                                    renew_due = renew_at(auth_expires_at_unix_ms, Jitter::draw());
                                }
                                // The Cell could not judge the ticket, or the seat is no
                                // longer taking work: keep the retry that is already due.
                                (AuthRefreshOutcome::Accepted, SeatState::DrainOnly)
                                | (AuthRefreshOutcome::KeysUnavailable, SeatState::Active | SeatState::DrainOnly) => {
                                    tracing::warn!(?outcome, ?state, "control ticket renewal did not restore the seat yet");
                                }
                            }
                        }
                        ControlMessage::Drain { grace_ms } => {
                            tracing::info!(?grace_ms, "the cell is draining");
                            if duty == Duty::Seated && session.placement.assigned.is_some() {
                                return SessionEnd::Draining;
                            }
                        }
                        ControlMessage::Revoke { endpoint_id, lease_id, reason } => {
                            tracing::warn!(?endpoint_id, ?lease_id, reason, "the relay revoked access");
                        }
                        ControlMessage::Error { code, message } => tracing::warn!(code, message, "the cell reported an error"),
                        ControlMessage::Hello { .. }
                        | ControlMessage::HostChallenge { .. }
                        | ControlMessage::HostChallengeAck { .. }
                        | ControlMessage::HelloAck { .. }
                        | ControlMessage::AuthRefresh { .. } => tracing::debug!("ignored an unexpected control message"),
                    }
                }
            }
        }
    }

    fn terminate(&self, reason: TerminationReason) {
        match &reason {
            TerminationReason::Shutdown => tracing::info!("host agent stopped"),
            TerminationReason::CredentialRefused { .. }
            | TerminationReason::Rejected { .. }
            | TerminationReason::Failed { .. } => {
                tracing::error!(reason = %reason, "host agent stopped for good");
            }
        }
        self.cancel.cancel();
        self.status.send_replace(HostStatus::Terminated(reason));
    }

    /// Waits, then tries to seat again, until a seat is taken or trying cannot help.
    async fn recover(
        &self,
        pacing: &mut Pacing,
        first_wait: Duration,
        previous: Option<(String, u64)>,
    ) -> Result<Session, TerminationReason> {
        let mut wait = first_wait;
        loop {
            tracing::info!(
                wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
                "host agent will reconnect"
            );
            tokio::select! {
                () = self.cancel.cancelled() => return Err(TerminationReason::Shutdown),
                () = tokio::time::sleep(wait) => {}
            }
            let attempt = async {
                let placement = self.place(true).await?;
                // A generation is a Cell's own counter: it only names a seat on the Cell it came from.
                let previous_generation = previous
                    .as_ref()
                    .filter(|(ws_url, _)| *ws_url == placement.ws_url)
                    .map(|(_, generation)| *generation);
                self.seat(placement, previous_generation).await
            };
            let failure = tokio::select! {
                () = self.cancel.cancelled() => return Err(TerminationReason::Shutdown),
                attempt = attempt => match attempt {
                    Ok(session) => return Ok(session),
                    Err(failure) => failure,
                },
            };
            match judge(&failure.error, failure.peer) {
                Verdict::Stop(reason) => return Err(reason),
                Verdict::Retry { loss, retry_after } => {
                    tracing::warn!(error = %failure.error, "host agent could not take a seat");
                    wait = pacing.retry(loss, retry_after, Instant::now(), Jitter::draw());
                }
            }
        }
    }

    async fn run(self: Arc<Self>, mut session: Session) {
        let mut pacing = Pacing::new();
        pacing.connected(Instant::now());
        let reason = loop {
            let end = self.serve(&mut session, Duty::Seated).await;
            let previous = Some((session.placement.ws_url.clone(), session.generation));
            let now = Instant::now();
            let (first_wait, previous) = match end {
                SessionEnd::Shutdown => break TerminationReason::Shutdown,
                SessionEnd::Moved(placement) => {
                    tracing::info!("the director placed this host on another cell");
                    close(&mut session.ws, 1000, "host_moved").await;
                    match self.seat(placement, None).await {
                        Ok(next) => {
                            session = next;
                            pacing.connected(Instant::now());
                            continue;
                        }
                        Err(failure) => match judge(&failure.error, failure.peer) {
                            Verdict::Stop(reason) => break reason,
                            Verdict::Retry { loss, .. } => {
                                (pacing.begin(loss, now, Jitter::draw()), None)
                            }
                        },
                    }
                }
                SessionEnd::Draining => {
                    // The old seat keeps carrying its splices until the Cell lets go of it.
                    let agent = Arc::clone(&self);
                    let mut old = session;
                    self.tracker.spawn(async move {
                        let end = agent.serve(&mut old, Duty::LameDuck).await;
                        if let SessionEnd::Lost(failure) = end {
                            tracing::debug!(error = %failure.error, "the drained control connection ended");
                        }
                    });
                    (pacing.begin(Loss::Draining, now, Jitter::draw()), None)
                }
                SessionEnd::Lost(failure) => match judge(&failure.error, failure.peer) {
                    Verdict::Stop(reason) => break reason,
                    Verdict::Retry { loss, .. } => {
                        tracing::warn!(error = %failure.error, "host agent lost its control connection");
                        (pacing.begin(loss, now, Jitter::draw()), previous)
                    }
                },
            };
            self.status.send_replace(HostStatus::Reconnecting);
            session = match self.recover(&mut pacing, first_wait, previous).await {
                Ok(session) => session,
                Err(reason) => break reason,
            };
            pacing.connected(Instant::now());
        };
        self.terminate(reason);
    }
}

#[cfg(test)]
#[path = "test/host.rs"]
mod tests;
