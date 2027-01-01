//! Shared single-splice mux connector for local port forwarding.
//!
//! The tunnel lazily resolves and opens one `mux_v1` splice, then multiplexes
//! every local ingress TCP connection over that single splice. If the
//! underlying splice dies, the next `open_stream` call rebuilds it.

use std::sync::Arc;

use tokio::sync::Mutex;

use crate::client::ClientDialer;
use crate::error::SdkError;
use crate::mux::{MuxConfig, MuxSession, MuxStream};

const MAX_OPEN_ATTEMPTS: usize = 2;

/// Lazily established, reusable mux splice shared by all local connections.
#[derive(Debug)]
pub struct MuxTunnel {
    dialer: ClientDialer,
    config: MuxConfig,
    session: Mutex<Option<Arc<MuxSession>>>,
}

impl MuxTunnel {
    /// Creates a tunnel backed by `dialer` with the given mux configuration.
    #[must_use]
    pub fn new(dialer: ClientDialer, config: MuxConfig) -> Self {
        Self {
            dialer,
            config,
            session: Mutex::new(None),
        }
    }

    /// Returns the dialer used to resolve and connect new mux splices.
    #[must_use]
    pub fn dialer(&self) -> &ClientDialer {
        &self.dialer
    }

    /// Returns whether a live mux session is currently cached.
    pub async fn has_live_session(&self) -> bool {
        let guard = self.session.lock().await;
        guard.as_ref().is_some_and(|session| session.is_alive())
    }

    /// Opens a new logical stream, rebuilding the shared splice if it died.
    ///
    /// # Errors
    /// Returns resolve/connect authentication errors (for example revoked
    /// tokens or quotas), stream-limit errors, or transport failures.
    pub async fn open_stream(&self) -> Result<MuxStream, SdkError> {
        let mut attempt = 0_usize;
        loop {
            attempt = attempt.saturating_add(1);
            let session = self.session().await?;
            match session.open_stream().await {
                Ok(stream) => return Ok(stream),
                Err(err) => {
                    if session.is_alive() || attempt >= MAX_OPEN_ATTEMPTS {
                        return Err(err);
                    }
                    self.clear_if_same(&session).await;
                }
            }
        }
    }

    /// Closes the cached mux splice, if any.
    pub async fn close(&self) {
        let session = {
            let mut guard = self.session.lock().await;
            guard.take()
        };
        if let Some(session) = session {
            session.close().await;
        }
    }

    async fn session(&self) -> Result<Arc<MuxSession>, SdkError> {
        let mut guard = self.session.lock().await;
        if let Some(existing) = guard.as_ref()
            && existing.is_alive()
        {
            return Ok(Arc::clone(existing));
        }
        *guard = None;
        let session = Arc::new(self.dialer.connect_mux_with_config(self.config).await?);
        *guard = Some(Arc::clone(&session));
        Ok(session)
    }

    async fn clear_if_same(&self, session: &Arc<MuxSession>) {
        let mut guard = self.session.lock().await;
        if guard
            .as_ref()
            .is_some_and(|current| Arc::ptr_eq(current, session))
        {
            *guard = None;
        }
    }
}
