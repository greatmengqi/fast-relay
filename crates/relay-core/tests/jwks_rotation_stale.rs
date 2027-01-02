#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use pretty_assertions::assert_eq;
use relay_core::auth::{AuthError, JwksVerifier};
use relay_core::{Metrics, TokenAuthority};
use relay_proto::{JwksView, TokenScope};
use support::{ENDPOINT, loopback_ephemeral, temp_dir};
use tracing::instrument::WithSubscriber;

#[derive(Clone)]
struct JwksState {
    jwks: Arc<tokio::sync::RwLock<JwksView>>,
    fail: Arc<AtomicBool>,
    hits: Arc<AtomicUsize>,
}

async fn serve_jwks(State(state): State<JwksState>) -> Response {
    state.hits.fetch_add(1, Ordering::Relaxed);
    if state.fail.load(Ordering::Relaxed) {
        return (StatusCode::INTERNAL_SERVER_ERROR, "jwks unavailable").into_response();
    }
    let document = state.jwks.read().await.clone();
    Json(document).into_response()
}

fn load_key_pem(authority: &TokenAuthority, dir: &std::path::Path) -> String {
    let path = dir.join("signing-key.pem");
    assert!(authority.kid().starts_with("fr-"));
    std::fs::read_to_string(path).expect("read generated signing key")
}

async fn spawn_jwks_server(state: JwksState) -> (String, tokio::task::JoinHandle<()>) {
    let app = Router::new()
        .route("/v1/jwks.json", get(serve_jwks))
        .with_state(state);
    let listener = tokio::net::TcpListener::bind(loopback_ephemeral())
        .await
        .expect("bind jwks server");
    let addr = listener.local_addr().expect("jwks addr");
    let task = tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, app).await {
            eprintln!("jwks test server exited: {err}");
        }
    });
    (format!("http://{addr}"), task)
}

#[derive(Clone, Default)]
struct LogCapture(Arc<std::sync::Mutex<Vec<u8>>>);

struct CaptureWriter(Arc<std::sync::Mutex<Vec<u8>>>);

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
    type Writer = CaptureWriter;

    fn make_writer(&'a self) -> Self::Writer {
        CaptureWriter(self.0.clone())
    }
}

impl std::io::Write for CaptureWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0
            .lock()
            .expect("lock log capture")
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn warn_line_count(capture: &LogCapture) -> usize {
    let bytes = capture.0.lock().expect("lock log capture").clone();
    String::from_utf8_lossy(&bytes)
        .lines()
        .filter(|line| line.contains("WARN"))
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn multi_key_jwks_rotation_and_stale_if_error_cache() {
    let old_dir = temp_dir();
    let new_dir = temp_dir();
    let unknown_dir = temp_dir();
    let old_authority = TokenAuthority::load_or_generate(old_dir.path()).expect("old authority");
    let new_signer = TokenAuthority::load_or_generate(new_dir.path()).expect("new authority");
    let unknown_authority =
        TokenAuthority::load_or_generate(unknown_dir.path()).expect("unknown authority");
    let old_pem = load_key_pem(&old_authority, old_dir.path());
    let new_pem = load_key_pem(&new_signer, new_dir.path());
    assert_ne!(old_authority.kid(), new_signer.kid());

    // Rotated authority signs with the new kid while still validating/publishing the old kid.
    let rotated = TokenAuthority::from_pems(&new_pem, &[old_pem]).expect("rotated authority");
    assert_eq!(rotated.kid(), new_signer.kid());
    assert_eq!(rotated.public_jwks().keys.len(), 2);

    let old_token = old_authority
        .issue_token(TokenScope::ClientConnect, "client-old", Some(ENDPOINT), 120)
        .expect("old token")
        .0;
    let new_token = rotated
        .issue_token(TokenScope::ClientConnect, "client-new", Some(ENDPOINT), 120)
        .expect("new token")
        .0;
    let unknown_token = unknown_authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-unknown",
            Some(ENDPOINT),
            120,
        )
        .expect("unknown token")
        .0;
    assert!(rotated.verify(&old_token).is_ok());
    assert!(rotated.verify(&new_token).is_ok());

    let state = JwksState {
        jwks: Arc::new(tokio::sync::RwLock::new(rotated.public_jwks().clone())),
        fail: Arc::new(AtomicBool::new(false)),
        hits: Arc::new(AtomicUsize::new(0)),
    };
    let (jwks_url, server) = spawn_jwks_server(state.clone()).await;

    let verifier = JwksVerifier::new(&jwks_url, reqwest::Client::new())
        .with_max_stale(Duration::from_millis(300))
        .with_fetch_retry_after(Duration::from_millis(20))
        .with_refresh_interval(Duration::from_millis(20));
    verifier.warm_up().await;
    assert!(verifier.is_ready().await);
    assert_eq!(
        verifier.verify(&old_token).await.expect("old kid").sub,
        "client-old"
    );
    assert_eq!(
        verifier.verify(&new_token).await.expect("new kid").sub,
        "client-new"
    );

    // A successful JWKS response that lacks the target kid fails closed immediately.
    let unknown = verifier
        .verify(&unknown_token)
        .await
        .expect_err("missing kid must fail closed");
    assert!(
        matches!(unknown, AuthError::InvalidToken(_)),
        "err={unknown:?}"
    );

    // Network/5xx failures may use the stale cache inside max_stale.
    state.fail.store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(
        verifier
            .verify(&old_token)
            .await
            .expect("stale-if-error within max_stale")
            .sub,
        "client-old"
    );

    // Beyond max_stale the verifier fails closed instead of trusting stale keys.
    tokio::time::sleep(Duration::from_millis(380)).await;
    let expired = verifier
        .verify(&old_token)
        .await
        .expect_err("stale cache beyond max_stale must fail");
    assert!(
        matches!(expired, AuthError::JwksUnavailable(_)),
        "err={expired:?}"
    );
    assert!(!verifier.is_ready().await);

    // Once the server recovers with only the new key, the removed old kid fails closed.
    *state.jwks.write().await = new_signer.public_jwks().clone();
    state.fail.store(false, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_millis(30)).await;
    let removed = verifier
        .verify(&old_token)
        .await
        .expect_err("removed kid must fail closed after successful refresh");
    assert!(
        matches!(removed, AuthError::InvalidToken(_)),
        "err={removed:?}"
    );
    assert_eq!(
        verifier
            .verify(&new_token)
            .await
            .expect("active kid after rotation")
            .sub,
        "client-new"
    );
    assert!(verifier.is_ready().await);

    server.abort();
}

