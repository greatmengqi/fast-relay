#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]
// WHY: every scenario file compiles its own copy of these fixtures and uses a different part of them.
#![allow(dead_code)]

use std::future::Future;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use futures_util::{SinkExt as _, StreamExt as _};
use relay_core::auth::{generate_signing_key_pem, write_private_file};
use relay_core::{Role, RunningServer, ServerConfig, TokenAuthority, start_server};
use relay_proto::host_proof::{HOST_PROOF_NONCE_BYTES, HostProofTranscript};
use relay_proto::{
    AdminStatusResponse, CapabilityClaims, ControlMessage, HOST_PROOF_NOISE_PATTERN,
    PROTOCOL_VERSION, TokenScope, hex,
};
use relay_sdk::{
    ClientConfig, ClientDialer, HostAgent, HostConfig, HostHandle, HostIdentity, HostIdentityPin,
    SecureStream,
};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Mutex;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest as _;
use tokio_tungstenite::tungstenite::http::HeaderValue;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

pub const ADMIN_SECRET: &str = "test-admin-secret";
pub const INTERNAL_SECRET: &str = "test-internal-secret";
pub const ENDPOINT: &str = "ep-1";
/// Longest any single step of a scenario is waited for.
pub const STEP: Duration = Duration::from_secs(10);

pub type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub const fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

/// Waits for `future`, failing the test if it takes longer than a step may.
pub async fn within<T>(what: &str, future: impl Future<Output = T>) -> T {
    match tokio::time::timeout(STEP, future).await {
        Ok(value) => value,
        Err(_) => panic!("timed out waiting for {what}"),
    }
}

/// Polls `check` until it yields a value.
pub async fn eventually<T, F, Fut>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    within(what, async {
        loop {
            if let Some(value) = check().await {
                return value;
            }
            tokio::time::sleep(ms(20)).await;
        }
    })
    .await
}

/// A signing key on disk, and the authority tests mint credentials with.
pub struct Fixture {
    pub dir: TempDir,
    pub key_path: PathBuf,
    pub authority: TokenAuthority,
}

impl Fixture {
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let key_path = dir.path().join("signing-key.pem");
        let pem = generate_signing_key_pem().unwrap();
        write_private_file(&key_path, &pem).unwrap();
        Self {
            authority: TokenAuthority::from_pem(&pem, &[]).unwrap(),
            dir,
            key_path,
        }
    }

    /// Settings every role shares in tests: a free port, fast heartbeats, known secrets.
    fn base(&self, role: Role, name: &str) -> ServerConfig {
        ServerConfig {
            role,
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            data_dir: self.dir.path().join(name),
            heartbeat_interval_ms: 50,
            cell_timeout_ms: 1_000,
            maintenance_interval_ms: 100,
            internal_secret: Some(INTERNAL_SECRET.to_owned()),
            admin_secret: Some(ADMIN_SECRET.to_owned()),
            rate_limit_enabled: false,
            host_timeout_ms: 2_000,
            shutdown_grace_ms: 500,
            ..ServerConfig::default()
        }
    }

    pub fn combined(&self) -> ServerConfig {
        ServerConfig {
            signing_key_path: Some(self.key_path.clone()),
            ..self.base(Role::Combined, "combined")
        }
    }

    /// A combined node with short pairing windows for HTTP tests.
    pub fn combined_with_pairing(&self) -> ServerConfig {
        ServerConfig {
            pair_invite_ttl_secs: 5,
            pair_token_ttl_secs: 2,
            pair_rotation_interval_ms: 200,
            pair_grace_window_ms: 1_000,
            pair_resume_ttl_ms: 10_000,
            ..self.combined()
        }
    }

    pub fn director(&self) -> ServerConfig {
        ServerConfig {
            signing_key_path: Some(self.key_path.clone()),
            ..self.base(Role::Director, "director")
        }
    }

    pub fn cell(&self, cell_id: &str, director_http_url: &str) -> ServerConfig {
        ServerConfig {
            cell_id: cell_id.to_owned(),
            director_url: Some(director_http_url.to_owned()),
            jwks_initial_backoff_min_ms: 20,
            jwks_initial_backoff_max_ms: 100,
            ..self.base(Role::Cell, cell_id)
        }
    }

    pub fn token(&self, scope: TokenScope, subject: &str, ttl_secs: u64) -> String {
        self.authority.issue(scope, subject, ttl_secs).unwrap().0
    }

    pub fn host_token(&self, endpoint: &str) -> String {
        self.token(
            TokenScope::HostBase {
                endpoint: endpoint.to_owned(),
            },
            "host-subject",
            3_600,
        )
    }

    pub fn client_token(&self, endpoint: &str) -> String {
        self.token(
            TokenScope::ClientConnect {
                endpoint: endpoint.to_owned(),
            },
            "client-subject",
            3_600,
        )
    }

    pub fn admin_token(&self) -> String {
        self.token(TokenScope::Admin, "operator", 3_600)
    }

    /// A token whose claims are exactly `claims`, for expiry and tamper cases.
    pub fn sign(&self, claims: &CapabilityClaims) -> String {
        self.authority.sign(claims).unwrap()
    }
}

