//! Dialer-side SDK: resolve an endpoint and open an E2EE splice stream.

use std::time::Duration;

use relay_proto::HandshakeMode;
use relay_proto::ids::random_id;
use relay_proto::protocol::{ResolveRequest, ResolveResponse, validate_ws_url};
use serde_json::json;

use crate::e2ee::HostIdentityPin;
use crate::error::SdkError;
use crate::mux::{MuxConfig, MuxSession};
use crate::transport::{SecureStream, client_handshake, connect_ws, init_crypto_provider};

/// Default timeout for the E2EE handshake over a fresh splice.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Configuration for [`ClientDialer`].
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// Director base HTTP URL (for example `http://127.0.0.1:9000`).
    pub director_url: String,
    /// Client capability token with the `client_connect` scope bound to `endpoint_id`.
    pub token: String,
    /// Endpoint the dialer wants to reach.
    pub endpoint_id: String,
    /// Timeout applied to each resolve HTTP request.
    pub request_timeout: Duration,
    /// Timeout waiting for the host's `ServerHello`.
    pub handshake_timeout: Duration,
    /// Expected host static identity; [`HostIdentityPin::Unpinned`] keeps dev/test compatibility.
    pub host_identity_pin: HostIdentityPin,
    /// Optional custom trust root CA in PEM format for HTTPS and WSS.
    pub ca_cert_pem: Option<Vec<u8>>,
}

impl ClientConfig {
    /// Creates a config with default timeouts.
    #[must_use]
    pub fn new(
        director_url: impl Into<String>,
        token: impl Into<String>,
        endpoint_id: impl Into<String>,
    ) -> Self {
        Self {
            director_url: director_url.into(),
            token: token.into(),
            endpoint_id: endpoint_id.into(),
            request_timeout: Duration::from_secs(10),
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            host_identity_pin: HostIdentityPin::Unpinned,
            ca_cert_pem: None,
        }
    }

    /// Sets the handshake timeout.
    #[must_use]
    pub const fn with_handshake_timeout(mut self, timeout: Duration) -> Self {
        self.handshake_timeout = timeout;
        self
    }

    /// Sets the HTTP request timeout.
    #[must_use]
    pub const fn with_request_timeout(mut self, timeout: Duration) -> Self {
        self.request_timeout = timeout;
        self
    }

    /// Sets the host identity pin used to authenticate the host static key.
    #[must_use]
    pub fn with_host_identity_pin(mut self, pin: HostIdentityPin) -> Self {
        self.host_identity_pin = pin;
        self
    }

    /// Sets the host identity pin (alias for [`Self::with_host_identity_pin`]).
    #[must_use]
    pub fn with_host_pin(self, pin: HostIdentityPin) -> Self {
        self.with_host_identity_pin(pin)
    }

    /// Pins one 32-byte host public key.
    #[must_use]
    pub fn with_host_public_key(mut self, public_key: [u8; 32]) -> Self {
        self.host_identity_pin = HostIdentityPin::Pinned(public_key);
        self
    }

    /// Configures a custom trust root CA (PEM) for HTTPS and WSS connections.
    #[must_use]
    pub fn with_ca_cert_pem(mut self, pem: impl Into<Vec<u8>>) -> Self {
        self.ca_cert_pem = Some(pem.into());
        self
    }
}

/// Dialer that resolves endpoints through the Director and opens encrypted splices.
#[derive(Debug, Clone)]
pub struct ClientDialer {
    config: ClientConfig,
    http: reqwest::Client,
}

impl ClientDialer {
    /// Builds a dialer with its own HTTP client.
    ///
    /// # Errors
    /// Returns an error when the HTTP client cannot be constructed.
    pub fn new(config: ClientConfig) -> Result<Self, SdkError> {
        init_crypto_provider();
        let mut builder = reqwest::Client::builder().timeout(config.request_timeout);
        if let Some(pem) = &config.ca_cert_pem {
            builder = builder.add_root_certificate(reqwest::Certificate::from_pem(pem)?);
        }
        let http = builder.build()?;
        Ok(Self { config, http })
    }

    /// Builds a dialer around an existing HTTP client (useful for tests/proxies).
    #[must_use]
    pub fn with_http(config: ClientConfig, http: reqwest::Client) -> Self {
        Self { config, http }
    }

    /// Returns the client configuration.
    #[must_use]
    pub fn config(&self) -> &ClientConfig {
        &self.config
    }

