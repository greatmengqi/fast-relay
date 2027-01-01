#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;

#[test]
fn repeated_init_is_safe() {
    init_crypto_provider();
    init_crypto_provider();
    assert!(rustls::crypto::CryptoProvider::get_default().is_some());
}
