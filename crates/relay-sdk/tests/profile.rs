#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::too_many_lines,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Device profile persistence and dual-slot rolling refresh behaviour.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use relay_proto::{DeviceRole, PairRedeemResponse, now_unix_ms};
use relay_sdk::{
    DeviceProfile, ProfileSession, ProfileStore, ResumeKey, SdkError, redeem_pairing_invite,
    with_profile_token,
};
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};

const HOST_KEY: &str = "aa00000000000000000000000000000000000000000000000000000000000001";
const DIRECTOR: &str = "http://127.0.0.1:9";

#[derive(Debug, Clone)]
struct SeenRequest {
    path: String,
    body: serde_json::Value,
    authorization: Option<String>,
}

type Responder = Arc<dyn Fn(&str, &serde_json::Value) -> (u16, String) + Send + Sync>;

struct MockServer {
    url: String,
    seen: Arc<Mutex<Vec<SeenRequest>>>,
}

impl MockServer {
    async fn start(responder: Responder) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr: SocketAddr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_thread = Arc::clone(&seen);
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let responder = Arc::clone(&responder);
                let seen = Arc::clone(&seen_thread);
                tokio::spawn(async move {
                    if let Err(error) = serve(stream, responder, seen).await {
                        eprintln!("mock server connection error: {error}");
                    }
                });
            }
        });
        Self {
            url: format!("http://{addr}"),
            seen,
        }
    }

    fn seen(&self) -> Vec<SeenRequest> {
        self.seen.lock().unwrap().clone()
    }
}

async fn serve(
    mut stream: TcpStream,
    responder: Responder,
    seen: Arc<Mutex<Vec<SeenRequest>>>,
) -> std::io::Result<()> {
    let mut buffer = Vec::new();
    let header_end = loop {
        let mut chunk = [0_u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            return Ok(());
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_bytes(&buffer, b"\r\n\r\n") {
            break position + 4;
        }
    };
    let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let path = request_line
        .split_whitespace()
        .nth(1)
        .unwrap_or("/")
        .to_owned();
    let mut authorization = None;
    let mut content_length = 0_usize;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        if name.eq_ignore_ascii_case("authorization") {
            authorization = Some(value.trim().to_owned());
        } else if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse::<usize>().unwrap_or(0);
        }
    }
    let mut body = buffer[header_end..].to_vec();
    while body.len() < content_length {
        let mut chunk = [0_u8; 4096];
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..read]);
    }
    body.truncate(content_length);
    let body_value: serde_json::Value =
        serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
    seen.lock().unwrap().push(SeenRequest {
        path: path.clone(),
        body: body_value.clone(),
        authorization,
    });
    let (status, response_body) = responder(&path, &body_value);
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        _ => "Status",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
        response_body.len()
    );
    stream.write_all(response.as_bytes()).await?;
    stream.flush().await?;
    Ok(())
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    haystack
        .windows(needle.len())
        .position(|window| window == needle)
}

fn profile(resume_ver: u64, fallback_ver: Option<u64>) -> DeviceProfile {
    DeviceProfile {
        director_url: DIRECTOR.to_owned(),
        device_id: "dev_test".to_owned(),
        role: DeviceRole::Client,
        endpoint: "ep-1".to_owned(),
        pinned_host_pubkey: HOST_KEY.to_owned(),
        label: Some("laptop".to_owned()),
        resume: ResumeKey {
            secret: format!("resume-current-v{resume_ver}"),
            ver: resume_ver,
        },
        fallback: fallback_ver.map(|ver| ResumeKey {
            secret: format!("resume-fallback-v{ver}"),
            ver,
        }),
    }
}

fn token_response(token: &str, expires_in_ms: u64, resume: Option<(&str, u64)>) -> String {
    let now = now_unix_ms();
    serde_json::json!({
        "token": token,
        "expires_at_unix_ms": now + expires_in_ms,
        "resume": resume.map(|(secret, _)| secret),
        "resume_ver": resume.map(|(_, ver)| ver),
    })
    .to_string()
}

