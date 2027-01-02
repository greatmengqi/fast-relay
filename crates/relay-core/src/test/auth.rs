#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::get;
use pretty_assertions::assert_eq;
use tokio::net::TcpListener;

use super::*;

fn new_authority() -> TokenAuthority {
    TokenAuthority::from_pem(&generate_signing_key_pem().unwrap(), &[]).unwrap()
}

fn host_base() -> TokenScope {
    TokenScope::HostBase {
        endpoint: "ep-1".into(),
    }
}

fn token(authority: &TokenAuthority) -> String {
    authority.issue(host_base(), "host-1", 300).unwrap().0
}

fn now_secs() -> u64 {
    relay_proto::now_unix_ms() / 1_000
}

fn claims(exp: u64, iss: &str) -> CapabilityClaims {
    CapabilityClaims {
        iss: iss.to_owned(),
        sub: "host-1".to_owned(),
        iat: exp.saturating_sub(60),
        exp,
        jti: "jti-1".to_owned(),
        scope: host_base(),
    }
}

/// Replaces the middle (claims) part of a token, keeping header and signature.
fn with_claims(token: &str, claims: &CapabilityClaims) -> String {
    let mut parts: Vec<String> = token.split('.').map(str::to_owned).collect();
    parts[1] = URL_SAFE_NO_PAD.encode(serde_json::to_vec(claims).unwrap());
    parts.join(".")
}

#[test]
fn every_scope_is_issued_and_verified_with_its_bindings() {
    let authority = new_authority();
    let scopes = [
        TokenScope::ClientConnect {
            endpoint: "ep-1".into(),
        },
        host_base(),
        TokenScope::HostAssigned {
            endpoint: "ep-1".into(),
            cell_id: "cell-1".into(),
            route_epoch: 7,
        },
        TokenScope::DialerLease {
            lease_id: "lease-1".into(),
            endpoint: "ep-1".into(),
            cell_id: "cell-1".into(),
            route_epoch: 7,
        },
        TokenScope::Admin,
    ];
    for scope in scopes {
        let (token, issued) = authority.issue(scope.clone(), "subject-1", 60).unwrap();
        let verified = authority.verify(&token).unwrap();
        assert_eq!(verified, issued);
        assert_eq!(
            (verified.scope, verified.sub.as_str(), verified.iss.as_str()),
            (scope, "subject-1", TOKEN_ISSUER)
        );
        assert_eq!(verified.exp - verified.iat, 60);
    }
    let (first, second) = (
        authority.issue(host_base(), "s", 60).unwrap().1,
        authority.issue(host_base(), "s", 60).unwrap().1,
    );
    assert_ne!(
        first.jti, second.jti,
        "two tokens share a revocation handle"
    );
}

#[test]
fn a_token_that_was_altered_expired_or_issued_elsewhere_is_refused_with_the_reason() {
    let authority = new_authority();
    let good = token(&authority);

    let widened = CapabilityClaims {
        scope: TokenScope::Admin,
        ..authority.verify(&good).unwrap()
    };
    assert_eq!(
        authority.verify(&with_claims(&good, &widened)),
        Err(AuthError::InvalidSignature)
    );

    let expired = authority
        .sign(&claims(now_secs() - 1, TOKEN_ISSUER))
        .unwrap();
    assert_eq!(authority.verify(&expired), Err(AuthError::Expired));
    // No leeway: a token is not accepted in the second it expires.
    let expiring_now = authority.sign(&claims(now_secs(), TOKEN_ISSUER)).unwrap();
    assert_eq!(authority.verify(&expiring_now), Err(AuthError::Expired));

    let foreign = authority
        .sign(&claims(now_secs() + 60, "someone-else"))
        .unwrap();
    assert_eq!(authority.verify(&foreign), Err(AuthError::WrongIssuer));

    assert_eq!(new_authority().verify(&good), Err(AuthError::UnknownKey));
    for malformed in ["", "not-a-token", "a.b.c", &good.replace('.', "")] {
        assert!(
            matches!(authority.verify(malformed), Err(AuthError::Malformed(_))),
            "{malformed:?}"
        );
    }
}

