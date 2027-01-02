//! Configurable CORS for separately hosted `console-web` and dev servers.

use std::sync::Arc;

use axum::extract::{Request, State};
use axum::http::{HeaderValue, Method, StatusCode, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};

use crate::error::CoreError;

/// Validated allow-list of exact `scheme://host[:port]` origins.
#[derive(Debug, Clone, Default)]
pub struct CorsConfig {
    origins: Vec<String>,
}

impl CorsConfig {
    /// Validates and normalizes configured origins.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] when an origin is malformed or uses `*`.
    pub fn new(origins: &[String]) -> Result<Self, CoreError> {
        let mut normalized = Vec::with_capacity(origins.len());
        for raw in origins {
            let trimmed = raw.trim().trim_end_matches('/');
            if trimmed.is_empty() {
                continue;
            }
            if trimmed == "*" {
                return Err(CoreError::Config(
                    "cors_origin must be an explicit origin; wildcard '*' is not allowed".into(),
                ));
            }
            let Some((scheme, host)) = trimmed.split_once("://") else {
                return Err(CoreError::Config(format!(
                    "invalid cors_origin {raw:?}; expected scheme://host[:port]"
                )));
            };
            let mut scheme_bytes = scheme.bytes();
            let valid_scheme = scheme_bytes
                .next()
                .is_some_and(|byte| byte.is_ascii_alphabetic())
                && scheme_bytes
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'));
            let valid_host = !host.is_empty()
                && !host.contains('/')
                && !host.contains('?')
                && !host.contains('#')
                && !host.contains('@')
                && !host.chars().any(char::is_whitespace);
            if !valid_scheme || !valid_host {
                return Err(CoreError::Config(format!(
                    "invalid cors_origin {raw:?}; expected scheme://host[:port]"
                )));
            }
            normalized.push(trimmed.to_owned());
        }
        Ok(Self {
            origins: normalized,
        })
    }

    /// Whether any origin was configured.
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        !self.origins.is_empty()
    }

    /// Returns true when `origin` exactly matches a configured origin.
    #[must_use]
    pub fn allows(&self, origin: &str) -> bool {
        let trimmed = origin.trim().trim_end_matches('/');
        self.origins.iter().any(|allowed| allowed == trimmed)
    }
}

/// CORS middleware: adds allow headers for configured origins and answers preflight requests.
pub async fn cors_middleware(
    State(cors): State<Arc<CorsConfig>>,
    request: Request,
    next: Next,
) -> Response {
    let origin = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    let Some(origin) = origin else {
        return next.run(request).await;
    };
    let allowed = cors.allows(&origin);
    let preflight = request.method() == Method::OPTIONS
        && request
            .headers()
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD);
    if preflight {
        let mut response = StatusCode::NO_CONTENT.into_response();
        apply_headers(response.headers_mut(), &origin, allowed);
        if allowed {
            let headers = response.headers_mut();
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_METHODS,
                HeaderValue::from_static("GET, POST, OPTIONS"),
            );
            headers.insert(
                header::ACCESS_CONTROL_ALLOW_HEADERS,
                HeaderValue::from_static("authorization, content-type, x-fast-relay-admin-secret"),
            );
            headers.insert(
                header::ACCESS_CONTROL_MAX_AGE,
                HeaderValue::from_static("600"),
            );
        }
        return response;
    }
    let mut response = next.run(request).await;
    apply_headers(response.headers_mut(), &origin, allowed);
    response
}

fn apply_headers(headers: &mut axum::http::HeaderMap, origin: &str, allowed: bool) {
    headers.append(header::VARY, HeaderValue::from_static("Origin"));
    if allowed && let Ok(value) = HeaderValue::from_str(origin) {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, value);
    }
}

/// Short-lived alias to keep the public middleware surface small.
#[must_use]
pub fn state(cors: CorsConfig) -> Arc<CorsConfig> {
    Arc::new(cors)
}
