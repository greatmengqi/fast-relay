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
fn renders_prometheus_text() {
    let metrics = Metrics::default();
    metrics.add_splice_bytes(42);
    metrics.record_revocation("director");
    metrics.record_rate_limited(RateLimitScope::Ip);
    metrics.record_resolve("director", Duration::from_millis(2));
    let text = metrics.render();
    assert!(text.contains("# TYPE fast_relay_splice_bytes_relayed counter"));
    assert!(text.contains("fast_relay_splice_bytes_relayed_total 42"));
    assert!(text.contains("# TYPE fast_relay_controls gauge"));
    assert!(text.contains("fast_relay_controls 0"));
    assert!(text.contains("fast_relay_splices 0"));
    assert!(text.contains("fast_relay_revocations_total{role=\"director\"} 1"));
    assert!(text.contains("fast_relay_rate_limited_total{scope=\"ip\"} 1"));
    assert!(text.contains("fast_relay_resolve_total{role=\"director\"} 1"));
    assert!(text.contains("fast_relay_resolve_duration_seconds_bucket"));
    assert!(text.contains("fast_relay_resolve_duration_seconds_sum"));
}

#[test]
fn observer_is_bounded() {
    let observer = TrafficObserver::default();
    for i in 0..(OBSERVED_FRAMES + 5) {
        observer.record(&[u8::try_from(i % 256).unwrap()]);
    }
    let snapshot = observer.snapshot();
    assert_eq!(snapshot.frames.len(), OBSERVED_FRAMES);
    assert_eq!(snapshot.total_bytes, (OBSERVED_FRAMES + 5) as u64);
}
