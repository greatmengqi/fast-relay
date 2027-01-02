//! Splices: a dialer and a host joined through the Cell, which forwards their
//! frames without being able to read them.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt as _, StreamExt as _};
use relay_proto::{
    ConnTicket, ControlMessage, LeaseKind, LeaseVerifyRequest, TokenScope, bearer_token,
    close_codes, headers, now_unix_ms, validate_resource_id,
};
use serde::Deserialize;
use tokio::sync::oneshot;

use super::{
    CellState, LeaseTerms, PendingJoin, SpliceCancel, SplicePhase, SpliceSlotGuard, lease_refusal,
    refuse,
};
use crate::auth::AuthError;
use crate::error::ApiError;
use crate::forwarder::{ForwardEnd, FrameSink, FrameSource, SourceEvent, forward};

/// How long the Cell waits for a close frame to be written.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
/// Close sent to both sides when the server stops.
const SHUTDOWN: (u16, &str) = (1001, "server_shutdown");

#[derive(Debug, Deserialize)]
pub(super) struct DialerQuery {
    splice_id: String,
}

#[derive(Debug, Deserialize)]
pub(super) struct HostQuery {
    splice_id: String,
}

struct WsSource(SplitStream<WebSocket>);

impl FrameSource for WsSource {
    async fn next(&mut self) -> SourceEvent {
        loop {
            match self.0.next().await {
                Some(Ok(Message::Binary(frame))) => return SourceEvent::Frame(frame),
                Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
                Some(Ok(Message::Text(_))) => {
                    return SourceEvent::Violation("text frame on a splice");
                }
                // A close frame is a deliberate end, with or without a status code.
                Some(Ok(Message::Close(frame))) => {
                    let close = frame.map_or((1000, String::new()), |frame| {
                        (frame.code, frame.reason.to_string())
                    });
                    return SourceEvent::Closed(Some(close));
                }
                Some(Err(_)) => return SourceEvent::Failed,
                // The connection ended without one: the peer is simply gone.
                None => return SourceEvent::Closed(None),
            }
        }
    }
}

struct WsSink(SplitSink<WebSocket, Message>);

impl FrameSink for WsSink {
    async fn send(&mut self, frame: Bytes) -> Result<(), ()> {
        self.0.send(Message::Binary(frame)).await.map_err(|_| ())
    }
}

async fn close(sink: &mut WsSink, code: u16, reason: &str) {
    let frame = Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    }));
    match tokio::time::timeout(CLOSE_TIMEOUT, sink.0.send(frame)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            tracing::debug!(error = %error, code, "splice close frame was not delivered")
        }
        Err(_) => tracing::debug!(code, "splice close frame timed out"),
    }
}

fn upgrade(ws: WebSocketUpgrade, max_frame_bytes: usize) -> WebSocketUpgrade {
    ws.max_message_size(max_frame_bytes)
        .max_frame_size(max_frame_bytes)
}

