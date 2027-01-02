#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;

fn origins(list: &[&str]) -> Vec<String> {
    list.iter().map(|origin| (*origin).to_owned()).collect()
}

#[test]
fn only_exact_configured_origins_are_allowed() {
    let cors = CorsConfig::new(&origins(&[
        "https://console.example",
        "http://localhost:5173/",
        " tauri://localhost ",
    ]))
    .unwrap();
    assert!(cors.is_enabled());
    for allowed in [
        "https://console.example",
        "https://console.example/",
        "http://localhost:5173",
        "tauri://localhost",
    ] {
        assert!(cors.allows(allowed), "{allowed}");
    }
    let refused = [
        "https://console.example.evil.test",
        "https://evil.test/https://console.example",
        "http://console.example",
        "https://console.example:8443",
        "http://localhost:5174",
        "https://CONSOLE.example",
        "null",
        "",
    ];
    for origin in refused {
        assert!(!cors.allows(origin), "{origin}");
    }
}

#[test]
fn no_configured_origin_means_no_cors_at_all() {
    let cors = CorsConfig::new(&origins(&["", "  "])).unwrap();
    assert!(!cors.is_enabled());
    assert!(!cors.allows("https://console.example"));
    assert_eq!(cors, CorsConfig::default());
}

#[test]
fn a_wildcard_or_a_malformed_origin_is_a_configuration_error() {
    let rejected = [
        "*",
        "https://*.example",
        "console.example",
        "https://",
        "://console.example",
        "https://console.example/path",
        "https://user@console.example",
        "https://console.example?x=1",
        "1http://console.example",
        "https://console .example",
    ];
    for origin in rejected {
        let error = CorsConfig::new(&origins(&["https://ok.example", origin])).unwrap_err();
        assert!(matches!(error, CoreError::Config(_)), "{origin}: {error}");
    }
}
