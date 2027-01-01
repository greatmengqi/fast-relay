//! Server startup, role wiring and graceful shutdown.

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use axum::routing::get;
use axum::{Json, Router};
use relay_proto::{HealthResponse, ids::random_id, now_unix_ms, validate_cell_id};
use relay_store::{CellHeartbeat, RelayStore, SqliteStore};
use tokio::net::TcpListener;
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::auth::{JwksVerifier, TokenAuthority, TokenVerifier};
use crate::cell::{
    CellConfig, CellState, build_cell_state, cell_api_routes, cell_health,
    cell_http_heartbeat_loop, cell_metrics, combined_heartbeat_loop,
};
use crate::config::{Role, ServerConfig};
use crate::director::{
    DirectorConfig, DirectorState, director_api_routes, director_health, director_metrics,
    director_reaper_loop, metrics_response,
};
use crate::error::CoreError;
use crate::metrics::{Metrics, TrafficObserver, TrafficSnapshot};
use crate::tls::init_crypto_provider;

/// A running server process context with handles for tests and graceful shutdown.
pub struct RunningServer {
    /// Role this server was started with.
    pub role: Role,
    /// Bound listen address (with the real port when `0` was requested).
    pub addr: SocketAddr,
    /// Base HTTP URL (`http://host:port`).
    pub http_url: String,
    /// Base WebSocket URL (`ws://host:port`).
    pub ws_url: String,
    authority: Option<Arc<TokenAuthority>>,
    director: Option<Arc<DirectorState>>,
    cell: Option<Arc<CellState>>,
    shutdown_tx: Option<watch::Sender<bool>>,
    tasks: Vec<JoinHandle<()>>,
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
        if let Some(tx) = self.shutdown_tx.take()
            && tx.send(true).is_err()
        {
            tracing::debug!("server shutdown receivers already dropped");
        }
        let tasks = std::mem::take(&mut self.tasks);
        for mut handle in tasks {
            if tokio::time::timeout(Duration::from_secs(2), &mut handle)
                .await
                .is_err()
            {
                handle.abort();
                if let Err(err) = handle.await {
                    tracing::debug!(error = %err, "server task failed after abort");
                }
            }
        }
    }
}

impl Drop for RunningServer {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take()
            && tx.send(true).is_err()
        {
            tracing::debug!("server shutdown receivers already dropped");
        }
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

fn build_http_client() -> Result<reqwest::Client, CoreError> {
    Ok(reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()?)
}

fn spawn_serve(
    listener: TcpListener,
    app: Router,
    shutdown_rx: watch::Receiver<bool>,
) -> JoinHandle<()> {
    let mut rx = shutdown_rx;
    tokio::spawn(async move {
        let shutdown_future = async move {
            loop {
                if *rx.borrow() {
                    break;
                }
                if rx.changed().await.is_err() {
                    break;
                }
            }
        };
        if let Err(err) = axum::serve(listener, app)
            .with_graceful_shutdown(shutdown_future)
            .await
        {
            tracing::error!(error = %err, "server exited with error");
        }
    })
}

async fn open_store(data_dir: &std::path::Path) -> Result<Arc<dyn RelayStore>, CoreError> {
    tokio::fs::create_dir_all(data_dir).await?;
    let store = SqliteStore::open(data_dir.join("fast-relay.sqlite")).await?;
    Ok(Arc::new(store))
}

/// Starts a single-process combined Director + Cell server.
///
/// # Errors
/// Returns [`CoreError`] when configuration, key material, storage or binding fails.
pub async fn start_combined(config: ServerConfig) -> Result<RunningServer, CoreError> {
    init_crypto_provider();
    let store = open_store(&config.data_dir).await?;
    let authority = Arc::new(TokenAuthority::load_or_generate(&config.data_dir)?);
    let listener = TcpListener::bind(config.listen_addr).await?;
    let addr = listener.local_addr()?;
    let host = base_host(addr);
    let http_url = format!("http://{host}");
    let ws_url = format!("ws://{host}");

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
    let http = build_http_client()?;

    let director = Arc::new(DirectorState {
        config: DirectorConfig {
            role_label: Role::Combined.as_str().to_owned(),
            internal_secret: internal_secret.clone(),
            admin_secret: config.admin_secret.clone(),
            cell_timeout_ms: config.cell_timeout_ms,
            lease_ttl_secs: config.lease_ttl_secs,
        },
        store: store.clone(),
        authority: authority.clone(),
        metrics: metrics.clone(),
        http: http.clone(),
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
        },
        TokenVerifier::Local(authority.clone()),
        Some(store.clone()),
        metrics.clone(),
        observer,
        http,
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
            now_unix_ms: now_unix_ms(),
        })
        .await?;