pub async fn start(config: ServerConfig) -> RunningServer {
    start_server(config).await.unwrap()
}

/// One Director and `cells` Cells reporting to it, all ready.
pub async fn cluster(fixture: &Fixture, cells: &[&str]) -> (RunningServer, Vec<RunningServer>) {
    let director = start(fixture.director()).await;
    let mut started = Vec::new();
    for cell_id in cells {
        started.push(start(fixture.cell(cell_id, &director.http_url)).await);
    }
    wait_cells(&director.http_url, cells).await;
    (director, started)
}

/// Waits until the Director lists each of `cells` as healthy and ready to take hosts.
pub async fn wait_cells(director_http_url: &str, cells: &[&str]) {
    eventually("the cells to be listed as healthy", || async {
        let status = status(director_http_url).await;
        cells
            .iter()
            .all(|wanted| {
                status
                    .cells
                    .iter()
                    .any(|cell| cell.cell_id == *wanted && cell.healthy && cell.ready)
            })
            .then_some(())
    })
    .await;
}

pub fn http() -> reqwest::Client {
    reqwest::Client::builder().timeout(STEP).build().unwrap()
}

pub async fn wait_ready(http_url: &str) {
    let client = http();
    eventually("the server to be ready", || async {
        let response = client.get(format!("{http_url}/readyz")).send().await.ok()?;
        response.status().is_success().then_some(())
    })
    .await;
}

/// Value of one sample of `/metrics`, `0` when it was never recorded.
pub async fn metric(http_url: &str, sample: &str) -> f64 {
    let body = http()
        .get(format!("{http_url}/metrics"))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    body.lines()
        .find_map(|line| {
            line.strip_prefix(sample)
                .and_then(|rest| rest.strip_prefix(' '))
        })
        .map_or(0.0, |value| value.trim().parse().unwrap())
}

pub async fn wait_metric(http_url: &str, sample: &str, expected: f64) {
    let mut last = f64::NAN;
    let reached = tokio::time::timeout(STEP, async {
        loop {
            last = metric(http_url, sample).await;
            if (last - expected).abs() < f64::EPSILON {
                return;
            }
            tokio::time::sleep(ms(20)).await;
        }
    })
    .await;
    assert!(
        reached.is_ok(),
        "{sample} stayed at {last}, expected {expected}"
    );
}

pub async fn admin_post<B: serde::Serialize + Sync>(
    http_url: &str,
    path: &str,
    body: &B,
) -> reqwest::Response {
    http()
        .post(format!("{http_url}{path}"))
        .header(relay_proto::headers::ADMIN_SECRET, ADMIN_SECRET)
        .json(body)
        .send()
        .await
        .unwrap()
}

pub async fn status(http_url: &str) -> AdminStatusResponse {
    let response = http()
        .get(format!("{http_url}/v1/admin/status"))
        .header(relay_proto::headers::ADMIN_SECRET, ADMIN_SECRET)
        .send()
        .await
        .unwrap();
    assert!(
        response.status().is_success(),
        "status answered {}",
        response.status()
    );
    response.json().await.unwrap()
}

