//! Server startup, role wiring and graceful shutdown.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::StatusCode;
use axum::middleware::{Next, from_fn, from_fn_with_state};
use axum::response::IntoResponse;
use axum::routing::get;
use axum::{Json, Router};
use relay_proto::{HealthResponse, ids::random_id, now_unix_ms, validate_cell_id};
use relay_store::{CellHeartbeat, PostgresStore, RelayStore, SqliteStore};
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::auth::{JwksVerifier, TokenAuthority, TokenVerifier};
use crate::cell::{
    CellConfig, CellState, build_cell_state, cell_api_routes, cell_health,
    cell_http_heartbeat_loop, cell_metrics, cell_ready, combined_heartbeat_loop,
};
use crate::config::{Role, ServerConfig};
use crate::director::{
    DirectorConfig, DirectorState, ReadyState, director_api_routes, director_health,
    director_metrics, director_ready, director_reaper_loop, metrics_response,
};
use crate::error::CoreError;
use crate::metrics::{Metrics, TrafficObserver, TrafficSnapshot};
use crate::rate_limit::{RateLimitState, rate_limit_middleware};
use crate::tls::{ClientAddr, RelayListener, init_crypto_provider, load_tls_acceptor};
use crate::ui::ui_routes;

const SERVER_SHUTDOWN_GRACE: Duration = Duration::from_secs(5);

/// A running server process context with handles for tests and graceful shutdown.
pub struct RunningServer {
    /// Role this server was started with.
    pub role: Role,
    /// Bound listen address (with the real port when `0` was requested).
    pub addr: SocketAddr,
    /// Base HTTP URL (`http://host:port` or `https://host:port`).
    pub http_url: String,
    /// Base WebSocket URL (`ws://host:port` or `wss://host:port`).
    pub ws_url: String,
    authority: Option<Arc<TokenAuthority>>,
    director: Option<Arc<DirectorState>>,
    cell: Option<Arc<CellState>>,
    shutdown: Option<CancellationToken>,
    tracker: TaskTracker,
}

impl RunningServer {
    /// Returns the ES256 token authority (combined and director roles).
    #[must_use]
    pub fn authority(&self) -> Option<Arc<TokenAuthority>> {
        self.authority.clone()
    }

    /// Returns the Director state handle (combined and director roles).
    #[must_use]
    pub fn director_state(&self) -> Option<Arc<DirectorState>> {
        self.director.clone()
    }

    /// Returns the Cell state handle (combined and cell roles).
    #[must_use]
    pub fn cell_state(&self) -> Option<Arc<CellState>> {
        self.cell.clone()
    }

    /// Returns a snapshot of ciphertext frames observed on the Cell, if any.
    #[must_use]
    pub fn traffic_snapshot(&self) -> Option<TrafficSnapshot> {
        self.cell.as_ref().map(|cell| cell.traffic_snapshot())
    }

    /// Signals shutdown and waits (with a bounded grace period) for background tasks.
    pub async fn shutdown(mut self) {
        if let Some(token) = self.shutdown.take() {
            token.cancel();
        }
        self.tracker.close();
        if tokio::time::timeout(SERVER_SHUTDOWN_GRACE, self.tracker.wait())
            .await
            .is_err()
        {
            tracing::warn!("server shutdown timed out waiting for background tasks");
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(token) = self.shutdown.take() {
            token.cancel();
        }
        self.tracker.close();
    }
}

fn base_host(addr: SocketAddr) -> String {
    let ip = if addr.ip().is_unspecified() {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        addr.ip()
    };
    match ip {
        IpAddr::V4(v4) => format!("{v4}:{}", addr.port()),
        IpAddr::V6(v6) => format!("[{v6}]:{}", addr.port()),
    }
}

fn build_http_client(trust_cert_path: Option<&Path>) -> Result<reqwest::Client, CoreError> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .pool_max_idle_per_host(32)
        .pool_idle_timeout(Duration::from_secs(15));
    if let Some(path) = trust_cert_path {
        let pem = std::fs::read(path).map_err(|err| {
            CoreError::Config(format!(
                "failed to read TLS certificate {} for internal HTTP trust: {err}",
                path.display()
            ))
        })?;
        let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&pem)
            .collect::<Result<_, _>>()
            .map_err(|err| CoreError::Config(format!("invalid TLS certificate PEM: {err}")))?;
        for cert in certs {
            builder = builder.add_root_certificate(reqwest::Certificate::from_der(cert.as_ref())?);
        }
    }
    Ok(builder.build()?)
}