pub(super) async fn splice_dialer(
    State(state): State<Arc<CellState>>,
    Query(query): Query<DialerQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response, ApiError> {
    validate_resource_id("splice_id", &query.splice_id)?;
    let token = bearer_token(
        headers
            .get("authorization")
            .and_then(|value| value.to_str().ok()),
    )
    .ok_or(AuthError::Missing)?;
    let claims = state.verifier.verify(token).await?;
    let TokenScope::DialerLease {
        lease_id,
        endpoint,
        cell_id,
        route_epoch,
    } = &claims.scope
    else {
        return Err(AuthError::WrongScope {
            expected: "dialer_lease",
            actual: claims.scope.kind(),
        }
        .into());
    };
    if *cell_id != state.settings.cell_id {
        return Err(AuthError::WrongCell.into());
    }
    // The slot is taken before the lease is checked and travels with the
    // connection from here on. Whatever happens next, dropping it frees the slot.
    let guard = state.reserve(
        &query.splice_id,
        &LeaseTerms {
            lease_id,
            endpoint_id: endpoint,
            route_epoch: *route_epoch,
        },
    )?;
    let request = LeaseVerifyRequest {
        lease_id: lease_id.clone(),
        kind: LeaseKind::Splice,
        endpoint_id: endpoint.clone(),
        cell_id: cell_id.clone(),
        route_epoch: *route_epoch,
    };
    let checked = state.link.verify_lease(&request).await.map_err(|down| {
        tracing::debug!(reason = %down.0, "could not check a lease with the director");
        ApiError::unavailable(
            "director_unavailable",
            "the director could not be reached",
            1,
        )
    })?;
    if let Some(refusal) = lease_refusal(checked.verdict) {
        return Err(refusal);
    }
    state.confirm_lease(
        &guard,
        checked.issued_at_unix_ms.unwrap_or_else(now_unix_ms),
    );
    let max_frame_bytes = state.settings.forward.max_frame_bytes;
    Ok(upgrade(ws, max_frame_bytes).on_upgrade(move |socket| run_splice(state, guard, socket)))
}

pub(super) async fn splice_host(
    State(state): State<Arc<CellState>>,
    Query(query): Query<HostQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Response {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    let presented = header(headers::CONN_TICKET).and_then(ConnTicket::parse);
    let generation =
        header(headers::CONTROL_GENERATION).and_then(|value| value.parse::<u64>().ok());
    let joined = match (presented, generation) {
        (Some(ticket), Some(generation)) => state.take_join(&query.splice_id, &ticket, generation),
        (None, _) | (_, None) => None,
    };
    let Some(host) = joined else {
        // One answer for every failure: a wrong ticket learns nothing about which part was wrong.
        return refuse(
            StatusCode::UNAUTHORIZED,
            "invalid_join_ticket",
            "splice join ticket was not accepted",
        );
    };
    let max_frame_bytes = state.settings.forward.max_frame_bytes;
    upgrade(ws, max_frame_bytes).on_upgrade(move |socket| async move {
        if host.send(socket).is_err() {
            tracing::debug!("dialer left before the host joined");
        }
    })
}

fn tickets_match(expected: &ConnTicket, presented: &ConnTicket) -> bool {
    // Every byte is compared, so the time taken does not depend on where they differ.
    expected
        .as_bytes()
        .iter()
        .zip(presented.as_bytes())
        .fold(0_u8, |diff, (a, b)| diff | (a ^ b))
        == 0
}

impl CellState {
    fn confirm_lease(&self, guard: &SpliceSlotGuard, issued_at_ms: u64) {
        if let Some(splice) = self.lock().splices.get_mut(&guard.splice_id) {
            splice.issued_at_ms = Some(issued_at_ms);
        }
    }

    /// Tells the host a dialer is waiting. Returns where the host's socket will arrive.
    fn arm_join(
        &self,
        guard: &SpliceSlotGuard,
    ) -> Result<oneshot::Receiver<WebSocket>, (u16, &'static str)> {
        let offline = (close_codes::ENDPOINT_OFFLINE, "endpoint_offline");
        let mut inner = self.lock();
        let outbox = inner
            .seats
            .get(&guard.endpoint_id)
            .filter(|seat| seat.generation == guard.generation)
            .map(|seat| seat.outbox.clone())
            .ok_or(offline)?;
        let ticket = ConnTicket::generate();
        let (host, host_socket) = oneshot::channel();
        let splice = inner.splices.get_mut(&guard.splice_id).ok_or(offline)?;
        splice.phase = SplicePhase::Waiting(PendingJoin {
            ticket: ticket.clone(),
            host,
        });
        let expires_at_unix_ms = now_unix_ms().saturating_add(
            u64::try_from(self.settings.host_timeout.as_millis()).unwrap_or(u64::MAX),
        );
        outbox
            .try_send(ControlMessage::OpenSplice {
                splice_id: guard.splice_id.clone(),
                endpoint_id: guard.endpoint_id.clone(),
                lease_id: guard.lease_id.clone(),
                expires_at_unix_ms,
                conn_ticket: ticket,
                generation: guard.generation,
            })
            .map_err(|_| (close_codes::LIMIT_EXCEEDED, "host_control_backlogged"))?;
        Ok(host_socket)
    }

    /// Consumes the one-time ticket of a waiting splice.
    fn take_join(
        &self,
        splice_id: &str,
        presented: &ConnTicket,
        generation: u64,
    ) -> Option<oneshot::Sender<WebSocket>> {
        let mut inner = self.lock();
        let splice = inner.splices.get(splice_id)?;
        let SplicePhase::Waiting(pending) = &splice.phase else {
            return None;
        };
        // The ticket is bound to the seat that was told about it: a Control
        // connection that has since been replaced cannot join with it.
        let seat_current = inner
            .seats
            .get(&splice.endpoint_id)
            .is_some_and(|seat| seat.generation == generation);
        if splice.generation != generation
            || !seat_current
            || !tickets_match(&pending.ticket, presented)
        {
            return None;
        }
        let splice = inner.splices.get_mut(splice_id)?;
        match std::mem::replace(&mut splice.phase, SplicePhase::Relaying) {
            SplicePhase::Waiting(pending) => Some(pending.host),
            SplicePhase::Admitting | SplicePhase::Relaying => None,
        }
    }
}

/// Close code a peer's own close is passed on with.
fn passed_on(close: Option<(u16, String)>) -> (u16, String) {
    match close {
        // A normal close and application codes travel through unchanged.
        Some((code, reason)) if code == 1000 || (4000..5000).contains(&code) => (code, reason),
        Some(_) | None => (close_codes::HOST_TIMEOUT, "peer_dropped".to_owned()),
    }
}

fn close_for(end: ForwardEnd) -> (u16, String) {
    match end {
        ForwardEnd::SourceClosed(close) => passed_on(close),
        ForwardEnd::SourceFailed | ForwardEnd::SinkFailed => {
            (close_codes::HOST_TIMEOUT, "peer_dropped".to_owned())
        }
        ForwardEnd::Violation(what) => (close_codes::PROTOCOL_ERROR, what.to_owned()),
        ForwardEnd::QueueLimit => (close_codes::LIMIT_EXCEEDED, "relay_queue_limit".to_owned()),
        ForwardEnd::Wedged => (close_codes::LIMIT_EXCEEDED, "wedged_relay_link".to_owned()),
    }
}

/// What the dialer sent before the host arrived.
struct Early {
    frames: Vec<Bytes>,
    bytes: u64,
}

enum Waited {
    // Boxed: a socket is far larger than the other outcomes.
    Joined(Box<WebSocket>),
    Ended(u16, &'static str, &'static str),
    DialerLeft,
}

/// Waits for the host while holding on to what the dialer already sent.
async fn wait_for_host(
    state: &CellState,
    guard: &mut SpliceSlotGuard,
    dialer: &mut WsSource,
    mut host_socket: oneshot::Receiver<WebSocket>,
    early: &mut Early,
) -> Waited {
    let deadline = tokio::time::sleep(state.settings.host_timeout);
    tokio::pin!(deadline);
    loop {
        tokio::select! {
            biased;
            () = state.cancel.cancelled() => return Waited::Ended(SHUTDOWN.0, SHUTDOWN.1, SHUTDOWN.1),
            changed = guard.cancelled.changed() => {
                let reason = (*guard.cancelled.borrow_and_update()).filter(|_| changed.is_ok()).unwrap_or(SpliceCancel::HostGone);
                let (code, text) = reason.close();
                return Waited::Ended(code, text, reason.label());
            }
            joined = &mut host_socket => return match joined {
                Ok(socket) => Waited::Joined(Box::new(socket)),
                Err(_) => Waited::Ended(close_codes::HOST_TIMEOUT, "host_join_failed", "host_join_failed"),
            },
            () = &mut deadline => {
                state.metrics.record_host_timeout();
                return Waited::Ended(close_codes::HOST_TIMEOUT, "host_timeout", "host_timeout");
            }
            // Once the early buffer is full the dialer is simply not read until the host is there.
            event = dialer.next(), if early.bytes < state.settings.forward.queue_bytes => match event {
                SourceEvent::Frame(frame) if frame.len() <= state.settings.forward.max_frame_bytes => {
                    early.bytes = early.bytes.saturating_add(u64::try_from(frame.len()).unwrap_or(u64::MAX));
                    early.frames.push(frame);
                }
                SourceEvent::Frame(_) | SourceEvent::Violation(_) => {
                    return Waited::Ended(close_codes::PROTOCOL_ERROR, "protocol_violation", "protocol_violation");
                }
                SourceEvent::Closed(_) | SourceEvent::Failed => return Waited::DialerLeft,
            },
        }
    }
}

async fn run_splice(state: Arc<CellState>, mut guard: SpliceSlotGuard, socket: WebSocket) {
    let (dialer_sink, dialer_stream) = socket.split();
    let (mut dialer_sink, mut dialer) = (WsSink(dialer_sink), WsSource(dialer_stream));
    let host_socket = match state.arm_join(&guard) {
        Ok(host_socket) => host_socket,
        Err((code, reason)) => {
            state.metrics.record_splice_end(reason);
            return close(&mut dialer_sink, code, reason).await;
        }
    };
    let mut early = Early {
        frames: Vec::new(),
        bytes: 0,
    };
    let host = match wait_for_host(&state, &mut guard, &mut dialer, host_socket, &mut early).await {
        Waited::Joined(host) => *host,
        Waited::Ended(code, reason, label) => {
            state.metrics.record_splice_end(label);
            return close(&mut dialer_sink, code, reason).await;
        }
        Waited::DialerLeft => return state.metrics.record_splice_end("dialer_left_waiting"),
    };
    state.metrics.record_splice_started();
    let (host_sink, host_stream) = host.split();
    let (mut host_sink, mut host) = (WsSink(host_sink), WsSource(host_stream));

    let observe = |frame: &[u8]| {
        state
            .metrics
            .add_splice_bytes(u64::try_from(frame.len()).unwrap_or(u64::MAX))
    };
    let limits = &state.settings.forward;
    let relay = async {
        for frame in early.frames.drain(..) {
            observe(&frame);
            if host_sink.send(frame).await.is_err() {
                return ("transport_error", close_for(ForwardEnd::SinkFailed));
            }
        }
        let end = tokio::select! {
            end = forward(&mut dialer, &mut host_sink, limits, &state.budget, &observe) => end,
            end = forward(&mut host, &mut dialer_sink, limits, &state.budget, &observe) => end,
        };
        (end.label(), close_for(end))
    };
    let (label, (code, reason)) = tokio::select! {
        biased;
        () = state.cancel.cancelled() => (SHUTDOWN.1, (SHUTDOWN.0, SHUTDOWN.1.to_owned())),
        changed = guard.cancelled.changed() => {
            let cancel = (*guard.cancelled.borrow_and_update()).filter(|_| changed.is_ok()).unwrap_or(SpliceCancel::HostGone);
            let (code, text) = cancel.close();
            (cancel.label(), (code, text.to_owned()))
        }
        ended = relay => ended,
    };
    state.metrics.record_splice_end(label);
    tokio::join!(
        close(&mut dialer_sink, code, &reason),
        close(&mut host_sink, code, &reason)
    );
}
