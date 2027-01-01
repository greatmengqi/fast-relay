//! Shared single-splice mux connector for local port forwarding.
//!
//! The tunnel lazily resolves and opens one `mux_v1` splice, then multiplexes
//! every local ingress TCP connection over that single splice. If the
//! underlying splice dies, the next `open_stream` call rebuilds it.

use std::sync::Arc;
use std::time::Duration;

use backon::{ExponentialBuilder, Retryable};
use tokio::sync::Mutex;

use crate::client::ClientDialer;
use crate::error::SdkError;
use crate::mux::{MuxConfig, MuxSession, MuxStream};

const MAX_RETRIES: usize = 2;
const RETRY_MIN_DELAY: Duration = Duration::from_millis(25);
const RETRY_MAX_DELAY: Duration = Duration::from_millis(200);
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
        let backoff = ExponentialBuilder::default()
            .with_min_delay(RETRY_MIN_DELAY)
            .with_max_delay(RETRY_MAX_DELAY)
            .with_max_times(MAX_RETRIES)
            .with_jitter();
        let open = || async {
            let session = self.session().await?;
            match session.open_stream().await {
                Ok(stream) => Ok(stream),
                Err(err) => {
                    if !session.is_alive() {
                        self.clear_if_same(&session).await;
                    }
                    Err(err)
                }
            }
        };
        open.retry(backoff)
            .when(is_retryable)
            .notify(|err, delay| {
                tracing::debug!(
                    error = %err,
                    delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                    "retrying mux splice open after failure"
                );
            })
            .await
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

fn is_retryable(err: &SdkError) -> bool {
    match err {
        SdkError::HttpStatus { status, .. } => !matches!(*status, 401 | 403),
        SdkError::Closed { code, .. } => !matches!(*code, 4001 | 4401 | 4403),
        SdkError::Remote { code, .. } => {
            !matches!(code.as_str(), "revoked" | "unauthorized" | "forbidden")
        }
        SdkError::HostKeyMismatch { .. } | SdkError::StreamLimitExceeded { .. } => false,
        SdkError::Proto(_)
        | SdkError::Ws(_)
        | SdkError::Http(_)
        | SdkError::Json(_)
        | SdkError::Io(_)
        | SdkError::Crypto(_)
        | SdkError::Handshake(_)
        | SdkError::Timeout(_)
        | SdkError::UnexpectedFrame(_)
        | SdkError::Join(_)
        | SdkError::Mux(_) => true,
    }
}
