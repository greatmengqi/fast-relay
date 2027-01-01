//! Crate-level errors and HTTP API error mapping.

use std::fmt::Display;

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use relay_proto::ErrorResponse;
use relay_store::StoreError;

use crate::auth::AuthError;

/// Errors returned by server startup and internal library helpers.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// State store failure.
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    /// Authentication / token failure.
    #[error("auth error: {0}")]
    Auth(#[from] AuthError),
    /// Networking / filesystem IO failure.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Invalid configuration.
    #[error("configuration error: {0}")]
    Config(String),
    /// HTTP client failure.
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    /// Protocol payload failure.
    #[error("protocol error: {0}")]
    Proto(#[from] relay_proto::ProtoError),
    /// Internal invariant failure.
    #[error("internal error: {0}")]
    Internal(String),
}

/// JSON API error returned by HTTP handlers.
#[derive(Debug, Clone)]
pub struct ApiError {
    /// HTTP status code.
    pub status: StatusCode,
    /// Stable machine-readable error code.
    pub code: String,
    /// Human readable message.
    pub message: String,
}

impl ApiError {
    /// Creates an API error with an explicit status.
    #[must_use]
    pub fn new(status: StatusCode, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
        }
    }

    /// 400 Bad Request.
    #[must_use]
    pub fn bad_request(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    /// 401 Unauthorized.
    #[must_use]
    pub fn unauthorized(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, code, message)
    }

    /// 403 Forbidden.
    #[must_use]
    pub fn forbidden(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, code, message)
    }

    /// 404 Not Found.
    #[must_use]
    pub fn not_found(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, code, message)
    }

    /// 429 Too Many Requests.
    #[must_use]
    pub fn too_many_requests(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, code, message)
    }

    /// 503 Service Unavailable.
    #[must_use]
    pub fn service_unavailable(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self::new(StatusCode::SERVICE_UNAVAILABLE, code, message)
    }

    /// 500 Internal Server Error.
    #[must_use]
    pub fn internal(message: impl Display) -> Self {
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal_error",
            message.to_string(),
        )
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorResponse {
            error: self.code,
            message: self.message,
        };
        (self.status, Json(body)).into_response()
    }
}

impl From<AuthError> for ApiError {
    fn from(err: AuthError) -> Self {
        match err {
            AuthError::InvalidToken(message) => Self::unauthorized("invalid_token", message),
            AuthError::WrongScope { expected, got } => Self::forbidden(
                "wrong_scope",
                format!(
                    "token scope {} is not allowed; required {}",
                    got.as_str(),
                    expected.as_str()
                ),
            ),
            AuthError::MissingEndpoint => {
                Self::forbidden("missing_endpoint", "token is not bound to an endpoint")
            }
            AuthError::EndpointMismatch { expected, got } => Self::forbidden(
                "endpoint_forbidden",
                format!("token is bound to endpoint {got}, not {expected}"),
            ),
            AuthError::CellMismatch { expected, got } => Self::forbidden(
                "cell_forbidden",
                format!("token is bound to cell {got}, not {expected}"),
            ),
            AuthError::JwksUnavailable(message) => {
                Self::service_unavailable("jwks_unavailable", message)
            }
            AuthError::Crypto(message) => Self::internal(format!("auth: {message}")),
        }
    }
}

impl From<StoreError> for ApiError {
    fn from(err: StoreError) -> Self {
        tracing::error!(error = %err, "store operation failed");
        Self::internal("state store failure")
    }
}

impl From<relay_proto::ProtoError> for ApiError {
    fn from(err: relay_proto::ProtoError) -> Self {
        Self::bad_request("invalid_request", err.to_string())
    }
}

/// Extracts the Bearer token from the `Authorization` header.
///
/// # Errors
/// Returns a 401 [`ApiError`] when the header is missing or malformed.
pub fn bearer_token(headers: &axum::http::HeaderMap) -> Result<&str, ApiError> {
    let value = headers
        .get(axum::http::header::AUTHORIZATION)
        .ok_or_else(|| {
            ApiError::unauthorized("missing_token", "Authorization header is required")
        })?;
    let text = value.to_str().map_err(|_| {
        ApiError::unauthorized("invalid_token", "Authorization header is not valid UTF-8")
    })?;
    text.strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|token| !token.is_empty())
        .ok_or_else(|| {
            ApiError::unauthorized("invalid_token", "expected Authorization: Bearer <token>")
        })
}

/// Parses an optional JSON request body, returning `T::default()` for empty bodies.
///
/// # Errors
/// Returns a 400 [`ApiError`] when the body is non-empty and not valid JSON.
pub fn parse_optional_json<T>(body: &[u8]) -> Result<T, ApiError>
where
    T: serde::de::DeserializeOwned + Default,
{
    if body.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice(body)
        .map_err(|err| ApiError::bad_request("invalid_request", err.to_string()))
}