fn save_profile(store: &ProfileStore, name: &str, profile: &DeviceProfile) {
    store.save(name, profile).unwrap();
}

#[test]
fn profile_store_round_trip_permissions_and_validation() {
    let dir = tempfile::tempdir().unwrap();
    let store = ProfileStore::at(dir.path().join("profiles"));
    let original = profile(2, Some(1));
    save_profile(&store, "laptop", &original);

    let path = store.root().join("laptop.json");
    let contents = std::fs::read_to_string(&path).unwrap();
    assert!(
        !contents.contains("\"token\""),
        "JWT must never be persisted"
    );
    assert_eq!(store.load("laptop").unwrap(), original);

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(store.root())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
    }
    let entries: Vec<_> = std::fs::read_dir(store.root())
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(entries.len(), 1, "temporary files must be cleaned up");

    let updated = profile(3, Some(2));
    save_profile(&store, "laptop", &updated);
    assert_eq!(store.load("laptop").unwrap(), updated);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(
            std::fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }

    for name in ["", ".hidden", "..", "a/b", "a b"] {
        assert!(store.load(name).is_err(), "name {name:?} must be refused");
    }
    let mut bad = original.clone();
    bad.fallback = Some(ResumeKey {
        secret: "resume-fallback".into(),
        ver: 2,
    });
    assert!(bad.validate().is_err(), "fallback version must be lower");
    let mut bad_secret = original.clone();
    bad_secret.resume.secret = "resume with space".into();
    assert!(bad_secret.validate().is_err());
    let mut bad_label = original.clone();
    bad_label.label = Some("bad\nlabel".into());
    assert!(bad_label.validate().is_err());
    let mut with_token = serde_json::to_value(&original).unwrap();
    with_token["token"] = serde_json::Value::String("eyJ.a.b".into());
    std::fs::write(&path, serde_json::to_vec(&with_token).unwrap()).unwrap();
    assert!(
        store.load("laptop").is_err(),
        "profile with a JWT field must be rejected"
    );

    let debug = format!("{:?}", original.resume);
    assert!(!debug.contains("resume-current"));
    assert!(debug.contains("redacted"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_preserves_fallback_and_only_adopts_strictly_higher_versions() {
    let dir = tempfile::tempdir().unwrap();
    let store = ProfileStore::at(dir.path());
    save_profile(&store, "client", &profile(2, Some(1)));

    let call = Arc::new(Mutex::new(0_u64));
    let call_thread = Arc::clone(&call);
    let server = MockServer::start(Arc::new(move |path, _body| {
        assert_eq!(path, "/v1/pair/refresh");
        let mut index = call_thread.lock().unwrap();
        *index += 1;
        match *index {
            1 => (200, token_response("jwt-token-only", 60_000, None)),
            2 => (
                200,
                token_response("jwt-low-same", 60_000, Some(("resume-ignored-2", 2))),
            ),
            3 => (
                200,
                token_response("jwt-low-old", 60_000, Some(("resume-ignored-1", 1))),
            ),
            4 => (
                200,
                token_response("jwt-rotated", 60_000, Some(("resume-next-v3", 3))),
            ),
            other => panic!("unexpected refresh call {other}"),
        }
    }))
    .await;

    let mut initial = profile(2, Some(1));
    initial.director_url = server.url.clone();
    save_profile(&store, "client", &initial);
    let session =
        ProfileSession::open(store.clone(), "client", Duration::from_secs(2), None).unwrap();

    assert_eq!(session.refresh_now().await.unwrap(), "jwt-token-only");
    let kept = store.load("client").unwrap();
    assert_eq!(kept.resume.ver, 2);
    assert_eq!(kept.fallback.as_ref().unwrap().ver, 1);

    assert_eq!(session.refresh_now().await.unwrap(), "jwt-low-same");
    assert_eq!(store.load("client").unwrap(), kept);
    assert_eq!(session.refresh_now().await.unwrap(), "jwt-low-old");
    assert_eq!(store.load("client").unwrap(), kept);

    assert_eq!(session.refresh_now().await.unwrap(), "jwt-rotated");
    let rotated = store.load("client").unwrap();
    assert_eq!(rotated.resume.secret, "resume-next-v3");
    assert_eq!(rotated.resume.ver, 3);
    let fallback = rotated.fallback.unwrap();
    assert_eq!(fallback.secret, "resume-current-v2");
    assert_eq!(fallback.ver, 2);

    let seen = server.seen();
    assert_eq!(seen.len(), 4);
    for request in &seen {
        assert_eq!(request.path, "/v1/pair/refresh");
        assert_eq!(request.authorization, None);
        assert!(request.body.get("device_id").is_some());
        assert!(request.body.get("resume").is_some());
        assert!(request.body.get("token").is_none());
    }
    let raw_profile = std::fs::read_to_string(store.root().join("client.json")).unwrap();
    for token in [
        "jwt-token-only",
        "jwt-low-same",
        "jwt-low-old",
        "jwt-rotated",
    ] {
        assert!(!raw_profile.contains(token), "JWT leaked to disk");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_retries_with_fallback_on_401_and_recovers_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let store = ProfileStore::at(dir.path());
    let server = MockServer::start(Arc::new(|path, body| {
        assert_eq!(path, "/v1/pair/refresh");
        let secret = body
            .get("resume")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("");
        if secret == "resume-current-v2" {
            (
                401,
                r#"{"error":"invalid_resume","message":"refused"}"#.to_owned(),
            )
        } else if secret == "resume-fallback-v1" {
            (
                200,
                token_response("jwt-recovered", 60_000, Some(("resume-recovered-v3", 3))),
            )
        } else {
            panic!("unexpected presented secret {secret}");
        }
    }))
    .await;
    let mut initial = profile(2, Some(1));
    initial.director_url = server.url.clone();
    save_profile(&store, "client", &initial);
    let session =
        ProfileSession::open(store.clone(), "client", Duration::from_secs(2), None).unwrap();

    assert_eq!(session.refresh_now().await.unwrap(), "jwt-recovered");
    let seen = server.seen();
    assert_eq!(seen.len(), 2);
    assert_eq!(seen[0].body["resume"], "resume-current-v2");
    assert_eq!(seen[1].body["resume"], "resume-fallback-v1");

    let recovered = store.load("client").unwrap();
    assert_eq!(recovered.resume.secret, "resume-recovered-v3");
    assert_eq!(recovered.resume.ver, 3);
    let fallback = recovered.fallback.clone().unwrap();
    assert_eq!(fallback.secret, "resume-fallback-v1");
    assert_eq!(fallback.ver, 1);
    drop(session);

    let server2 = MockServer::start(Arc::new(|_path, body| {
        assert_eq!(body["resume"], "resume-recovered-v3");
        (200, token_response("jwt-token-only", 60_000, None))
    }))
    .await;
    let mut updated = recovered;
    updated.director_url = server2.url.clone();
    save_profile(&store, "client", &updated);
    let session2 =
        ProfileSession::open(store.clone(), "client", Duration::from_secs(2), None).unwrap();
    assert_eq!(session2.refresh_now().await.unwrap(), "jwt-token-only");
    assert_eq!(store.load("client").unwrap().fallback, Some(fallback));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn current_token_caches_retries_on_401_and_background_renews() {
    let dir = tempfile::tempdir().unwrap();
    let store = ProfileStore::at(dir.path());

    let call = Arc::new(Mutex::new(0_u64));
    let call_thread = Arc::clone(&call);
    let server = MockServer::start(Arc::new(move |_path, _body| {
        let mut index = call_thread.lock().unwrap();
        *index += 1;
        match *index {
            1 => (200, token_response("jwt-first", 60_000, None)),
            2 => (200, token_response("jwt-second", 900, None)),
            other => (200, token_response(&format!("jwt-bg-{other}"), 600, None)),
        }
    }))
    .await;
    let mut initial = profile(1, None);
    initial.director_url = server.url.clone();
    save_profile(&store, "client", &initial);
    let session =
        ProfileSession::open(store.clone(), "client", Duration::from_secs(2), None).unwrap();

    assert_eq!(session.current_token().await.unwrap(), "jwt-first");
    assert_eq!(session.current_token().await.unwrap(), "jwt-first");
    assert_eq!(server.seen().len(), 1);

    let calls = Arc::new(Mutex::new(Vec::<String>::new()));
    let calls_thread = Arc::clone(&calls);
    let result = with_profile_token(Some(&session), "ignored-static", |bearer| {
        let calls_thread = Arc::clone(&calls_thread);
        async move {
            calls_thread.lock().unwrap().push(bearer.clone());
            if bearer == "jwt-first" {
                Err(SdkError::HttpStatus {
                    status: 401,
                    body: "expired".into(),
                    retry_after: None,
                })
            } else {
                Ok(bearer)
            }
        }
    })
    .await
    .unwrap();
    assert_eq!(result, "jwt-second");
    assert_eq!(*calls.lock().unwrap(), vec!["jwt-first", "jwt-second"]);
    assert_eq!(server.seen().len(), 2);

    let start = server.seen().len();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        if server.seen().len() > start {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "background renewal did not refresh the token"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    drop(session);

    let static_result = with_profile_token(None, "static-token", |bearer| async move {
        assert_eq!(bearer, "static-token");
        Ok(7_u32)
    })
    .await
    .unwrap();
    assert_eq!(static_result, 7);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn redeem_parses_profile_without_persisting_jwt() {
    let server = MockServer::start(Arc::new(|path, body| {
        assert_eq!(path, "/v1/pair/redeem");
        assert_eq!(body["code"], "pair_code");
        assert_eq!(body["host_pubkey"], HOST_KEY);
        let response = PairRedeemResponse {
            device_id: "dev_redeem".to_owned(),
            role: DeviceRole::Host,
            endpoint_id: "ep-1".to_owned(),
            pinned_host_pubkey: Some(HOST_KEY.to_owned()),
            label: Some("host".to_owned()),
            token: "jwt-secret-token".to_owned(),
            expires_at_unix_ms: now_unix_ms() + 60_000,
            resume: "resume_initial".to_owned(),
            resume_ver: 1,
        };
        (200, serde_json::to_string(&response).unwrap())
    }))
    .await;
    let (device, answer) = redeem_pairing_invite(
        &server.url,
        "pair_code",
        Some(HOST_KEY),
        Duration::from_secs(2),
        None,
    )
    .await
    .unwrap();
    assert_eq!(device.device_id, "dev_redeem");
    assert_eq!(device.role, DeviceRole::Host);
    assert_eq!(device.endpoint, "ep-1");
    assert_eq!(device.pinned_host_pubkey, HOST_KEY);
    assert_eq!(device.resume.secret, "resume_initial");
    assert_eq!(device.resume.ver, 1);
    assert_eq!(device.fallback, None);
    assert_eq!(answer.token, "jwt-secret-token");
    let raw = serde_json::to_string(&device).unwrap();
    assert!(!raw.contains("jwt-secret-token"));
    assert!(!raw.contains("\"token\""));

    let missing_pin = MockServer::start(Arc::new(|_path, _body| {
        let response = PairRedeemResponse {
            device_id: "dev_redeem".to_owned(),
            role: DeviceRole::Client,
            endpoint_id: "ep-1".to_owned(),
            pinned_host_pubkey: None,
            label: None,
            token: "jwt".to_owned(),
            expires_at_unix_ms: now_unix_ms() + 60_000,
            resume: "resume_initial".to_owned(),
            resume_ver: 1,
        };
        (200, serde_json::to_string(&response).unwrap())
    }))
    .await;
    assert!(
        redeem_pairing_invite(
            &missing_pin.url,
            "pair_code",
            None,
            Duration::from_secs(2),
            None,
        )
        .await
        .is_err()
    );
}
