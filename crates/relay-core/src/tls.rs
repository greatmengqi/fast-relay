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
        if rustls::crypto::aws_lc_rs::default_provider()
            .install_default()
            .is_err()
        {
            tracing::debug!("rustls crypto provider was already installed");
        }
    });
}

#[cfg(test)]
#[path = "test/tls.rs"]
mod tests;
