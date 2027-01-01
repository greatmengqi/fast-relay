//! Small dependency-free hex codec used for handshake public keys and random ids.

use crate::ProtoError;

const HEX_DIGITS: &[u8; 16] = b"0123456789abcdef";

/// Encodes bytes as lowercase hexadecimal.
#[must_use]
pub fn encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(char::from(HEX_DIGITS[usize::from(byte >> 4)]));
        out.push(char::from(HEX_DIGITS[usize::from(byte & 0x0f)]));
    }
    out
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
        let hi = nibble(pair[0])?;
        let lo = nibble(pair[1])?;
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
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn roundtrip() {
        let bytes = [0x00, 0x0f, 0xa5, 0xff];
        let encoded = encode(&bytes);
        assert_eq!(encoded, "000fa5ff");
        assert_eq!(decode(&encoded).unwrap(), bytes);
        assert_eq!(decode("000FA5FF").unwrap(), bytes);
    }

    #[test]
    fn rejects_malformed_input() {
        assert!(decode("abc").is_err());
        assert!(decode("zz").is_err());
    }
}
