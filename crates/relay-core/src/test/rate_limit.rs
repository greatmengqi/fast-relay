#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use axum::http::HeaderValue;
use pretty_assertions::assert_eq;

use super::*;
use crate::config::{List, Role};
use crate::ingress::{IngressClaim, sign_ingress_header};

fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}

fn trusted(blocks: &[&str]) -> Vec<TrustedProxy> {
    blocks
        .iter()
        .map(|block| TrustedProxy::parse(block).unwrap())
        .collect()
}

fn forwarded(values: &[&'static str]) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for value in values {
        headers.append("x-forwarded-for", HeaderValue::from_static(value));
    }
    headers
}

fn charged(peer: &str, chain: &[&'static str], proxies: &[&str]) -> IpAddr {
    client_ip_from_parts(ip(peer), &forwarded(chain), &trusted(proxies))
}

#[test]
fn trusted_proxy_parses_ip_and_cidr_and_matches_by_family() {
    let v4 = TrustedProxy::parse("10.0.0.0/8").unwrap();
    assert!(v4.matches(ip("10.20.30.40")));
    assert!(!v4.matches(ip("11.0.0.1")));
    let narrow = TrustedProxy::parse("34.96.0.0/20").unwrap();
    assert!(narrow.matches(ip("34.96.15.255")));
    assert!(!narrow.matches(ip("34.96.16.0")));

    let v6 = TrustedProxy::parse("2001:db8::/32").unwrap();
    assert!(v6.matches(ip("2001:DB8:ffff::1")));
    assert!(!v6.matches(ip("2001:db9::1")));
    // An IPv4-mapped IPv6 address is not the IPv4 address it wraps.
    assert!(!narrow.matches(ip("::ffff:34.96.0.1")));
    assert!(!v6.matches(ip("32.1.13.184")));

    assert!(
        TrustedProxy::parse("127.0.0.1")
            .unwrap()
            .matches(ip("127.0.0.1"))
    );
    assert!(
        !TrustedProxy::parse("127.0.0.1")
            .unwrap()
            .matches(ip("127.0.0.2"))
    );
    assert!(
        TrustedProxy::parse("0.0.0.0/0")
            .unwrap()
            .matches(ip("203.0.113.9"))
    );
    assert!(
        TrustedProxy::parse("::/0")
            .unwrap()
            .matches(ip("2001:db8::1"))
    );
    for bad in [
        "",
        "400.0.0.1/8",
        "10.0.0.1/33",
        "2001:db8::/129",
        "34.96.0.0/x",
        "1.2.3",
        "1::2::3",
        "g::1",
        "10.0.0.0/-1",
    ] {
        assert!(TrustedProxy::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn xff_is_only_honored_from_a_trusted_proxy_and_walked_right_to_left() {
    let proxies = ["10.0.0.0/8", "192.168.0.0/16"];
    let chain = ["203.0.113.9, 10.1.1.1, 192.168.1.5"];
    assert_eq!(charged("10.0.0.2", &chain, &proxies), ip("203.0.113.9"));
    // An untrusted peer is the client, whatever it claims.
    assert_eq!(
        charged("198.51.100.7", &chain, &proxies),
        ip("198.51.100.7")
    );
    // The entry nearest to us that is not ours is the client; what is left of it is the client's own text.
    assert_eq!(
        charged("10.0.0.2", &["1.1.1.1, 203.0.113.9, 10.1.1.1"], &proxies),
        ip("203.0.113.9")
    );
    // Every entry is one of our proxies: the outermost of them is charged.
    assert_eq!(
        charged("10.0.0.2", &["10.9.9.9, 192.168.1.5"], &proxies),
        ip("10.9.9.9")
    );
    assert_eq!(charged("10.0.0.2", &[], &proxies), ip("10.0.0.2"));
    assert_eq!(
        charged("10.0.0.2", &["not-an-ip"], &proxies),
        ip("10.0.0.2")
    );
}

#[test]
fn text_a_client_wrote_on_the_left_never_moves_the_charge_onto_the_proxy() {
    let proxies = ["10.0.0.0/8"];
    for chain in [
        "x, 203.0.113.9",
        "not-an-ip, , 203.0.113.9",
        "10.0.0.2, 203.0.113.9",
        "203.0.113.9",
    ] {
        assert_eq!(
            charged("10.0.0.2", &[chain], &proxies),
            ip("203.0.113.9"),
            "{chain:?}"
        );
    }
    // A client cannot name a proxy of ours to be charged as it either.
    assert_eq!(
        charged("10.0.0.2", &["10.0.0.9, 198.51.100.1"], &proxies),
        ip("198.51.100.1")
    );
}

#[test]
fn several_header_lines_form_one_chain_and_entries_may_carry_ports() {
    let proxies = ["10.0.0.0/8"];
    assert_eq!(
        charged(
            "10.0.0.2",
            &["1.1.1.1", "203.0.113.9", "10.1.1.1"],
            &proxies
        ),
        ip("203.0.113.9")
    );
    assert_eq!(
        charged("10.0.0.2", &["203.0.113.9:4711, 10.1.1.1:80"], &proxies),
        ip("203.0.113.9")
    );
    assert_eq!(
        charged("10.0.0.2", &["[2001:db8::9]:4711"], &proxies),
        ip("2001:db8::9")
    );
    assert_eq!(
        charged("10.0.0.2", &[" 203.0.113.9 ,10.1.1.1 "], &proxies),
        ip("203.0.113.9")
    );
    // A trusted proxy that wrote something unreadable is charged itself.
    assert_eq!(
        charged("10.0.0.2", &["203.0.113.9, garbage, 10.1.1.1"], &proxies),
        ip("10.1.1.1")
    );
}

#[test]
fn readiness_and_static_paths_are_exempt() {
    let exempt = [
        "/",
        "/healthz",
        "/readyz",
        "/metrics",
        "/v1/cells/heartbeat",
        "/v1/internal/leases/verify",
        "/v1/internal/revoke",
        "/v1/jwks.json",
        "/ui",
        "/ui/assets/app.js",
    ];
    for path in exempt {
        assert!(is_exempt_path(path), "{path}");
    }
    for path in [
        "/v1/resolve",
        "/v1/assign",
        "/v1/control",
        "/v1/splice",
        "/v1/admin/status",
        "/uix",
        "/v1/internalx",
        "/healthz/extra",
    ] {
        assert!(!is_exempt_path(path), "{path}");
    }
}

fn state(config: &ServerConfig) -> RateLimitState {
    RateLimitState::new(config, Arc::new(Metrics::new(Role::Combined.as_str())))
}

#[test]
fn a_verified_ingress_header_names_the_client_and_an_unverified_one_is_ignored() {
    const SECRET: &str = "ingress-secret-0123456789abcdef-0123";
    let config = ServerConfig {
        trusted_proxies: List(vec!["10.0.0.0/8".into()]),
        ingress_secrets: List(vec![SECRET.into()]),
        ..ServerConfig::default()
    };
    let state = state(&config);
    let claim = IngressClaim {
        name: "front".into(),
        origin: "https://relay.example".into(),
        client_ip: ip("198.51.100.7"),
    };
    let mut headers = forwarded(&["203.0.113.9"]);
    let signed = sign_ingress_header(SECRET, &claim, relay_proto::now_unix_ms());
    headers.insert(
        relay_proto::headers::INGRESS,
        HeaderValue::from_str(&signed).unwrap(),
    );
    // Verified: the signed address wins, from any peer.
    assert_eq!(
        state.client_ip(ip("192.0.2.1"), &headers),
        ip("198.51.100.7")
    );

    let forged = sign_ingress_header(
        "another-secret-0123456789abcdef-0123",
        &claim,
        relay_proto::now_unix_ms(),
    );
    headers.insert(
        relay_proto::headers::INGRESS,
        HeaderValue::from_str(&forged).unwrap(),
    );
    // Not verified: exactly as if the header were absent.
    assert_eq!(state.client_ip(ip("192.0.2.1"), &headers), ip("192.0.2.1"));
    assert_eq!(state.client_ip(ip("10.0.0.2"), &headers), ip("203.0.113.9"));
}

#[test]
fn each_address_has_its_own_bucket_and_the_global_bucket_covers_everyone() {
    let one = std::num::NonZeroU32::MIN;
    let two = std::num::NonZeroU32::new(2).unwrap();
    let config = ServerConfig {
        rate_limit_per_ip_per_second: one,
        rate_limit_per_ip_burst: two,
        rate_limit_global_per_second: one,
        rate_limit_global_burst: std::num::NonZeroU32::new(5).unwrap(),
        ..ServerConfig::default()
    };
    let state = state(&config);
    let (first, second) = (ip("203.0.113.1"), ip("203.0.113.2"));
    assert!(state.per_ip.check_key(&first).is_ok());
    assert!(state.per_ip.check_key(&first).is_ok());
    assert!(
        state.per_ip.check_key(&first).is_err(),
        "the burst of one address was not enforced"
    );
    assert!(
        state.per_ip.check_key(&second).is_ok(),
        "one address used up another's allowance"
    );

    let allowed = (0..10).filter(|_| state.global.check().is_ok()).count();
    assert_eq!(allowed, 5);
    state.forget_idle();
}
