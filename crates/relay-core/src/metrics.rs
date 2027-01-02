//! Prometheus metrics.
//!
//! Every label value comes from a fixed set. Nothing a peer sends (reasons,
//! endpoint ids, addresses, tokens) ever becomes a label.

use std::time::Duration;

use prometheus_client::encoding::EncodeLabelSet;
use prometheus_client::encoding::text::encode;
use prometheus_client::metrics::counter::Counter;
use prometheus_client::metrics::family::Family;
use prometheus_client::metrics::gauge::Gauge;
use prometheus_client::metrics::histogram::{Histogram, exponential_buckets};
use prometheus_client::registry::Registry;

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct RoleLabel {
    role: &'static str,
}

#[derive(Clone, Debug, Hash, PartialEq, Eq, EncodeLabelSet)]
struct KindLabel {
    kind: &'static str,
}

/// Which limiter rejected a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateLimitScope {
    /// Per-client-address limiter.
    Ip,
    /// Process-wide limiter.
    Global,
}

/// How a TLS handshake ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TlsHandshakeEnd {
    /// The connection is being served.
    Completed,
    /// The peer sent something that is not a valid handshake.
    Failed,
    /// The peer did not finish in time.
    TimedOut,
}

/// Why a Control handshake stopped short of a seat.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandshakeEnd {
    /// The host took its seat.
    Seated,
    /// The host's clock disagrees with the Cell's.
    ClockSkew,
    /// The host dialled an origin the Cell does not answer for.
    OriginMismatch,
    /// The host's proof did not verify.
    ProofRefused,
    /// The host stopped answering.
    Timeout,
    /// The host's placement moved on.
    EpochStale,
    /// A protocol violation.
    Protocol,
    /// The relay could not seat the host right now.
    Unavailable,
    /// Anything else.
    Other,
}

impl HandshakeEnd {
    /// Maps the reason a host gave for closing during the handshake onto the
    /// fixed set. The text is never recorded.
    #[must_use]
    pub fn classify_close_reason(reason: &str) -> Self {
        let has = |needle: &str| reason.contains(needle);
        if has("clock_skew") || has("not_yet_valid") || has("expired") {
            Self::ClockSkew
        } else if has("origin_mismatch") {
            Self::OriginMismatch
        } else if has("invalid_host_proof") || has("proof_refused") {
            Self::ProofRefused
        } else {
            Self::Other
        }
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Seated => "seated",
            Self::ClockSkew => "clock_skew",
            Self::OriginMismatch => "origin_mismatch",
            Self::ProofRefused => "proof_refused",
            Self::Timeout => "timeout",
            Self::EpochStale => "epoch_stale",
            Self::Protocol => "protocol",
            Self::Unavailable => "unavailable",
            Self::Other => "other",
        }
    }
}

/// Metrics served on `GET /metrics`.
#[derive(Debug)]
pub struct Metrics {
    role: RoleLabel,
    registry: Registry,
    controls: Gauge,
    splices: Gauge,
    queued_bytes: Gauge,
    splices_created: Family<RoleLabel, Counter>,
    splice_bytes_relayed: Counter,
    splice_ends: Family<KindLabel, Counter>,
    revocations: Family<RoleLabel, Counter>,
    kicked_splices: Family<RoleLabel, Counter>,
    revoke_unconfirmed: Counter,
    resolve: Family<RoleLabel, Counter>,
    resolve_duration_seconds: Histogram,
    assigns: Family<KindLabel, Counter>,
    heartbeats: Family<RoleLabel, Counter>,
    drains: Family<RoleLabel, Counter>,
    host_timeouts: Family<RoleLabel, Counter>,
    rate_limited: Family<KindLabel, Counter>,
    tls_handshakes: Family<KindLabel, Counter>,
    control_handshakes: Family<KindLabel, Counter>,
    auth_expiry: Family<KindLabel, Counter>,
}

impl Metrics {
    /// Creates a registry for a server running as `role`.
    #[must_use]
    pub fn new(role: &'static str) -> Self {
        let mut registry = Registry::default();
        macro_rules! metric {
            ($name:literal, $help:literal, $value:expr) => {{
                let metric = $value;
                registry.register($name, $help, metric.clone());
                metric
            }};
        }
        Self {
            role: RoleLabel { role },
            controls: metric!(
                "fast_relay_controls",
                "Seated host Control connections",
                Gauge::default()
            ),
            splices: metric!(
                "fast_relay_splices",
                "Splice slots currently held",
                Gauge::default()
            ),
            queued_bytes: metric!(
                "fast_relay_splice_queued_bytes",
                "Ciphertext bytes queued across all splices",
                Gauge::default()
            ),
            splices_created: metric!(
                "fast_relay_splices_created",
                "Splices that started relaying",
                Family::default()
            ),
            splice_bytes_relayed: metric!(
                "fast_relay_splice_bytes_relayed",
                "Ciphertext bytes forwarded",
                Counter::default()
            ),
            splice_ends: metric!(
                "fast_relay_splice_ends",
                "Splices ended, by cause",
                Family::default()
            ),
            revocations: metric!(
                "fast_relay_revocations",
                "Revocation requests processed by the Director",
                Family::default()
            ),
            kicked_splices: metric!(
                "fast_relay_kicked_splices",
                "Splices a Cell closed for a revocation",
                Family::default()
            ),
            revoke_unconfirmed: metric!(
                "fast_relay_revoke_unconfirmed_cells",
                "Cells that did not confirm a pushed revocation in time",
                Counter::default()
            ),
            resolve: metric!(
                "fast_relay_resolve",
                "Resolve requests answered with a lease",
                Family::default()
            ),
            resolve_duration_seconds: metric!(
                "fast_relay_resolve_duration_seconds",
                "Resolve latency in seconds",
                Histogram::new(exponential_buckets(0.0005, 2.0, 12))
            ),
            assigns: metric!(
                "fast_relay_assigns",
                "Host placements, by outcome",
                Family::default()
            ),
            heartbeats: metric!(
                "fast_relay_heartbeats",
                "Cell heartbeats accepted",
                Family::default()
            ),
            drains: metric!(
                "fast_relay_drains",
                "Drain and undrain requests processed by the Director",
                Family::default()
            ),
            host_timeouts: metric!(
                "fast_relay_host_timeouts",
                "Splices whose host did not join in time",
                Family::default()
            ),
            rate_limited: metric!(
                "fast_relay_rate_limited",
                "Requests rejected by a rate limiter",
                Family::default()
            ),
            tls_handshakes: metric!(
                "fast_relay_tls_handshakes",
                "TLS handshakes, by outcome",
                Family::default()
            ),
            control_handshakes: metric!(
                "fast_relay_control_handshakes",
                "Control handshakes, by outcome",
                Family::default()
            ),
            auth_expiry: metric!(
                "fast_relay_control_auth_expiry",
                "Seats held or closed after their credential expired",
                Family::default()
            ),
            registry,
        }
    }