/// `error` code of a JSON error answer, with its status.
pub async fn refusal(response: reqwest::Response) -> (u16, String) {
    let status = response.status().as_u16();
    let body: relay_proto::ErrorResponse = response.json().await.unwrap();
    (status, body.error)
}

/// Timeouts short enough that a lost connection is noticed within a test.
fn tuned(config: HostConfig) -> HostConfig {
    config
        .with_timeouts(ms(3_000), ms(3_000))
        .with_liveness(ms(100), ms(1_000))
}

/// A host registered directly with the Cell at `ws_url`.
pub async fn expose(
    fixture: &Fixture,
    ws_url: &str,
    endpoint: &str,
) -> (HostHandle, HostIdentityPin) {
    let identity = HostIdentity::generate().unwrap();
    let pin = HostIdentityPin::Pinned(identity.public_key_bytes());
    let config = tuned(HostConfig::direct(
        ws_url,
        endpoint,
        fixture.host_token(endpoint),
        identity,
    ));
    (HostAgent::start(config).await.unwrap(), pin)
}

/// A host the Director at `http_url` places.
pub async fn expose_assigned(
    fixture: &Fixture,
    http_url: &str,
    endpoint: &str,
) -> (HostHandle, HostIdentityPin) {
    let identity = HostIdentity::generate().unwrap();
    let pin = HostIdentityPin::Pinned(identity.public_key_bytes());
    let config = tuned(HostConfig::assigned(
        http_url,
        endpoint,
        fixture.host_token(endpoint),
        identity,
    ));
    (HostAgent::start(config).await.unwrap(), pin)
}

pub fn dialer(
    fixture: &Fixture,
    http_url: &str,
    endpoint: &str,
    pin: HostIdentityPin,
) -> ClientDialer {
    let config = ClientConfig::new(http_url, endpoint, fixture.client_token(endpoint), pin)
        .with_timeouts(ms(3_000), ms(3_000));
    ClientDialer::new(config).unwrap()
}

/// Dials until the Director knows where the host is seated.
pub async fn dial(dialer: &ClientDialer) -> SecureStream {
    eventually("a splice to the host", || async {
        dialer.connect().await.ok()
    })
    .await
}

/// Echoes every splice the host accepts, until the agent stops.
pub fn echo(mut host: HostHandle) -> tokio::task::JoinHandle<HostHandle> {
    tokio::spawn(async move {
        while let Some(splice) = host.accept().await {
            tokio::spawn(async move {
                let mut stream = splice.stream;
                while let Ok(Some(data)) = stream.recv().await {
                    if stream.send(&data).await.is_err() {
                        return;
                    }
                }
            });
        }
        host
    })
}

/// Sends `payload` and reads the same number of bytes back.
pub async fn round_trip(stream: &mut SecureStream, payload: &[u8]) -> Vec<u8> {
    stream.send(payload).await.unwrap();
    let mut received = Vec::new();
    while received.len() < payload.len() {
        let chunk = within("an echoed chunk", stream.recv())
            .await
            .unwrap()
            .expect("the splice ended before the echo arrived");
        received.extend(chunk);
    }
    received
}

/// A listener that accepts connections and never says anything.
pub async fn silent_listener() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((stream, _)) = listener.accept().await {
            held.push(stream);
        }
    });
    addr
}

/// A TCP proxy that can stop forwarding without closing anything, and that
/// remembers what it carried towards the client.
pub struct Proxy {
    pub addr: SocketAddr,
    target: Arc<std::sync::OnceLock<SocketAddr>>,
    frozen: Arc<AtomicBool>,
    connections: Arc<AtomicUsize>,
    to_client: Arc<Mutex<Vec<u8>>>,
}

