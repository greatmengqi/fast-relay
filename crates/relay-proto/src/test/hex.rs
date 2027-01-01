#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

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
