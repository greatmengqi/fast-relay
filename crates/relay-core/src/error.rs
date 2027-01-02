//! Error types of the control and data plane.

use axum::Json;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use relay_proto::{ErrorResponse, ProtoError};
use relay_store::{AdmissionError, PairingError, StoreError};

use crate::auth::AuthError;

/// Errors that stop a server from starting or running.
#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    /// A setting is missing, malformed, out of range or contradicts another.
    #[error("configuration error: {0}")]
    Config(String),
    /// Filesystem or socket error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// The authoritative store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Key material or token handling failed.
    #[error(transparent)]
    Auth(#[from] AuthError),
    /// The HTTP client could not be built.
    #[error("http client error: {0}")]
    Http(#[from] reqwest::Error),
    /// A protocol value was invalid.
    #[error(transparent)]
    Proto(#[from] ProtoError),
}

/// An HTTP error answer: status, stable code, message and an optional retry hint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApiError {
    /// HTTP status.
    pub status: StatusCode,
    /// Stable machine-readable code.
    pub code: &'static str,
    /// Human readable message. Never contains credentials.
    pub message: String,
    /// Seconds after which the caller may try again.
    pub retry_after_secs: Option<u32>,
}

impl ApiError {
    /// Builds an error answer.
    pub fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
            retry_after_secs: None,
        }
    }

    /// 400.
    pub fn bad_request(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, code, message)
    }

    /// 401.
    pub fn unauthorized(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, code, message)
    }

    /// 403.
    pub fn forbidden(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::FORBIDDEN, code, message)
    }

    /// 404.
    pub fn not_found(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, code, message)
    }

    /// 409.
    pub fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, code, message)
    }

    /// 429.
    pub fn too_many_requests(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(StatusCode::TOO_MANY_REQUESTS, code, message)
    }

    /// 503 with a retry hint: the caller did nothing wrong and should come back.
    pub fn unavailable(
        code: &'static str,
        message: impl Into<String>,
        retry_after_secs: u32,
    ) -> Self {
        Self {
            retry_after_secs: Some(retry_after_secs),
            ..Self::new(StatusCode::SERVICE_UNAVAILABLE, code, message)
        }
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = ErrorResponse {
            error: self.code.to_owned(),
            message: self.message,
        };
        let mut response = (self.status, Json(body)).into_response();
        if let Some(seconds) = self.retry_after_secs {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from(seconds));
        }
        response
    }
}

/// How long a caller is told to wait when the store is briefly unavailable.
pub const STORE_RETRY_AFTER_SECS: u32 = 2;

impl From<StoreError> for ApiError {
    fn from(error: StoreError) -> Self {
        if error.is_transient() {
            // The detail stays in the log: driver messages can name tables and hosts.
            tracing::warn!(error = %error, "store temporarily unavailable");
            return Self::unavailable(
                "store_unavailable",
                "state store is temporarily unavailable",
                STORE_RETRY_AFTER_SECS,
            );
        }
        match error {
            StoreError::Admission(refusal) => {
                let status = match refusal {
                    AdmissionError::InvalidAttempt
                    | AdmissionError::FingerprintRequired
                    | AdmissionError::IncompleteMembership => StatusCode::BAD_REQUEST,
                    AdmissionError::CellNotFound => StatusCode::NOT_FOUND,
                    AdmissionError::MembershipMismatch
                    | AdmissionError::GenerationMismatch
                    | AdmissionError::AttemptMismatch
                    | AdmissionError::LegacyReenable
                    | AdmissionError::MembershipDrift
                    | AdmissionError::BoundaryActive
                    | AdmissionError::BoundaryRequired
                    | AdmissionError::CellExists => StatusCode::CONFLICT,
                };
                Self::new(status, "admission_refused", refusal.to_string())
            }
            StoreError::CellNotAdmitted(cell) => Self::forbidden(
                "cell_not_admitted",
                format!("cell {cell:?} is not admitted"),
            ),
            StoreError::Pairing(refusal) => match refusal {
                PairingError::InviteUnavailable => {
                    Self::unauthorized("invalid_invite", refusal.to_string())
                }
                PairingError::Unauthorized => {
                    Self::unauthorized("invalid_resume", refusal.to_string())
                }
                PairingError::HostPubkeyConflict => {
                    Self::conflict("host_pubkey_conflict", refusal.to_string())
                }
                PairingError::HostPubkeyMismatch => {
                    Self::conflict("host_pubkey_mismatch", refusal.to_string())
                }
                PairingError::InvalidRequest(_) => {
                    Self::bad_request("invalid_pairing_request", refusal.to_string())
                }
            },
            other @ (StoreError::Database(_)
            | StoreError::Migration(_)
            | StoreError::Io(_)
            | StoreError::Config(_)
            | StoreError::Corrupt(_)) => {
                tracing::error!(error = %other, "store failure");
                Self::new(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "internal_error",
                    "internal error",
                )
            }
        }
    }
}

impl From<ProtoError> for ApiError {
    fn from(error: ProtoError) -> Self {
        Self::bad_request("invalid_request", error.to_string())
    }
}

impl From<AuthError> for ApiError {
    fn from(error: AuthError) -> Self {
        let message = error.to_string();
        match error {
            AuthError::Missing => Self::unauthorized("missing_token", message),
            AuthError::Malformed(_) | AuthError::InvalidSignature | AuthError::WrongIssuer => {
                Self::unauthorized("invalid_token", message)
            }
            AuthError::Expired => Self::unauthorized("token_expired", message),
            AuthError::Revoked => Self::unauthorized("token_revoked", message),
            AuthError::UnknownKey => Self::unauthorized("unknown_key", message),
            AuthError::WrongScope { .. } => Self::forbidden("wrong_scope", message),
            AuthError::EndpointMismatch => Self::forbidden("endpoint_mismatch", message),
            AuthError::WrongCell => Self::forbidden("wrong_cell", message),
            // Nothing was decided about the credential; the caller must not treat this as a refusal.
            AuthError::KeysUnavailable => Self::unavailable("keys_unavailable", message, 1),
            AuthError::Key(_) => Self::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal_error",
                "internal error",
            ),
        }
    }
}