    let metrics_for_handler = metrics.clone();
    let app = Router::new()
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
            "/metrics",
            get(move || {
                let metrics = metrics_for_handler.clone();
                async move { metrics_response(&metrics) }
            }),
        );

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let serve = spawn_serve(listener, app, shutdown_rx.clone());
    let reaper = tokio::spawn(director_reaper_loop(director.clone(), shutdown_rx.clone()));
    let heartbeat = tokio::spawn(combined_heartbeat_loop(cell.clone(), store, shutdown_rx));

    Ok(RunningServer {
        role: Role::Combined,
        addr,
        http_url,
        ws_url,
        authority: Some(authority),
        director: Some(director),
        cell: Some(cell),
        shutdown_tx: Some(shutdown_tx),
        tasks: vec![serve, reaper, heartbeat],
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
    let store = open_store(&config.data_dir).await?;
    let authority = Arc::new(TokenAuthority::load_or_generate(&config.data_dir)?);
    let listener = TcpListener::bind(config.listen_addr).await?;
    let addr = listener.local_addr()?;
    let host = base_host(addr);
    let http_url = format!("http://{host}");
    let ws_url = format!("ws://{host}");
    let metrics = Arc::new(Metrics::default());
    let http = build_http_client()?;

    let director = Arc::new(DirectorState {
        config: DirectorConfig {
            role_label: Role::Director.as_str().to_owned(),
            internal_secret: config.internal_secret.clone(),
            admin_secret: config.admin_secret.clone(),
            cell_timeout_ms: config.cell_timeout_ms,
            lease_ttl_secs: config.lease_ttl_secs,
        },
        store,
        authority: authority.clone(),
        metrics,
        http,
    });

    let app = Router::new()
        .merge(director_api_routes())
        .route("/healthz", get(director_health))
        .route("/metrics", get(director_metrics))
        .with_state(director.clone());

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let serve = spawn_serve(listener, app, shutdown_rx.clone());
    let reaper = tokio::spawn(director_reaper_loop(director.clone(), shutdown_rx));

    Ok(RunningServer {
        role: Role::Director,
        addr,
        http_url,
        ws_url,
        authority: Some(authority),
        director: Some(director),
        cell: None,
        shutdown_tx: Some(shutdown_tx),
        tasks: vec![serve, reaper],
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
    let listener = TcpListener::bind(config.listen_addr).await?;
    let addr = listener.local_addr()?;
    let host = base_host(addr);
    let http_url = format!("http://{host}");
    let ws_url = format!("ws://{host}");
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
    let http = build_http_client()?;
    let verifier = TokenVerifier::Jwks(Arc::new(JwksVerifier::new(&director_url, http.clone())));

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
        },
        verifier,
        None,
        metrics,
        observer,
        http,
    );

    let app = Router::new()
        .merge(cell_api_routes())
        .route("/healthz", get(cell_health))
        .route("/metrics", get(cell_metrics))
        .with_state(cell.clone());

    let (shutdown_tx, shutdown_rx) = watch::channel(false);
    let serve = spawn_serve(listener, app, shutdown_rx.clone());
    let heartbeat = tokio::spawn(cell_http_heartbeat_loop(cell.clone(), shutdown_rx));

    Ok(RunningServer {
        role: Role::Cell,
        addr,
        http_url,
        ws_url,
        authority: None,
        director: None,
        cell: Some(cell),
        shutdown_tx: Some(shutdown_tx),
        tasks: vec![serve, heartbeat],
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
