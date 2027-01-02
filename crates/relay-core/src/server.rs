//! Server startup, role wiring and graceful shutdown.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::http::StatusCode;
use axum::middleware::from_fn_with_state;
use axum::routing::get;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

use crate::auth::{JwksSettings, JwksVerifier, TokenAuthority, TokenVerifier};
use crate::cell::{
    CellSettings, CellState, DirectorLink, cell_api_routes, cell_health, cell_metrics, cell_ready,
};
use crate::config::{Role, ServerConfig};
use crate::control_auth::AuthLimits;
use crate::cors::CorsConfig;
use crate::director::{
    DirectorSettings, DirectorState, director_api_routes, director_health, director_metrics,
    director_ready,
};
use crate::error::CoreError;
use crate::forwarder::ForwardLimits;
use crate::metrics::Metrics;
use crate::rate_limit::{RateLimitState, rate_limit_middleware};
use crate::readiness::{Readiness, ReadinessSettings};
use crate::tls::{ClientAddr, RelayListener, TlsSettings, init_crypto_provider, load_tls_acceptor};
use crate::ui::ui_routes;

/// How often idle per-address rate limit buckets are forgotten.
const RATE_LIMIT_SWEEP: Duration = Duration::from_secs(60);

/// A running server, with handles for tests and graceful shutdown.
pub struct RunningServer {
    /// Role this server was started with.
    pub role: Role,
    /// Bound listen address, with the real port when `0` was requested.
    pub addr: SocketAddr,
    /// Base HTTP URL.
    pub http_url: String,
    /// Base WebSocket URL.
    pub ws_url: String,
    cancel: CancellationToken,
    tracker: TaskTracker,
    shutdown_grace: Duration,
}

impl std::fmt::Debug for RunningServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunningServer")
            .field("role", &self.role)
            .field("addr", &self.addr)
            .finish_non_exhaustive()
    }
}

impl RunningServer {
    /// Resolves once the server has been told to stop.
    pub async fn stopped(&self) {
        self.cancel.cancelled().await;
    }

    /// Stops the server and waits, up to the configured grace, for its tasks.
    pub async fn shutdown(self) {
        self.cancel.cancel();
        self.tracker.close();
        if tokio::time::timeout(self.shutdown_grace, self.tracker.wait())
            .await
            .is_err()
        {
            tracing::warn!("shutdown grace elapsed with tasks still running");
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.tracker.close();
    }
}

fn base_urls(addr: SocketAddr, tls: bool) -> (String, String) {
    let ip = if addr.ip().is_unspecified() {
        IpAddr::V4(Ipv4Addr::LOCALHOST)
    } else {
        addr.ip()
    };
    let host = SocketAddr::new(ip, addr.port());
    if tls {
        (format!("https://{host}"), format!("wss://{host}"))
    } else {
        (format!("http://{host}"), format!("ws://{host}"))
    }
}

/// Client for Director and Cell calls. A configured TLS certificate is trusted,
/// so a deployment using its own CA can reach its own nodes.
fn internal_http_client(config: &ServerConfig) -> Result<reqwest::Client, CoreError> {
    let mut builder = reqwest::Client::builder()
        .timeout(Duration::from_millis(config.internal_request_timeout_ms));
    if let Some(path) = &config.tls_cert_path {
        let pem = std::fs::read(path).map_err(|error| {
            CoreError::Config(format!("cannot read {}: {error}", path.display()))
        })?;
        for cert in CertificateDer::pem_slice_iter(&pem) {
            let cert = cert
                .map_err(|error| CoreError::Config(format!("invalid TLS certificate: {error}")))?;
            builder = builder.add_root_certificate(reqwest::Certificate::from_der(&cert)?);
        }
    }
    Ok(builder.build()?)
}

/// Everything the three roles set up the same way.
struct Foundation {
    listener: TcpListener,
    tls: Option<TlsSettings>,
    addr: SocketAddr,
    http_url: String,
    ws_url: String,
    metrics: Arc<Metrics>,
    http: reqwest::Client,
    cancel: CancellationToken,
    tracker: TaskTracker,
}

async fn foundation(config: &ServerConfig) -> Result<Foundation, CoreError> {
    config.validate()?;
    init_crypto_provider();
    let tls = match (&config.tls_cert_path, &config.tls_key_path) {
        (Some(cert), Some(key)) => Some(TlsSettings {
            acceptor: load_tls_acceptor(cert, key)?,
            handshake_timeout: Duration::from_millis(config.tls_handshake_timeout_ms),
            max_handshakes: config.max_tls_handshakes.get() as usize,
        }),
        (None, None) | (Some(_), None) | (None, Some(_)) => None,
    };
    let listener = TcpListener::bind(config.listen_addr).await?;
    let addr = listener.local_addr()?;
    let (http_url, ws_url) = base_urls(addr, tls.is_some());
    Ok(Foundation {
        listener,
        tls,
        addr,
        http_url,
        ws_url,
        metrics: Arc::new(Metrics::new(config.role.as_str())),
        http: internal_http_client(config)?,
        cancel: CancellationToken::new(),
        tracker: TaskTracker::new(),
    })
}

fn serve(
    app: Router,
    config: &ServerConfig,
    foundation: Foundation,
) -> Result<(CancellationToken, TaskTracker), CoreError> {
    let Foundation {
        listener,
        tls,
        metrics,
        cancel,
        tracker,
        ..
    } = foundation;
    let limits = Arc::new(RateLimitState::new(config, Arc::clone(&metrics)));
    let app = app
        .layer(DefaultBodyLimit::max(
            usize::try_from(config.max_request_body_bytes).unwrap_or(usize::MAX),
        ))
        // The per-request span is enough; a second ERROR line for every 5xx answer would drown real failures.
        .layer(TraceLayer::new_for_http().on_failure(()))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_millis(config.request_timeout_ms),
        ))
        .layer(from_fn_with_state(
            Arc::clone(&limits),
            rate_limit_middleware,
        ));
    let cors = CorsConfig::new(&config.cors_origins)?;
    let app = if cors.is_enabled() {
        app.layer(cors.layer())
    } else {
        app
    };

    let listener = RelayListener::new(listener, tls, &cancel, &tracker, &metrics)?;
    let stop = cancel.clone();
    tracker.spawn(async move {
        let served = axum::serve(
            listener,
            app.into_make_service_with_connect_info::<ClientAddr>(),
        )
        .with_graceful_shutdown(async move { stop.cancelled().await })
        .await;
        if let Err(error) = served {
            tracing::error!(error = %error, "server stopped with an error");
        }
    });
    let stop = cancel.clone();
    tracker.spawn(async move {
        let mut sweep = tokio::time::interval(RATE_LIMIT_SWEEP);
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                _ = sweep.tick() => limits.forget_idle(),
            }
        }
    });
    Ok((cancel, tracker))
}

