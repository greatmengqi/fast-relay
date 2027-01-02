#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;

#[test]
fn round_trips_bytes_and_accepts_uppercase() {
    let bytes = [0x00, 0x0f, 0xa5, 0xff];
    assert_eq!(encode(&bytes), "000fa5ff");
    assert_eq!(decode("000FA5ff").unwrap(), bytes);
    assert_eq!(decode_array::<4>("000fa5ff").unwrap(), bytes);
}

#[test]
fn rejects_odd_length_bad_digits_and_wrong_size() {
    assert!(decode("abc").is_err());
    assert!(decode("zz").is_err());
    assert!(decode_array::<4>("00ff").is_err());
}
