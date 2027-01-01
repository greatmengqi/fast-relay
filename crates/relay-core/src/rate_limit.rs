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
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use governor::{DefaultDirectRateLimiter, DefaultKeyedRateLimiter, Quota};
use relay_proto::ErrorResponse;

use crate::config::ServerConfig;
use crate::metrics::{Metrics, RateLimitScope};
use crate::tls::ClientAddr;

/// Shared rate limiters attached to the Axum router.
#[derive(Debug)]
pub(crate) struct RateLimitState {
    enabled: bool,
    global: DefaultDirectRateLimiter,
    per_ip: DefaultKeyedRateLimiter<IpAddr>,
    metrics: Arc<Metrics>,
}

impl RateLimitState {
    pub(crate) fn new(config: &ServerConfig, metrics: Arc<Metrics>) -> Self {
        let global = governor_quota(
            config.rate_limit_global_per_second,
            config.rate_limit_global_burst,
        );
        let per_ip = governor_quota(
            config.rate_limit_per_ip_per_second,
            config.rate_limit_per_ip_burst,
        );
        Self {
            enabled: config.rate_limit_enabled,
            global: DefaultDirectRateLimiter::direct(global),
            per_ip: DefaultKeyedRateLimiter::keyed(per_ip),
            metrics,
        }
    }
}

fn nonzero(value: u32) -> NonZeroU32 {
    NonZeroU32::new(value.max(1)).unwrap_or(NonZeroU32::MIN)
}

fn governor_quota(per_second: u32, burst: u32) -> Quota {
    let rate = nonzero(per_second);
    Quota::per_second(rate).allow_burst(nonzero(burst))
}

fn client_ip(request: &axum::extract::Request) -> IpAddr {
    request
        .extensions()
        .get::<ConnectInfo<ClientAddr>>()
        .map_or(IpAddr::V4(Ipv4Addr::LOCALHOST), |info| (info.0).0.ip())
}

fn is_internal_or_observability_path(path: &str) -> bool {
    matches!(path, "/healthz" | "/metrics" | "/v1/cells/heartbeat")
        || path == "/v1/internal"
        || path.starts_with("/v1/internal/")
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
    let ip = client_ip(&request);
    if state.per_ip.check_key(&ip).is_err() {
        state.metrics.record_rate_limited(RateLimitScope::Ip);
        return rate_limited_response();
    }
    next.run(request).await
}