impl Proxy {
    /// Binds the proxy. Nothing is forwarded until [`Proxy::forward_to`] names the target.
    pub async fn bind() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let target = Arc::new(std::sync::OnceLock::new());
        let frozen = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(AtomicUsize::new(0));
        let to_client = Arc::new(Mutex::new(Vec::new()));
        let (to, freeze, count, record) = (
            Arc::clone(&target),
            Arc::clone(&frozen),
            Arc::clone(&connections),
            Arc::clone(&to_client),
        );
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let Some(target) = to.get().copied() else {
                    continue;
                };
                let Ok(server) = TcpStream::connect(target).await else {
                    continue;
                };
                count.fetch_add(1, Ordering::SeqCst);
                let (client_read, client_write) = client.into_split();
                let (server_read, server_write) = server.into_split();
                tokio::spawn(Self::pump(
                    client_read,
                    server_write,
                    Arc::clone(&freeze),
                    None,
                ));
                tokio::spawn(Self::pump(
                    server_read,
                    client_write,
                    Arc::clone(&freeze),
                    Some(Arc::clone(&record)),
                ));
            }
        });
        Self {
            addr,
            target,
            frozen,
            connections,
            to_client,
        }
    }

    pub fn forward_to(&self, target: SocketAddr) {
        self.target.set(target).unwrap();
    }

    pub async fn start(target: SocketAddr) -> Self {
        let proxy = Self::bind().await;
        proxy.forward_to(target);
        proxy
    }

    async fn pump(
        mut from: tokio::net::tcp::OwnedReadHalf,
        mut to: tokio::net::tcp::OwnedWriteHalf,
        frozen: Arc<AtomicBool>,
        record: Option<Arc<Mutex<Vec<u8>>>>,
    ) {
        let mut buffer = vec![0_u8; 16 * 1_024];
        loop {
            let Ok(read) = from.read(&mut buffer).await else {
                return;
            };
            if read == 0 {
                return;
            }
            // Frozen: the bytes are held here, and neither side is told anything.
            while frozen.load(Ordering::SeqCst) {
                tokio::time::sleep(ms(20)).await;
            }
            if let Some(record) = &record {
                record.lock().await.extend_from_slice(&buffer[..read]);
            }
            if to.write_all(&buffer[..read]).await.is_err() {
                return;
            }
        }
    }

    pub fn freeze(&self) {
        self.frozen.store(true, Ordering::SeqCst);
    }

    /// Lets through again whatever was held while frozen.
    pub fn thaw(&self) {
        self.frozen.store(false, Ordering::SeqCst);
    }

    pub fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }

    /// Whether `needle` appeared in anything sent towards the client side.
    pub async fn carried_to_client(&self, needle: &[u8]) -> bool {
        self.to_client
            .lock()
            .await
            .windows(needle.len())
            .any(|window| window == needle)
    }

    pub async fn bytes_to_client(&self) -> usize {
        self.to_client.lock().await.len()
    }

    pub fn ws_url(&self) -> String {
        format!("ws://{}", self.addr)
    }

    pub fn http_url(&self) -> String {
        format!("http://{}", self.addr)
    }
}

/// Opens a WebSocket with the given headers; the error keeps a refused upgrade's status.
pub async fn ws_connect(
    url: &str,
    bearer: Option<&str>,
    headers: &[(&'static str, String)],
) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
    let mut request = url.into_client_request().unwrap();
    if let Some(token) = bearer {
        request.headers_mut().insert(
            "authorization",
            HeaderValue::from_str(&format!("Bearer {token}")).unwrap(),
        );
    }
    for (name, value) in headers {
        request
            .headers_mut()
            .insert(*name, HeaderValue::from_str(value).unwrap());
    }
    within(
        "a websocket answer",
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map(|(ws, _)| ws)
}

/// Status and error code of a refused WebSocket upgrade.
pub fn upgrade_refusal(error: tokio_tungstenite::tungstenite::Error) -> (u16, String) {
    let tokio_tungstenite::tungstenite::Error::Http(response) = error else {
        panic!("expected a refused upgrade, got {error}");
    };
    let code = response
        .body()
        .as_deref()
        .and_then(|body| serde_json::from_slice::<relay_proto::ErrorResponse>(body).ok())
        .map_or_else(String::new, |body| body.error);
    (response.status().as_u16(), code)
}

/// What a peer speaking the Control protocol by hand received.
#[derive(Debug)]
pub enum Received {
    Message(ControlMessage),
    Closed(u16, String),
    Dropped,
}

pub async fn send_control(ws: &mut Ws, message: &ControlMessage) {
    ws.send(Message::text(serde_json::to_string(message).unwrap()))
        .await
        .unwrap();
}

pub async fn next_control(ws: &mut Ws) -> Received {
    within("a control frame", async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Text(text))) => {
                    return Received::Message(serde_json::from_str(&text).unwrap());
                }
                Some(Ok(Message::Close(frame))) => {
                    return frame.map_or(Received::Closed(1005, String::new()), |frame| {
                        Received::Closed(frame.code.into(), frame.reason.to_string())
                    });
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return Received::Dropped,
            }
        }
    })
    .await
}