    fn kind(&self, family: &Family<KindLabel, Counter>, kind: &'static str) {
        family.get_or_create(&KindLabel { kind }).inc();
    }

    /// A host took a seat.
    pub fn record_control_opened(&self) {
        self.controls.inc();
    }

    /// A seat ended.
    pub fn record_control_closed(&self) {
        self.controls.dec();
    }

    /// A Control handshake ended.
    pub fn record_control_handshake(&self, end: HandshakeEnd) {
        self.kind(&self.control_handshakes, end.as_str());
    }

    /// A seat's expired credential was held, rescued, or closed.
    pub fn record_auth_expiry(&self, event: &'static str) {
        self.kind(&self.auth_expiry, event);
    }

    /// A splice slot was reserved or given back.
    pub fn set_splice_slots(&self, held: u64) {
        self.splices.set(i64::try_from(held).unwrap_or(i64::MAX));
    }

    /// A splice started relaying.
    pub fn record_splice_started(&self) {
        self.splices_created.get_or_create(&self.role).inc();
    }

    /// A splice ended for `cause`.
    pub fn record_splice_end(&self, cause: &'static str) {
        self.kind(&self.splice_ends, cause);
    }

    /// Ciphertext was forwarded.
    pub fn add_splice_bytes(&self, bytes: u64) {
        self.splice_bytes_relayed.inc_by(bytes);
    }

    /// Bytes queued across all splices changed.
    pub fn set_queued_bytes(&self, bytes: u64) {
        self.queued_bytes
            .set(i64::try_from(bytes).unwrap_or(i64::MAX));
    }

    /// A revocation was processed.
    pub fn record_revocation(&self) {
        self.revocations.get_or_create(&self.role).inc();
    }

    /// Splices were closed by a revocation.
    pub fn add_kicked_splices(&self, count: u64) {
        self.kicked_splices.get_or_create(&self.role).inc_by(count);
    }

    /// Cells did not confirm a pushed revocation in time.
    pub fn add_revoke_unconfirmed(&self, cells: u64) {
        self.revoke_unconfirmed.inc_by(cells);
    }

    /// A resolve was answered with a lease.
    pub fn record_resolve(&self, elapsed: Duration) {
        self.resolve.get_or_create(&self.role).inc();
        self.resolve_duration_seconds.observe(elapsed.as_secs_f64());
    }

    /// A host placement ended with `outcome`.
    pub fn record_assign(&self, outcome: &'static str) {
        self.kind(&self.assigns, outcome);
    }

    /// A heartbeat was accepted.
    pub fn record_heartbeat(&self) {
        self.heartbeats.get_or_create(&self.role).inc();
    }

    /// A drain request was processed.
    pub fn record_drain(&self) {
        self.drains.get_or_create(&self.role).inc();
    }

    /// A host did not join a splice in time.
    pub fn record_host_timeout(&self) {
        self.host_timeouts.get_or_create(&self.role).inc();
    }

    /// A request was rejected by a rate limiter.
    pub fn record_rate_limited(&self, scope: RateLimitScope) {
        let scope = match scope {
            RateLimitScope::Ip => "ip",
            RateLimitScope::Global => "global",
        };
        self.rate_limited
            .get_or_create(&KindLabel { kind: scope })
            .inc();
    }

    /// A TLS handshake ended.
    pub fn record_tls_handshake(&self, end: TlsHandshakeEnd) {
        let end = match end {
            TlsHandshakeEnd::Completed => "completed",
            TlsHandshakeEnd::Failed => "failed",
            TlsHandshakeEnd::TimedOut => "timed_out",
        };
        self.kind(&self.tls_handshakes, end);
    }

    /// Renders the registry in Prometheus text format.
    #[must_use]
    pub fn render(&self) -> String {
        let mut out = String::new();
        if let Err(error) = encode(&mut out, &self.registry) {
            tracing::error!(error = %error, "failed to encode metrics");
        }
        out
    }
}

#[cfg(test)]
#[path = "test/metrics.rs"]
mod tests;