fn tls_acceptor(config: &ServerConfig) -> Result<Option<TlsAcceptor>, CoreError> {
    match (&config.tls_cert_path, &config.tls_key_path) {
        (Some(cert), Some(key)) => Ok(Some(load_tls_acceptor(cert, key)?)),
        (None, None) => Ok(None),
        _ => Err(CoreError::Config(
            "tls_cert_path and tls_key_path must be configured together".into(),
        )),
    }
}

fn scheme_urls(addr: SocketAddr, tls_enabled: bool) -> (String, String) {
    let host = base_host(addr);
    if tls_enabled {
        (format!("https://{host}"), format!("wss://{host}"))
    } else {
        (format!("http://{host}"), format!("ws://{host}"))
    }
}

#[derive(Clone)]
struct ResponsePath(String);

async fn stamp_response_path(request: Request, next: Next) -> axum::response::Response {
    let path = request.uri().path().to_owned();
    let mut response = next.run(request).await;
    response.extensions_mut().insert(ResponsePath(path));
    response
}

fn trace_response(response: &axum::response::Response, latency: Duration, _span: &tracing::Span) {
    let status = response.status();
    if !status.is_server_error() {
        return;
    }
    let path = response
        .extensions()
        .get::<ResponsePath>()
        .map_or("", |entry| entry.0.as_str());
    let latency_ms = latency.as_millis();
    if status == StatusCode::SERVICE_UNAVAILABLE && matches!(path, "/readyz" | "/healthz") {
        tracing::debug!(
            status = %status,
            path,
            latency_ms,
            "readiness probe failed"
        );
    } else {
        tracing::error!(
            status = %status,
            path,
            latency_ms,
            "request failed with server error"
        );
    }
}

fn with_http_layers(
    router: Router,
    config: &ServerConfig,
    metrics: Arc<Metrics>,
) -> Result<Router, CoreError> {
    let rate_state = Arc::new(RateLimitState::try_new(config, metrics)?);
    let timeout = Duration::from_millis(config.request_timeout_ms.max(1));
    Ok(router
        .layer(DefaultBodyLimit::disable())
        .layer(from_fn(stamp_response_path))
        .layer(TraceLayer::new_for_http().on_response(trace_response))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            timeout,
        ))
        .layer(RequestBodyLimitLayer::new(config.max_request_body_bytes))
        .layer(from_fn_with_state(rate_state, rate_limit_middleware)))
}

fn spawn_serve(
    listener: TcpListener,
    tls: Option<TlsAcceptor>,
    app: Router,
    cancel: CancellationToken,
    tracker: &TaskTracker,
) {
    let listener = RelayListener::new(listener, tls);
    tracker.spawn(async move {
        let shutdown = async move {
            cancel.cancelled().await;
        };
        if let Err(err) = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<ClientAddr>(),
        )
        .with_graceful_shutdown(shutdown)
        .await
        {
            tracing::error!(error = %err, "server exited with error");
        }
    });
}

fn effective_database_url(config: &ServerConfig) -> Option<String> {
    let env_url = std::env::var("FAST_RELAY_DATABASE_URL").ok();
    config
        .database_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            env_url
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        })
        .map(str::to_owned)
}

fn is_postgres_url(url: &str) -> bool {
    url.starts_with("postgres://") || url.starts_with("postgresql://")
}

async fn open_store(config: &ServerConfig) -> Result<Arc<dyn RelayStore>, CoreError> {
    if !(4..=256).contains(&config.database_max_connections) {
        return Err(CoreError::Config(format!(
            "database_max_connections must be between 4 and 256, got {}",
            config.database_max_connections
        )));
    }
    match effective_database_url(config) {
        Some(url) if is_postgres_url(&url) => {
            let store = PostgresStore::open_configured(
                &url,
                config.database_max_connections,
                Duration::from_millis(config.database_acquire_timeout_ms),
            )
            .await?;
            Ok(Arc::new(store))
        }
        Some(url) => {
            tokio::fs::create_dir_all(&config.data_dir).await?;
            let path = url.strip_prefix("sqlite://").unwrap_or(&url);
            if path.is_empty() {
                return Err(CoreError::Config(
                    "sqlite database url must include a file path".into(),
                ));
            }
            let store = SqliteStore::open(path).await?;
            Ok(Arc::new(store))
        }
        None => {
            tokio::fs::create_dir_all(&config.data_dir).await?;
            let store = SqliteStore::open(config.data_dir.join("director.db")).await?;
            Ok(Arc::new(store))
        }
    }
}