pub fn expect_close(received: Received) -> (u16, String) {
    let Received::Closed(code, reason) = received else {
        panic!("expected a close frame, got {received:?}");
    };
    (code, reason)
}

/// A host driven message by message, for what the SDK never sends.
pub struct RawHost {
    pub ws: Ws,
    pub identity: HostIdentity,
    secret: [u8; 32],
    pub endpoint: String,
    pub token: String,
    pub ws_url: String,
}

/// A challenge as a raw host received it.
pub struct RawChallenge {
    pub challenge_id: String,
    pub cell_id: String,
    pub cell_origin: String,
    pub nonce: String,
    pub issued_at_unix_ms: u64,
    pub expires_at_unix_ms: u64,
    pub message: String,
}

impl RawHost {
    /// Opens the Control socket and stops before saying anything.
    pub async fn open(ws_url: &str, endpoint: &str, token: &str) -> Self {
        let ws = ws_connect(
            &format!("{ws_url}/v1/control?endpoint={endpoint}"),
            Some(token),
            &[],
        )
        .await
        .unwrap();
        let keypair = snow::Builder::new("Noise_XX_25519_ChaChaPoly_SHA256".parse().unwrap())
            .generate_keypair()
            .unwrap();
        let secret: [u8; 32] = keypair.private.as_slice().try_into().unwrap();
        let identity =
            HostIdentity::from_hex_parts(&hex::encode(&secret), &hex::encode(&keypair.public))
                .unwrap();
        Self {
            ws,
            identity,
            secret,
            endpoint: endpoint.to_owned(),
            token: token.to_owned(),
            ws_url: ws_url.to_owned(),
        }
    }

    pub async fn hello(&mut self) {
        let hello = ControlMessage::Hello {
            protocol_version: PROTOCOL_VERSION,
            endpoint_id: self.endpoint.clone(),
            host_public_key: self.identity.public_key_hex(),
            previous_generation: None,
        };
        send_control(&mut self.ws, &hello).await;
    }

    pub async fn challenge(&mut self) -> RawChallenge {
        let received = next_control(&mut self.ws).await;
        let Received::Message(ControlMessage::HostChallenge {
            challenge_id,
            cell_id,
            cell_origin,
            nonce,
            issued_at_unix_ms,
            expires_at_unix_ms,
            message,
        }) = received
        else {
            panic!("expected a host challenge, got {received:?}");
        };
        RawChallenge {
            challenge_id,
            cell_id,
            cell_origin,
            nonce,
            issued_at_unix_ms,
            expires_at_unix_ms,
            message,
        }
    }

    /// The answer only the holder of this host's key can give to `challenge`.
    pub fn answer(&self, challenge: &RawChallenge) -> String {
        let claims = CapabilityClaims::peek_unverified(&self.token).unwrap();
        let route_epoch = match claims.scope {
            TokenScope::HostAssigned { route_epoch, .. } => Some(route_epoch),
            TokenScope::HostBase { .. }
            | TokenScope::ClientConnect { .. }
            | TokenScope::DialerLease { .. }
            | TokenScope::Admin => None,
        };
        let nonce: [u8; HOST_PROOF_NONCE_BYTES] = hex::decode_array(&challenge.nonce).unwrap();
        let transcript = HostProofTranscript {
            cell_origin: &challenge.cell_origin,
            cell_id: &challenge.cell_id,
            challenge_nonce: nonce,
            challenge_id: &challenge.challenge_id,
            issued_at_unix_ms: challenge.issued_at_unix_ms,
            expires_at_unix_ms: challenge.expires_at_unix_ms,
            subject: &claims.sub,
            endpoint_id: &self.endpoint,
            host_public_key: self.identity.public_key_bytes(),
            route_epoch,
            previous_generation: None,
        }
        .encode();
        let mut state = snow::Builder::new(HOST_PROOF_NOISE_PATTERN.parse().unwrap())
            .local_private_key(&self.secret)
            .unwrap()
            .prologue(&transcript)
            .unwrap()
            .build_responder()
            .unwrap();
        let mut buffer = [0_u8; 256];
        state
            .read_message(&hex::decode(&challenge.message).unwrap(), &mut buffer)
            .unwrap();
        let written = state.write_message(&[], &mut buffer).unwrap();
        hex::encode(&buffer[..written])
    }

