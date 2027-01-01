//! Small dependency-free hex codec used for handshake public keys and random ids.

use crate::ProtoError;

/// Encodes bytes as lowercase hexadecimal.
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(hex_digit(byte >> 4));
        out.push(hex_digit(byte & 0x0f));
    }
    out
}

fn hex_digit(nibble: u8) -> char {
    if nibble < 10 {
        char::from(b'0' + nibble)
    } else {
        char::from(b'a' + (nibble - 10))
    }
}

/// Decodes a hexadecimal string into raw bytes.
///
/// # Errors
/// Returns [`ProtoError::InvalidHex`] when the input has odd length or contains
/// characters outside `[0-9a-fA-F]`.
pub fn decode(input: &str) -> Result<Vec<u8>, ProtoError> {
    let raw = input.as_bytes();
    if !raw.len().is_multiple_of(2) {
        return Err(ProtoError::InvalidHex("odd number of hex digits".into()));
    }
    let mut out = Vec::with_capacity(raw.len() / 2);
    for pair in raw.chunks_exact(2) {
        let Ok([hi_byte, lo_byte]) = <[u8; 2]>::try_from(pair) else {
            return Err(ProtoError::InvalidHex("odd number of hex digits".into()));
        };
        let hi = nibble(hi_byte)?;
        let lo = nibble(lo_byte)?;
        out.push((hi << 4) | lo);
    }
    Ok(out)
}

fn nibble(byte: u8) -> Result<u8, ProtoError> {
    match byte {
        b'0'..=b'9' => Ok(byte - b'0'),
        b'a'..=b'f' => Ok(byte - b'a' + 10),
        b'A'..=b'F' => Ok(byte - b'A' + 10),
        _ => Err(ProtoError::InvalidHex("invalid hex character".into())),
    }
}

#[cfg(test)]
#[path = "test/hex.rs"]
mod tests;
