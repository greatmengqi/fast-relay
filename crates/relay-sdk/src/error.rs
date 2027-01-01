//! SDK error types.

use relay_proto::ProtoError;

/// Errors returned by the fast-relay SDK.
#[derive(Debug, thiserror::Error)]
pub enum SdkError {
    /// Protocol payload or frame error.
    #[error("protocol error: {0}")]
    Proto(#[from] ProtoError),
    /// WebSocket transport error.
    #[error("websocket error: {0}")]
    Ws(#[from] tokio_tungstenite::tungstenite::Error),
    /// HTTP client error.
    #[error("http error: {0}")]
    Http(#[from] reqwest::Error),
    /// JSON serialization error.
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    /// TCP or filesystem IO error.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Symmetric or asymmetric crypto failure.
    #[error("crypto error: {0}")]
    Crypto(String),
    /// E2EE handshake validation failure.
    #[error("handshake failed: {0}")]
    Handshake(String),
    /// The host static identity key did not match the dialer's pin.
    #[error("host identity mismatch: expected {expected}, got {actual}")]
    HostKeyMismatch {
        /// Expected lowercase hex public key.
        expected: String,
        /// Observed lowercase hex public key.
        actual: String,
    },
    /// Non-2xx HTTP response from the Director or Cell.
    #[error("http status {status}: {body}")]
    HttpStatus {
        /// HTTP status code.
        status: u16,
        /// Raw response body, usually a JSON `ErrorResponse`.
        body: String,
    },
    /// The splice WebSocket closed with a non-normal close code.
    #[error("connection closed: code={code} reason={reason}")]
    Closed {
        /// WebSocket close code.
        code: u16,
        /// WebSocket close reason.
        reason: String,
    },
    /// An operation timed out.
    #[error("timeout waiting for {0}")]
    Timeout(&'static str),
    /// An unexpected WebSocket frame arrived.
    #[error("unexpected frame: {0}")]
    UnexpectedFrame(String),
    /// The remote peer reported an explicit protocol error.
    #[error("remote error: code={code} message={message}")]
    Remote {
        /// Stable remote error code.
        code: String,
        /// Human readable message.
        message: String,
    },
    /// A background task failed or was cancelled.
    #[error("background task failed: {0}")]
    Join(String),
    /// Multiplexing protocol or session error.
    #[error("mux error: {0}")]
    Mux(String),
    /// The configured concurrent stream limit was reached.
    #[error("stream limit exceeded: max {limit} concurrent streams")]
    StreamLimitExceeded {
        /// Configured maximum number of concurrent streams.
        limit: usize,
    },
}

impl SdkError {
    /// Returns the HTTP status code when the failure came from an HTTP response.
    #[must_use]
    pub const fn http_status(&self) -> Option<u16> {
        match self {
            Self::HttpStatus { status, .. } => Some(*status),
            Self::Proto(_)
            | Self::Ws(_)
            | Self::Http(_)
            | Self::Json(_)
            | Self::Io(_)
            | Self::Crypto(_)
            | Self::Handshake(_)
            | Self::HostKeyMismatch { .. }
            | Self::Closed { .. }
            | Self::Timeout(_)
            | Self::UnexpectedFrame(_)
            | Self::Remote { .. }
            | Self::Join(_)
            | Self::Mux(_)
            | Self::StreamLimitExceeded { .. } => None,
        }
    }
}
