//! Pre-auth rate limiting middleware backed by `governor`.
//!
//! Two token buckets are enforced before authentication or body parsing:
//! a process-wide limiter and a per-client-IP limiter. Rejections are returned
//! as HTTP 429 JSON with `error: "rate_limited"` and counted in Prometheus.

use std::net::{IpAddr, Ipv4Addr};
use std::num::NonZeroU32;
use std::sync::Arc;

use axum::Json;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use governor::{DefaultDirectRateLimiter, DefaultKeyedRateLimiter, Quota};
use relay_proto::ErrorResponse;

use crate::config::ServerConfig;
use crate::error::CoreError;
use crate::metrics::{Metrics, RateLimitScope};
use crate::tls::ClientAddr;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TrustedProxy {
    V4 { network: u32, mask: u32 },
    V6 { network: u128, mask: u128 },
}

impl TrustedProxy {
    fn parse(raw: &str) -> Result<Self, String> {
        let value = raw.trim();
        if value.is_empty() {
            return Err("empty proxy address".to_owned());
        }
        let (addr_text, prefix_text) = match value.split_once('/') {
            Some((addr, prefix)) => (addr, Some(prefix)),
            None => (value, None),
        };
        let addr: IpAddr = addr_text
            .parse()
            .map_err(|err| format!("invalid IP address: {err}"))?;
        match normalize_ip(addr) {
            IpAddr::V4(v4) => {
                let prefix = match prefix_text {
                    Some(text) => text
                        .parse::<u8>()
                        .map_err(|err| format!("invalid prefix length: {err}"))?,
                    None => 32,
                };
                if prefix > 32 {
                    return Err(format!("IPv4 prefix length {prefix} exceeds 32"));
                }
                let mask = mask_v4(prefix);
                Ok(Self::V4 {
                    network: u32::from_be_bytes(v4.octets()) & mask,
                    mask,
                })
            }
            IpAddr::V6(v6) => {
                let prefix = match prefix_text {
                    Some(text) => text
                        .parse::<u8>()
                        .map_err(|err| format!("invalid prefix length: {err}"))?,
                    None => 128,
                };
                if prefix > 128 {
                    return Err(format!("IPv6 prefix length {prefix} exceeds 128"));
                }
                let mask = mask_v6(prefix);
                Ok(Self::V6 {
                    network: u128::from_be_bytes(v6.octets()) & mask,
                    mask,
                })
            }
        }
    }

    fn matches(self, candidate: IpAddr) -> bool {
        match (self, normalize_ip(candidate)) {
            (Self::V4 { network, mask }, IpAddr::V4(v4)) => {
                (u32::from_be_bytes(v4.octets()) & mask) == network
            }
            (Self::V4 { .. }, IpAddr::V6(_)) => false,
            (Self::V6 { .. }, IpAddr::V4(_)) => false,
            (Self::V6 { network, mask }, IpAddr::V6(v6)) => {
                (u128::from_be_bytes(v6.octets()) & mask) == network
            }
        }
    }
}

fn mask_v4(prefix: u8) -> u32 {
    if prefix == 0 {
        0
    } else if prefix >= 32 {
        u32::MAX
    } else {
        u32::MAX << (32 - prefix)
    }
}

fn mask_v6(prefix: u8) -> u128 {
    if prefix == 0 {
        0
    } else if prefix >= 128 {
        u128::MAX
    } else {
        u128::MAX << (128 - prefix)
    }
}

fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
    }
}

/// Parses and validates configured reverse proxy IPs/CIDRs.
///
/// # Errors
/// Returns [`CoreError::Config`] when any configured proxy entry is invalid.
fn parse_trusted_proxies(configured: &[String]) -> Result<Vec<TrustedProxy>, CoreError> {
    let mut trusted_proxies = Vec::with_capacity(configured.len());
    for raw in configured {
        let parsed = TrustedProxy::parse(raw)
            .map_err(|err| CoreError::Config(format!("invalid trusted proxy {raw:?}: {err}")))?;
        trusted_proxies.push(parsed);
    }
    Ok(trusted_proxies)
}

/// Validates configured reverse proxy IPs/CIDRs without retaining parsed values.
///
/// # Errors
/// Returns [`CoreError::Config`] when any configured proxy entry is invalid.
pub(crate) fn validate_trusted_proxies(configured: &[String]) -> Result<(), CoreError> {
    parse_trusted_proxies(configured).map(|_| ())
}

