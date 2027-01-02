#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Drain decisions reach a Cell by a push and in every heartbeat answer, and
//! the two can arrive in either order. A Cell must end up with the latest
//! decision, whichever message carrying it came last.

mod support;

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use axum::extract::State;
use axum::routing::{get, post};
use axum::{Json, Router};
use relay_proto::{
    CellDrainRequest, CellDrainResponse, ControlMessage, HeartbeatResponse, JwksView, LeaseVerdict,
    LeaseVerifyResponse, TokenCheckResponse, TokenScope, now_unix_ms,
};
use support::*;
use tokio::sync::Notify;
use tokio_tungstenite::tungstenite::Message;

/// A drain decision as the Director holds it: `(draining, deadline, generation)`.
type Decision = (bool, Option<u64>, u64);

/// A stand-in Director that answers a Cell like the real one, except that the
/// test decides what each heartbeat is told and when that answer is delivered.
struct Director {
    url: String,
    state: Arc<DirectorState>,
}

struct DirectorState {
    jwks: JwksView,
    decision: Mutex<Decision>,
    /// Armed by the test: the next heartbeat's answer is written at once but delivered only when released.
    gate: Mutex<Option<Arc<Notify>>>,
    holding: AtomicBool,
    answered: AtomicUsize,
}

async fn heartbeat(State(state): State<Arc<DirectorState>>) -> Json<HeartbeatResponse> {
    // The answer is decided when the heartbeat arrives, as a real Director decides it in its transaction.
    let (draining, drain_deadline_unix_ms, drain_generation) = *state.decision.lock().unwrap();
    let gate = state.gate.lock().unwrap().take();
    if let Some(gate) = gate {
        state.holding.store(true, Ordering::SeqCst);
        gate.notified().await;
        state.holding.store(false, Ordering::SeqCst);
    }
    state.answered.fetch_add(1, Ordering::SeqCst);
    Json(HeartbeatResponse {
        ok: true,
        draining,
        drain_deadline_unix_ms,
        drain_generation,
        server_time_unix_ms: now_unix_ms(),
        seat_resync_required: false,
        revoked_lease_ids: Vec::new(),
        fenced_seats: Vec::new(),
    })
}

impl Director {
    async fn start(fixture: &Fixture) -> Self {
        let state = Arc::new(DirectorState {
            jwks: fixture.authority.jwks(),
            decision: Mutex::new((false, None, 0)),
            gate: Mutex::new(None),
            holding: AtomicBool::new(false),
            answered: AtomicUsize::new(0),
        });
        let app =
            Router::new()
                .route(
                    "/v1/jwks.json",
                    get(|State(state): State<Arc<DirectorState>>| async move {
                        Json(state.jwks.clone())
                    }),
                )
                .route("/v1/cells/heartbeat", post(heartbeat))
                .route(
                    "/v1/internal/leases/verify",
                    post(|| async {
                        Json(LeaseVerifyResponse {
                            verdict: LeaseVerdict::Valid,
                            issued_at_unix_ms: Some(now_unix_ms()),
                        })
                    }),
                )
                .route(
                    "/v1/internal/tokens/check",
                    post(|| async { Json(TokenCheckResponse { revoked: false }) }),
                )
                .with_state(Arc::clone(&state));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self { url, state }
    }

    /// Records a decision; every heartbeat that arrives from now on is answered with it.
    fn decide(&self, decision: Decision) {
        *self.state.decision.lock().unwrap() = decision;
    }

    /// Delays the answer to the next heartbeat until the returned handle is notified.
    async fn hold_next_answer(&self) -> Arc<Notify> {
        let gate = Arc::new(Notify::new());
        *self.state.gate.lock().unwrap() = Some(Arc::clone(&gate));
        eventually("a heartbeat to be in flight", || async {
            self.state.holding.load(Ordering::SeqCst).then_some(())
        })
        .await;
        gate
    }

    /// Waits until the Cell has received `count` more answers.
    async fn answered_more(&self, count: usize) {
        let from = self.state.answered.load(Ordering::SeqCst);
        eventually("more heartbeat answers", || async {
            (self.state.answered.load(Ordering::SeqCst) >= from + count).then_some(())
        })
        .await;
    }
}

/// Pushes a decision to the Cell, as a Director does right after recording it.
async fn push(cell_http_url: &str, decision: Decision) -> CellDrainResponse {
    let (draining, deadline_unix_ms, generation) = decision;
    let response = http()
        .post(format!("{cell_http_url}/v1/internal/drain"))
        .header(relay_proto::headers::INTERNAL_SECRET, INTERNAL_SECRET)
        .json(&CellDrainRequest {
            draining,
            deadline_unix_ms,
            generation,
        })
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_success(),
        "the drain push answered {}",
        response.status()
    );
    response.json().await.unwrap()
}

