#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pretty_assertions::assert_eq;

use super::*;

const fn ms(value: u64) -> Duration {
    Duration::from_millis(value)
}

fn readiness(grace: Duration) -> Arc<Readiness> {
    Arc::new(Readiness::new(ReadinessSettings {
        timeout: ms(1_500),
        cache: ms(1_000),
        grace,
    }))
}

/// A dependency that never answers, counting how often it was asked.
async fn hung(probes: Arc<AtomicUsize>) -> bool {
    probes.fetch_add(1, Ordering::SeqCst);
    std::future::pending().await
}

async fn answering(probes: Arc<AtomicUsize>, healthy: bool) -> bool {
    probes.fetch_add(1, Ordering::SeqCst);
    healthy
}

#[tokio::test(start_paused = true)]
async fn probes_that_arrive_while_the_dependency_hangs_share_one_verdict_and_one_wait() {
    let readiness = readiness(Duration::ZERO);
    let probes = Arc::new(AtomicUsize::new(0));
    let started = Instant::now();
    let waiting: Vec<_> = (0..20)
        .map(|_| {
            let (readiness, probes) = (Arc::clone(&readiness), Arc::clone(&probes));
            tokio::spawn(async move { readiness.check(|| hung(probes)).await })
        })
        .collect();
    for waiter in waiting {
        assert!(!waiter.await.unwrap());
    }
    // Twenty callers waited for one probe, not for twenty in a row.
    assert_eq!(probes.load(Ordering::SeqCst), 1);
    assert_eq!(started.elapsed(), ms(1_500));

    // The verdict was stamped when the probe finished, so it is still fresh now.
    assert!(!readiness.check(|| hung(Arc::clone(&probes))).await);
    assert_eq!(probes.load(Ordering::SeqCst), 1);
    assert_eq!(started.elapsed(), ms(1_500));
}

#[tokio::test(start_paused = true)]
async fn a_verdict_is_reused_for_the_cache_window_and_probed_again_after_it() {
    let readiness = readiness(Duration::ZERO);
    let probes = Arc::new(AtomicUsize::new(0));
    assert!(
        readiness
            .check(|| answering(Arc::clone(&probes), true))
            .await
    );
    tokio::time::advance(ms(999)).await;
    assert!(
        readiness
            .check(|| answering(Arc::clone(&probes), false))
            .await,
        "a fresh verdict was discarded"
    );
    assert_eq!(probes.load(Ordering::SeqCst), 1);

    tokio::time::advance(ms(2)).await;
    assert!(
        !readiness
            .check(|| answering(Arc::clone(&probes), false))
            .await
    );
    assert_eq!(probes.load(Ordering::SeqCst), 2);
    // It recovers as soon as the dependency does.
    tokio::time::advance(ms(1_001)).await;
    assert!(
        readiness
            .check(|| answering(Arc::clone(&probes), true))
            .await
    );
}

#[tokio::test(start_paused = true)]
async fn a_failing_dependency_stays_ready_only_for_the_grace_after_its_last_success() {
    let readiness = readiness(ms(5_000));
    let probes = Arc::new(AtomicUsize::new(0));
    assert!(
        readiness
            .check(|| answering(Arc::clone(&probes), true))
            .await
    );

    tokio::time::advance(ms(3_000)).await;
    assert!(
        readiness
            .check(|| answering(Arc::clone(&probes), false))
            .await,
        "the grace was not applied"
    );
    tokio::time::advance(ms(3_000)).await;
    assert!(
        !readiness
            .check(|| answering(Arc::clone(&probes), false))
            .await,
        "the grace never ended"
    );

    // A dependency that was never healthy gets no grace at all.
    let never = self::readiness(ms(5_000));
    assert!(!never.check(|| answering(Arc::clone(&probes), false)).await);
}