#[tokio::test]
async fn silent_warm_up_keeps_jwks_ready_beyond_max_stale() {
    let dir = temp_dir();
    let authority = TokenAuthority::load_or_generate(dir.path()).expect("authority");
    let token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-silent",
            Some(ENDPOINT),
            120,
        )
        .expect("token")
        .0;
    let state = JwksState {
        jwks: Arc::new(tokio::sync::RwLock::new(authority.public_jwks().clone())),
        fail: Arc::new(AtomicBool::new(false)),
        hits: Arc::new(AtomicUsize::new(0)),
    };
    let (jwks_url, server) = spawn_jwks_server(state.clone()).await;
    let verifier = JwksVerifier::new(&jwks_url, reqwest::Client::new())
        .with_max_stale(Duration::from_millis(120))
        .with_fetch_retry_after(Duration::from_millis(50))
        .with_refresh_interval(Duration::from_millis(20));
    verifier.warm_up().await;
    assert!(verifier.is_ready().await, "initial warm_up must fetch keys");
    let initial_hits = state.hits.load(Ordering::Relaxed);
    assert!(initial_hits >= 1);

    // No verify() calls: only periodic heartbeat warm_up refreshes keep keys fresh.
    for iteration in 0..8 {
        tokio::time::sleep(Duration::from_millis(25)).await;
        verifier.warm_up().await;
        assert!(
            verifier.is_ready().await,
            "warm_up must renew readiness beyond max_stale (iteration {iteration})"
        );
    }
    assert!(
        state.hits.load(Ordering::Relaxed) > initial_hits,
        "periodic warm_up must refresh the JWKS cache"
    );
    assert_eq!(
        verifier
            .verify(&token)
            .await
            .expect("verify after silent refresh")
            .sub,
        "client-silent"
    );
    server.abort();
}

#[tokio::test]
async fn refresh_failures_emit_bounded_warnings_and_increment_metric() {
    let dir = temp_dir();
    let authority = TokenAuthority::load_or_generate(dir.path()).expect("authority");
    let token = authority
        .issue_token(
            TokenScope::ClientConnect,
            "client-warn",
            Some(ENDPOINT),
            120,
        )
        .expect("token")
        .0;
    let state = JwksState {
        jwks: Arc::new(tokio::sync::RwLock::new(authority.public_jwks().clone())),
        fail: Arc::new(AtomicBool::new(false)),
        hits: Arc::new(AtomicUsize::new(0)),
    };
    let (jwks_url, server) = spawn_jwks_server(state.clone()).await;
    let metrics = Arc::new(Metrics::new());
    let capture = LogCapture::default();
    let subscriber = tracing_subscriber::fmt()
        .with_max_level(tracing::Level::WARN)
        .with_ansi(false)
        .with_writer(capture.clone())
        .finish();

    async {
        let verifier = JwksVerifier::new(&jwks_url, reqwest::Client::new())
            .with_max_stale(Duration::from_secs(5))
            .with_fetch_retry_after(Duration::from_secs(2))
            .with_refresh_interval(Duration::from_millis(20))
            .with_metrics(Arc::clone(&metrics));
        verifier.warm_up().await;
        assert!(verifier.is_ready().await);

        state.fail.store(true, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(25)).await;
        verifier.warm_up().await;
        assert!(verifier.is_ready().await, "stale cache remains usable");

        for _ in 0..20 {
            verifier.warm_up().await;
        }
        for _ in 0..30 {
            assert_eq!(
                verifier.verify(&token).await.expect("stale verify").sub,
                "client-warn"
            );
        }
        assert!(
            metrics.jwks_refresh_failures() >= 1,
            "refresh failures must be counted"
        );
    }
    .with_subscriber(subscriber)
    .await;

    assert_eq!(
        warn_line_count(&capture),
        1,
        "failure window must emit one WARN, not one per probe or verify"
    );
    server.abort();
}
