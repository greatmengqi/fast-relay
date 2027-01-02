//! Dependency-free hex codec used for handshake messages, public keys and random ids.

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
/// Returns [`ProtoError::InvalidHex`] for odd lengths or non-hex characters.
pub fn decode(input: &str) -> Result<Vec<u8>, ProtoError> {
    let raw = input.as_bytes();
    if !raw.len().is_multiple_of(2) {
        return Err(ProtoError::InvalidHex("odd number of hex digits".into()));
    }
    raw.chunks_exact(2)
        .map(|pair| match pair {
            [hi, lo] => Ok((nibble(*hi)? << 4) | nibble(*lo)?),
            _ => Err(ProtoError::InvalidHex("odd number of hex digits".into())),
        })
        .collect()
}

/// Decodes exactly `N` bytes of hexadecimal.
///
/// # Errors
/// Returns [`ProtoError::InvalidHex`] when the input is not `2 * N` hex digits.
pub fn decode_array<const N: usize>(input: &str) -> Result<[u8; N], ProtoError> {
    let raw = decode(input)?;
    let len = raw.len();
    raw.try_into()
        .map_err(|_| ProtoError::InvalidHex(format!("expected {N} bytes, got {len}")))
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
