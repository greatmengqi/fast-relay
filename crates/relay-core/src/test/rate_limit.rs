#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use super::*;
use axum::http::HeaderValue;

#[test]
fn trusted_proxy_parses_ip_and_cidr() {
    let v4 = TrustedProxy::parse("10.0.0.0/8").expect("v4 cidr");
    assert!(v4.matches("10.20.30.40".parse().expect("ip")));
    assert!(!v4.matches("11.0.0.1".parse().expect("ip")));

    let v6 = TrustedProxy::parse("2001:db8::/32").expect("v6 cidr");
    assert!(v6.matches("2001:db8::1".parse().expect("ip")));
    assert!(!v6.matches("2001:db9::1".parse().expect("ip")));

    assert!(
        TrustedProxy::parse("127.0.0.1")
            .expect("single ip")
            .matches("127.0.0.1".parse().expect("ip"))
    );
    assert!(TrustedProxy::parse("400.0.0.1/8").is_err());
    assert!(TrustedProxy::parse("10.0.0.1/33").is_err());
    assert!(TrustedProxy::parse("").is_err());
}

#[test]
fn xff_is_only_honored_from_trusted_proxy_and_walked_right_to_left() {
    let trusted = vec![
        TrustedProxy::parse("10.0.0.0/8").expect("proxy cidr"),
        TrustedProxy::parse("192.168.0.0/16").expect("proxy cidr"),
    ];
    let mut headers = HeaderMap::new();
    headers.insert(
        "x-forwarded-for",
        HeaderValue::from_static("203.0.113.9, 10.1.1.1, 192.168.1.5"),
    );
    let client = client_ip_from_parts(
        "10.0.0.2".parse().expect("peer"),
        &headers,
        trusted.as_slice(),
    );
    assert_eq!(client, "203.0.113.9".parse::<IpAddr>().expect("client"));

    let untrusted_peer = "198.51.100.7".parse().expect("peer");
    assert_eq!(
        client_ip_from_parts(untrusted_peer, &headers, trusted.as_slice()),
        untrusted_peer
    );

    let mut malformed = HeaderMap::new();
    malformed.insert("x-forwarded-for", HeaderValue::from_static("not-an-ip"));
    assert_eq!(
        client_ip_from_parts(
            "10.0.0.2".parse().expect("peer"),
            &malformed,
            trusted.as_slice()
        ),
        "10.0.0.2".parse::<IpAddr>().expect("peer")
    );
}

#[test]
fn readiness_and_static_paths_are_exempt() {
    for path in [
        "/",
        "/healthz",
        "/readyz",
        "/metrics",
        "/v1/cells/heartbeat",
        "/v1/internal/leases/verify",
        "/v1/jwks.json",
        "/ui",
        "/ui/assets/app.js",
    ] {
        assert!(is_internal_or_observability_path(path), "path={path}");
    }
    assert!(!is_internal_or_observability_path("/v1/resolve"));
    assert!(!is_internal_or_observability_path("/v1/assign"));
}
