//! Lightweight Prometheus text metrics and ciphertext traffic observation.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum number of relayed ciphertext frames retained for observation.
const OBSERVED_FRAMES: usize = 64;

/// Atomic counters rendered on `GET /metrics` in Prometheus text format.
#[derive(Debug, Default)]
pub struct Metrics {
    /// Active host Control WebSocket connections.
    pub controls: AtomicU64,
    /// Total host Control registrations.
    pub controls_total: AtomicU64,
    /// Active splices currently relaying ciphertext.
    pub splices: AtomicU64,
    /// Total splices that reached the relay state.
    pub splices_total: AtomicU64,
    /// Total ciphertext bytes blindly forwarded by Cells.
    pub splice_bytes_relayed_total: AtomicU64,
    /// Total revocation operations processed.
    pub revocations_total: AtomicU64,
    /// Total in-flight splices kicked by revocations.
    pub kicked_splices_total: AtomicU64,
    /// Total resolve requests served by the Director.
    pub resolve_total: AtomicU64,
    /// Total Cell heartbeats accepted by the Director.
    pub heartbeats_total: AtomicU64,
    /// Total drain operations processed.
    pub drains_total: AtomicU64,
    /// Total splices that timed out waiting for the host.
    pub host_timeouts_total: AtomicU64,
}

impl Metrics {
    /// Increments a counter by one.
    pub fn inc(counter: &AtomicU64) {
        counter.fetch_add(1, Ordering::Relaxed);
    }

    /// Adds `delta` to a counter.
    pub fn add(counter: &AtomicU64, delta: u64) {
        counter.fetch_add(delta, Ordering::Relaxed);
    }

    /// Decrements a gauge without underflowing.
    pub fn dec(gauge: &AtomicU64) {
        let _ = gauge.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| {
            Some(v.saturating_sub(1))
        });
    }

    /// Renders all metrics in Prometheus text exposition format.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        let entries: [(&str, &str, u64); 11] = [
            (
                "fast_relay_controls",
                "gauge",
                self.controls.load(Ordering::Relaxed),
            ),
            (
                "fast_relay_controls_total",
                "counter",
                self.controls_total.load(Ordering::Relaxed),
            ),
            (
                "fast_relay_splices",
                "gauge",
                self.splices.load(Ordering::Relaxed),
            ),
            (
                "fast_relay_splices_total",
                "counter",
                self.splices_total.load(Ordering::Relaxed),
            ),
            (
                "fast_relay_splice_bytes_relayed_total",
                "counter",
                self.splice_bytes_relayed_total.load(Ordering::Relaxed),
            ),
            (
                "fast_relay_revocations_total",
                "counter",
                self.revocations_total.load(Ordering::Relaxed),
            ),
            (
                "fast_relay_kicked_splices_total",
                "counter",
                self.kicked_splices_total.load(Ordering::Relaxed),
            ),
            (
                "fast_relay_resolve_total",
                "counter",
                self.resolve_total.load(Ordering::Relaxed),
            ),
            (
                "fast_relay_heartbeats_total",
                "counter",
                self.heartbeats_total.load(Ordering::Relaxed),
            ),
            (
                "fast_relay_drains_total",
                "counter",
                self.drains_total.load(Ordering::Relaxed),
            ),
            (
                "fast_relay_host_timeouts_total",
                "counter",
                self.host_timeouts_total.load(Ordering::Relaxed),
            ),
        ];
        for (name, kind, value) in entries {
            out.push_str(&format!("# TYPE {name} {kind}\n{name} {value}\n"));
        }
        out
    }
}

/// Snapshot of recently observed ciphertext frames on a Cell.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrafficSnapshot {
    /// Most recent blindly relayed ciphertext frames (bounded).
    pub frames: Vec<Vec<u8>>,
    /// Total ciphertext bytes relayed since process start.
    pub total_bytes: u64,
}

/// Bounded observer of blindly forwarded ciphertext frames.
///
/// Cells only ever see ciphertext records; keeping the last frames makes the
/// blind-relay property directly testable without exposing plaintext anywhere.
#[derive(Debug, Default)]
pub struct TrafficObserver {
    frames: Mutex<VecDeque<Vec<u8>>>,
    total_bytes: AtomicU64,
}

impl TrafficObserver {
    /// Records one relayed frame and updates the byte counter.
    pub fn record(&self, frame: &[u8]) {
        Self::record_bytes(&self.total_bytes, frame.len());
        let mut frames = match self.frames.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if frames.len() >= OBSERVED_FRAMES {
            frames.pop_front();
        }
        frames.push_back(frame.to_vec());
    }

    fn record_bytes(total: &AtomicU64, len: usize) {
        total.fetch_add(u64::try_from(len).unwrap_or(u64::MAX), Ordering::Relaxed);
    }

    /// Returns a snapshot of the observed frames.
    #[must_use]
    pub fn snapshot(&self) -> TrafficSnapshot {
        let frames = match self.frames.lock() {
            Ok(guard) => guard.iter().cloned().collect(),
            Err(poisoned) => poisoned.into_inner().iter().cloned().collect(),
        };
        TrafficSnapshot {
            frames,
            total_bytes: self.total_bytes.load(Ordering::Relaxed),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn renders_prometheus_text() {
        let metrics = Metrics::default();
        Metrics::add(&metrics.splice_bytes_relayed_total, 42);
        let text = metrics.render();
        assert!(text.contains("# TYPE fast_relay_splice_bytes_relayed_total counter"));
        assert!(text.contains("fast_relay_splice_bytes_relayed_total 42"));
        assert!(text.contains("fast_relay_controls"));
        assert!(text.contains("fast_relay_splices"));
        assert!(text.contains("fast_relay_revocations_total"));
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
}