async fn ready(cell_http_url: &str) -> u16 {
    http()
        .get(format!("{cell_http_url}/readyz"))
        .send()
        .await
        .unwrap()
        .status()
        .as_u16()
}

async fn wait_ready_status(cell_http_url: &str, expected: u16) {
    eventually("the cell's readiness to change", || async {
        (ready(cell_http_url).await == expected).then_some(())
    })
    .await;
}

/// A Cell reporting to `director`, with a seated host and one running splice.
async fn cell_with_a_running_splice(
    fixture: &Fixture,
    director: &Director,
) -> (relay_core::RunningServer, RawHost, Ws, Ws) {
    let mut config = fixture.cell("cell-1", &director.url);
    config.heartbeat_interval_ms = 50;
    let cell = start(config).await;
    wait_ready(&cell.http_url).await;
    let (mut host, _, _) =
        RawHost::seat(&cell.ws_url, ENDPOINT, &fixture.host_token(ENDPOINT)).await;
    let lease = fixture.token(
        TokenScope::DialerLease {
            lease_id: "lease-1".into(),
            endpoint: ENDPOINT.into(),
            cell_id: "cell-1".into(),
            route_epoch: 1,
        },
        "client-subject",
        60,
    );
    let dialer = ws_connect(
        &format!("{}/v1/splice?splice_id=sp-1", cell.ws_url),
        Some(&lease),
        &[],
    )
    .await
    .unwrap();
    let (splice_id, ticket, generation) = host.open_splice().await;
    let host_side = join_splice(&cell.ws_url, &splice_id, &ticket, generation)
        .await
        .unwrap();
    wait_metric(&cell.http_url, "fast_relay_splices", 1.0).await;
    (cell, host, dialer, host_side)
}

