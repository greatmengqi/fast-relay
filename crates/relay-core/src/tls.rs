//! Rustls provider initialization and native TLS listener support.
//!
//! `rustls 0.23` requires a process-wide crypto provider before any TLS config
//! is built. We install the `aws_lc_rs` provider exactly once via
//! `std::sync::Once`, then build a `tokio-rustls` acceptor from PEM files for
//! HTTPS and WSS connections.

use std::io;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::{Arc, Once};
use std::time::Duration;

use axum::extract::connect_info::Connected;
use axum::serve::{IncomingStream, Listener};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpListener;
use tokio_rustls::TlsAcceptor;
use tokio_rustls::rustls;
use tokio_rustls::rustls::pki_types::pem::PemObject;
use tokio_rustls::rustls::pki_types::{CertificateDer, PrivateKeyDer};

use crate::error::CoreError;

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
    let cert_pem = std::fs::read(cert_path).map_err(|err| {
        CoreError::Config(format!(
            "failed to read TLS certificate {}: {err}",
            cert_path.display()
        ))
    })?;
    let key_pem = std::fs::read(key_path).map_err(|err| {
        CoreError::Config(format!(
            "failed to read TLS private key {}: {err}",
            key_path.display()
        ))
    })?;
    let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&cert_pem)
        .collect::<Result<_, _>>()
        .map_err(|err| CoreError::Config(format!("invalid TLS certificate PEM: {err}")))?;
    if certs.is_empty() {
        return Err(CoreError::Config(
            "TLS certificate file contains no certificates".into(),
        ));
    }
    let key = PrivateKeyDer::from_pem_slice(&key_pem)
        .map_err(|err| CoreError::Config(format!("invalid TLS private key PEM: {err}")))?;
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|err| CoreError::Config(format!("invalid TLS protocol versions: {err}")))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|err| CoreError::Config(format!("invalid TLS certificate or key: {err}")))?;
    Ok(TlsAcceptor::from(Arc::new(config)))
}

/// Connection address extracted for Axum handlers and rate limiting.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ClientAddr(pub SocketAddr);

impl Connected<IncomingStream<'_, RelayListener>> for ClientAddr {
    fn connect_info(stream: IncomingStream<'_, RelayListener>) -> Self {
        Self(*stream.remote_addr())
    }
}

/// Combined async read/write stream accepted by the TLS-capable listener.
pub trait RelayIo: AsyncRead + AsyncWrite + Unpin + Send {}

impl<T: AsyncRead + AsyncWrite + Unpin + Send> RelayIo for T {}

type BoxedIo = Box<dyn RelayIo>;

/// TCP listener that optionally performs a TLS handshake per accepted stream.
pub(crate) struct RelayListener {
    inner: TcpListener,
    tls: Option<TlsAcceptor>,
}

impl RelayListener {
    pub(crate) const fn new(inner: TcpListener, tls: Option<TlsAcceptor>) -> Self {
        Self { inner, tls }
    }
}

impl Listener for RelayListener {
    type Io = BoxedIo;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            match self.inner.accept().await {
                Ok((tcp, addr)) => {
                    if let Some(acceptor) = &self.tls {
                        match acceptor.accept(tcp).await {
                            Ok(stream) => {
                                if let Err(err) = stream.get_ref().0.set_nodelay(true) {
                                    tracing::debug!(error = %err, peer = %addr, "set_nodelay failed");
                                }
                                return (Box::new(stream), addr);
                            }
                            Err(err) => {
                                tracing::debug!(error = %err, peer = %addr, "TLS handshake failed");
                                continue;
                            }
                        }
                    }
                    if let Err(err) = tcp.set_nodelay(true) {
                        tracing::debug!(error = %err, peer = %addr, "set_nodelay failed");
                    }
                    return (Box::new(tcp), addr);
                }
                Err(err) => {
                    tracing::warn!(error = %err, "listener accept failed");
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.inner.local_addr()
    }
}

#[cfg(test)]
#[path = "test/tls.rs"]
mod tests;
