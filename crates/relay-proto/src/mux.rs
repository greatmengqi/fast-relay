//! Binary framing for the E2EE single-splice multiplexer (`mux_v1`).
//!
//! Mux frames are encrypted inside E2EE records and are never visible to the
//! Cell. Every encoded frame fits inside one [`crate::protocol::MAX_PLAINTEXT_CHUNK_BYTES`]
//! plaintext chunk so it can be sealed into a single ChaCha20-Poly1305 record.

use crate::ProtoError;
use crate::protocol::MAX_PLAINTEXT_CHUNK_BYTES;

/// Fixed mux frame header: kind (1) + stream id (4) + arg (4) + payload len (4).
pub const MUX_HEADER_BYTES: usize = 13;
/// Maximum encoded size of one mux frame (must fit a single E2EE plaintext chunk).
pub const MAX_MUX_FRAME_BYTES: usize = MAX_PLAINTEXT_CHUNK_BYTES;
/// Maximum data payload carried by one `Data` frame.
pub const MAX_MUX_DATA_PAYLOAD_BYTES: usize = MAX_MUX_FRAME_BYTES - MUX_HEADER_BYTES;
/// Initial per-stream flow-control window in bytes.
pub const INITIAL_STREAM_WINDOW_BYTES: u32 = 256 * 1024;
/// Bytes consumed by a receiver before it sends a `WindowUpdate`.
pub const WINDOW_UPDATE_THRESHOLD_BYTES: u32 = INITIAL_STREAM_WINDOW_BYTES / 2;
/// Default maximum number of concurrently open logical streams per session.
pub const DEFAULT_MAX_CONCURRENT_STREAMS: usize = 128;

const KIND_OPEN: u8 = 1;
const KIND_DATA: u8 = 2;
const KIND_FIN: u8 = 3;
const KIND_RESET: u8 = 4;
const KIND_WINDOW_UPDATE: u8 = 5;
const KIND_GOAWAY: u8 = 6;

/// Reason carried by a `Reset` frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResetCode {
    /// The stream was cancelled locally (for example dropped before completion).
    Cancelled = 0,
    /// Protocol violation on a single stream.
    ProtocolError = 1,
    /// The peer exceeded the stream flow-control window.
    FlowControlError = 2,
    /// The configured concurrent stream limit was reached.
    StreamLimitExceeded = 3,
    /// The mux session is closing or has closed.
    SessionClosed = 4,
    /// The host failed to establish the backing target connection.
    InternalError = 5,
}

impl ResetCode {
    /// Numeric wire representation.
    #[must_use]
    pub const fn as_u32(self) -> u32 {
        match self {
            Self::Cancelled => 0,
            Self::ProtocolError => 1,
            Self::FlowControlError => 2,
            Self::StreamLimitExceeded => 3,
            Self::SessionClosed => 4,
            Self::InternalError => 5,
        }
    }

    /// Parses a numeric wire representation.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidFrame`] for unknown reset codes.
    pub fn from_u32(value: u32) -> Result<Self, ProtoError> {
        match value {
            0 => Ok(Self::Cancelled),
            1 => Ok(Self::ProtocolError),
            2 => Ok(Self::FlowControlError),
            3 => Ok(Self::StreamLimitExceeded),
            4 => Ok(Self::SessionClosed),
            5 => Ok(Self::InternalError),
            other => Err(ProtoError::InvalidFrame(format!(
                "unknown mux reset code {other}"
            ))),
        }
    }
}

/// One multiplexing control or data frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuxFrame {
    /// Client → host: open logical stream `stream_id`.
    Open {
        /// Logical stream identifier (non-zero).
        stream_id: u32,
    },
    /// Bidirectional stream payload.
    Data {
        /// Logical stream identifier (non-zero).
        stream_id: u32,
        /// Data bytes, at most [`MAX_MUX_DATA_PAYLOAD_BYTES`].
        payload: Vec<u8>,
    },
    /// Sender finished its write half (half-close).
    Fin {
        /// Logical stream identifier (non-zero).
        stream_id: u32,
    },
    /// Abort one logical stream without affecting others.
    Reset {
        /// Logical stream identifier (non-zero).
        stream_id: u32,
        /// Why the stream was reset.
        code: ResetCode,
    },
    /// Grant additional send credit on one stream.
    WindowUpdate {
        /// Logical stream identifier (non-zero).
        stream_id: u32,
        /// Additional bytes the peer may send.
        increment: u32,
    },
    /// Session is draining and will not accept new streams.
    GoAway {
        /// Highest peer-initiated stream id accepted by the sender.
        last_stream_id: u32,
    },
}

