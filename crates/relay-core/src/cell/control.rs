//! Host Control connections: hello, key-possession proof, the seat, and its
//! authorization over time.

use std::sync::Arc;
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use relay_proto::{
    AuthRefreshOutcome, CapabilityClaims, ControlMessage, MAX_CONTROL_FRAME_BYTES,
    PROTOCOL_VERSION, SeatState, SeatView, TokenScope, bearer_token, close_codes, hex, now_unix_ms,
    validate_endpoint_id,
};
use serde::Deserialize;
use tokio::sync::{mpsc, watch};
use tokio::time::Instant;

use super::{CONTROL_OUTBOX, CellState, CloseOrder, SeatEntry, SpliceCancel, SplicePhase};
use crate::auth::AuthError;
use crate::control_auth::{
    AuthPhase, ControlAuth, HoldEvent, RefreshEffect, RefreshVerdict, SeatIdentity,
};
use crate::error::ApiError;
use crate::metrics::HandshakeEnd;
use crate::proof::{ChallengeContext, HostChallenge};

/// How long the Cell waits for a close frame to be written.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

#[derive(Debug, Deserialize)]
pub(super) struct ControlQuery {
    endpoint: String,
}

/// What a verified credential lets a host register.
fn control_terms(
    claims: &CapabilityClaims,
    cell_id: &str,
) -> Result<(String, Option<u64>), AuthError> {
    match &claims.scope {
        TokenScope::HostBase { endpoint } => Ok((endpoint.clone(), None)),
        TokenScope::HostAssigned {
            endpoint,
            cell_id: bound,
            route_epoch,
        } if bound == cell_id => Ok((endpoint.clone(), Some(*route_epoch))),
        // A ticket issued for another Cell never seats a host here.
        TokenScope::HostAssigned { .. } => Err(AuthError::WrongCell),
        other @ (TokenScope::ClientConnect { .. }
        | TokenScope::DialerLease { .. }
        | TokenScope::Admin) => Err(AuthError::WrongScope {
            expected: "host_base or host_assigned",
            actual: other.kind(),
        }),
    }
}

impl CellState {
    /// A directly presented host-base token is checked against the Director's revocations.
    async fn refuse_revoked(&self, claims: &CapabilityClaims) -> Result<(), ApiError> {
        if !matches!(claims.scope, TokenScope::HostBase { .. }) {
            return Ok(());
        }
        match self.link.token_revoked(&claims.jti).await {
            Ok(false) => Ok(()),
            Ok(true) => Err(AuthError::Revoked.into()),
            Err(down) => {
                tracing::debug!(reason = %down.0, "could not check a host credential with the director");
                Err(ApiError::unavailable(
                    "director_unavailable",
                    "the director could not be reached",
                    1,
                ))
            }
        }
    }
}

pub(super) async fn control_ws(
    State(state): State<Arc<CellState>>,
    Query(query): Query<ControlQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    validate_endpoint_id(&query.endpoint)?;
    let token = bearer_token(
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok()),
    )
    .ok_or(AuthError::Missing)?;
    let claims = state.verifier.verify(token).await?;
    let (endpoint_id, route_epoch) = control_terms(&claims, &state.settings.cell_id)?;
    if endpoint_id != query.endpoint {
        return Err(AuthError::EndpointMismatch.into());
    }
    state.refuse_revoked(&claims).await?;
    if state.is_draining() {
        return Err(ApiError::unavailable(
            "cell_draining",
            "cell is draining",
            1,
        ));
    }
    let identity = SeatIdentity {
        subject: claims.sub.clone(),
        endpoint_id,
        route_epoch,
    };
    Ok(ws
        .max_message_size(MAX_CONTROL_FRAME_BYTES)
        .max_frame_size(MAX_CONTROL_FRAME_BYTES)
        .on_upgrade(move |socket| session(state, socket, identity, claims.expires_at_unix_ms())))
}

async fn close(socket: &mut WebSocket, (code, reason): CloseOrder) {
    let frame = Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }));
    match tokio::time::timeout(CLOSE_TIMEOUT, socket.send(frame)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::debug!(error = %error, code, "control close frame was not delivered")
        }
        Err(_) => tracing::debug!(code, "control close frame timed out"),
    }
}