fn load_authority(config: &ServerConfig) -> Result<Arc<TokenAuthority>, CoreError> {
    let env_signing_pem = std::env::var("FAST_RELAY_SIGNING_KEY_PEM").ok();
    let env_signing_path = std::env::var("FAST_RELAY_SIGNING_KEY_PATH").ok();
    let env_verify = std::env::var("FAST_RELAY_VERIFY_KEYS_PEM").ok();
    let signing_pem = config
        .signing_key_pem
        .as_deref()
        .filter(|value| !value.trim().is_empty())
        .or_else(|| {
            env_signing_pem
                .as_deref()
                .filter(|value| !value.trim().is_empty())
        });
    let env_path = env_signing_path
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(PathBuf::from);
    let signing_path = config.signing_key_path.clone().or(env_path);
    let uses_postgres = effective_database_url(config).is_some_and(|url| is_postgres_url(&url));
    if uses_postgres && signing_pem.is_none() && signing_path.is_none() {
        return Err(CoreError::Config(
            "postgresql store requires an explicit signing key via signing_key_path or signing_key_pem (FAST_RELAY_SIGNING_KEY_PATH / FAST_RELAY_SIGNING_KEY_PEM)".into(),
        ));
    }
    let verify_pem = config.verify_keys_pem.as_deref().or(env_verify.as_deref());
    let authority = TokenAuthority::load_configured(
        &config.data_dir,
        signing_path.as_deref(),
        signing_pem,
        &config.verify_key_paths,
        verify_pem,
    )?;
    Ok(Arc::new(authority))
}

async fn combined_ready(
    State((director, cell)): State<(Arc<DirectorState>, Arc<CellState>)>,
) -> axum::response::Response {
    match director.check_ready().await {
        Ok(()) => cell_ready(State(cell)).await,
        Err(_) => crate::error::ApiError::service_unavailable(
            "dependency_unavailable",
            "state store is unavailable",
        )
        .into_response(),
    }
}

