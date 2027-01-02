//! CORS for a separately hosted console.

use std::time::Duration;

use axum::http::{HeaderName, HeaderValue, Method, header};
use tower_http::cors::{AllowOrigin, CorsLayer};

use crate::error::CoreError;

/// How long a browser may cache a preflight answer.
const PREFLIGHT_MAX_AGE: Duration = Duration::from_secs(600);

/// Allow-list of exact `scheme://host[:port]` origins.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CorsConfig {
    origins: Vec<HeaderValue>,
}

impl CorsConfig {
    /// Validates and normalizes configured origins.
    ///
    /// # Errors
    /// Returns [`CoreError::Config`] for a wildcard or a malformed origin.
    pub fn new(origins: &[String]) -> Result<Self, CoreError> {
        let invalid = |raw: &str| {
            CoreError::Config(format!(
                "invalid cors origin {raw:?}; expected scheme://host[:port]"
            ))
        };
        origins
            .iter()
            .map(|raw| raw.trim().trim_end_matches('/'))
            .filter(|origin| !origin.is_empty())
            .map(|origin| {
                if origin.contains('*') {
                    return Err(CoreError::Config(
                        "cors origins must be explicit; wildcards are not allowed".into(),
                    ));
                }
                let (scheme, host) = origin.split_once("://").ok_or_else(|| invalid(origin))?;
                let scheme_ok = scheme
                    .bytes()
                    .next()
                    .is_some_and(|b| b.is_ascii_alphabetic())
                    && scheme
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'-' | b'.'));
                let host_ok = !host.is_empty()
                    && !host.contains(['/', '?', '#', '@'])
                    && !host.contains(char::is_whitespace);
                if !scheme_ok || !host_ok {
                    return Err(invalid(origin));
                }
                HeaderValue::from_str(origin).map_err(|_| invalid(origin))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(|origins| Self { origins })
    }

    /// Whether any origin is configured.
    #[must_use]
    pub const fn is_enabled(&self) -> bool {
        !self.origins.is_empty()
    }

    /// Whether `origin` exactly matches a configured origin.
    #[must_use]
    pub fn allows(&self, origin: &str) -> bool {
        let origin = origin.trim().trim_end_matches('/');
        self.origins
            .iter()
            .any(|allowed| allowed.as_bytes() == origin.as_bytes())
    }

    /// The layer that answers preflights and marks responses for allowed origins.
    pub(crate) fn layer(&self) -> CorsLayer {
        CorsLayer::new()
            .allow_origin(AllowOrigin::list(self.origins.iter().cloned()))
            .allow_methods([Method::GET, Method::POST, Method::OPTIONS])
            .allow_headers([
                header::AUTHORIZATION,
                header::CONTENT_TYPE,
                HeaderName::from_static(relay_proto::headers::ADMIN_SECRET),
            ])
            .max_age(PREFLIGHT_MAX_AGE)
    }
}

#[cfg(test)]
#[path = "test/cors.rs"]
mod tests;