impl MuxFrame {
    /// Returns the stream id the frame applies to (`0` for `GoAway`).
    #[must_use]
    pub const fn stream_id(&self) -> u32 {
        match self {
            Self::Open { stream_id }
            | Self::Data { stream_id, .. }
            | Self::Fin { stream_id }
            | Self::Reset { stream_id, .. }
            | Self::WindowUpdate { stream_id, .. } => *stream_id,
            Self::GoAway { .. } => 0,
        }
    }

    fn kind(&self) -> u8 {
        match self {
            Self::Open { .. } => KIND_OPEN,
            Self::Data { .. } => KIND_DATA,
            Self::Fin { .. } => KIND_FIN,
            Self::Reset { .. } => KIND_RESET,
            Self::WindowUpdate { .. } => KIND_WINDOW_UPDATE,
            Self::GoAway { .. } => KIND_GOAWAY,
        }
    }

    fn arg(&self) -> u32 {
        match self {
            Self::Open { .. } | Self::Data { .. } | Self::Fin { .. } => 0,
            Self::Reset { code, .. } => code.as_u32(),
            Self::WindowUpdate { increment, .. } => *increment,
            Self::GoAway { last_stream_id } => *last_stream_id,
        }
    }

    fn payload(&self) -> &[u8] {
        match self {
            Self::Data { payload, .. } => payload,
            Self::Open { .. }
            | Self::Fin { .. }
            | Self::Reset { .. }
            | Self::WindowUpdate { .. }
            | Self::GoAway { .. } => &[],
        }
    }

    fn validate(&self) -> Result<(), ProtoError> {
        let stream_id = self.stream_id();
        if let Self::GoAway { .. } = self {
            return Ok(());
        }
        if stream_id == 0 {
            return Err(ProtoError::InvalidFrame(
                "mux frame stream_id must be non-zero".to_owned(),
            ));
        }
        match self {
            Self::Data { payload, .. } => {
                if payload.is_empty() {
                    return Err(ProtoError::InvalidFrame(
                        "mux data frame must carry a non-empty payload".to_owned(),
                    ));
                }
                if payload.len() > MAX_MUX_DATA_PAYLOAD_BYTES {
                    return Err(ProtoError::InvalidFrame(format!(
                        "mux data payload {} exceeds {MAX_MUX_DATA_PAYLOAD_BYTES}",
                        payload.len()
                    )));
                }
                Ok(())
            }
            Self::WindowUpdate { increment, .. } => {
                if *increment == 0 {
                    return Err(ProtoError::InvalidFrame(
                        "mux window update increment must be non-zero".to_owned(),
                    ));
                }
                Ok(())
            }
            Self::Open { .. } | Self::Fin { .. } | Self::Reset { .. } => Ok(()),
            Self::GoAway { .. } => Ok(()),
        }
    }

