//! Binary framing for the E2EE single-splice multiplexer (`mux_v1`).
//!
//! Mux frames travel inside E2EE records and are never visible to a Cell. Every
//! encoded frame fits one [`crate::protocol::MAX_PLAINTEXT_CHUNK_BYTES`] chunk,
//! so it is sealed into exactly one ChaCha20-Poly1305 record.

use crate::ProtoError;
use crate::protocol::MAX_PLAINTEXT_CHUNK_BYTES;

/// Fixed mux frame header: kind (1) + stream id (4) + arg (4) + payload len (4).
pub const MUX_HEADER_BYTES: usize = 13;
/// Maximum encoded size of one mux frame.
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
    /// The stream was cancelled locally.
    Cancelled,
    /// Protocol violation on a single stream.
    ProtocolError,
    /// The peer exceeded the stream flow-control window.
    FlowControlError,
    /// The concurrent stream limit was reached.
    StreamLimitExceeded,
    /// The mux session is closing or has closed.
    SessionClosed,
    /// The host failed to reach its target.
    InternalError,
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
            other => Err(invalid(format!("unknown mux reset code {other}"))),
        }
    }
}

/// One multiplexing control or data frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MuxFrame {
    /// Dialer → host: open logical stream `stream_id`.
    Open {
        /// Logical stream identifier (non-zero).
        stream_id: u32,
    },
    /// Stream payload in either direction.
    Data {
        /// Logical stream identifier (non-zero).
        stream_id: u32,
        /// Data bytes, 1..=[`MAX_MUX_DATA_PAYLOAD_BYTES`].
        payload: Vec<u8>,
    },
    /// The sender finished its write half.
    Fin {
        /// Logical stream identifier (non-zero).
        stream_id: u32,
    },
    /// Abort one logical stream without affecting the others.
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
        /// Additional bytes the peer may send (non-zero).
        increment: u32,
    },
    /// The session is draining and accepts no new streams.
    GoAway {
        /// Highest peer-initiated stream id the sender accepted.
        last_stream_id: u32,
    },
}

impl MuxFrame {
    /// Stream id the frame applies to (`0` for `GoAway`).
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

    const fn header(&self) -> (u8, u32) {
        match self {
            Self::Open { .. } => (KIND_OPEN, 0),
            Self::Data { .. } => (KIND_DATA, 0),
            Self::Fin { .. } => (KIND_FIN, 0),
            Self::Reset { code, .. } => (KIND_RESET, code.as_u32()),
            Self::WindowUpdate { increment, .. } => (KIND_WINDOW_UPDATE, *increment),
            Self::GoAway { last_stream_id } => (KIND_GOAWAY, *last_stream_id),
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
        match self {
            Self::GoAway { .. } => Ok(()),
            Self::Open { stream_id } | Self::Fin { stream_id } | Self::Reset { stream_id, .. } => {
                require_stream(*stream_id)
            }
            Self::Data { stream_id, payload } => {
                require_stream(*stream_id)?;
                if payload.is_empty() || payload.len() > MAX_MUX_DATA_PAYLOAD_BYTES {
                    return Err(invalid(format!(
                        "mux data payload of {} bytes must be 1..={MAX_MUX_DATA_PAYLOAD_BYTES}",
                        payload.len()
                    )));
                }
                Ok(())
            }
            Self::WindowUpdate {
                stream_id,
                increment,
            } => {
                require_stream(*stream_id)?;
                if *increment == 0 {
                    return Err(invalid("mux window update increment must be non-zero"));
                }
                Ok(())
            }
        }
    }

    /// Encodes the frame into its binary representation.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidFrame`] when the frame violates a framing limit.
    pub fn encode(&self) -> Result<Vec<u8>, ProtoError> {
        self.validate()?;
        let (kind, arg) = self.header();
        let payload = self.payload();
        let payload_len =
            u32::try_from(payload.len()).map_err(|_| invalid("mux payload length exceeds u32"))?;
        let mut bytes = Vec::with_capacity(MUX_HEADER_BYTES + payload.len());
        bytes.push(kind);
        bytes.extend_from_slice(&self.stream_id().to_be_bytes());
        bytes.extend_from_slice(&arg.to_be_bytes());
        bytes.extend_from_slice(&payload_len.to_be_bytes());
        bytes.extend_from_slice(payload);
        Ok(bytes)
    }

    /// Decodes exactly one mux frame from `bytes`.
    ///
    /// # Errors
    /// Returns [`ProtoError::InvalidFrame`] when the frame is truncated, oversized,
    /// has trailing bytes, uses an unknown kind or violates a field invariant.
    pub fn decode(bytes: &[u8]) -> Result<Self, ProtoError> {
        if bytes.len() > MAX_MUX_FRAME_BYTES {
            return Err(invalid(format!(
                "mux frame of {} bytes exceeds {MAX_MUX_FRAME_BYTES}",
                bytes.len()
            )));
        }
        let (Some(kind), Some(payload)) = (bytes.first(), bytes.get(MUX_HEADER_BYTES..)) else {
            return Err(invalid(format!(
                "mux frame of {} bytes is shorter than the {MUX_HEADER_BYTES} byte header",
                bytes.len()
            )));
        };
        let stream_id = read_u32(bytes, 1)?;
        let arg = read_u32(bytes, 5)?;
        let declared = read_u32(bytes, 9)?;
        if u32::try_from(payload.len()).ok() != Some(declared) {
            return Err(invalid(format!(
                "mux payload length mismatch: header says {declared}, got {}",
                payload.len()
            )));
        }
        let bare = |frame: Self| {
            if payload.is_empty() {
                Ok(frame)
            } else {
                Err(invalid("mux control frame carries a payload"))
            }
        };
        let zero_arg = |frame: Self| {
            if arg == 0 {
                Ok(frame)
            } else {
                Err(invalid("mux frame arg must be zero"))
            }
        };
        let frame = match *kind {
            KIND_OPEN => bare(zero_arg(Self::Open { stream_id })?)?,
            KIND_DATA => zero_arg(Self::Data {
                stream_id,
                payload: payload.to_vec(),
            })?,
            KIND_FIN => bare(zero_arg(Self::Fin { stream_id })?)?,
            KIND_RESET => bare(Self::Reset {
                stream_id,
                code: ResetCode::from_u32(arg)?,
            })?,
            KIND_WINDOW_UPDATE => bare(Self::WindowUpdate {
                stream_id,
                increment: arg,
            })?,
            KIND_GOAWAY if stream_id == 0 => bare(Self::GoAway {
                last_stream_id: arg,
            })?,
            KIND_GOAWAY => return Err(invalid("mux goaway must use stream_id 0")),
            other => return Err(invalid(format!("unknown mux frame kind {other}"))),
        };
        frame.validate()?;
        Ok(frame)
    }
}

fn invalid(message: impl Into<String>) -> ProtoError {
    ProtoError::InvalidFrame(message.into())
}

fn require_stream(stream_id: u32) -> Result<(), ProtoError> {
    if stream_id == 0 {
        Err(invalid("mux frame stream_id must be non-zero"))
    } else {
        Ok(())
    }
}

fn read_u32(bytes: &[u8], offset: usize) -> Result<u32, ProtoError> {
    bytes
        .get(offset..offset + 4)
        .and_then(|raw| <[u8; 4]>::try_from(raw).ok())
        .map(u32::from_be_bytes)
        .ok_or_else(|| invalid("mux frame header is truncated"))
}

#[cfg(test)]
#[path = "test/mux.rs"]
mod tests;