async fn assert_splice_carries_data(dialer: &mut Ws, host_side: &mut Ws) {
    futures_util::SinkExt::send(dialer, Message::binary(vec![7_u8; 32]))
        .await
        .expect("the splice was closed");
    let forwarded = within(
        "a forwarded frame",
        futures_util::StreamExt::next(host_side),
    )
    .await;
    assert!(
        matches!(forwarded, Some(Ok(Message::Binary(_)))),
        "the splice did not carry data: {forwarded:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delayed_draining_answer_that_arrives_after_an_undrain_push_does_not_drain_the_cell_again()
 {
    let fixture = Fixture::new();
    let director = Director::start(&fixture).await;
    let (cell, mut host, mut dialer, mut host_side) =
        cell_with_a_running_splice(&fixture, &director).await;

    // The operator drains the Cell, with a deadline soon enough to matter.
    let deadline = now_unix_ms() + 1_500;
    let drain: Decision = (true, Some(deadline), 1);
    director.decide(drain);
    wait_ready_status(&cell.http_url, 503).await;
    assert!(matches!(
        host.next().await,
        Received::Message(ControlMessage::Drain { .. })
    ));

    // A heartbeat is answered "draining", and that answer is delayed on its way to the Cell.
    let delayed = director.hold_next_answer().await;
    // Meanwhile the operator lifts the drain. The Director records it and pushes it.
    let undrain: Decision = (false, None, 2);
    director.decide(undrain);
    assert!(!push(&cell.http_url, undrain).await.draining);
    assert_eq!(ready(&cell.http_url).await, 200);

    // Now the delayed answer arrives: the decision of generation 1, after generation 2 was applied.
    delayed.notify_one();
    director.answered_more(3).await;
    assert_eq!(
        ready(&cell.http_url).await,
        200,
        "a drain the operator had lifted was applied again"
    );

    // Past the deadline of the lifted drain nothing was closed, and nothing is.
    tokio::time::sleep(ms(deadline.saturating_sub(now_unix_ms()) + 500)).await;
    assert_eq!(ready(&cell.http_url).await, 200);
    assert_eq!(
        metric(&cell.http_url, "fast_relay_splices").await,
        1.0,
        "a healthy splice was evicted after the undrain"
    );
    assert_splice_carries_data(&mut dialer, &mut host_side).await;
    // The host was not told to move a second time, and its seat is untouched.
    assert!(
        tokio::time::timeout(ms(300), host.next()).await.is_err(),
        "the host was told about a drain that no longer exists"
    );
    assert_eq!(metric(&cell.http_url, "fast_relay_controls").await, 1.0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_delayed_not_draining_answer_that_arrives_after_a_drain_push_does_not_lift_the_drain() {
    let fixture = Fixture::new();
    let director = Director::start(&fixture).await;
    let (cell, mut host, mut dialer, mut host_side) =
        cell_with_a_running_splice(&fixture, &director).await;

    // A heartbeat is answered "not draining" (generation 0), and that answer is delayed.
    let delayed = director.hold_next_answer().await;
    // Meanwhile the operator drains the Cell, with no deadline.
    let drain: Decision = (true, None, 1);
    director.decide(drain);
    assert!(push(&cell.http_url, drain).await.draining);
    assert!(matches!(
        host.next().await,
        Received::Message(ControlMessage::Drain { grace_ms: None })
    ));

    delayed.notify_one();
    director.answered_more(3).await;
    assert_eq!(
        ready(&cell.http_url).await,
        503,
        "a stale answer lifted a drain the operator had just ordered"
    );
    // Had the stale answer been applied, the answers after it would have drained
    // the Cell a second time and told the host so again.
    assert!(
        tokio::time::timeout(ms(300), host.next()).await.is_err(),
        "the drain was lifted by a stale answer and then applied again"
    );
    // New dialers are still refused, and the running splice keeps running.
    let lease = fixture.token(
        TokenScope::DialerLease {
            lease_id: "lease-2".into(),
            endpoint: ENDPOINT.into(),
            cell_id: "cell-1".into(),
            route_epoch: 1,
        },
        "client-subject",
        60,
    );
    let refused = ws_connect(
        &format!("{}/v1/splice?splice_id=sp-2", cell.ws_url),
        Some(&lease),
        &[],
    )
    .await
    .unwrap_err();
    assert_eq!(upgrade_refusal(refused), (503, "cell_draining".to_owned()));
    assert_splice_carries_data(&mut dialer, &mut host_side).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_same_decision_arriving_by_push_and_by_heartbeat_is_applied_once() {
    let fixture = Fixture::new();
    let director = Director::start(&fixture).await;
    let (cell, mut host, mut dialer, mut host_side) =
        cell_with_a_running_splice(&fixture, &director).await;

    let drain: Decision = (true, None, 1);
    director.decide(drain);
    push(&cell.http_url, drain).await;
    push(&cell.http_url, drain).await;
    director.answered_more(3).await;
    // The host is told once, however many messages carried the decision.
    assert!(matches!(
        host.next().await,
        Received::Message(ControlMessage::Drain { .. })
    ));
    assert!(
        tokio::time::timeout(ms(300), host.next()).await.is_err(),
        "the host was told twice about one drain"
    );
    assert_splice_carries_data(&mut dialer, &mut host_side).await;

    // A push older than the decision in force is answered with the state the Cell is actually in.
    let stale_undrain: Decision = (false, None, 0);
    assert!(push(&cell.http_url, stale_undrain).await.draining);
    assert_eq!(ready(&cell.http_url).await, 503);
}

/// `spec/tla/CellEvacuation.tla`, `ApplyDecision`: whatever reaches the Cell,
/// by either path, in any order and any number of times, the decision in
/// force is the newest one it was ever shown.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn whatever_order_decisions_arrive_in_the_cell_holds_the_newest_one_it_was_shown() {
    let fixture = Fixture::new();
    let director = Director::start(&fixture).await;
    let mut config = fixture.cell("cell-1", &director.url);
    config.heartbeat_interval_ms = 20;
    let cell = start(config).await;
    wait_ready(&cell.http_url).await;

    // No deadline of this walk ever comes: what is checked is which decision is in force.
    let far = now_unix_ms() + 3_600_000;
    let mut random = 0x5eed_u64;
    let mut below = move |bound: usize| {
        random ^= random >> 12;
        random ^= random << 25;
        random ^= random >> 27;
        usize::try_from(random.wrapping_mul(0x2545_f491_4f6c_dd1d) % bound as u64).unwrap()
    };
    // Every decision the Store ever recorded; the index is its generation.
    let mut decisions: Vec<Decision> = vec![(false, None, 0)];
    let mut shown = 0_usize;

    for step in 0..40 {
        let generation = decisions.len() as u64;
        decisions.push(match below(3) {
            0 => (false, None, generation),
            1 => (true, None, generation),
            _ => (true, Some(far), generation),
        });
        // The new decision, or one recorded earlier that is only now delivered.
        let delivered = if below(2) == 0 {
            decisions.len() - 1
        } else {
            below(decisions.len())
        };
        if below(2) == 0 {
            push(&cell.http_url, decisions[delivered]).await;
        } else {
            director.decide(decisions[delivered]);
            director.answered_more(2).await;
        }
        shown = shown.max(delivered);

        let (draining, _, in_force) = decisions[shown];
        assert_eq!(
            ready(&cell.http_url).await == 503,
            draining,
            "step {step}: generation {delivered} was delivered, {in_force} is the newest shown"
        );
        // A decision the Cell has already overtaken changes nothing, whatever it says.
        let overtaken = decisions[below(shown + 1)];
        assert_eq!(
            push(&cell.http_url, overtaken).await.draining,
            draining,
            "step {step}: generation {} was applied over {in_force}",
            overtaken.2
        );
    }
}