/// Starts a single-process combined Director + Cell server.
///
/// # Errors
/// Returns [`CoreError`] when configuration, key material, storage or binding fails.
pub async fn start_combined(config: ServerConfig) -> Result<RunningServer, CoreError> {
    init_crypto_provider();
    let tls = tls_acceptor(&config)?;
    let authority = load_authority(&config)?;
    let store = open_store(&config).await?;
    let listener = TcpListener::bind(config.listen_addr).await?;
    let addr = listener.local_addr()?;
    let (http_url, ws_url) = scheme_urls(addr, tls.is_some());

    let internal_secret = if config.internal_secret.trim().is_empty() {
        random_id("internal")
    } else {
        config.internal_secret.clone()
    };
    let cell_id = if config.cell_id.trim().is_empty() {
        "cell-local".to_owned()
    } else {
        config.cell_id.clone()
    };
    validate_cell_id(&cell_id)?;
    let advertise_url = config
        .advertise_url
        .clone()
        .unwrap_or_else(|| ws_url.clone());
    let internal_url = config
        .internal_url
        .clone()
        .unwrap_or_else(|| http_url.clone());

    let metrics = Arc::new(Metrics::default());
    let observer = Arc::new(TrafficObserver::default());
    let http = build_http_client(config.tls_cert_path.as_deref())?;
    let cancel = CancellationToken::new();
    let tracker = TaskTracker::new();

    let director = Arc::new(DirectorState {
        config: DirectorConfig {
            role_label: Role::Combined.as_str().to_owned(),
            internal_secret: internal_secret.clone(),
            admin_secret: config.admin_secret.clone(),
            cell_timeout_ms: config.cell_timeout_ms,
            lease_ttl_secs: config.lease_ttl_secs,
            drain_default_deadline_ms: config.drain_default_deadline_ms,
        },
        store: store.clone(),
        authority: authority.clone(),
        metrics: metrics.clone(),
        http: http.clone(),
        ready_cache: tokio::sync::Mutex::new(ReadyState::default()),
    });
    let cell = build_cell_state(
        CellConfig {
            role_label: Role::Combined.as_str().to_owned(),
            cell_id: cell_id.clone(),
            advertise_url: advertise_url.clone(),
            internal_url: internal_url.clone(),
            internal_secret: internal_secret.clone(),
            capacity: config.cell_capacity,
            max_splices_per_endpoint: config.max_splices_per_endpoint,
            host_timeout_ms: config.host_timeout_ms,
            heartbeat_interval_ms: config.heartbeat_interval_ms,
            director_url: http_url.clone(),
            control_idle_timeout_ms: config.control_idle_timeout_ms,
            drain_default_deadline_ms: config.drain_default_deadline_ms,
        },
        TokenVerifier::Local(authority.clone()),
        Some(store.clone()),
        metrics.clone(),
        observer,
        http,
        cancel.clone(),
        tracker.clone(),
    );

    // Register the local cell immediately so /v1/resolve works as soon as we return.
    store
        .upsert_cell_heartbeat(&CellHeartbeat {
            cell_id,
            advertise_url,
            internal_url,
            capacity: config.cell_capacity,
            active_splices: 0,
            endpoints: Vec::new(),
            draining: false,
            cell_incarnation: cell.cell_incarnation.clone(),
            ready: true,
            active_lease_ids: Vec::new(),
            now_unix_ms: now_unix_ms(),
        })
        .await?;

    let metrics_for_handler = metrics.clone();
    let app = Router::new()
        .merge(ui_routes())
        .merge(director_api_routes().with_state(director.clone()))
        .merge(cell_api_routes().with_state(cell.clone()))
        .route(
            "/healthz",
            get(move || async move {
                Json(HealthResponse {
                    status: "ok".to_owned(),
                    role: Role::Combined.as_str().to_owned(),
                    version: env!("CARGO_PKG_VERSION").to_owned(),
                })
            }),
        )
        .route(
            "/readyz",
            get(combined_ready).with_state((director.clone(), cell.clone())),
        )
        .route(
            "/metrics",
            get(move || {
                let metrics = metrics_for_handler.clone();
                async move { metrics_response(&metrics) }
            }),
        );
    let app = with_http_layers(app, &config, metrics)?;

    spawn_serve(listener, tls, app, cancel.clone(), &tracker);
    tracker.spawn(director_reaper_loop(director.clone(), cancel.clone()));
    tracker.spawn(combined_heartbeat_loop(cell.clone(), store, cancel.clone()));

    Ok(RunningServer {
        role: Role::Combined,
        addr,
        http_url,
        ws_url,
        authority: Some(authority),
        director: Some(director),
        cell: Some(cell),
        shutdown: Some(cancel),
        tracker,
    })
}

/// Starts a standalone Director control plane.
///
/// # Errors
/// Returns [`CoreError`] when configuration, key material, storage or binding fails.
pub async fn start_director(config: ServerConfig) -> Result<RunningServer, CoreError> {
    init_crypto_provider();
    if config.internal_secret.trim().is_empty() {
        return Err(CoreError::Config(
            "director role requires a non-empty internal_secret".into(),
        ));
    }
    let tls = tls_acceptor(&config)?;
    let authority = load_authority(&config)?;
    let store = open_store(&config).await?;
    let listener = TcpListener::bind(config.listen_addr).await?;
    let addr = listener.local_addr()?;
    let (http_url, ws_url) = scheme_urls(addr, tls.is_some());
    let metrics = Arc::new(Metrics::default());
    let http = build_http_client(config.tls_cert_path.as_deref())?;
    let cancel = CancellationToken::new();
    let tracker = TaskTracker::new();

    let director = Arc::new(DirectorState {
        config: DirectorConfig {
            role_label: Role::Director.as_str().to_owned(),
            internal_secret: config.internal_secret.clone(),
            admin_secret: config.admin_secret.clone(),
            cell_timeout_ms: config.cell_timeout_ms,
            lease_ttl_secs: config.lease_ttl_secs,
            drain_default_deadline_ms: config.drain_default_deadline_ms,
        },
        store,
        authority: authority.clone(),
        metrics: metrics.clone(),
        http,
        ready_cache: tokio::sync::Mutex::new(ReadyState::default()),
    });

    let app = Router::new()
        .merge(ui_routes())
        .merge(director_api_routes())
        .route("/healthz", get(director_health))
        .route("/readyz", get(director_ready))
        .route("/metrics", get(director_metrics))
        .with_state(director.clone());
    let app = with_http_layers(app, &config, metrics)?;

    spawn_serve(listener, tls, app, cancel.clone(), &tracker);
    tracker.spawn(director_reaper_loop(director.clone(), cancel.clone()));

    Ok(RunningServer {
        role: Role::Director,
        addr,
        http_url,
        ws_url,
        authority: Some(authority),
        director: Some(director),
        cell: None,
        shutdown: Some(cancel),
        tracker,
    })
}