async fn send(socket: &mut WebSocket, message: &ControlMessage) -> bool {
    match serde_json::to_string(message) {
        Ok(text) => socket.send(Message::Text(text.into())).await.is_ok(),
        Err(error) => {
            tracing::error!(error = %error, "failed to encode a control message");
            false
        }
    }
}

enum Received {
    Message(ControlMessage),
    Closed(Option<(u16, String)>),
    Timeout,
    Violation,
}

async fn receive(socket: &mut WebSocket, deadline: Instant) -> Received {
    loop {
        let Ok(incoming) = tokio::time::timeout_at(deadline, socket.recv()).await else {
            return Received::Timeout;
        };
        match incoming {
            Some(Ok(Message::Text(text))) => {
                return serde_json::from_str(&text).map_or(Received::Violation, Received::Message);
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(Message::Binary(_))) => return Received::Violation,
            Some(Ok(Message::Close(frame))) => {
                return Received::Closed(frame.map(|frame| (frame.code, frame.reason.to_string())));
            }
            Some(Err(_)) | None => return Received::Closed(None),
        }
    }
}

/// Ends a handshake that did not reach a seat: one metric, one explicit close.
async fn abort(state: &CellState, socket: &mut WebSocket, end: HandshakeEnd, order: CloseOrder) {
    state.metrics.record_control_handshake(end);
    close(socket, order).await;
}

struct Seated {
    generation: u64,
    outbox: mpsc::Receiver<ControlMessage>,
    close: watch::Receiver<Option<CloseOrder>>,
}

impl CellState {
    /// Gives the seat of `identity.endpoint_id` to a host that proved its key,
    /// replacing whoever held it.
    fn seat(&self, identity: &SeatIdentity, host_public_key: &str) -> Result<Seated, CloseOrder> {
        let mut inner = self.lock();
        if inner.drain.draining {
            return Err((close_codes::DRAINING, "cell_draining"));
        }
        let endpoint = &identity.endpoint_id;
        if !inner.seats.contains_key(endpoint)
            && inner.seats.len() >= self.settings.max_hosts.get() as usize
        {
            return Err((close_codes::LIMIT_EXCEEDED, "cell_full"));
        }
        let generation = self
            .generations
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            + 1;
        let (outbox, outbox_rx) = mpsc::channel(CONTROL_OUTBOX);
        let (close, close_rx) = watch::channel(None);
        let entry = SeatEntry {
            generation,
            route_epoch: identity.route_epoch,
            state: SeatState::Active,
            outbox,
            close,
        };
        if let Some(replaced) = inner.seats.insert(endpoint.clone(), entry) {
            replaced
                .close
                .send_replace(Some((close_codes::SUPERSEDED, "superseded")));
            // Dialers still waiting for the replaced host will never be joined by it.
            for splice in inner.splices.values() {
                let waiting = matches!(
                    splice.phase,
                    SplicePhase::Admitting | SplicePhase::Waiting(_)
                );
                if waiting
                    && splice.endpoint_id == *endpoint
                    && splice.generation == replaced.generation
                {
                    splice.cancel.send_replace(Some(SpliceCancel::HostGone));
                }
            }
        } else {
            self.metrics.record_control_opened();
        }
        inner.log.join(SeatView {
            endpoint_id: endpoint.clone(),
            route_epoch: identity.route_epoch,
            generation,
            state: SeatState::Active,
            joined_at_unix_ms: now_unix_ms(),
            host_public_key: host_public_key.to_owned(),
        });
        self.seats_changed.notify_one();
        Ok(Seated {
            generation,
            outbox: outbox_rx,
            close: close_rx,
        })
    }

    /// Ends the seat of `generation`. A newer seat of the same endpoint is untouched.
    fn unseat(&self, endpoint_id: &str, generation: u64, close_code: Option<u16>, host_left: bool) {
        let mut inner = self.lock();
        if inner
            .seats
            .get(endpoint_id)
            .is_some_and(|seat| seat.generation == generation)
        {
            inner.seats.remove(endpoint_id);
            self.metrics.record_control_closed();
        }
        inner.log.leave(endpoint_id, generation, close_code);
        self.seats_changed.notify_one();
        for splice in inner.splices.values() {
            let relaying = matches!(splice.phase, SplicePhase::Relaying);
            // When the host itself went away its splices are dead too. When the
            // relay closed the connection, only splices it had not joined yet end.
            if splice.endpoint_id == endpoint_id
                && splice.generation == generation
                && (host_left || !relaying)
            {
                splice.cancel.send_replace(Some(SpliceCancel::HostGone));
            }
        }
    }