fn director_settings(config: &ServerConfig, internal_secret: String) -> DirectorSettings {
    DirectorSettings {
        role: config.role,
        internal_secret,
        admin_secret: config.admin_secret.clone(),
        cell_timeout_ms: config.cell_timeout_ms,
        lease_ttl_secs: config.lease_ttl_secs,
        host_ticket_ttl_secs: config.host_ticket_ttl_secs,
        pair_invite_ttl_secs: config.pair_invite_ttl_secs,
        pair_token_ttl_secs: config.pair_token_ttl_secs,
        pair_rotation_interval_ms: config.pair_rotation_interval_ms,
        pair_grace_window_ms: config.pair_grace_window_ms,
        pair_resume_ttl_ms: config.pair_resume_ttl_ms,
        push_concurrency: config.revoke_concurrency,
        push_timeout: Duration::from_millis(config.revoke_cell_timeout_ms),
        push_budget: Duration::from_millis(config.revoke_budget_ms),
        maintenance_interval: Duration::from_millis(config.maintenance_interval_ms),
        dead_cell_retention_ms: config.dead_cell_retention_ms,
        revocation_retention_ms: config.revocation_retention_ms,
        heartbeat_body_bytes: usize::try_from(config.heartbeat_body_bytes).unwrap_or(usize::MAX),
        drain_default_grace_ms: config.drain_default_grace_ms,
    }
}

fn cell_settings(
    config: &ServerConfig,
    advertise_url: String,
    internal_url: String,
    internal_secret: String,
) -> CellSettings {
    CellSettings {
        role: config.role,
        cell_id: config.cell_id.clone(),
        advertise_url,
        internal_url,
        internal_secret,
        capacity: config.cell_capacity,
        max_hosts: config.cell_max_hosts,
        max_splices_per_endpoint: config.max_splices_per_endpoint,
        host_timeout: Duration::from_millis(config.host_timeout_ms),
        hello_timeout: Duration::from_millis(config.control_hello_timeout_ms),
        control_idle_timeout: Duration::from_millis(config.control_idle_timeout_ms),
        heartbeat_interval: Duration::from_millis(config.heartbeat_interval_ms),
        auth_limits: AuthLimits {
            expired_grace_ms: config.expired_auth_grace_ms,
            keys_unavailable_grace_ms: config.keys_unavailable_grace_ms,
        },
        forward: ForwardLimits {
            queue_frames: config.splice_queue_frames.get() as usize,
            queue_bytes: config.splice_queue_bytes,
            max_frame_bytes: relay_proto::MAX_SPLICE_FRAME_BYTES,
            wedged_timeout: Duration::from_millis(config.splice_wedged_timeout_ms),
            min_drain_bytes_per_sec: config.splice_min_drain_bytes_per_sec,
        },
    }
}

