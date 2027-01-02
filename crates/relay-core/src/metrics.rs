//! Prometheus metrics and ciphertext traffic observation.

use std::collections::VecDeque;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::Registry;

/// Maximum number of relayed ciphertext frames retained for observation.
const OBSERVED_FRAMES: usize = 64;

/// Label set identifying which relay role emitted a metric.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct RoleLabel {
    role: String,
}

/// Label set identifying which rate limit scope rejected a request.
#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct ScopeLabel {
    scope: &'static str,
}

/// Rate limit scope recorded on `fast_relay_rate_limited_total`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateLimitScope {
    /// Per-client-IP limiter.
    Ip,
    /// Process-wide limiter.
    Global,
}

impl RateLimitScope {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Ip => "ip",
            Self::Global => "global",
        }
    }
}

/// Metrics registered on `GET /metrics` in Prometheus text format.
#[derive(Debug)]
pub struct Metrics {
    registry: Registry,
    controls: Gauge,
    control_registrations: Family<RoleLabel, Counter>,
    splices: Gauge,
    splices_created: Family<RoleLabel, Counter>,
    splice_bytes_relayed: Counter,
    revocations: Family<RoleLabel, Counter>,
    kicked_splices: Family<RoleLabel, Counter>,
    resolve: Family<RoleLabel, Counter>,
    resolve_duration_seconds: Histogram,
    heartbeats: Family<RoleLabel, Counter>,
    drains: Family<RoleLabel, Counter>,
    host_timeouts: Family<RoleLabel, Counter>,
    rate_limited: Family<ScopeLabel, Counter>,
    epoch_fencing_rejections: Family<RoleLabel, Counter>,
    jwks_refresh_failures: Counter,
}

impl Default for Metrics {
    fn default() -> Self {
        Self::new()
    }
}

impl Metrics {
    /// Creates an empty registry with all relay metrics registered.
    #[must_use]
    pub fn new() -> Self {
        let mut registry = Registry::default();
        let controls = Gauge::default();
        registry.register(
            "fast_relay_controls",
            "Active host Control WebSocket connections",
            controls.clone(),
        );
        let control_registrations = Family::<RoleLabel, Counter>::default();
        registry.register(
            "fast_relay_control_registrations",
            "Total host Control registrations",
            control_registrations.clone(),
        );
        let splices = Gauge::default();
        registry.register(
            "fast_relay_splices",
            "Active splices currently relaying ciphertext",
            splices.clone(),
        );
        let splices_created = Family::<RoleLabel, Counter>::default();
        registry.register(
            "fast_relay_splices_created",
            "Total splices that reached the relay state",
            splices_created.clone(),
        );
        let splice_bytes_relayed = Counter::default();
        registry.register(
            "fast_relay_splice_bytes_relayed",
            "Total ciphertext bytes blindly forwarded by Cells",
            splice_bytes_relayed.clone(),
        );
        let revocations = Family::<RoleLabel, Counter>::default();
        registry.register(
            "fast_relay_revocations",
            "Total revocation operations processed",
            revocations.clone(),
        );
        let kicked_splices = Family::<RoleLabel, Counter>::default();
        registry.register(
            "fast_relay_kicked_splices",
            "Total in-flight splices kicked by revocations",
            kicked_splices.clone(),
        );
        let resolve = Family::<RoleLabel, Counter>::default();
        registry.register(
            "fast_relay_resolve",
            "Total resolve requests served by the Director",
            resolve.clone(),
        );
        let resolve_duration_seconds = Histogram::new(exponential_buckets(0.0005, 2.0, 12));
        registry.register(
            "fast_relay_resolve_duration_seconds",
            "Director resolve latency in seconds",
            resolve_duration_seconds.clone(),
        );
        let heartbeats = Family::<RoleLabel, Counter>::default();
        registry.register(
            "fast_relay_heartbeats",
            "Total Cell heartbeats accepted by the Director",
            heartbeats.clone(),
        );
        let drains = Family::<RoleLabel, Counter>::default();
        registry.register(
            "fast_relay_drains",
            "Total drain operations processed",
            drains.clone(),
        );
        let host_timeouts = Family::<RoleLabel, Counter>::default();
        registry.register(
            "fast_relay_host_timeouts",
            "Total splices that timed out waiting for the host",
            host_timeouts.clone(),
        );
        let rate_limited = Family::<ScopeLabel, Counter>::default();
        registry.register(
            "fast_relay_rate_limited",
            "Total requests rejected by pre-auth rate limiting",
            rate_limited.clone(),
        );
        let epoch_fencing_rejections = Family::<RoleLabel, Counter>::default();
        registry.register(
            "fast_relay_epoch_fencing_rejections",
            "Total lease or assignment verifications rejected for stale route epochs",
            epoch_fencing_rejections.clone(),
        );
        let jwks_refresh_failures = Counter::default();
        registry.register(
            "fast_relay_jwks_refresh_failures",
            "Total JWKS refresh or stale-key verification failures observed by Cells",
            jwks_refresh_failures.clone(),
        );
        Self {
            registry,
            controls,
            control_registrations,
            splices,
            splices_created,
            splice_bytes_relayed,
            revocations,
            kicked_splices,
            resolve,
            resolve_duration_seconds,
            heartbeats,
            drains,
            host_timeouts,
            rate_limited,
            epoch_fencing_rejections,
            jwks_refresh_failures,
        }
    }