    fn set_seat_state(&self, endpoint_id: &str, generation: u64, state: SeatState) {
        let mut inner = self.lock();
        if let Some(seat) = inner
            .seats
            .get_mut(endpoint_id)
            .filter(|seat| seat.generation == generation)
        {
            seat.state = state;
            inner.log.set_state(endpoint_id, generation, state);
            self.seats_changed.notify_one();
        }
    }

    async fn judge_refresh(&self, token: &str, current: &SeatIdentity) -> RefreshVerdict {
        let claims = match self.verifier.verify(token).await {
            Ok(claims) => claims,
            // No key could be obtained: the token was not judged either way.
            Err(AuthError::KeysUnavailable) => return RefreshVerdict::KeysUnavailable,
            Err(_) => return RefreshVerdict::Invalid,
        };
        let Ok((endpoint_id, route_epoch)) = control_terms(&claims, &self.settings.cell_id) else {
            return RefreshVerdict::Invalid;
        };
        let identity = SeatIdentity {
            subject: claims.sub.clone(),
            endpoint_id,
            route_epoch,
        };
        if identity == *current && self.refuse_revoked(&claims).await.is_err() {
            return RefreshVerdict::Invalid;
        }
        RefreshVerdict::Verified {
            identity,
            expires_at_ms: claims.expires_at_unix_ms(),
        }
    }
}

/// Shortens a hold by a random amount so seats held by one outage do not all end together.
fn hold_jitter_ms(keys_unavailable_grace_ms: u64) -> u64 {
    u64::from_be_bytes(relay_proto::ids::random_bytes()) % (keys_unavailable_grace_ms / 5 + 1)
}

