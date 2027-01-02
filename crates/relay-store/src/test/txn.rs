#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pretty_assertions::assert_eq;

use super::*;

#[derive(Default)]
struct Fake {
    statements: Mutex<Vec<String>>,
    released: Mutex<Vec<ConnFate>>,
    failures: Mutex<HashMap<String, VecDeque<DbError>>>,
    acquired: AtomicUsize,
    acquire_failure: Mutex<Option<DbError>>,
}

struct FakeConn;

impl Fake {
    fn failing(self, sql: &str, errors: impl IntoIterator<Item = DbError>) -> Self {
        self.failures
            .lock()
            .unwrap()
            .insert(sql.to_owned(), errors.into_iter().collect());
        self
    }

    fn send(&self, sql: &str) -> Result<u64, DbError> {
        self.statements.lock().unwrap().push(sql.to_owned());
        match self
            .failures
            .lock()
            .unwrap()
            .get_mut(sql)
            .and_then(VecDeque::pop_front)
        {
            Some(error) => Err(error),
            None => Ok(1),
        }
    }

    fn statements(&self) -> Vec<String> {
        self.statements.lock().unwrap().clone()
    }

    fn released(&self) -> Vec<ConnFate> {
        self.released.lock().unwrap().clone()
    }
}

impl TxBackend for Fake {
    type Conn = FakeConn;

    async fn acquire(&self) -> Result<FakeConn, DbError> {
        self.acquired.fetch_add(1, Ordering::SeqCst);
        match self.acquire_failure.lock().unwrap().clone() {
            Some(error) => Err(error),
            None => Ok(FakeConn),
        }
    }

    async fn control(&self, _conn: &mut FakeConn, verb: TxVerb) -> Result<(), DbError> {
        let sql = match verb {
            TxVerb::Begin => "BEGIN",
            TxVerb::Commit => "COMMIT",
            TxVerb::Rollback => "ROLLBACK",
        };
        self.send(sql).map(|_| ())
    }

    async fn savepoint(&self, _conn: &mut FakeConn, step: SavepointStep) -> Result<(), DbError> {
        let sql = match step {
            SavepointStep::Open => "SAVEPOINT",
            SavepointStep::Release => "RELEASE",
            SavepointStep::Undo => "UNDO",
        };
        self.send(sql).map(|_| ())
    }

    async fn reset_plans(&self, _conn: &mut FakeConn) {
        self.statements
            .lock()
            .unwrap()
            .push("RESET PLANS".to_owned());
    }

    fn release(&self, _conn: FakeConn, fate: ConnFate) {
        self.released.lock().unwrap().push(fate);
    }
}

fn server(code: &str, class: FailureClass) -> DbError {
    DbError::new(class, Some(code), "injected")
}

/// Future of a transaction whose body borrows the attempt as `$tx` and the backend as `$fake`.
macro_rules! transaction {
    ($fake:ident, $policy:expr, |$tx:ident| $body:expr) => {
        run_transaction(&$fake, &$policy, |mut attempt| {
            let $fake = &$fake;
            let _: &Fake = $fake;
            Box::pin(async move {
                let result = {
                    let $tx = &mut attempt;
                    async { $body }.await
                };
                (attempt, result)
            })
        })
    };
}

macro_rules! transact {
    ($fake:ident, $policy:expr, |$tx:ident| $body:expr) => {
        transaction!($fake, $policy, |$tx| $body).await
    };
}

async fn exec(fake: &Fake, tx: &mut Tx<'_, Fake>, sql: &str) -> Result<u64, DbError> {
    tx.run(async |_conn| fake.send(sql)).await
}