    /// Calls `POST /v1/resolve` to obtain a routing decision and a short-TTL lease.
    ///
    /// # Errors
    /// Returns [`SdkError::HttpStatus`] for rejected requests (expired token,
    /// wrong scope, quota, unknown endpoint, ...) or a transport error.
    pub async fn resolve(&self) -> Result<ResolveResponse, SdkError> {
        let url = format!(
            "{}/v1/resolve",
            self.config.director_url.trim_end_matches('/')
        );
        let request = ResolveRequest {
            endpoint_id: self.config.endpoint_id.clone(),
        };
        let response = self
            .http
            .post(url)
            .bearer_auth(&self.config.token)
            .json(&request)
            .send()
            .await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(SdkError::HttpStatus {
                status: status.as_u16(),
                body: error_summary(&body),
            });
        }
        let resolved: ResolveResponse = serde_json::from_str(&body)?;
        Ok(resolved)
    }

    /// Resolves then connects, returning both the routing decision and stream.
    ///
    /// # Errors
    /// Returns any error from [`Self::resolve`] or [`Self::connect_resolved`].
    pub async fn connect(&self) -> Result<(ResolveResponse, SecureStream), SdkError> {
        let resolved = self.resolve().await?;
        let stream = self.connect_resolved(&resolved).await?;
        Ok((resolved, stream))
    }

    /// Connects to the resolved Cell using the lease token and runs the E2EE
    /// handshake. A fresh client-chosen splice id binds the handshake to this
    /// connection.
    ///
    /// # Errors
    /// Returns [`SdkError::HttpStatus`] when the Cell rejects the splice
    /// (revoked/expired lease, quota, draining, endpoint offline), a handshake
    /// error, or a transport failure.
    pub async fn connect_resolved(
        &self,
        resolved: &ResolveResponse,
    ) -> Result<SecureStream, SdkError> {
        self.open_resolved(resolved, HandshakeMode::Raw).await
    }

    /// Resolves then connects a multiplexed (`mux_v1`) splice session.
    ///
    /// # Errors
    /// Returns resolve errors, splice rejection errors, or handshake errors.
    pub async fn connect_mux(&self) -> Result<MuxSession, SdkError> {
        self.connect_mux_with_config(MuxConfig::default()).await
    }

    /// Resolves then connects a multiplexed (`mux_v1`) splice with `config`.
    ///
    /// # Errors
    /// Returns resolve errors, splice rejection errors, or handshake errors.
    pub async fn connect_mux_with_config(&self, config: MuxConfig) -> Result<MuxSession, SdkError> {
        let resolved = self.resolve().await?;
        self.connect_mux_resolved(&resolved, config).await
    }

    /// Connects a multiplexed (`mux_v1`) session to an already resolved lease.
    ///
    /// # Errors
    /// Returns splice rejection errors, handshake errors, or mux setup errors.
    pub async fn connect_mux_resolved(
        &self,
        resolved: &ResolveResponse,
        config: MuxConfig,
    ) -> Result<MuxSession, SdkError> {
        let secure = self.open_resolved(resolved, HandshakeMode::MuxV1).await?;
        MuxSession::client(secure, config)
    }

    async fn open_resolved(
        &self,
        resolved: &ResolveResponse,
        mode: HandshakeMode,
    ) -> Result<SecureStream, SdkError> {
        if resolved.endpoint_id != self.config.endpoint_id {
            return Err(SdkError::Handshake(format!(
                "director resolved endpoint {:?} but dialer requested {:?}",
                resolved.endpoint_id, self.config.endpoint_id
            )));
        }
        let cell_base = resolved.cell_url.trim_end_matches('/');
        validate_ws_url(cell_base)?;
        let splice_id = random_id("splice");
        let url = format!("{cell_base}/v1/splice?splice_id={splice_id}");
        let ws = connect_ws(
            &url,
            &resolved.lease_token,
            self.config.ca_cert_pem.as_deref(),
        )
        .await?;
        client_handshake(
            ws,
            &splice_id,
            self.config.handshake_timeout,
            mode,
            &self.config.host_identity_pin,
        )
        .await
    }
}

pub(crate) fn error_summary_public(body: &str) -> String {
    error_summary(body)
}

fn error_summary(body: &str) -> String {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .and_then(|value| {
            let code = value.get("error").and_then(serde_json::Value::as_str);
            let message = value.get("message").and_then(serde_json::Value::as_str);
            match (code, message) {
                (Some(code), Some(message)) => Some(format!("{code}: {message}")),
                (Some(code), None) => Some(code.to_owned()),
                (None, Some(message)) => Some(message.to_owned()),
                (None, None) => None,
            }
        })
        .unwrap_or_else(|| body.to_owned())
}

/// Builds the JSON body for a syntactically valid but unauthorized resolve
/// request (used by tests and diagnostics).
#[must_use]
pub fn resolve_request_json(endpoint_id: &str) -> serde_json::Value {
    json!({ "endpoint_id": endpoint_id })
}