    fn role(role: &str) -> RoleLabel {
        RoleLabel {
            role: role.to_owned(),
        }
    }

    /// Records a new Control WebSocket registration.
    pub fn record_control_opened(&self, role: &str) {
        self.controls.inc();
        self.control_registrations
            .get_or_create(&Self::role(role))
            .inc();
    }

    /// Records a Control WebSocket closing.
    pub fn record_control_closed(&self) {
        self.controls.dec();
    }

    /// Records a splice entering the relaying state.
    pub fn record_splice_opened(&self, role: &str) {
        self.splices.inc();
        self.splices_created.get_or_create(&Self::role(role)).inc();
    }

    /// Records a splice leaving the relaying state.
    pub fn record_splice_closed(&self) {
        self.splices.dec();
    }

    /// Adds forwarded ciphertext bytes.
    pub fn add_splice_bytes(&self, delta: u64) {
        self.splice_bytes_relayed.inc_by(delta);
    }

    /// Records a processed revocation operation.
    pub fn record_revocation(&self, role: &str) {
        self.revocations.get_or_create(&Self::role(role)).inc();
    }

    /// Adds splices kicked by a revocation.
    pub fn add_kicked_splices(&self, role: &str, delta: u64) {
        self.kicked_splices
            .get_or_create(&Self::role(role))
            .inc_by(delta);
    }

    /// Records a successful resolve request and its latency.
    pub fn record_resolve(&self, role: &str, elapsed: Duration) {
        self.resolve.get_or_create(&Self::role(role)).inc();
        self.resolve_duration_seconds.observe(elapsed.as_secs_f64());
    }

    /// Records an accepted Cell heartbeat.
    pub fn record_heartbeat(&self, role: &str) {
        self.heartbeats.get_or_create(&Self::role(role)).inc();
    }

    /// Records a drain operation.
    pub fn record_drain(&self, role: &str) {
        self.drains.get_or_create(&Self::role(role)).inc();
    }

    /// Records a host wait timeout.
    pub fn record_host_timeout(&self, role: &str) {
        self.host_timeouts.get_or_create(&Self::role(role)).inc();
    }

    /// Records a request rejected by pre-auth rate limiting.
    pub fn record_rate_limited(&self, scope: RateLimitScope) {
        self.rate_limited
            .get_or_create(&ScopeLabel {
                scope: scope.as_str(),
            })
            .inc();
    }

    /// Records a lease verification rejected because its route epoch is stale.
    pub fn record_epoch_fencing_rejection(&self, role: &str) {
        self.epoch_fencing_rejections
            .get_or_create(&Self::role(role))
            .inc();
    }

    /// Records a JWKS refresh or stale-key verification failure.
    pub fn record_jwks_refresh_failure(&self) {
        self.jwks_refresh_failures.inc();
    }

    /// Returns the number of JWKS refresh failures recorded so far.
    #[must_use]
    pub fn jwks_refresh_failures(&self) -> u64 {
        self.jwks_refresh_failures.get()
    }

    /// Renders all metrics in Prometheus/OpenMetrics text exposition format.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        if let Err(err) = encode(&mut out, &self.registry) {
            tracing::error!(error = %err, "failed to encode metrics");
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
#[path = "test/metrics.rs"]
mod tests;