/// Shared rate limiters attached to the Axum router.
#[derive(Debug)]
pub(crate) struct RateLimitState {
    enabled: bool,
    global: DefaultDirectRateLimiter,
    per_ip: DefaultKeyedRateLimiter<IpAddr>,
    trusted_proxies: Vec<TrustedProxy>,
    metrics: Arc<Metrics>,
}

impl RateLimitState {
    pub(crate) fn try_new(config: &ServerConfig, metrics: Arc<Metrics>) -> Result<Self, CoreError> {
        let trusted_proxies = parse_trusted_proxies(&config.trusted_proxies)?;
        let global = governor_quota(
            "rate_limit_global_per_sec",
            config.rate_limit_global_per_sec,
            config.rate_limit_global_burst,
        )?;
        let per_ip = governor_quota(
            "rate_limit_ip_per_sec",
            config.rate_limit_ip_per_sec,
            config.rate_limit_ip_burst,
        )?;
        Ok(Self {
            enabled: config.rate_limit_enabled,
            global: DefaultDirectRateLimiter::direct(global),
            per_ip: DefaultKeyedRateLimiter::keyed(per_ip),
            trusted_proxies,
            metrics,
        })
    }
}

fn nonzero(field: &str, value: u32) -> Result<NonZeroU32, CoreError> {
    NonZeroU32::new(value)
        .ok_or_else(|| CoreError::Config(format!("{field} must be greater than 0")))
}

fn governor_quota(rate_field: &str, per_second: u32, burst: u32) -> Result<Quota, CoreError> {
    let rate = nonzero(rate_field, per_second)?;
    let burst = nonzero("rate limit burst", burst)?;
    Ok(Quota::per_second(rate).allow_burst(burst))
}

fn client_ip(request: &axum::extract::Request, trusted: &[TrustedProxy]) -> IpAddr {
    let peer = request
        .extensions()
        .get::<ConnectInfo<ClientAddr>>()
        .map_or(IpAddr::V4(Ipv4Addr::LOCALHOST), |info| (info.0).0.ip());
    client_ip_from_parts(peer, request.headers(), trusted)
}

fn client_ip_from_parts(peer: IpAddr, headers: &HeaderMap, trusted: &[TrustedProxy]) -> IpAddr {
    let peer = normalize_ip(peer);
    if !trusted.iter().any(|proxy| proxy.matches(peer)) {
        return peer;
    }
    let mut chain = Vec::new();
    for value in headers.get_all("x-forwarded-for") {
        let Ok(text) = value.to_str() else {
            return peer;
        };
        for part in text.split(',') {
            let trimmed = part.trim();
            if trimmed.is_empty() {
                return peer;
            }
            let Ok(ip) = trimmed.parse::<IpAddr>() else {
                return peer;
            };
            chain.push(normalize_ip(ip));
        }
    }
    for candidate in chain.into_iter().rev() {
        if trusted.iter().any(|proxy| proxy.matches(candidate)) {
            continue;
        }
        return candidate;
    }
    peer
}

fn is_internal_or_observability_path(path: &str) -> bool {
    matches!(
        path,
        "/" | "/healthz" | "/readyz" | "/metrics" | "/v1/cells/heartbeat" | "/v1/jwks.json" | "/ui"
    ) || path == "/v1/internal"
        || path.starts_with("/v1/internal/")
        || path.starts_with("/ui/")
}

fn rate_limited_response() -> Response {
    let body = ErrorResponse {
        error: "rate_limited".to_owned(),
        message: "request rate limit exceeded".to_owned(),
    };
    (StatusCode::TOO_MANY_REQUESTS, Json(body)).into_response()
}

/// Axum middleware enforcing global and per-IP limits before authentication.
pub(crate) async fn rate_limit_middleware(
    axum::extract::State(state): axum::extract::State<Arc<RateLimitState>>,
    request: axum::extract::Request,
    next: Next,
) -> Response {
    if !state.enabled || is_internal_or_observability_path(request.uri().path()) {
        return next.run(request).await;
    }
    if state.global.check().is_err() {
        state.metrics.record_rate_limited(RateLimitScope::Global);
        return rate_limited_response();
    }
    let ip = client_ip(&request, &state.trusted_proxies);
    if state.per_ip.check_key(&ip).is_err() {
        state.metrics.record_rate_limited(RateLimitScope::Ip);
        return rate_limited_response();
    }
    next.run(request).await
}

#[cfg(test)]
#[path = "test/rate_limit.rs"]
mod tests;