    /// Completes the handshake and returns `(generation, auth_expires_at_unix_ms)`.
    pub async fn seat(ws_url: &str, endpoint: &str, token: &str) -> (Self, u64, u64) {
        let mut host = Self::open(ws_url, endpoint, token).await;
        host.hello().await;
        let challenge = host.challenge().await;
        let message = host.answer(&challenge);
        send_control(
            &mut host.ws,
            &ControlMessage::HostChallengeAck {
                challenge_id: challenge.challenge_id,
                message,
            },
        )
        .await;
        let received = next_control(&mut host.ws).await;
        let Received::Message(ControlMessage::HelloAck {
            generation,
            auth_expires_at_unix_ms,
            ..
        }) = received
        else {
            panic!("expected a hello ack, got {received:?}");
        };
        (host, generation, auth_expires_at_unix_ms)
    }

    /// Waits for the next message that is not a keepalive.
    pub async fn next(&mut self) -> Received {
        next_control(&mut self.ws).await
    }

    /// Waits for the Cell to announce a splice and returns `(splice_id, ticket, generation)`.
    pub async fn open_splice(&mut self) -> (String, String, u64) {
        loop {
            match self.next().await {
                Received::Message(ControlMessage::OpenSplice {
                    splice_id,
                    conn_ticket,
                    generation,
                    ..
                }) => {
                    return (splice_id, conn_ticket.encode(), generation);
                }
                Received::Message(_) => {}
                ended @ (Received::Closed(..) | Received::Dropped) => {
                    panic!("expected an open_splice, got {ended:?}")
                }
            }
        }
    }
}

/// Opens the host side of a splice with a join ticket.
pub async fn join_splice(
    ws_url: &str,
    splice_id: &str,
    ticket: &str,
    generation: u64,
) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
    let headers = [
        (relay_proto::headers::CONN_TICKET, ticket.to_owned()),
        (
            relay_proto::headers::CONTROL_GENERATION,
            generation.to_string(),
        ),
    ];
    ws_connect(
        &format!("{ws_url}/v1/splice/host?splice_id={splice_id}"),
        None,
        &headers,
    )
    .await
}

/// Asks the Director for a lease and returns the answer.
pub async fn resolve(fixture: &Fixture, http_url: &str, endpoint: &str) -> reqwest::Response {
    http()
        .post(format!("{http_url}/v1/resolve"))
        .bearer_auth(fixture.client_token(endpoint))
        .json(&relay_proto::ResolveRequest {
            endpoint_id: endpoint.to_owned(),
        })
        .send()
        .await
        .unwrap()
}

/// Resolves until a lease is issued.
pub async fn lease(
    fixture: &Fixture,
    http_url: &str,
    endpoint: &str,
) -> relay_proto::ResolveResponse {
    eventually("a lease", || async {
        let response = resolve(fixture, http_url, endpoint).await;
        if response.status().is_success() {
            response.json().await.ok()
        } else {
            None
        }
    })
    .await
}

/// Opens the dialer side of a splice with a lease.
pub async fn dial_raw(
    lease: &relay_proto::ResolveResponse,
    splice_id: &str,
) -> Result<Ws, tokio_tungstenite::tungstenite::Error> {
    ws_connect(
        &format!("{}/v1/splice?splice_id={splice_id}", lease.cell_url),
        Some(&lease.lease_token),
        &[],
    )
    .await
}

/// Close code and reason a raw splice socket ends with.
pub async fn splice_close(ws: &mut Ws) -> (u16, String) {
    within("a splice close", async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Close(frame))) => {
                    return frame.map_or((1005, String::new()), |frame| {
                        (frame.code.into(), frame.reason.to_string())
                    });
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return (1006, String::new()),
            }
        }
    })
    .await
}