#[test]
fn a_token_that_names_no_key_or_another_algorithm_is_malformed() {
    let authority = new_authority();
    let header = |json: &str| URL_SAFE_NO_PAD.encode(json);
    let good = token(&authority);
    let rest = good.split_once('.').unwrap().1;
    let no_kid = format!("{}.{rest}", header(r#"{"alg":"ES256","typ":"JWT"}"#));
    assert_eq!(
        authority.verify(&no_kid),
        Err(AuthError::Malformed("missing key id".into()))
    );
    for alg in ["none", "HS256", "RS256"] {
        let other = format!(
            "{}.{rest}",
            header(&format!(
                r#"{{"alg":"{alg}","typ":"JWT","kid":"{}"}}"#,
                authority.kid()
            ))
        );
        assert!(
            matches!(authority.verify(&other), Err(AuthError::Malformed(_))),
            "{alg}"
        );
    }
}

#[test]
fn a_rotated_in_key_signs_while_the_rotated_out_key_is_still_accepted() {
    let old_pem = generate_signing_key_pem().unwrap();
    let old = TokenAuthority::from_pem(&old_pem, &[]).unwrap();
    let new_pem = generate_signing_key_pem().unwrap();
    let rotated =
        TokenAuthority::from_pem(&new_pem, &[("old.pem".into(), old_pem.clone())]).unwrap();

    assert_ne!(rotated.kid(), old.kid());
    assert!(
        rotated.verify(&token(&old)).is_ok(),
        "a token of the rotated-out key was refused during the overlap"
    );
    assert!(rotated.verify(&token(&rotated)).is_ok());
    let published: Vec<String> = rotated.jwks().keys.into_iter().map(|key| key.kid).collect();
    assert_eq!(
        published,
        [rotated.kid().to_owned(), old.kid().to_owned()],
        "the signing key is published first"
    );

    // Once the old key is dropped from the accepted set its tokens are refused.
    let after = TokenAuthority::from_pem(&new_pem, &[]).unwrap();
    assert_eq!(after.verify(&token(&old)), Err(AuthError::UnknownKey));
    // Listing the signing key again as an accepted key does not publish it twice.
    let doubled =
        TokenAuthority::from_pem(&new_pem, &[("same.pem".into(), new_pem.clone())]).unwrap();
    assert_eq!(doubled.jwks().keys.len(), 1);
}

#[test]
fn an_accepted_key_may_be_given_as_a_public_key() {
    let old_pem = generate_signing_key_pem().unwrap();
    let old = TokenAuthority::from_pem(&old_pem, &[]).unwrap();
    let private = PrivatePkcs8KeyDer::from_pem_slice(old_pem.as_bytes()).unwrap();
    let pair = EcdsaKeyPair::from_pkcs8(
        &ECDSA_P256_SHA256_FIXED_SIGNING,
        private.secret_pkcs8_der(),
        &SystemRandom::new(),
    )
    .unwrap();
    // SubjectPublicKeyInfo of a P-256 key: a fixed 26-byte prefix, then the point.
    let mut spki = vec![
        0x30, 0x59, 0x30, 0x13, 0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01, 0x06, 0x08,
        0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07, 0x03, 0x42, 0x00,
    ];
    spki.extend_from_slice(pair.public_key().as_ref());
    let public_pem = pem::encode(&pem::Pem::new("PUBLIC KEY", spki));

    let rotated = TokenAuthority::from_pem(
        &generate_signing_key_pem().unwrap(),
        &[("old.pub.pem".into(), public_pem)],
    )
    .unwrap();
    assert!(rotated.verify(&token(&old)).is_ok());
    for unusable in [
        "",
        "not pem",
        "-----BEGIN PUBLIC KEY-----\nAAAA\n-----END PUBLIC KEY-----\n",
    ] {
        let refused = TokenAuthority::from_pem(
            &generate_signing_key_pem().unwrap(),
            &[("bad.pem".into(), unusable.to_owned())],
        );
        assert!(matches!(refused, Err(CoreError::Config(_))), "{unusable:?}");
    }
}

#[test]
fn a_configured_key_file_that_is_empty_or_missing_is_an_error_and_nothing_is_generated() {
    let dir = tempfile::tempdir().unwrap();
    let data_dir = dir.path().join("data");
    for contents in ["", "\n\n", "   \n"] {
        let path = dir.path().join("signing-key.pem");
        std::fs::write(&path, contents).unwrap();
        let error = TokenAuthority::load(Some(&path), &data_dir, &[]).unwrap_err();
        assert!(
            matches!(&error, CoreError::Config(message) if message.contains("is empty")),
            "{error}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            contents,
            "the empty file was filled in"
        );
    }
    let missing = dir.path().join("absent.pem");
    assert!(matches!(
        TokenAuthority::load(Some(&missing), &data_dir, &[]),
        Err(CoreError::Config(_))
    ));
    assert!(!missing.exists());
    assert!(
        !data_dir.join(GENERATED_KEY_FILE).exists(),
        "a replacement key was generated"
    );

    let not_a_key = dir.path().join("garbage.pem");
    std::fs::write(
        &not_a_key,
        "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
    )
    .unwrap();
    assert!(matches!(
        TokenAuthority::load(Some(&not_a_key), &data_dir, &[]),
        Err(CoreError::Config(_))
    ));
    let empty_accepted = dir.path().join("accepted.pem");
    std::fs::write(&empty_accepted, "").unwrap();
    let configured = dir.path().join("good.pem");
    std::fs::write(&configured, generate_signing_key_pem().unwrap()).unwrap();
    let accepted = [empty_accepted.display().to_string()];
    assert!(matches!(
        TokenAuthority::load(Some(&configured), &data_dir, &accepted),
        Err(CoreError::Config(_))
    ));
}

#[test]
fn a_single_node_generates_its_key_once_private_and_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let first = TokenAuthority::load(None, dir.path(), &[]).unwrap();
    let path = dir.path().join(GENERATED_KEY_FILE);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
    let second = TokenAuthority::load(None, dir.path(), &[]).unwrap();
    assert_eq!(first.kid(), second.kid());
    assert!(second.verify(&token(&first)).is_ok());
    // A generated key that was emptied later is an error too, not a reason to mint another.
    std::fs::write(&path, "").unwrap();
    assert!(matches!(
        TokenAuthority::load(None, dir.path(), &[]),
        Err(CoreError::Config(_))
    ));
}

#[test]
fn a_private_file_is_never_replaced_and_leaves_nothing_behind() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("keys").join("key.pem");
    write_private_file(&path, "first").unwrap();
    let error = write_private_file(&path, "second").unwrap_err();
    assert!(
        matches!(&error, CoreError::Io(io) if io.kind() == std::io::ErrorKind::AlreadyExists),
        "{error}"
    );
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
    let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries, ["key.pem"], "a staged file was left behind");
}

