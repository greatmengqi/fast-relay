#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use pretty_assertions::assert_eq;

use super::*;

/// Value of the sample whose line starts with `name` (including its labels).
fn sample(rendered: &str, name: &str) -> Option<String> {
    rendered.lines().find_map(|line| {
        line.strip_prefix(name)
            .and_then(|rest| rest.strip_prefix(' '))
            .map(str::to_owned)
    })
}

#[test]
fn a_host_closing_during_the_handshake_is_counted_from_a_fixed_set_whatever_it_wrote() {
    let cases = [
        (
            "invalid host challenge: clock_skew",
            HandshakeEnd::ClockSkew,
        ),
        ("challenge not_yet_valid", HandshakeEnd::ClockSkew),
        ("challenge expired", HandshakeEnd::ClockSkew),
        (
            "invalid host challenge: origin_mismatch",
            HandshakeEnd::OriginMismatch,
        ),
        ("invalid_host_proof", HandshakeEnd::ProofRefused),
        ("proof_refused", HandshakeEnd::ProofRefused),
        ("invalid host challenge: malformed", HandshakeEnd::Other),
        ("", HandshakeEnd::Other),
        ("kind=\"x\"} 1\nfast_relay_injected 1", HandshakeEnd::Other),
    ];
    for (reason, expected) in cases {
        assert_eq!(
            HandshakeEnd::classify_close_reason(reason),
            expected,
            "{reason:?}"
        );
    }
}

#[test]
fn text_a_peer_sent_never_becomes_a_label() {
    let metrics = Metrics::new("cell");
    let hostile = "evil\"} 999\nfast_relay_injected{x=\"";
    metrics.record_control_handshake(HandshakeEnd::classify_close_reason(hostile));
    let rendered = metrics.render();
    assert!(
        !rendered.contains("evil") && !rendered.contains("injected"),
        "{rendered}"
    );
    assert_eq!(
        sample(
            &rendered,
            "fast_relay_control_handshakes_total{kind=\"other\"}"
        )
        .as_deref(),
        Some("1")
    );
}

#[test]
fn every_recorded_event_shows_up_under_its_own_name_and_label() {
    let metrics = Metrics::new("combined");
    metrics.record_control_opened();
    metrics.record_control_opened();
    metrics.record_control_closed();
    metrics.set_splice_slots(3);
    metrics.set_queued_bytes(4_096);
    metrics.record_splice_started();
    metrics.add_splice_bytes(1_000);
    metrics.add_splice_bytes(24);
    metrics.record_splice_end("revoked");
    metrics.record_splice_end("revoked");
    metrics.record_splice_end("wedged");
    metrics.record_revocation();
    metrics.add_kicked_splices(2);
    metrics.add_revoke_unconfirmed(2);
    metrics.record_resolve(Duration::from_millis(3));
    metrics.record_assign("placed");
    metrics.record_heartbeat();
    metrics.record_drain();
    metrics.record_host_timeout();
    metrics.record_rate_limited(RateLimitScope::Ip);
    metrics.record_rate_limited(RateLimitScope::Global);
    metrics.record_tls_handshake(TlsHandshakeEnd::Completed);
    metrics.record_tls_handshake(TlsHandshakeEnd::TimedOut);
    metrics.record_tls_handshake(TlsHandshakeEnd::Failed);
    metrics.record_control_handshake(HandshakeEnd::Seated);
    metrics.record_auth_expiry("held");

    let rendered = metrics.render();
    let expected = [
        ("fast_relay_controls", "1"),
        ("fast_relay_splices", "3"),
        ("fast_relay_splice_queued_bytes", "4096"),
        ("fast_relay_splices_created_total{role=\"combined\"}", "1"),
        ("fast_relay_splice_bytes_relayed_total", "1024"),
        ("fast_relay_splice_ends_total{kind=\"revoked\"}", "2"),
        ("fast_relay_splice_ends_total{kind=\"wedged\"}", "1"),
        ("fast_relay_revocations_total{role=\"combined\"}", "1"),
        ("fast_relay_kicked_splices_total{role=\"combined\"}", "2"),
        ("fast_relay_revoke_unconfirmed_cells_total", "2"),
        ("fast_relay_resolve_total{role=\"combined\"}", "1"),
        ("fast_relay_resolve_duration_seconds_count", "1"),
        ("fast_relay_assigns_total{kind=\"placed\"}", "1"),
        ("fast_relay_heartbeats_total{role=\"combined\"}", "1"),
        ("fast_relay_drains_total{role=\"combined\"}", "1"),
        ("fast_relay_host_timeouts_total{role=\"combined\"}", "1"),
        ("fast_relay_rate_limited_total{kind=\"ip\"}", "1"),
        ("fast_relay_rate_limited_total{kind=\"global\"}", "1"),
        ("fast_relay_tls_handshakes_total{kind=\"completed\"}", "1"),
        ("fast_relay_tls_handshakes_total{kind=\"timed_out\"}", "1"),
        ("fast_relay_tls_handshakes_total{kind=\"failed\"}", "1"),
        ("fast_relay_control_handshakes_total{kind=\"seated\"}", "1"),
        ("fast_relay_control_auth_expiry_total{kind=\"held\"}", "1"),
    ];
    for (name, value) in expected {
        assert_eq!(
            sample(&rendered, name).as_deref(),
            Some(value),
            "{name}\n{rendered}"
        );
    }
    assert!(rendered.ends_with("# EOF\n"));
}