/// Starts a standalone Cell data plane that heartbeats to a Director.
///
/// # Errors
/// Returns [`CoreError`] when configuration, storage or binding fails.
pub async fn start_cell(config: ServerConfig) -> Result<RunningServer, CoreError> {
    init_crypto_provider();
    let director_url = config
        .director_url
        .clone()
        .ok_or_else(|| CoreError::Config("cell role requires director_url".into()))?;
    if config.internal_secret.trim().is_empty() {
        return Err(CoreError::Config(
            "cell role requires a non-empty internal_secret".into(),
        ));
    }
    let cell_id = if config.cell_id.trim().is_empty() {
        return Err(CoreError::Config("cell role requires cell_id".into()));
    } else {
        config.cell_id.clone()
    };
    validate_cell_id(&cell_id)?;
    let tls = tls_acceptor(&config)?;
    let listener = TcpListener::bind(config.listen_addr).await?;
    let addr = listener.local_addr()?;
    let (http_url, ws_url) = scheme_urls(addr, tls.is_some());
    let advertise_url = config
        .advertise_url
        .clone()
        .unwrap_or_else(|| ws_url.clone());
    let internal_url = config
        .internal_url
        .clone()
        .unwrap_or_else(|| http_url.clone());
    let metrics = Arc::new(Metrics::default());
    let observer = Arc::new(TrafficObserver::default());
    let http = build_http_client(config.tls_cert_path.as_deref())?;
    let cancel = CancellationToken::new();
    let tracker = TaskTracker::new();
    let jwks = Arc::new(
        JwksVerifier::new(&director_url, http.clone())
            .with_max_stale(Duration::from_millis(config.jwks_max_stale_ms))
            .with_fetch_retry_after(Duration::from_millis(config.jwks_fetch_retry_after_ms))
            .with_refresh_interval(Duration::from_millis(config.jwks_refresh_interval_ms))
            .with_metrics(metrics.clone()),
    );
    jwks.warm_up().await;
    let verifier = TokenVerifier::Jwks(jwks);

    let cell = build_cell_state(
        CellConfig {
            role_label: Role::Cell.as_str().to_owned(),
            cell_id,
            advertise_url,
            internal_url,
            internal_secret: config.internal_secret.clone(),
            capacity: config.cell_capacity,
            max_splices_per_endpoint: config.max_splices_per_endpoint,
            host_timeout_ms: config.host_timeout_ms,
            heartbeat_interval_ms: config.heartbeat_interval_ms,
            director_url,
            control_idle_timeout_ms: config.control_idle_timeout_ms,
            drain_default_deadline_ms: config.drain_default_deadline_ms,
        },
        verifier,
        None,
        metrics.clone(),
        observer,
        http,
        cancel.clone(),
        tracker.clone(),
    );

    let app = Router::new()
        .merge(cell_api_routes())
        .route("/healthz", get(cell_health))
        .route("/readyz", get(cell_ready))
        .route("/metrics", get(cell_metrics))
        .with_state(cell.clone());
    let app = with_http_layers(app, &config, metrics)?;

    spawn_serve(listener, tls, app, cancel.clone(), &tracker);
    tracker.spawn(cell_http_heartbeat_loop(cell.clone(), cancel.clone()));

    Ok(RunningServer {
        role: Role::Cell,
        addr,
        http_url,
        ws_url,
        authority: None,
        director: None,
        cell: Some(cell),
        shutdown: Some(cancel),
        tracker,
    })
}

/// Starts the server for the configured role.
///
/// # Errors
/// Returns [`CoreError`] when configuration, storage or binding fails.
pub async fn start_server(config: ServerConfig) -> Result<RunningServer, CoreError> {
    match config.role {
        Role::Combined => start_combined(config).await,
        Role::Director => start_director(config).await,
        Role::Cell => start_cell(config).await,
    }
}

#[cfg(test)]
#[path = "test/server.rs"]
mod tests;