async fn open_director(
    config: &ServerConfig,
    internal_secret: String,
    foundation: &Foundation,
) -> Result<(Arc<DirectorState>, Arc<TokenAuthority>), CoreError> {
    let target = config.database_target()?;
    if !target.is_shared() {
        tokio::fs::create_dir_all(&config.data_dir).await?;
    }
    let store = relay_store::open_store(&target, &config.pool_settings()).await?;
    let authority = Arc::new(TokenAuthority::load(
        config.signing_key_path.as_deref(),
        Path::new(&config.data_dir),
        &config.verify_key_paths,
    )?);
    let readiness = Readiness::new(ReadinessSettings {
        timeout: Duration::from_millis(config.readiness_timeout_ms),
        cache: Duration::from_millis(config.readiness_cache_ms),
        grace: Duration::from_millis(config.readiness_grace_ms),
    });
    let director = DirectorState::new(
        director_settings(config, internal_secret),
        store,
        Arc::clone(&authority),
        Arc::clone(&foundation.metrics),
        foundation.http.clone(),
        readiness,
        foundation.tracker.clone(),
    );
    Ok((director, authority))
}

fn with_ui<S: Clone + Send + Sync + 'static>(
    app: Router<S>,
    config: &ServerConfig,
) -> Result<Router<S>, CoreError> {
    match &config.ui_dir {
        Some(dir) => Ok(app.merge(ui_routes(dir)?)),
        None => Ok(app),
    }
}

/// Starts a Director and a Cell in one process.
///
/// # Errors
/// Returns [`CoreError`] when the configuration, key material, store or listener cannot be used.
pub async fn start_combined(config: ServerConfig) -> Result<RunningServer, CoreError> {
    let foundation = foundation(&config).await?;
    // Nothing outside this process needs the secret of a single node.
    let internal_secret = config
        .internal_secret
        .clone()
        .unwrap_or_else(|| relay_proto::ids::random_id("internal"));
    let (director, authority) =
        open_director(&config, internal_secret.clone(), &foundation).await?;
    let advertise_url = config
        .advertise_url
        .clone()
        .unwrap_or_else(|| foundation.ws_url.clone());
    let internal_url = config
        .internal_url
        .clone()
        .unwrap_or_else(|| foundation.http_url.clone());
    let cell = CellState::new(
        cell_settings(&config, advertise_url, internal_url, internal_secret),
        TokenVerifier::Local(Arc::clone(&authority)),
        DirectorLink::Local(Arc::clone(&director)),
        Arc::clone(&foundation.metrics),
        config.process_queued_bytes,
        foundation.cancel.clone(),
        foundation.tracker.clone(),
    );
    director.attach_local_cell(&cell);
    // Registered before the first request, so the node is usable as soon as this returns.
    if let Err(down) = cell.heartbeat_once().await {
        return Err(CoreError::Config(format!(
            "the local cell could not register: {}",
            down.0
        )));
    }

    let director_routes = director_api_routes(director.settings.heartbeat_body_bytes)
        .route("/healthz", get(director_health))
        .route("/readyz", get(director_ready));
    // Both halves write to one registry; the Cell's handler also refreshes its gauges.
    let app = with_ui(director_routes, &config)?
        .with_state(Arc::clone(&director))
        .merge(
            cell_api_routes()
                .route("/metrics", get(cell_metrics))
                .with_state(Arc::clone(&cell)),
        );

    let (addr, http_url, ws_url) = (
        foundation.addr,
        foundation.http_url.clone(),
        foundation.ws_url.clone(),
    );
    let (cancel, tracker) = serve(app, &config, foundation)?;
    tracker.spawn(Arc::clone(&director).run_maintenance(cancel.clone()));
    tracker.spawn(Arc::clone(&cell).run_heartbeats());
    Ok(RunningServer {
        role: Role::Combined,
        addr,
        http_url,
        ws_url,
        cancel,
        tracker,
        shutdown_grace: Duration::from_millis(config.shutdown_grace_ms),
    })
}