async fn session(
    state: Arc<CellState>,
    mut socket: WebSocket,
    identity: SeatIdentity,
    expires_at_ms: u64,
) {
    let deadline = Instant::now() + state.settings.hello_timeout;
    let (host_key, host_key_hex, previous_generation) = match receive(&mut socket, deadline).await {
        Received::Message(ControlMessage::Hello {
            protocol_version,
            endpoint_id,
            host_public_key,
            previous_generation,
        }) if protocol_version == PROTOCOL_VERSION && endpoint_id == identity.endpoint_id => {
            match hex::decode_array::<32>(&host_public_key) {
                Ok(key) => (key, host_public_key, previous_generation),
                Err(_) => {
                    return abort(
                        &state,
                        &mut socket,
                        HandshakeEnd::Protocol,
                        (close_codes::PROTOCOL_ERROR, "invalid_host_key"),
                    )
                    .await;
                }
            }
        }
        Received::Message(ControlMessage::Hello {
            protocol_version, ..
        }) if protocol_version != PROTOCOL_VERSION => {
            return abort(
                &state,
                &mut socket,
                HandshakeEnd::Protocol,
                (close_codes::PROTOCOL_ERROR, "unsupported_protocol_version"),
            )
            .await;
        }
        Received::Message(ControlMessage::Hello { .. }) => {
            return abort(
                &state,
                &mut socket,
                HandshakeEnd::Protocol,
                (close_codes::FORBIDDEN, "endpoint_mismatch"),
            )
            .await;
        }
        Received::Timeout => {
            return abort(
                &state,
                &mut socket,
                HandshakeEnd::Timeout,
                (close_codes::HOST_TIMEOUT, "hello_timeout"),
            )
            .await;
        }
        Received::Closed(_) => return state.metrics.record_control_handshake(HandshakeEnd::Other),
        Received::Message(_) | Received::Violation => {
            return abort(
                &state,
                &mut socket,
                HandshakeEnd::Protocol,
                (close_codes::PROTOCOL_ERROR, "expected_hello"),
            )
            .await;
        }
    };

    let issued_at_unix_ms = now_unix_ms();
    let expires_at_unix_ms = issued_at_unix_ms.saturating_add(
        u64::try_from(state.settings.hello_timeout.as_millis()).unwrap_or(u64::MAX),
    );
    let cell_origin = state.settings.advertise_url.trim_end_matches('/');
    let Some(challenge) = HostChallenge::issue(&ChallengeContext {
        cell_origin,
        cell_id: &state.settings.cell_id,
        issued_at_unix_ms,
        expires_at_unix_ms,
        subject: &identity.subject,
        endpoint_id: &identity.endpoint_id,
        host_public_key: host_key,
        route_epoch: identity.route_epoch,
        previous_generation,
    }) else {
        return abort(
            &state,
            &mut socket,
            HandshakeEnd::Protocol,
            (close_codes::PROTOCOL_ERROR, "invalid_host_key"),
        )
        .await;
    };
    let asked = ControlMessage::HostChallenge {
        challenge_id: challenge.challenge_id.clone(),
        cell_id: state.settings.cell_id.clone(),
        cell_origin: cell_origin.to_owned(),
        nonce: hex::encode(&challenge.nonce),
        issued_at_unix_ms,
        expires_at_unix_ms,
        message: challenge.message.clone(),
    };
    if !send(&mut socket, &asked).await {
        return state.metrics.record_control_handshake(HandshakeEnd::Other);
    }
    match receive(&mut socket, deadline).await {
        Received::Message(ControlMessage::HostChallengeAck {
            challenge_id,
            message,
        }) => {
            if !challenge.verify(&challenge_id, &message) {
                return abort(
                    &state,
                    &mut socket,
                    HandshakeEnd::ProofRefused,
                    (close_codes::UNAUTHORIZED, "invalid_host_proof"),
                )
                .await;
            }
        }
        // The host refused the challenge. Its reason is mapped onto a fixed set, never recorded.
        Received::Closed(Some((_, reason))) => {
            return state
                .metrics
                .record_control_handshake(HandshakeEnd::classify_close_reason(&reason));
        }
        Received::Closed(None) => {
            return state.metrics.record_control_handshake(HandshakeEnd::Other);
        }
        Received::Timeout => {
            return abort(
                &state,
                &mut socket,
                HandshakeEnd::Timeout,
                (close_codes::HOST_TIMEOUT, "proof_timeout"),
            )
            .await;
        }
        Received::Message(_) | Received::Violation => {
            return abort(
                &state,
                &mut socket,
                HandshakeEnd::Protocol,
                (close_codes::PROTOCOL_ERROR, "expected_host_proof"),
            )
            .await;
        }
    }

    // Nothing about the previous holder changes until this host has proved its key.
    let seated = match state.seat(&identity, &host_key_hex) {
        Ok(seated) => seated,
        Err(order) => return abort(&state, &mut socket, HandshakeEnd::Unavailable, order).await,
    };
    let generation = seated.generation;
    let ack = ControlMessage::HelloAck {
        protocol_version: PROTOCOL_VERSION,
        cell_id: state.settings.cell_id.clone(),
        endpoint_id: identity.endpoint_id.clone(),
        heartbeat_interval_ms: u64::try_from(state.settings.heartbeat_interval.as_millis())
            .unwrap_or(u64::MAX),
        generation,
        auth_expires_at_unix_ms: expires_at_ms,
    };
    state.metrics.record_control_handshake(HandshakeEnd::Seated);
    let (close_code, host_left) = if send(&mut socket, &ack).await {
        serve(
            &state,
            &mut socket,
            seated,
            ControlAuth::new(identity.clone(), expires_at_ms),
        )
        .await
    } else {
        (None, true)
    };
    state.unseat(&identity.endpoint_id, generation, close_code, host_left);
}

