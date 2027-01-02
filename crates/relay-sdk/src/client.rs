//! Dialer side: resolve an endpoint at the Director, join a splice on the Cell
//! it names, and run the end-to-end handshake with the host.

use std::sync::Arc;
use std::time::Duration;

use relay_proto::ids::random_id;
use relay_proto::{
    DeviceRole, HandshakeMode, ResolveRequest, ResolveResponse, close_codes, validate_endpoint_id,
    validate_http_url,
};

use crate::e2ee::HostIdentityPin;
use crate::error::SdkError;
use crate::mux::{MuxConfig, MuxSession};
use crate::profile::{ProfileSession, with_profile_token};
use crate::transport::{
    SecureStream, WsRequest, client_handshake, connect_ws, error_summary, init_crypto_provider,
    parse_ca_bundle,
};

/// Default bound on establishing one connection (TCP, TLS and the HTTP exchange).
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// Default bound on the end-to-end handshake once the splice is open.
pub const DEFAULT_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
/// How often a dial is started again when the placement changed under it.
const MAX_PLACEMENT_RETRIES: usize = 2;

/// Configuration of a dialer.
#[derive(Debug, Clone)]
pub struct ClientConfig {
    /// HTTP(S) base URL of a Director.
    pub director_url: String,
    /// Endpoint to reach.
    pub endpoint_id: String,
    /// `client_connect` token for that endpoint.
    pub token: String,
    /// Which host key the dialer accepts.
    pub host_pin: HostIdentityPin,
    /// Bound on each connection establishment.
    pub connect_timeout: Duration,
    /// Bound on the end-to-end handshake.
    pub handshake_timeout: Duration,
    /// Extra root certificate (PEM) trusted for the Director and Cells.
    pub ca_cert_pem: Option<Vec<u8>>,
    /// Paired-device profile that supplies short-lived JWTs.
    pub profile: Option<Arc<ProfileSession>>,
}

impl ClientConfig {
    /// Builds a configuration with default timeouts.
    #[must_use]
    pub fn new(
        director_url: impl Into<String>,
        endpoint_id: impl Into<String>,
        token: impl Into<String>,
        host_pin: HostIdentityPin,
    ) -> Self {
        Self {
            director_url: director_url.into(),
            endpoint_id: endpoint_id.into(),
            token: token.into(),
            host_pin,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            handshake_timeout: DEFAULT_HANDSHAKE_TIMEOUT,
            ca_cert_pem: None,
            profile: None,
        }
    }

    /// Sets both timeouts.
    #[must_use]
    pub const fn with_timeouts(mut self, connect: Duration, handshake: Duration) -> Self {
        self.connect_timeout = connect;
        self.handshake_timeout = handshake;
        self
    }

    /// Trusts an extra root certificate.
    #[must_use]
    pub fn with_ca_cert_pem(mut self, pem: Vec<u8>) -> Self {
        self.ca_cert_pem = Some(pem);
        self
    }

    /// Uses a paired-device profile for Director credentials.
    #[must_use]
    pub fn with_profile(mut self, profile: Arc<ProfileSession>) -> Self {
        self.profile = Some(profile);
        self
    }

    fn validate(&self) -> Result<(), SdkError> {
        validate_http_url(&self.director_url)?;
        validate_endpoint_id(&self.endpoint_id)?;
        if let Some(profile) = &self.profile {
            profile.ensure_matches(DeviceRole::Client, &self.endpoint_id, &self.director_url)?;
            let pin = profile.host_pin();
            if !matches!(pin, HostIdentityPin::Pinned(_)) || self.host_pin != pin {
                return Err(SdkError::Config(
                    "dialer host pin must match the profile's pinned host public key".into(),
                ));
            }
        }
        Ok(())
    }
}

/// Builds the HTTP client used for Director calls. Redirects are refused: a
/// credential is only ever sent to the origin it was configured for.
pub(crate) fn http_client(
    timeout: Duration,
    ca_cert_pem: Option<&[u8]>,
) -> Result<reqwest::Client, SdkError> {
    init_crypto_provider();
    let mut builder = reqwest::Client::builder()
        .timeout(timeout)
        .connect_timeout(timeout)
        .redirect(reqwest::redirect::Policy::none());
    if let Some(pem) = ca_cert_pem {
        for certificate in parse_ca_bundle(pem)? {
            builder = builder.add_root_certificate(reqwest::Certificate::from_der(&certificate)?);
        }
    }
    Ok(builder.build()?)
}

