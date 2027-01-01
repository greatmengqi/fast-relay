#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use pretty_assertions::assert_eq;

fn test_authority() -> TokenAuthority {
    let dir = tempfile::tempdir().unwrap();
    TokenAuthority::load_or_generate(dir.path()).unwrap()
}

#[test]
fn generated_key_persists_and_reloads() {
    let dir = tempfile::tempdir().unwrap();
    let first = TokenAuthority::load_or_generate(dir.path()).unwrap();
    let second = TokenAuthority::load_or_generate(dir.path()).unwrap();
    assert_eq!(first.kid(), second.kid());
    assert_eq!(first.jwks(), second.jwks());
    assert_eq!(first.jwks().keys.len(), 1);
}

#[test]
fn signs_and_verifies_tokens() {
    let authority = test_authority();
    let (token, claims) = authority
        .issue_token(TokenScope::ClientConnect, "client-a", Some("echo@dev"), 60)
        .unwrap();
    let decoded = authority.verify(&token).unwrap();
    assert_eq!(decoded, claims);
    require_scope(&decoded, TokenScope::ClientConnect).unwrap();
    require_endpoint(&decoded, "echo@dev").unwrap();
    assert!(require_scope(&decoded, TokenScope::Admin).is_err());
    assert!(require_endpoint(&decoded, "other@dev").is_err());
}

#[test]
fn rejects_expired_and_tampered_tokens() {
    let authority = test_authority();
    let now = now_unix_ms() / 1000;
    let expired = CapabilityClaims {
        iss: TOKEN_ISSUER.into(),
        sub: "client-a".into(),
        iat: now.saturating_sub(120),
        exp: now.saturating_sub(60),
        jti: "tok_expired".into(),
        scope: TokenScope::ClientConnect,
        endpoint: Some("echo@dev".into()),
        cell_id: None,
        route_epoch: None,
    };
    let token = authority.sign_claims(&expired).unwrap();
    assert!(matches!(
        authority.verify(&token),
        Err(AuthError::InvalidToken(_))
    ));

    let (valid, _) = authority
        .issue_token(TokenScope::Admin, "ops", None, 60)
        .unwrap();
    let mut tampered = valid.clone();
    tampered.push('x');
    assert!(authority.verify(&tampered).is_err());

    let other = test_authority();
    let (foreign_token, _) = other
        .issue_token(TokenScope::Admin, "ops", None, 60)
        .unwrap();
    assert!(authority.verify(&foreign_token).is_err());
}

#[tokio::test]
async fn jwks_verifier_caches_key() {
    let authority = test_authority();
    let jwks_json = serde_json::to_string(authority.jwks()).unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/v1/jwks.json",
        axum::routing::get(move || {
            let body = jwks_json.clone();
            async move { body }
        }),
    );
    let server = tokio::spawn(async move {
        if let Err(err) = axum::serve(listener, app).await {
            eprintln!("test jwks server failed: {err}");
        }
    });

    let verifier = JwksVerifier::new(
        &format!("http://{addr}"),
        reqwest::Client::builder().build().unwrap(),
    );
    let (token, claims) = authority
        .issue_token(TokenScope::HostControl, "host-a", Some("echo@dev"), 60)
        .unwrap();
    let decoded = verifier.verify(&token).await.unwrap();
    assert_eq!(decoded, claims);
    // Second verification uses the cache.
    let decoded_again = verifier.verify(&token).await.unwrap();
    assert_eq!(decoded_again, claims);
    server.abort();
}

#[test]
fn constant_time_eq_works() {
    assert!(constant_time_eq(b"secret", b"secret"));
    assert!(!constant_time_eq(b"secret", b"secrex"));
    assert!(!constant_time_eq(b"secret", b"short"));
}
