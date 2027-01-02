//! Pre-auth rate limiting and the client address it is keyed on.
//!
//! Two token buckets run before authentication or body parsing: one for the
//! whole process and one per client address. Behind proxies the client address
//! comes from a verified ingress header, or from `X-Forwarded-For` read from
//! the right: each trusted proxy's entry is skipped and the first untrusted one
//! is the client. Anything a client writes on the left of that chain is never
//! looked at, so it cannot move the charge onto the proxy.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::extract::{ConnectInfo, Request, State};
use axum::http::HeaderMap;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use governor::{DefaultDirectRateLimiter, DefaultKeyedRateLimiter, Quota};

use crate::config::ServerConfig;
use crate::error::ApiError;
use crate::ingress::verify_ingress_header;
use crate::metrics::{Metrics, RateLimitScope};
use crate::tls::ClientAddr;

/// An address or CIDR block whose `X-Forwarded-For` entries are trusted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrustedProxy {
    network: IpAddr,
    prefix: u8,
}

impl TrustedProxy {
    /// Parses `addr` or `addr/prefix`.
    ///
    /// # Errors
    /// Returns a description of what is wrong with the text.
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let (address, prefix) = match text.split_once('/') {
            Some((address, prefix)) => (address, Some(prefix)),
            None => (text, None),
        };
        let network: IpAddr = address
            .parse()
            .map_err(|_| format!("invalid address {text:?}"))?;
        let width = if network.is_ipv4() { 32 } else { 128 };
        let prefix = match prefix {
            Some(prefix) => prefix.parse::<u8>().ok().filter(|bits| *bits <= width),
            None => Some(width),
        }
        .ok_or_else(|| format!("invalid prefix length in {text:?}"))?;
        Ok(Self { network, prefix })
    }

    /// Whether `address` is inside this block. Families never match each other.
    #[must_use]
    pub fn matches(&self, address: IpAddr) -> bool {
        fn bits(address: IpAddr) -> (u128, u32) {
            match address {
                IpAddr::V4(v4) => (u128::from(u32::from(v4)), 32),
                IpAddr::V6(v6) => (u128::from(v6), 128),
            }
        }
        let ((network, width), (candidate, candidate_width)) = (bits(self.network), bits(address));
        let shift = width - u32::from(self.prefix);
        width == candidate_width
            && network.checked_shr(shift).unwrap_or(0) == candidate.checked_shr(shift).unwrap_or(0)
    }
}

/// Parses one `X-Forwarded-For` entry: an address, `v4:port` or `[v6]:port`.
fn forwarded_entry(entry: &str) -> Option<IpAddr> {
    let entry = entry.trim();
    entry
        .parse::<IpAddr>()
        .ok()
        .or_else(|| entry.parse::<SocketAddr>().ok().map(|socket| socket.ip()))
}

/// The client address a request is charged to.
#[must_use]
pub fn client_ip_from_parts(peer: IpAddr, headers: &HeaderMap, trusted: &[TrustedProxy]) -> IpAddr {
    let is_trusted = |address: IpAddr| trusted.iter().any(|proxy| proxy.matches(address));
    if !is_trusted(peer) {
        return peer;
    }
    let mut hop = peer;
    let chain = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','));
    for entry in chain.collect::<Vec<_>>().into_iter().rev() {
        match forwarded_entry(entry) {
            // Still inside our own proxy chain: keep walking left.
            Some(address) if is_trusted(address) => hop = address,
            // The first address a trusted proxy vouches for that is not ours.
            Some(address) => return address,
            // A trusted proxy wrote something unreadable: charge that proxy.
            None => return hop,
        }
    }
    hop
}

/// Paths that must answer even when clients are being limited.
#[must_use]
pub fn is_exempt_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/healthz"
            | "/readyz"
            | "/metrics"
            | "/v1/jwks.json"
            | "/v1/cells/heartbeat"
            | "/ui"
            | "/v1/internal"
    ) || path.starts_with("/ui/")
        || path.starts_with("/v1/internal/")
}

/// Shared rate limiters attached to the router.
pub(crate) struct RateLimitState {
    enabled: bool,
    global: DefaultDirectRateLimiter,
    per_ip: DefaultKeyedRateLimiter<IpAddr>,
    trusted: Vec<TrustedProxy>,
    ingress_secrets: Vec<String>,
    metrics: Arc<Metrics>,
}

impl RateLimitState {
    pub(crate) fn new(config: &ServerConfig, metrics: Arc<Metrics>) -> Self {
        let quota = |rate, burst| Quota::per_second(rate).allow_burst(burst);
        Self {
            enabled: config.rate_limit_enabled,
            global: DefaultDirectRateLimiter::direct(quota(
                config.rate_limit_global_per_second,
                config.rate_limit_global_burst,
            )),
            per_ip: DefaultKeyedRateLimiter::keyed(quota(
                config.rate_limit_per_ip_per_second,
                config.rate_limit_per_ip_burst,
            )),
            // Validated at startup; an entry that no longer parses is skipped, not trusted.
            trusted: config
                .trusted_proxies
                .iter()
                .filter_map(|proxy| TrustedProxy::parse(proxy).ok())
                .collect(),
            ingress_secrets: config.ingress_secrets.0.clone(),
            metrics,
        }
    }

    fn client_ip(&self, peer: IpAddr, headers: &HeaderMap) -> IpAddr {
        let header = headers
            .get(relay_proto::headers::INGRESS)
            .and_then(|value| value.to_str().ok());
        verify_ingress_header(header, &self.ingress_secrets, relay_proto::now_unix_ms())
            .map_or_else(
                || client_ip_from_parts(peer, headers, &self.trusted),
                |claim| claim.client_ip,
            )
    }
}

/// Middleware enforcing the global and per-address limits.
pub(crate) async fn rate_limit_middleware(
    State(state): State<Arc<RateLimitState>>,
    request: Request,
    next: Next,
) -> Response {
    if !state.enabled || is_exempt_path(request.uri().path()) {
        return next.run(request).await;
    }
    let limited = |scope| {
        state.metrics.record_rate_limited(scope);
        ApiError::too_many_requests("rate_limited", "request rate limit exceeded").into_response()
    };
    if state.global.check().is_err() {
        return limited(RateLimitScope::Global);
    }
    let Some(ConnectInfo(ClientAddr(peer))) = request
        .extensions()
        .get::<ConnectInfo<ClientAddr>>()
        .copied()
    else {
        tracing::error!("request reached the rate limiter without a peer address");
        return limited(RateLimitScope::Global);
    };
    if state
        .per_ip
        .check_key(&state.client_ip(peer.ip(), request.headers()))
        .is_err()
    {
        return limited(RateLimitScope::Ip);
    }
    next.run(request).await
}

impl RateLimitState {
    /// Forgets addresses whose buckets are full again, bounding memory.
    pub(crate) fn forget_idle(&self) {
        self.per_ip.retain_recent();
    }
}

#[cfg(test)]
#[path = "test/rate_limit.rs"]
mod tests;