/// Turns a non-2xx answer into [`SdkError::HttpStatus`], keeping `Retry-After`.
pub(crate) async fn checked(response: reqwest::Response) -> Result<reqwest::Response, SdkError> {
    let status = response.status();
    if status.is_success() {
        return Ok(response);
    }
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let body = match response.text().await {
        Ok(body) => error_summary(&body),
        Err(error) => format!("unreadable error body: {error}"),
    };
    Err(SdkError::HttpStatus {
        status: status.as_u16(),
        body,
        retry_after,
    })
}

/// Dials an endpoint through the relay.
#[derive(Debug, Clone)]
pub struct ClientDialer {
    config: ClientConfig,
    http: reqwest::Client,
}

impl ClientDialer {
    /// Validates the configuration and prepares the HTTP client.
    ///
    /// # Errors
    /// Returns [`SdkError`] when the Director URL or endpoint id is invalid.
    pub fn new(config: ClientConfig) -> Result<Self, SdkError> {
        config.validate()?;
        let http = http_client(config.connect_timeout, config.ca_cert_pem.as_deref())?;
        Ok(Self { config, http })
    }

    /// Asks the Director where the endpoint's host is seated.
    ///
    /// # Errors
    /// Returns [`SdkError::HttpStatus`] when the Director refuses, with any
    /// `Retry-After` it sent.
    pub async fn resolve(&self) -> Result<ResolveResponse, SdkError> {
        let http = self.http.clone();
        let url = format!(
            "{}/v1/resolve",
            self.config.director_url.trim_end_matches('/')
        );
        let request = ResolveRequest {
            endpoint_id: self.config.endpoint_id.clone(),
        };
        with_profile_token(self.config.profile.as_ref(), &self.config.token, |bearer| {
            let http = http.clone();
            let url = url.clone();
            let request = request.clone();
            async move {
                let response = http
                    .post(url)
                    .bearer_auth(bearer)
                    .json(&request)
                    .send()
                    .await?;
                Ok(checked(response).await?.json().await?)
            }
        })
        .await
    }

    async fn open(
        &self,
        lease: &ResolveResponse,
        mode: HandshakeMode,
    ) -> Result<SecureStream, SdkError> {
        let splice_id = random_id("sp");
        let url = format!(
            "{}/v1/splice?splice_id={splice_id}",
            lease.cell_url.trim_end_matches('/')
        );
        let request = WsRequest {
            url: &url,
            bearer: Some(&lease.lease_token),
            headers: &[],
            ca_cert_pem: self.config.ca_cert_pem.as_deref(),
        };
        let ws = connect_ws(request, self.config.connect_timeout).await?;
        client_handshake(
            ws,
            &splice_id,
            self.config.handshake_timeout,
            mode,
            &self.config.host_pin,
        )
        .await
    }

    async fn dial(&self, mode: HandshakeMode) -> Result<SecureStream, SdkError> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let lease = self.resolve().await?;
            match self.open(&lease, mode).await {
                Ok(stream) => return Ok(stream),
                // The host moved between the resolve and the join: the lease names
                // a placement that is gone, and only a new resolve can name the current one.
                Err(error) if attempt < MAX_PLACEMENT_RETRIES && placement_changed(&error) => {
                    tracing::debug!(error = %error, "placement changed while dialing; resolving again");
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Opens one raw encrypted splice to the host.
    ///
    /// # Errors
    /// Returns [`SdkError`] when the resolve, the splice or the handshake fails.
    pub async fn connect(&self) -> Result<SecureStream, SdkError> {
        self.dial(HandshakeMode::Raw).await
    }

    /// Opens one splice and starts a multiplexed session on it.
    ///
    /// # Errors
    /// Returns [`SdkError`] when the resolve, the splice or the handshake fails.
    pub async fn connect_mux(&self, config: MuxConfig) -> Result<MuxSession, SdkError> {
        MuxSession::client(self.dial(HandshakeMode::MuxV1).await?, config)
    }
}

fn placement_changed(error: &SdkError) -> bool {
    error.http_status() == Some(409) || error.close_code() == Some(close_codes::EPOCH_STALE)
}

#[cfg(test)]
#[path = "test/client.rs"]
mod tests;
