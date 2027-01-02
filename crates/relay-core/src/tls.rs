//! TLS termination that never lets one connection delay another.
//!
//! The accept loop only accepts TCP connections. Each TLS handshake runs in its
//! own task under a deadline, and the number in progress is capped. A client
//! that connects and says nothing costs one slot until the deadline and is
//! then dropped; everyone else keeps being served.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::pin::Pin;
use std::sync::{Arc, Once};
use std::task::{Context, Poll};
use std::time::Duration;

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Semaphore, mpsc};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::error::CoreError;
use crate::metrics::{Metrics, TlsHandshakeEnd};

static PROVIDER_INIT: Once = Once::new();

/// Installs the `aws_lc_rs` rustls crypto provider once per process.
pub fn init_crypto_provider() {
    PROVIDER_INIT.call_once(|| {
        if rustls::crypto::aws_lc_rs::default_provider()
            .install_default()
            .is_err()
        {
            tracing::debug!("rustls crypto provider was already installed");
        }
    });
}

/// Loads a PEM certificate chain and private key into a TLS acceptor.
///
/// # Errors
/// Returns [`CoreError::Config`] when either PEM file is missing or invalid.
pub(crate) fn load_tls_acceptor(
    cert_path: &Path,
    key_path: &Path,
) -> Result<TlsAcceptor, CoreError> {
    init_crypto_provider();
    let read = |path: &Path| {
        std::fs::read(path)
            .map_err(|error| CoreError::Config(format!("cannot read {}: {error}", path.display())))
    };
    let invalid = |what: &str, error: &dyn std::fmt::Display| {
        CoreError::Config(format!("invalid TLS {what}: {error}"))
    };
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&read(cert_path)?)
        .collect::<Result<_, _>>()
        .map_err(|error| invalid("certificate", &error))?;
    if certs.is_empty() {
        return Err(CoreError::Config(format!(
            "{} contains no certificate",
            cert_path.display()
        )));
    }
    let key = PrivateKeyDer::from_pem_slice(&read(key_path)?)
        .map_err(|error| invalid("private key", &error))?;
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|error| invalid("protocol versions", &error))?
    .with_no_client_auth()
    .with_single_cert(certs, key)
    .map_err(|error| invalid("certificate or key", &error))?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Peer address of a connection, for handlers and rate limiting.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClientAddr(pub SocketAddr);

impl Connected<IncomingStream<'_, RelayListener>> for ClientAddr {
    fn connect_info(stream: IncomingStream<'_, RelayListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

/// A served connection: plain TCP, or TCP under TLS.
pub(crate) enum RelayIo {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

impl AsyncRead for RelayIo {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_read(cx, buf),
            Self::Tls(stream) => Pin::new(stream).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for RelayIo {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_write(cx, buf),
            Self::Tls(stream) => Pin::new(stream).poll_write(cx, buf),
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_flush(cx),
            Self::Tls(stream) => Pin::new(stream).poll_flush(cx),
        }
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            Self::Plain(stream) => Pin::new(stream).poll_shutdown(cx),
            Self::Tls(stream) => Pin::new(stream).poll_shutdown(cx),
        }
    }
}

/// How TLS handshakes are bounded.
pub(crate) struct TlsSettings {
    pub acceptor: TlsAcceptor,
    pub handshake_timeout: Duration,
    pub max_handshakes: usize,
}

enum Source {
    Plain(TcpListener),
    Tls(mpsc::Receiver<(RelayIo, SocketAddr)>),
}

/// Listener handed to `axum::serve`.
pub(crate) struct RelayListener {
    local_addr: SocketAddr,
    source: Source,
}

fn tune(stream: &TcpStream, peer: SocketAddr) {
    if let Err(error) = stream.set_nodelay(true) {
        tracing::debug!(error = %error, peer = %peer, "set_nodelay failed");
    }
}

async fn accept_tcp(listener: &TcpListener) -> (TcpStream, SocketAddr) {
    loop {
        match listener.accept().await {
            Ok((stream, peer)) => {
                tune(&stream, peer);
                return (stream, peer);
            }
            Err(error) => {
                // Typically out of file descriptors: back off instead of spinning.
                tracing::warn!(error = %error, "listener accept failed");
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }
    }
}

async fn accept_tls_loop(
    listener: TcpListener,
    settings: TlsSettings,
    ready: mpsc::Sender<(RelayIo, SocketAddr)>,
    cancel: CancellationToken,
    tracker: TaskTracker,
    metrics: Arc<Metrics>,
) {
    let slots = Arc::new(Semaphore::new(settings.max_handshakes));
    loop {
        // Taking the slot first bounds handshakes in progress; excess clients wait in the backlog.
        let slot = tokio::select! {
            () = cancel.cancelled() => return,
            slot = Arc::clone(&slots).acquire_owned() => match slot {
                Ok(slot) => slot,
                Err(_) => return,
            },
        };
        let (tcp, peer) = tokio::select! {
            () = cancel.cancelled() => return,
            accepted = accept_tcp(&listener) => accepted,
        };
        let (acceptor, ready, cancel, metrics) = (
            settings.acceptor.clone(),
            ready.clone(),
            cancel.clone(),
            Arc::clone(&metrics),
        );
        let deadline = settings.handshake_timeout;
        tracker.spawn(async move {
            let _slot = slot;
            let handshake = tokio::select! {
                () = cancel.cancelled() => return,
                handshake = tokio::time::timeout(deadline, acceptor.accept(tcp)) => handshake,
            };
            match handshake {
                Ok(Ok(stream)) => {
                    metrics.record_tls_handshake(TlsHandshakeEnd::Completed);
                    if ready.send((RelayIo::Tls(Box::new(stream)), peer)).await.is_err() {
                        tracing::debug!(peer = %peer, "server stopped before a handshaken connection was served");
                    }
                }
                Ok(Err(error)) => {
                    metrics.record_tls_handshake(TlsHandshakeEnd::Failed);
                    tracing::debug!(error = %error, peer = %peer, "TLS handshake failed");
                }
                Err(_) => {
                    metrics.record_tls_handshake(TlsHandshakeEnd::TimedOut);
                    tracing::debug!(peer = %peer, "TLS handshake timed out");
                }
            }
        });
    }
}

impl RelayListener {
    /// Wraps a bound listener; with `tls`, starts the handshake tasks.
    pub(crate) fn new(
        listener: TcpListener,
        tls: Option<TlsSettings>,
        cancel: &CancellationToken,
        tracker: &TaskTracker,
        metrics: &Arc<Metrics>,
    ) -> io::Result<Self> {
        let local_addr = listener.local_addr()?;
        let source = match tls {
            None => Source::Plain(listener),
            Some(settings) => {
                let (ready, handshaken) = mpsc::channel(settings.max_handshakes.clamp(1, 1_024));
                tracker.spawn(accept_tls_loop(
                    listener,
                    settings,
                    ready,
                    cancel.clone(),
                    tracker.clone(),
                    Arc::clone(metrics),
                ));
                Source::Tls(handshaken)
            }
        };
        Ok(Self { local_addr, source })
    }
}

impl Listener for RelayListener {
    type Io = RelayIo;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        match &mut self.source {
            Source::Plain(listener) => {
                let (stream, peer) = accept_tcp(listener).await;
                (RelayIo::Plain(stream), peer)
            }
            Source::Tls(handshaken) => match handshaken.recv().await {
                Some(connection) => connection,
                // The accept task stopped with the server; there is nothing more to serve.
                None => std::future::pending().await,
            },
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        Ok(self.local_addr)
    }
}