/// Runs a seated Control connection. Returns its close code, and whether the
/// host went away (as opposed to the relay closing the connection).
async fn serve(
    state: &Arc<CellState>,
    socket: &mut WebSocket,
    mut seated: Seated,
    mut auth: ControlAuth,
) -> (Option<u16>, bool) {
    let limits = state.settings.auth_limits;
    let endpoint_id = auth.identity().endpoint_id.clone();
    let mut seat_state = SeatState::Active;
    let mut last_heard = Instant::now();
    loop {
        let now_ms = now_unix_ms();
        let (phase, event) = auth.check(
            now_ms,
            limits,
            hold_jitter_ms(limits.keys_unavailable_grace_ms),
        );
        if event == Some(HoldEvent::Held) {
            state.metrics.record_auth_expiry("held");
        }
        let (wanted, wake_at_ms) = match phase {
            AuthPhase::Active => (SeatState::Active, auth.expires_at_ms()),
            AuthPhase::DrainOnly => (SeatState::DrainOnly, auth.close_at_ms(limits)),
            AuthPhase::Expired(label) => {
                state.metrics.record_auth_expiry(label.as_str());
                let order = (close_codes::UNAUTHORIZED, "authorization_expired");
                close(socket, order).await;
                return (Some(order.0), false);
            }
        };
        if wanted != seat_state {
            seat_state = wanted;
            state.set_seat_state(&endpoint_id, seated.generation, wanted);
        }
        let auth_wake = Duration::from_millis(wake_at_ms.saturating_sub(now_ms).saturating_add(1));
        tokio::select! {
            biased;
            () = state.cancel.cancelled() => {
                close(socket, (1001, "server_shutdown")).await;
                return (Some(1001), false);
            }
            changed = seated.close.changed() => {
                let order = *seated.close.borrow_and_update();
                match (changed, order) {
                    (Ok(()), Some(order)) => {
                        close(socket, order).await;
                        return (Some(order.0), false);
                    }
                    (Ok(()), None) => {}
                    (Err(_), _) => return (None, false),
                }
            }
            outgoing = seated.outbox.recv() => match outgoing {
                Some(message) => {
                    if !send(socket, &message).await {
                        return (None, true);
                    }
                }
                None => return (None, false),
            },
            () = tokio::time::sleep(auth_wake) => {}
            () = tokio::time::sleep_until(last_heard + state.settings.control_idle_timeout) => {
                let order = (close_codes::HOST_TIMEOUT, "control_silence_timeout");
                close(socket, order).await;
                return (Some(order.0), true);
            }
            incoming = socket.recv() => match incoming {
                Some(Ok(Message::Text(text))) => {
                    last_heard = Instant::now();
                    let Ok(ControlMessage::AuthRefresh { token }) = serde_json::from_str(&text) else {
                        let order = (close_codes::PROTOCOL_ERROR, "unexpected_control_message");
                        close(socket, order).await;
                        return (Some(order.0), false);
                    };
                    let verdict = state.judge_refresh(&token, auth.identity()).await;
                    let (effect, event) = auth.refresh(verdict, now_unix_ms());
                    match event {
                        Some(HoldEvent::Rescued) => state.metrics.record_auth_expiry("rescued"),
                        Some(HoldEvent::Ended) => state.metrics.record_auth_expiry("ended"),
                        Some(HoldEvent::Held) | None => {}
                    }
                    let outcome = match effect {
                        RefreshEffect::Extended | RefreshEffect::Unextended => AuthRefreshOutcome::Accepted,
                        RefreshEffect::Unjudged => AuthRefreshOutcome::KeysUnavailable,
                        RefreshEffect::Rejected => {
                            let order = (close_codes::UNAUTHORIZED, "refresh_identity_changed");
                            close(socket, order).await;
                            return (Some(order.0), false);
                        }
                    };
                    let state_now = if auth.is_active(now_unix_ms()) { SeatState::Active } else { SeatState::DrainOnly };
                    let ack = ControlMessage::AuthRefreshAck {
                        outcome,
                        auth_expires_at_unix_ms: auth.expires_at_ms(),
                        state: state_now,
                    };
                    if !send(socket, &ack).await {
                        return (None, true);
                    }
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => last_heard = Instant::now(),
                Some(Ok(Message::Binary(_))) => {
                    let order = (close_codes::PROTOCOL_ERROR, "unexpected_binary_frame");
                    close(socket, order).await;
                    return (Some(order.0), false);
                }
                Some(Ok(Message::Close(frame))) => return (frame.map(|frame| frame.code), true),
                Some(Err(_)) | None => return (None, true),
            },
        }
    }
}
