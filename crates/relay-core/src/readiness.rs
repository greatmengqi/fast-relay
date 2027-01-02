//! Readiness that stays cheap and honest when a dependency is down.
//!
//! One probe runs at a time under its own short deadline; concurrent callers
//! share its verdict. The verdict is stamped when the probe *finishes*, so the
//! callers that waited for a slow, failing probe get that answer instead of
//! each running another one.

use std::future::Future;
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use tokio::time::Instant;

/// Timing of a readiness probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReadinessSettings {
    /// Deadline of one probe.
    pub timeout: Duration,
    /// How long a verdict is reused.
    pub cache: Duration,
    /// How long a failing dependency still counts as ready after its last success.
    pub grace: Duration,
}

#[derive(Debug, Clone, Copy, Default)]
struct Verdict {
    ready: bool,
    decided_at: Option<Instant>,
    last_success_at: Option<Instant>,
}

/// Cached, single-flight readiness of one dependency.
#[derive(Debug)]
pub struct Readiness {
    settings: ReadinessSettings,
    verdict: Mutex<Verdict>,
    probing: tokio::sync::Mutex<()>,
}

impl Readiness {
    /// Creates a probe cache with no verdict yet.
    #[must_use]
    pub fn new(settings: ReadinessSettings) -> Self {
        Self {
            settings,
            verdict: Mutex::new(Verdict::default()),
            probing: tokio::sync::Mutex::new(()),
        }
    }

    fn fresh(&self) -> Option<bool> {
        let verdict = *self.verdict.lock().unwrap_or_else(PoisonError::into_inner);
        verdict
            .decided_at
            .filter(|at| at.elapsed() < self.settings.cache)
            .map(|_| verdict.ready)
    }

    /// Returns the cached verdict, or runs `probe` (at most one at a time).
    pub async fn check<F, Fut>(&self, probe: F) -> bool
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = bool>,
    {
        if let Some(ready) = self.fresh() {
            return ready;
        }
        let _single = self.probing.lock().await;
        // Whoever held the lock just finished a probe: use its verdict.
        if let Some(ready) = self.fresh() {
            return ready;
        }
        let healthy = tokio::time::timeout(self.settings.timeout, probe())
            .await
            .unwrap_or(false);
        let mut verdict = self.verdict.lock().unwrap_or_else(PoisonError::into_inner);
        let now = Instant::now();
        if healthy {
            verdict.last_success_at = Some(now);
        }
        verdict.ready = healthy
            || verdict
                .last_success_at
                .is_some_and(|at| now.duration_since(at) < self.settings.grace);
        verdict.decided_at = Some(now);
        verdict.ready
    }
}

#[cfg(test)]
#[path = "test/readiness.rs"]
mod tests;