    /// Encodes the frame into its binary representation.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidFrame`] when the frame violates framing
    /// limits or carries an invalid stream id/argument.
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        self.validate()?;
        let payload = self.payload();
        let payload_len = u32::try_from(payload.len()).map_err(|_| {
            ProtoError::InvalidFrame(format!("mux payload {} exceeds u32", payload.len()))
        })?;
        let mut bytes = Vec::with_capacity(MUX_HEADER_BYTES.saturating_add(payload.len()));
        bytes.push(self.kind());
        bytes.extend_from_slice(&self.stream_id().to_be_bytes());
        bytes.extend_from_slice(&self.arg().to_be_bytes());
        bytes.extend_from_slice(&payload_len.to_be_bytes());
        bytes.extend_from_slice(payload);
        if bytes.len() > MAX_MUX_FRAME_BYTES {
            return Err(ProtoError::InvalidFrame(format!(
                "encoded mux frame {} exceeds {MAX_MUX_FRAME_BYTES}",
                bytes.len()
            )));
        }
        Ok(bytes)
    }

    /// Decodes exactly one mux frame from `bytes`.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidFrame`] when the frame is truncated,
    /// oversized, has trailing bytes, uses an unknown kind or violates field
    /// invariants.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        if bytes.len() < MUX_HEADER_BYTES {
            return Err(ProtoError::InvalidFrame(format!(
                "mux frame of {} bytes is shorter than the {MUX_HEADER_BYTES} byte header",
                bytes.len()
            )));
        }
        if bytes.len() > MAX_MUX_FRAME_BYTES {
            return Err(ProtoError::InvalidFrame(format!(
                "mux frame of {} bytes exceeds {MAX_MUX_FRAME_BYTES}",
                bytes.len()
            )));
        }
        let kind = *bytes
            .first()
            .ok_or_else(|| ProtoError::InvalidFrame("mux frame is empty".to_owned()))?;
        let stream_id = read_u32(bytes, 1)?;
        let arg = read_u32(bytes, 5)?;
        let payload_len = read_u32(bytes, 9)?;
        let payload = bytes.get(MUX_HEADER_BYTES..).ok_or_else(|| {
            ProtoError::InvalidFrame("mux frame payload offset out of range".to_owned())
        })?;
        let actual_payload_len = u32::try_from(payload.len()).map_err(|_| {
            ProtoError::InvalidFrame(format!("mux payload {} exceeds u32", payload.len()))
        })?;
        if actual_payload_len != payload_len {
            return Err(ProtoError::InvalidFrame(format!(
                "mux payload length mismatch: header says {payload_len}, got {actual_payload_len}"
            )));
        }
        let frame = match kind {
            KIND_OPEN => {
                require_empty_controls(stream_id, arg, payload, "open")?;
                Self::Open { stream_id }
            }
            KIND_DATA => {
                if arg != 0 {
                    return Err(ProtoError::InvalidFrame(
                        "mux data frame arg must be zero".to_owned(),
                    ));
                }
                Self::Data {
                    stream_id,
                    payload: payload.to_vec(),
                }
            }
            KIND_FIN => {
                require_empty_controls(stream_id, arg, payload, "fin")?;
                Self::Fin { stream_id }
            }
            KIND_RESET => {
                require_control_payload(stream_id, payload, "reset")?;
                Self::Reset {
                    stream_id,
                    code: ResetCode::from_u32(arg)?,
                }
            }
            KIND_WINDOW_UPDATE => {
                require_control_payload(stream_id, payload, "window_update")?;
                Self::WindowUpdate {
                    stream_id,
                    increment: arg,
                }
            }
            KIND_GOAWAY => {
                if stream_id != 0 || !payload.is_empty() {
                    return Err(ProtoError::InvalidFrame(
                        "mux goaway must use stream_id 0 and an empty payload".to_owned(),
                    ));
                }
                Self::GoAway {
                    last_stream_id: arg,
                }
            }
            other => {
                return Err(ProtoError::InvalidFrame(format!(
                    "unknown mux frame kind {other}"
                )));
            }
        };
        frame.validate()?;
        Ok(frame)
    }
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, ProtoError> {
    let end = offset
        .checked_add(4)
        .ok_or_else(|| ProtoError::InvalidFrame("mux header offset overflow".to_owned()))?;
    let raw: [u8; 4] = bytes
        .get(offset..end)
        .ok_or_else(|| ProtoError::InvalidFrame("mux frame header is truncated".to_owned()))?
        .try_into()
        .map_err(|_| ProtoError::InvalidFrame("mux header field must be 4 bytes".to_owned()))?;
    Ok(u32::from_be_bytes(raw))
}

fn require_control_payload(stream_id: u32, payload: &[u8], kind: &str) -> Result<(), ProtoError> {
    if stream_id == 0 {
        return Err(ProtoError::InvalidFrame(format!(
            "mux {kind} stream_id must be non-zero"
        )));
    }
    if !payload.is_empty() {
        return Err(ProtoError::InvalidFrame(format!(
            "mux {kind} frame must not carry a payload"
        )));
    }
    Ok(())
}

fn require_empty_controls(
    stream_id: u32,
    arg: u32,
    payload: &[u8],
    kind: &str,
) -> Result<(), ProtoError> {
    require_control_payload(stream_id, payload, kind)?;
    if arg != 0 {
        return Err(ProtoError::InvalidFrame(format!(
            "mux {kind} frame arg must be zero"
        )));
    }
    Ok(())
}

#[cfg(test)]
#[path = "test/mux.rs"]
mod tests;