/// Starts a standalone Director.
///
/// # Errors
/// Returns [`CoreError`] when the configuration, key material, store or listener cannot be used.
pub async fn start_director(config: ServerConfig) -> Result<RunningServer, CoreError> {
    let foundation = foundation(&config).await?;
    let internal_secret = config
        .internal_secret
        .clone()
        .ok_or_else(|| CoreError::Config("director role: internal_secret is required".into()))?;
    let (director, _authority) = open_director(&config, internal_secret, &foundation).await?;
    let routes = director_api_routes(director.settings.heartbeat_body_bytes)
        .route("/healthz", get(director_health))
        .route("/readyz", get(director_ready))
        .route("/metrics", get(director_metrics));
    let app = with_ui(routes, &config)?.with_state(Arc::clone(&director));

    let (addr, http_url, ws_url) = (
        foundation.addr,
        foundation.http_url.clone(),
        foundation.ws_url.clone(),
    );
    let (cancel, tracker) = serve(app, &config, foundation)?;
    tracker.spawn(Arc::clone(&director).run_maintenance(cancel.clone()));
    Ok(RunningServer {
        role: Role::Director,
        addr,
        http_url,
        ws_url,
        cancel,
        tracker,
        shutdown_grace: Duration::from_millis(config.shutdown_grace_ms),
    })
}

/// Starts a standalone Cell that reports to a Director.
///
/// # Errors
/// Returns [`CoreError`] when the configuration or listener cannot be used.
pub async fn start_cell(config: ServerConfig) -> Result<RunningServer, CoreError> {
    let foundation = foundation(&config).await?;
    let missing = |setting: &str| CoreError::Config(format!("cell role: {setting} is required"));
    let director_url = config
        .director_url
        .clone()
        .ok_or_else(|| missing("director_url"))?;
    let internal_secret = config
        .internal_secret
        .clone()
        .ok_or_else(|| missing("internal_secret"))?;
    let verifier = Arc::new(JwksVerifier::new(
        &director_url,
        foundation.http.clone(),
        JwksSettings {
            max_stale: Duration::from_millis(config.jwks_max_stale_ms),
            retry_cooldown: Duration::from_millis(config.jwks_retry_cooldown_ms),
            refresh_interval: Duration::from_millis(config.jwks_refresh_interval_ms),
            initial_backoff_min: Duration::from_millis(config.jwks_initial_backoff_min_ms),
            initial_backoff_max: Duration::from_millis(config.jwks_initial_backoff_max_ms),
            request_timeout: Duration::from_millis(config.jwks_request_timeout_ms),
            min_refetch_interval: Duration::from_millis(config.jwks_min_refetch_interval_ms),
        },
    ));
    let advertise_url = config
        .advertise_url
        .clone()
        .unwrap_or_else(|| foundation.ws_url.clone());
    let internal_url = config
        .internal_url
        .clone()
        .unwrap_or_else(|| foundation.http_url.clone());
    let cell = CellState::new(
        cell_settings(
            &config,
            advertise_url,
            internal_url,
            internal_secret.clone(),
        ),
        TokenVerifier::Jwks(Arc::clone(&verifier)),
        DirectorLink::Remote {
            http: foundation.http.clone(),
            base_url: director_url,
            secret: internal_secret,
        },
        Arc::clone(&foundation.metrics),
        config.process_queued_bytes,
        foundation.cancel.clone(),
        foundation.tracker.clone(),
    );
    let app = cell_api_routes()
        .route("/healthz", get(cell_health))
        .route("/readyz", get(cell_ready))
        .route("/metrics", get(cell_metrics))
        .with_state(Arc::clone(&cell));

    let (addr, http_url, ws_url) = (
        foundation.addr,
        foundation.http_url.clone(),
        foundation.ws_url.clone(),
    );
    let (cancel, tracker) = serve(app, &config, foundation)?;
    tracker.spawn(verifier.run_refresher(cancel.clone()));
    tracker.spawn(Arc::clone(&cell).run_heartbeats());
    Ok(RunningServer {
        role: Role::Cell,
        addr,
        http_url,
        ws_url,
        cancel,
        tracker,
        shutdown_grace: Duration::from_millis(config.shutdown_grace_ms),
    })
}

/// Starts the server for the configured role.
///
/// # Errors
/// Returns [`CoreError`] when the configuration, key material, store or listener cannot be used.
pub async fn start_server(config: ServerConfig) -> Result<RunningServer, CoreError> {
    match config.role {
        Role::Combined => start_combined(config).await,
        Role::Director => start_director(config).await,
        Role::Cell => start_cell(config).await,
    }
}