#[test]
fn debug_output_of_an_authority_shows_no_key_material() {
    let pem = generate_signing_key_pem().unwrap();
    let authority = TokenAuthority::from_pem(&pem, &[]).unwrap();
    let shown = format!("{authority:?}");
    assert!(shown.contains(authority.kid()));
    assert!(
        !pem.lines()
            .filter(|line| !line.starts_with("-----"))
            .any(|line| shown.contains(line))
    );
}

/// What the key endpoint answers right now.
#[derive(Clone)]
enum Served {
    Keys(JwksView),
    Status(StatusCode),
    Body(&'static str),
}

struct KeyServer {
    addr: SocketAddr,
    served: Arc<Mutex<Served>>,
    hits: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl KeyServer {
    async fn start(served: Served) -> Self {
        Self::start_on(TcpListener::bind("127.0.0.1:0").await.unwrap(), served)
    }

    fn start_on(listener: TcpListener, served: Served) -> Self {
        let addr = listener.local_addr().unwrap();
        let served = Arc::new(Mutex::new(served));
        let hits = Arc::new(AtomicUsize::new(0));
        let (state, counter) = (Arc::clone(&served), Arc::clone(&hits));
        let app = Router::new().route(
            "/v1/jwks.json",
            get(move || {
                let (state, counter) = (Arc::clone(&state), Arc::clone(&counter));
                async move {
                    counter.fetch_add(1, Ordering::SeqCst);
                    let served = state.lock().unwrap().clone();
                    match served {
                        Served::Keys(set) => axum::Json(set).into_response(),
                        Served::Status(status) => status.into_response(),
                        Served::Body(body) => {
                            ([("content-type", "application/json")], body).into_response()
                        }
                    }
                }
            }),
        );
        let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        Self {
            addr,
            served,
            hits,
            task,
        }
    }

    fn serve(&self, served: Served) {
        *self.served.lock().unwrap() = served;
    }

    fn hits(&self) -> usize {
        self.hits.load(Ordering::SeqCst)
    }

    fn verifier(&self, settings: JwksSettings) -> JwksVerifier {
        JwksVerifier::new(
            &format!("http://{}/", self.addr),
            reqwest::Client::new(),
            settings,
        )
    }
}

impl Drop for KeyServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

const fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

/// Windows short enough to wait out, long enough not to race the test itself.
fn settings() -> JwksSettings {
    JwksSettings {
        max_stale: ms(60_000),
        retry_cooldown: ms(60_000),
        refresh_interval: ms(60_000),
        initial_backoff_min: ms(20),
        initial_backoff_max: ms(100),
        request_timeout: ms(2_000),
        min_refetch_interval: ms(60_000),
    }
}

const DOWN: Served = Served::Status(StatusCode::SERVICE_UNAVAILABLE);

#[tokio::test]
async fn a_cell_started_before_its_director_is_ready_as_soon_as_the_director_answers() {
    // Reserve a port, then free it: nothing listens there until the "Director" starts.
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    drop(listener);
    let authority = new_authority();
    let token = token(&authority);
    // The cooldown that applies once keys are cached is far longer than this test.
    let verifier = JwksVerifier::new(
        &format!("http://{addr}"),
        reqwest::Client::new(),
        settings(),
    );

    for _ in 0..5 {
        assert_eq!(
            verifier.verify(&token).await,
            Err(AuthError::KeysUnavailable)
        );
        assert!(!verifier.is_ready());
        tokio::time::sleep(ms(30)).await;
    }

    let _director = KeyServer::start_on(
        TcpListener::bind(addr).await.unwrap(),
        Served::Keys(authority.jwks()),
    );
    let started = Instant::now();
    loop {
        match verifier.verify(&token).await {
            Ok(claims) => break assert_eq!(claims.sub, "host-1"),
            Err(AuthError::KeysUnavailable) if started.elapsed() < ms(2_000) => {
                tokio::time::sleep(ms(10)).await
            }
            Err(error) => panic!(
                "not ready {:?} after the director came up: {error}",
                started.elapsed()
            ),
        }
    }
    assert!(verifier.is_ready());
}

#[tokio::test]
async fn with_no_keys_yet_a_failing_director_is_asked_again_with_a_short_growing_pause() {
    let director = KeyServer::start(DOWN).await;
    let verifier = director.verifier(settings());
    let token = token(&new_authority());
    let started = Instant::now();
    while started.elapsed() < ms(450) {
        assert_eq!(
            verifier.verify(&token).await,
            Err(AuthError::KeysUnavailable)
        );
        tokio::time::sleep(ms(2)).await;
    }
    // 20 ms, 40 ms, 80 ms, then every 100 ms: a handful of requests, not one per verification.
    assert!(
        (3..=9).contains(&director.hits()),
        "asked {} times in 450 ms",
        director.hits()
    );
}

#[tokio::test]
async fn the_stale_set_is_bounded_by_the_time_since_the_last_served_set() {
    let authority = new_authority();
    let director = KeyServer::start(Served::Keys(authority.jwks())).await;
    let verifier = director.verifier(JwksSettings {
        max_stale: ms(1_500),
        retry_cooldown: ms(50),
        ..settings()
    });
    assert!(verifier.verify(&token(&authority)).await.is_ok());

    director.serve(DOWN);
    tokio::time::sleep(ms(200)).await;
    // The Director is down: the set it last served is still trusted.
    assert!(verifier.verify(&token(&authority)).await.is_ok());
    assert!(verifier.is_ready());

    tokio::time::sleep(ms(1_500)).await;
    // Past the bound nothing is judged: not accepted, and not called unknown either.
    assert_eq!(
        verifier.verify(&token(&authority)).await,
        Err(AuthError::KeysUnavailable)
    );
    assert!(!verifier.is_ready());

    director.serve(Served::Keys(authority.jwks()));
    tokio::time::sleep(ms(80)).await;
    assert!(verifier.verify(&token(&authority)).await.is_ok());
    assert!(verifier.is_ready());
}

#[tokio::test]
async fn a_rotated_key_is_picked_up_once_the_director_is_back_and_the_rotated_out_one_is_dropped() {
    let before = new_authority();
    let director = KeyServer::start(Served::Keys(before.jwks())).await;
    let verifier = director.verifier(JwksSettings {
        retry_cooldown: ms(150),
        min_refetch_interval: ms(50),
        ..settings()
    });
    assert!(verifier.verify(&token(&before)).await.is_ok());

    let after = new_authority();
    director.serve(DOWN);
    tokio::time::sleep(ms(80)).await;
    // The set could not be refreshed, so a token of the new key is unjudged, not refused.
    assert_eq!(
        verifier.verify(&token(&after)).await,
        Err(AuthError::KeysUnavailable)
    );
    assert!(verifier.verify(&token(&before)).await.is_ok());

    director.serve(Served::Keys(after.jwks()));
    tokio::time::sleep(ms(200)).await;
    assert!(verifier.verify(&token(&after)).await.is_ok());
    assert_eq!(
        verifier.verify(&token(&before)).await,
        Err(AuthError::UnknownKey)
    );
}

#[tokio::test]
async fn a_key_the_director_does_not_publish_is_unknown_and_not_asked_about_again_right_away() {
    let authority = new_authority();
    let director = KeyServer::start(Served::Keys(authority.jwks())).await;
    let verifier = director.verifier(JwksSettings {
        min_refetch_interval: ms(2_000),
        ..settings()
    });
    assert!(verifier.verify(&token(&authority)).await.is_ok());
    assert_eq!(director.hits(), 1);

    let stranger = token(&new_authority());
    for _ in 0..20 {
        assert_eq!(verifier.verify(&stranger).await, Err(AuthError::UnknownKey));
    }
    assert_eq!(
        director.hits(),
        1,
        "a flood of unknown key ids became a flood of key fetches"
    );

    tokio::time::sleep(ms(2_100)).await;
    assert_eq!(verifier.verify(&stranger).await, Err(AuthError::UnknownKey));
    assert_eq!(director.hits(), 2);
}

#[tokio::test]
async fn an_answer_that_is_not_a_usable_key_set_never_replaces_the_last_good_one() {
    let authority = new_authority();
    let director = KeyServer::start(Served::Keys(authority.jwks())).await;
    let verifier = director.verifier(JwksSettings {
        retry_cooldown: ms(20),
        min_refetch_interval: ms(20),
        ..settings()
    });
    let known = token(&authority);
    assert!(verifier.verify(&known).await.is_ok());

    let stranger = token(&new_authority());
    let unusable = [
        Served::Body(r#"{"keys":[null]}"#),
        Served::Body(r#"{"keys":[]}"#),
        Served::Body("not json"),
        Served::Body(
            r#"{"keys":[{"kty":"RSA","crv":"P-256","x":"AA","y":"AA","use":"sig","alg":"RS256","kid":"k"}]}"#,
        ),
        Served::Status(StatusCode::INTERNAL_SERVER_ERROR),
    ];
    for served in unusable {
        director.serve(served);
        tokio::time::sleep(ms(40)).await;
        // An unknown key id makes the verifier fetch; what comes back is refused.
        assert_eq!(
            verifier.verify(&stranger).await,
            Err(AuthError::KeysUnavailable)
        );
        assert!(
            verifier.verify(&known).await.is_ok(),
            "the last good set was lost"
        );
    }
    assert!(director.hits() >= 6);
}

#[tokio::test]
async fn concurrent_verifications_share_one_key_fetch() {
    let authority = new_authority();
    let director = KeyServer::start(Served::Keys(authority.jwks())).await;
    let verifier = Arc::new(director.verifier(settings()));
    let token = token(&authority);
    let checks: Vec<_> = (0..32)
        .map(|_| {
            let (verifier, token) = (Arc::clone(&verifier), token.clone());
            tokio::spawn(async move { verifier.verify(&token).await })
        })
        .collect();
    for check in checks {
        assert!(check.await.unwrap().is_ok());
    }
    assert_eq!(director.hits(), 1);
}

#[tokio::test]
async fn the_background_refresh_follows_a_rotation_without_any_verification() {
    let before = new_authority();
    let director = KeyServer::start(Served::Keys(before.jwks())).await;
    let verifier = Arc::new(director.verifier(JwksSettings {
        refresh_interval: ms(60),
        ..settings()
    }));
    let cancel = CancellationToken::new();
    let refresher = tokio::spawn(Arc::clone(&verifier).run_refresher(cancel.clone()));

    let started = Instant::now();
    while !verifier.is_ready() {
        assert!(
            started.elapsed() < ms(2_000),
            "the refresher never loaded the keys"
        );
        tokio::time::sleep(ms(10)).await;
    }
    let after = new_authority();
    director.serve(Served::Keys(after.jwks()));
    tokio::time::sleep(ms(250)).await;
    cancel.cancel();
    tokio::time::timeout(ms(2_000), refresher)
        .await
        .unwrap()
        .unwrap();

    let hits = director.hits();
    // The new key is already cached: verifying its token asks the Director nothing.
    assert!(verifier.verify(&token(&after)).await.is_ok());
    assert_eq!(director.hits(), hits);
}

#[tokio::test]
async fn a_local_verifier_is_always_ready_and_a_following_one_only_with_keys() {
    let authority = Arc::new(new_authority());
    let local = TokenVerifier::Local(Arc::clone(&authority));
    assert!(local.is_ready());
    assert!(local.verify(&token(&authority)).await.is_ok());

    let director = KeyServer::start(DOWN).await;
    let following = TokenVerifier::Jwks(Arc::new(director.verifier(settings())));
    assert!(!following.is_ready());
    assert_eq!(
        following.verify(&token(&authority)).await,
        Err(AuthError::KeysUnavailable)
    );
    assert!(format!("{following:?}").contains("/v1/jwks.json"));
}
