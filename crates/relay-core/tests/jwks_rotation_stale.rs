#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use pretty_assertions::assert_eq;
use relay_core::TokenAuthority;
use relay_core::auth::{AuthError, JwksVerifier};
use relay_proto::{JwksView, TokenScope};
use support::{ENDPOINT, loopback_ephemeral, temp_dir};

#[derive(Clone)]
struct JwksState {
    jwks: Arc<tokio::sync::RwLock<JwksView>>,
    fail: Arc<AtomicBool>,
}

async fn serve_jwks(State(state): State<JwksState>) -> Response {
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
    };
    let app = Router::new()
        .route("/v1/jwks.json", get(serve_jwks))
        .with_state(state.clone());
    let listener = tokio::net::TcpListener::bind(loopback_ephemeral())
        .await
        .expect("bind jwks server");
    let addr = listener.local_addr().expect("jwks addr");
    let server = tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, app).await {
            eprintln!("jwks test server exited: {err}");
        }
    });

    let verifier = JwksVerifier::new(&format!("http://{addr}"), reqwest::Client::new())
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
