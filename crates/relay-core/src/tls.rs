//! Rustls provider initialization.
//!
//! `rustls 0.23` requires a process-wide crypto provider before any
//! `ClientConfig::builder()` call. We install the `aws_lc_rs` provider exactly
//! once via `std::sync::Once`.

use std::sync::Once;

static PROVIDER_INIT: Once = Once::new();

/// Installs the `aws_lc_rs` rustls crypto provider once per process.
pub fn init_crypto_provider() {
    PROVIDER_INIT.call_once(|| {
        let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_init_is_safe() {
        init_crypto_provider();
        init_crypto_provider();
        assert!(rustls::crypto::CryptoProvider::get_default().is_some());
    }
}