#[tokio::test]
async fn never_commits_after_an_operation_that_caught_the_timeout_and_carried_on() {
    let update = "UPDATE cells SET n = n + 1";
    let fake = Fake::default().failing(update, [DbError::read_timeout()]);
    let outcome = transact!(fake, RetryPolicy::DEFAULT, |tx| {
        assert_eq!(exec(fake, tx, update).await, Err(DbError::read_timeout()));
        // Every later statement on the poisoned transaction fails at once, unsent.
        assert_eq!(
            exec(fake, tx, "SELECT 1").await,
            Err(DbError::read_timeout())
        );
        Ok("carried on")
    });
    assert_eq!(outcome, Err(DbError::read_timeout()));
    assert_eq!(fake.statements(), ["BEGIN", update]);
    assert_eq!(fake.released(), [ConnFate::Destroy]);
    assert_eq!(fake.acquired.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn treats_a_lost_commit_reply_as_an_unknown_outcome_no_rollback_no_retry() {
    let fake = Fake::default().failing("COMMIT", [DbError::read_timeout()]);
    let outcome = transact!(fake, RetryPolicy::DEFAULT, |tx| exec(fake, tx, "SELECT 1")
        .await);
    assert_eq!(outcome, Err(DbError::read_timeout()));
    assert_eq!(fake.statements(), ["BEGIN", "SELECT 1", "COMMIT"]);
    assert_eq!(fake.released(), [ConnFate::Destroy]);
    assert_eq!(fake.acquired.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn hooks_run_once_after_commit_join_savepoints_and_survive_a_panicking_hook() {
    let fake = Fake::default();
    let events = &Arc::new(Mutex::new(Vec::new()));
    let log = |events: &Arc<Mutex<Vec<&'static str>>>, event| {
        let events = Arc::clone(events);
        move || events.lock().unwrap().push(event)
    };
    let outcome = transact!(fake, RetryPolicy::DEFAULT, |tx| {
        tx.after_commit(|| panic!("boom"));
        tx.after_commit(log(events, "outer"));
        let nested = tx.savepoint().await?;
        tx.after_commit(log(events, "nested"));
        tx.settle(nested, Ok(())).await?;
        events.lock().unwrap().push("body");
        Ok(())
    });
    assert_eq!(outcome, Ok(()));
    assert_eq!(*events.lock().unwrap(), ["body", "outer", "nested"]);
    assert_eq!(
        fake.statements(),
        ["BEGIN", "SAVEPOINT", "RELEASE", "COMMIT"]
    );
    assert_eq!(fake.released(), [ConnFate::Reuse]);
}

#[tokio::test]
async fn drops_the_hooks_of_a_retried_attempt() {
    let fake = Fake::default().failing("WRITE", [server("40001", FailureClass::Retryable)]);
    let ran = &Arc::new(Mutex::new(Vec::new()));
    let attempts = &AtomicU32::new(0);
    let outcome = transact!(fake, RetryPolicy::DEFAULT, |tx| {
        let current = attempts.fetch_add(1, Ordering::SeqCst) + 1;
        let ran = Arc::clone(ran);
        tx.after_commit(move || ran.lock().unwrap().push(current));
        exec(fake, tx, "WRITE").await
    });
    assert_eq!(outcome, Ok(1));
    assert_eq!(*ran.lock().unwrap(), [2]);
    assert_eq!(
        fake.statements(),
        ["BEGIN", "WRITE", "ROLLBACK", "BEGIN", "WRITE", "COMMIT"]
    );
    assert_eq!(fake.released(), [ConnFate::Reuse, ConnFate::Reuse]);
}

#[tokio::test]
async fn runs_nothing_when_commit_would_only_roll_back_an_aborted_transaction() {
    let division = server("22012", FailureClass::Fatal);
    let fake = Fake::default().failing("SELECT 1/0", [division.clone()]);
    let ran = &Arc::new(AtomicU32::new(0));
    let outcome = transact!(fake, RetryPolicy::DEFAULT, |tx| {
        let ran = Arc::clone(ran);
        tx.after_commit(move || {
            ran.fetch_add(1, Ordering::SeqCst);
        });
        assert!(exec(fake, tx, "SELECT 1/0").await.is_err());
        Ok(())
    });
    assert_eq!(outcome, Err(division));
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    assert_eq!(fake.statements(), ["BEGIN", "SELECT 1/0", "ROLLBACK"]);
}

#[tokio::test]
async fn a_statement_undone_by_its_savepoint_does_not_abort_or_repeat_the_transaction() {
    let bad_value = server("22P02", FailureClass::Fatal);
    let fake = Fake::default().failing("FIND", [bad_value]);
    let runs = &AtomicU32::new(0);
    let outcome = transact!(fake, RetryPolicy::DEFAULT, |tx| {
        runs.fetch_add(1, Ordering::SeqCst);
        exec(fake, tx, "UPDATE").await?;
        let find = tx.savepoint().await?;
        let found = exec(fake, tx, "FIND").await;
        let step = tx.settle(find, found).await;
        Ok(if step.is_ok() { "ok" } else { "failed" })
    });
    assert_eq!(outcome, Ok("failed"));
    assert_eq!(runs.load(Ordering::SeqCst), 1);
    assert_eq!(
        fake.statements(),
        ["BEGIN", "UPDATE", "SAVEPOINT", "FIND", "UNDO", "COMMIT"]
    );
}

#[tokio::test]
async fn transient_aborts_are_retried_a_bounded_number_of_times() {
    for code in ["40P01", "40001", "55P03"] {
        let abort = || server(code, FailureClass::Retryable);
        let recovering = Fake::default().failing("WRITE", [abort(), abort()]);
        assert_eq!(
            transact!(recovering, RetryPolicy::DEFAULT, |tx| exec(
                recovering, tx, "WRITE"
            )
            .await),
            Ok(1)
        );
        assert_eq!(recovering.acquired.load(Ordering::SeqCst), 3, "{code}");

        let stuck = Fake::default().failing("WRITE", [abort(), abort(), abort(), abort()]);
        assert_eq!(
            transact!(stuck, RetryPolicy::DEFAULT, |tx| exec(stuck, tx, "WRITE")
                .await),
            Err(abort())
        );
        assert_eq!(stuck.acquired.load(Ordering::SeqCst), 3, "{code}");
        assert_eq!(stuck.released(), [ConnFate::Reuse; 3]);
    }
}

#[tokio::test]
async fn conflicts_and_other_failures_are_never_retried() {
    for class in [
        FailureClass::Conflict,
        FailureClass::Fatal,
        FailureClass::Unavailable,
    ] {
        let failure = server("23505", class);
        let fake = Fake::default().failing("WRITE", [failure.clone(), failure.clone()]);
        assert_eq!(
            transact!(fake, RetryPolicy::DEFAULT, |tx| exec(fake, tx, "WRITE")
                .await),
            Err(failure)
        );
        assert_eq!(fake.acquired.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn a_connection_lost_under_a_statement_is_never_retried() {
    let terminated = server("57P01", FailureClass::LostReply);
    let fake = Fake::default().failing("WRITE", [terminated.clone()]);
    assert_eq!(
        transact!(fake, RetryPolicy::DEFAULT, |tx| exec(fake, tx, "WRITE")
            .await),
        Err(terminated)
    );
    assert_eq!(fake.statements(), ["BEGIN", "WRITE"]);
    assert_eq!(fake.released(), [ConnFate::Destroy]);
}

#[tokio::test]
async fn a_stale_plan_resets_plans_and_runs_the_whole_transaction_again() {
    let stale = server("0A000", FailureClass::StalePlan);
    let fake = Fake::default().failing("SELECT size", [stale]);
    let outcome = transact!(fake, RetryPolicy::DEFAULT, |tx| {
        exec(fake, tx, "UPDATE note").await?;
        exec(fake, tx, "SELECT size").await
    });
    assert_eq!(outcome, Ok(1));
    assert_eq!(
        fake.statements(),
        [
            "BEGIN",
            "UPDATE note",
            "SELECT size",
            "RESET PLANS",
            "ROLLBACK",
            "BEGIN",
            "UPDATE note",
            "SELECT size",
            "COMMIT"
        ]
    );
}

#[tokio::test]
async fn a_final_write_that_misses_rolls_back_and_lets_the_caller_keep_reading() {
    let fake = Fake::default();
    let ran = &Arc::new(AtomicU32::new(0));
    let outcome = transact!(fake, RetryPolicy::DEFAULT, |tx| {
        let ran = Arc::clone(ran);
        tx.after_commit(move || {
            ran.fetch_add(1, Ordering::SeqCst);
        });
        exec(fake, tx, "INSERT log").await?;
        let committed = tx
            .commit_with_final_write(async |_conn| {
                fake.statements
                    .lock()
                    .unwrap()
                    .push("UPDATE counter".to_owned());
                Ok(0)
            })
            .await?;
        assert!(!committed);
        // Already rolled back, so this runs outside the aborted transaction.
        exec(fake, tx, "SELECT row").await?;
        Ok("over-cap")
    });
    assert_eq!(outcome, Ok("over-cap"));
    assert_eq!(
        fake.statements(),
        [
            "BEGIN",
            "INSERT log",
            "UPDATE counter",
            "ROLLBACK",
            "SELECT row"
        ]
    );
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    assert_eq!(fake.released(), [ConnFate::Reuse]);
}

#[tokio::test]
async fn a_final_write_that_hits_commits_once_and_refuses_later_statements() {
    let fake = Fake::default();
    let outcome = transact!(fake, RetryPolicy::DEFAULT, |tx| {
        let committed = tx
            .commit_with_final_write(async |_conn| fake.send("UPDATE counter"))
            .await?;
        assert_eq!(
            exec(fake, tx, "SELECT 1").await,
            Err(DbError::already_committed())
        );
        Ok(committed)
    });
    assert_eq!(outcome, Ok(true));
    assert_eq!(fake.statements(), ["BEGIN", "UPDATE counter", "COMMIT"]);
}

#[tokio::test]
async fn a_deadlock_under_the_final_write_retries_and_commits_once() {
    let fake =
        Fake::default().failing("UPDATE counter", [server("40P01", FailureClass::Retryable)]);
    let attempts = &AtomicU32::new(0);
    let outcome = transact!(fake, RetryPolicy::DEFAULT, |tx| {
        attempts.fetch_add(1, Ordering::SeqCst);
        exec(fake, tx, "INSERT log").await?;
        tx.commit_with_final_write(async |_conn| fake.send("UPDATE counter"))
            .await
    });
    assert_eq!(outcome, Ok(true));
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        fake.statements()
            .iter()
            .filter(|sql| *sql == "COMMIT")
            .count(),
        1
    );
}

#[tokio::test]
async fn a_connection_lost_under_the_final_commit_is_an_unknown_outcome() {
    let fake = Fake::default().failing("COMMIT", [server("57P01", FailureClass::LostReply)]);
    let attempts = &AtomicU32::new(0);
    let outcome = transact!(fake, RetryPolicy::DEFAULT, |tx| {
        attempts.fetch_add(1, Ordering::SeqCst);
        tx.commit_with_final_write(async |_conn| fake.send("UPDATE counter"))
            .await
    });
    assert_eq!(outcome.unwrap_err().class, FailureClass::LostReply);
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(fake.released(), [ConnFate::Destroy]);
}

#[tokio::test]
async fn a_cancelled_transaction_destroys_its_connection() {
    let fake = Fake::default();
    let cancelled = tokio::time::timeout(
        std::time::Duration::from_millis(20),
        transaction!(fake, RetryPolicy::DEFAULT, |tx| {
            exec(fake, tx, "UPDATE").await?;
            std::future::pending::<Result<(), DbError>>().await
        }),
    )
    .await;
    assert!(cancelled.is_err());
    assert_eq!(fake.statements(), ["BEGIN", "UPDATE"]);
    assert_eq!(fake.released(), [ConnFate::Destroy]);
}

#[tokio::test]
async fn failing_to_obtain_a_connection_sends_nothing_and_is_not_retried() {
    let unavailable = DbError::new(FailureClass::Unavailable, None, "pool timed out");
    let fake = Fake::default();
    *fake.acquire_failure.lock().unwrap() = Some(unavailable.clone());
    assert_eq!(
        transact!(fake, RetryPolicy::DEFAULT, |tx| exec(fake, tx, "WRITE")
            .await),
        Err(unavailable)
    );
    assert!(fake.statements().is_empty());
    assert_eq!(fake.acquired.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn a_read_outside_a_transaction_destroys_its_connection_only_after_a_lost_reply() {
    let fake = Fake::default().failing("SLOW", [DbError::read_timeout()]);
    assert_eq!(
        with_connection(&fake, async |_conn| fake.send("FAST")).await,
        Ok(1)
    );
    assert_eq!(
        with_connection(&fake, async |_conn| fake.send("SLOW")).await,
        Err(DbError::read_timeout())
    );
    assert_eq!(fake.released(), [ConnFate::Reuse, ConnFate::Destroy]);
}

#[test]
fn delays_are_bounded_in_number_and_size() {
    let policy = RetryPolicy::DEFAULT;
    let delays: Vec<_> = policy.delays().collect();
    assert_eq!(delays.len(), 2, "three attempts mean two waits");
    // Jitter adds at most one more base delay on top of the exponential step.
    assert!(
        delays
            .iter()
            .all(|delay| *delay >= policy.base_backoff && *delay <= policy.max_backoff * 2)
    );
    assert_eq!(RetryPolicy::ONCE.delays().count(), 0);
}
