//! Transaction runner shared by every storage backend.
//!
//! The rules it enforces do not depend on the SQL dialect:
//!
//! * A transaction the server aborted for a transient reason (deadlock,
//!   serialization failure, lock timeout) is run again, a bounded number of times.
//! * A reply that never arrived leaves the outcome unknown. The transaction is
//!   poisoned: later statements fail at once without being sent, `COMMIT` is
//!   never issued, nothing is retried and the connection is destroyed.
//! * A lost `COMMIT` reply is the same unknown outcome: no `ROLLBACK`, no retry.
//! * After-commit hooks run exactly once, only after a confirmed commit, and the
//!   hooks of a retried attempt are dropped.

use std::future::Future;
use std::num::NonZeroU32;
use std::pin::Pin;
use std::time::Duration;

use backon::{BackoffBuilder as _, ExponentialBuilder};

/// Boxed future returned by a transaction body: the attempt handed back, and its result.
pub type TxFuture<'e, B, T> =
    Pin<Box<dyn Future<Output = (Tx<'e, B>, Result<T, DbError>)> + Send + 'e>>;

/// How a database failure must be handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    /// The server aborted the transaction for a transient reason; running it again is safe.
    Retryable,
    /// A cached statement plan no longer matches the schema; safe to run again once plans are reset.
    StalePlan,
    /// The reply was lost (timeout, dropped connection): the outcome is unknown.
    LostReply,
    /// No connection could be obtained; nothing was sent.
    Unavailable,
    /// A constraint the caller is expected to handle (unique violation).
    Conflict,
    /// Anything else.
    Fatal,
}

/// A classified database failure.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("database failure ({class:?}{}): {message}", .code.as_deref().map(|code| format!(", {code}")).unwrap_or_default())]
pub struct DbError {
    /// How the failure must be handled.
    pub class: FailureClass,
    /// SQLSTATE or driver code, when the server reported one.
    pub code: Option<String>,
    /// Driver message. May name tables and columns; never contains credentials.
    pub message: String,
}

impl DbError {
    /// Builds a failure of the given class.
    #[must_use]
    pub fn new(class: FailureClass, code: Option<&str>, message: impl Into<String>) -> Self {
        Self {
            class,
            code: code.map(str::to_owned),
            message: message.into(),
        }
    }

    /// A statement was issued on a transaction that already committed.
    #[must_use]
    pub fn already_committed() -> Self {
        Self::new(FailureClass::Fatal, None, "transaction_already_committed")
    }

    /// A reply did not arrive within the client-side deadline.
    #[must_use]
    pub fn read_timeout() -> Self {
        Self::new(FailureClass::LostReply, None, "query read timeout")
    }
}

/// Transaction control statements issued by the runner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxVerb {
    /// Open a transaction.
    Begin,
    /// Commit it.
    Commit,
    /// Roll it back.
    Rollback,
}

/// What happens to a connection when a transaction is done with it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConnFate {
    /// The connection is clean and may serve another caller.
    Reuse,
    /// The connection may still have a statement or transaction in flight.
    Destroy,
}

/// A storage backend the runner can drive.
pub trait TxBackend: Send + Sync {
    /// One checked-out connection.
    type Conn: Send;

    /// Checks a connection out.
    fn acquire(&self) -> impl Future<Output = Result<Self::Conn, DbError>> + Send;

    /// Issues a transaction control statement.
    fn control(
        &self,
        conn: &mut Self::Conn,
        verb: TxVerb,
    ) -> impl Future<Output = Result<(), DbError>> + Send;

    /// Opens, releases or rolls back to a savepoint.
    fn savepoint(
        &self,
        conn: &mut Self::Conn,
        step: SavepointStep,
    ) -> impl Future<Output = Result<(), DbError>> + Send;

    /// Drops cached statement plans after [`FailureClass::StalePlan`].
    fn reset_plans(&self, conn: &mut Self::Conn) -> impl Future<Output = ()> + Send;

    /// Hands the connection back.
    fn release(&self, conn: Self::Conn, fate: ConnFate);
}

/// Savepoint control statements.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SavepointStep {
    /// `SAVEPOINT`.
    Open,
    /// `RELEASE SAVEPOINT`.
    Release,
    /// `ROLLBACK TO SAVEPOINT` followed by `RELEASE SAVEPOINT`.
    Undo,
}

/// Bounds on how often an aborted transaction is run again.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RetryPolicy {
    /// Total attempts, including the first.
    pub max_attempts: NonZeroU32,
    /// Delay before the second attempt; doubles for each later one.
    pub base_backoff: Duration,
    /// Upper bound on the delay between attempts.
    pub max_backoff: Duration,
}

impl RetryPolicy {
    /// Three attempts with a short exponential backoff.
    pub const DEFAULT: Self = Self {
        max_attempts: match NonZeroU32::new(3) {
            Some(attempts) => attempts,
            None => NonZeroU32::MIN,
        },
        base_backoff: Duration::from_millis(5),
        max_backoff: Duration::from_millis(100),
    };

    /// A single attempt.
    pub const ONCE: Self = Self {
        max_attempts: NonZeroU32::MIN,
        base_backoff: Duration::ZERO,
        max_backoff: Duration::ZERO,
    };

    /// Delays before each further attempt: exponential with jitter, so
    /// transactions that aborted each other do not collide again in step.
    fn delays(&self) -> impl Iterator<Item = Duration> + Send + use<> {
        ExponentialBuilder::default()
            .with_min_delay(self.base_backoff)
            .with_max_delay(self.max_backoff)
            .with_factor(2.0)
            .with_jitter()
            .with_max_times(self.max_attempts.get().saturating_sub(1) as usize)
            .build()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxState {
    Open,
    Committed,
    RolledBack,
}

type Hook = Box<dyn FnOnce() + Send>;

/// An open savepoint; see [`Tx::savepoint`].
#[derive(Debug)]
#[must_use = "a savepoint must be closed with Tx::settle"]
pub struct Savepoint {
    aborted_before: Option<DbError>,
}

/// One transaction attempt. It owns its connection: dropping an attempt that
/// was not finished by the runner (a cancelled caller) destroys the connection,
/// so an open transaction is never handed to the next caller.
pub struct Tx<'e, B: TxBackend> {
    backend: &'e B,
    conn: Option<B::Conn>,
    state: TxState,
    lost: Option<DbError>,
    aborted: Option<DbError>,
    hooks: Vec<Hook>,
}

impl<B: TxBackend> Drop for Tx<'_, B> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.backend.release(conn, ConnFate::Destroy);
        }
    }
}

fn checkout_lost() -> DbError {
    DbError::new(FailureClass::Fatal, None, "connection checkout lost")
}

impl<'e, B: TxBackend> Tx<'e, B> {
    /// Backend this attempt runs on.
    #[must_use]
    pub const fn backend(&self) -> &'e B {
        self.backend
    }

    /// Runs one statement, recording how it failed.
    ///
    /// # Errors
    /// Returns the statement's failure, the failure that poisoned the
    /// transaction, or `transaction_already_committed`.
    pub async fn run<T>(
        &mut self,
        statement: impl AsyncFnOnce(&mut B::Conn) -> Result<T, DbError>,
    ) -> Result<T, DbError> {
        self.ensure_usable()?;
        let conn = self.conn.as_mut().ok_or_else(checkout_lost)?;
        let result = statement(conn).await;
        if let Err(error) = &result {
            self.note(error);
        }
        result
    }

    /// Registers a callback that runs once this attempt has committed.
    pub fn after_commit(&mut self, hook: impl FnOnce() + Send + 'static) {
        self.hooks.push(Box::new(hook));
    }

    /// Issues the transaction's last, guarded write and commits only when it
    /// changed at least one row. `Ok(false)` means the write missed and the whole
    /// transaction was rolled back; the caller may keep reading outside it.
    ///
    /// # Errors
    /// Returns the failure of the write or of the commit.
    pub async fn commit_with_final_write(
        &mut self,
        write: impl AsyncFnOnce(&mut B::Conn) -> Result<u64, DbError>,
    ) -> Result<bool, DbError> {
        let affected = self.run(write).await?;
        let verb = if affected == 0 {
            TxVerb::Rollback
        } else {
            TxVerb::Commit
        };
        let conn = self.conn.as_mut().ok_or_else(checkout_lost)?;
        let outcome = self.backend.control(conn, verb).await;
        if let Err(error) = &outcome {
            // An unanswered COMMIT or ROLLBACK leaves the connection mid-statement.
            self.lost.get_or_insert_with(|| DbError {
                class: FailureClass::LostReply,
                ..error.clone()
            });
        }
        outcome?;
        self.state = if affected == 0 {
            TxState::RolledBack
        } else {
            TxState::Committed
        };
        Ok(affected > 0)
    }

    /// Rolls the transaction back at once, discarding every statement of this
    /// attempt. The runner will not commit it afterwards.
    ///
    /// # Errors
    /// Returns the failure of the rollback statement, or the failure that
    /// already poisoned the transaction.
    pub async fn rollback(&mut self) -> Result<(), DbError> {
        self.ensure_usable()?;
        let conn = self.conn.as_mut().ok_or_else(checkout_lost)?;
        let outcome = self.backend.control(conn, TxVerb::Rollback).await;
        if let Err(error) = &outcome {
            self.lost.get_or_insert_with(|| DbError {
                class: FailureClass::LostReply,
                ..error.clone()
            });
        }
        outcome?;
        self.state = TxState::RolledBack;
        self.hooks.clear();
        Ok(())
    }

    /// Opens a savepoint. Pass the result of the statements that follow to
    /// [`Tx::settle`], which keeps them or undoes them.
    ///
    /// # Errors
    /// Returns the failure of the savepoint statement.
    pub async fn savepoint(&mut self) -> Result<Savepoint, DbError> {
        self.ensure_usable()?;
        self.step(SavepointStep::Open).await?;
        Ok(Savepoint {
            aborted_before: self.aborted.clone(),
        })
    }

    /// Closes a savepoint: keeps its statements when `result` is `Ok`, undoes
    /// them otherwise so the enclosing transaction stays usable.
    ///
    /// # Errors
    /// Returns `result`'s failure, or the failure of a savepoint statement.
    pub async fn settle<T>(
        &mut self,
        savepoint: Savepoint,
        result: Result<T, DbError>,
    ) -> Result<T, DbError> {
        match &result {
            Ok(_) => self.step(SavepointStep::Release).await?,
            Err(_) if self.lost.is_some() => {}
            Err(_) => {
                self.step(SavepointStep::Undo).await?;
                self.aborted = savepoint.aborted_before;
            }
        }
        result
    }

    async fn step(&mut self, step: SavepointStep) -> Result<(), DbError> {
        let conn = self.conn.as_mut().ok_or_else(checkout_lost)?;
        let outcome = self.backend.savepoint(conn, step).await;
        if let Err(error) = &outcome {
            self.note(error);
        }
        outcome
    }

    fn ensure_usable(&self) -> Result<(), DbError> {
        match (&self.lost, self.state) {
            (Some(lost), _) => Err(lost.clone()),
            (None, TxState::Committed) => Err(DbError::already_committed()),
            (None, TxState::Open | TxState::RolledBack) => Ok(()),
        }
    }

    fn note(&mut self, error: &DbError) {
        match error.class {
            FailureClass::LostReply => {
                self.lost.get_or_insert_with(|| error.clone());
            }
            FailureClass::Retryable
            | FailureClass::StalePlan
            | FailureClass::Unavailable
            | FailureClass::Conflict
            | FailureClass::Fatal => {
                if self.state == TxState::Open {
                    self.aborted.get_or_insert_with(|| error.clone());
                }
            }
        }
    }
}

/// Returns an unfinished connection to the backend as unusable, so a cancelled
/// caller can never hand an open transaction to the next one.
struct Checkout<'a, B: TxBackend> {
    backend: &'a B,
    conn: Option<B::Conn>,
}

impl<B: TxBackend> Checkout<'_, B> {
    fn finish(mut self, fate: ConnFate) {
        if let Some(conn) = self.conn.take() {
            self.backend.release(conn, fate);
        }
    }
}

impl<B: TxBackend> Drop for Checkout<'_, B> {
    fn drop(&mut self) {
        if let Some(conn) = self.conn.take() {
            self.backend.release(conn, ConnFate::Destroy);
        }
    }
}

enum Attempt<T> {
    Done(T, Vec<Hook>),
    Failed(DbError),
}

/// Runs `body` in a transaction, retrying per `policy`.
///
/// # Errors
/// Returns the failure of the last attempt. A [`FailureClass::LostReply`]
/// failure means the transaction may or may not have committed.
pub async fn run_transaction<'e, B, T, F>(
    backend: &'e B,
    policy: &RetryPolicy,
    mut body: F,
) -> Result<T, DbError>
where
    B: TxBackend,
    F: FnMut(Tx<'e, B>) -> TxFuture<'e, B, T> + Send,
    T: Send,
{
    let mut delays = policy.delays();
    loop {
        match run_attempt(backend, &mut body).await {
            Attempt::Done(value, hooks) => {
                run_hooks(hooks);
                return Ok(value);
            }
            Attempt::Failed(error) => {
                let retryable = matches!(
                    error.class,
                    FailureClass::Retryable | FailureClass::StalePlan
                );
                let Some(delay) = delays.next().filter(|_| retryable) else {
                    return Err(error);
                };
                tracing::debug!(code = ?error.code, "transaction aborted; running it again");
                tokio::time::sleep(delay).await;
            }
        }
    }
}

async fn run_attempt<'e, B, T, F>(backend: &'e B, body: &mut F) -> Attempt<T>
where
    B: TxBackend,
    F: FnMut(Tx<'e, B>) -> TxFuture<'e, B, T> + Send,
{
    let conn = match backend.acquire().await {
        Ok(conn) => conn,
        Err(error) => return Attempt::Failed(error),
    };
    let mut checkout = Checkout {
        backend,
        conn: Some(conn),
    };
    let Some(conn) = checkout.conn.as_mut() else {
        return Attempt::Failed(checkout_lost());
    };
    if let Err(error) = backend.control(conn, TxVerb::Begin).await {
        checkout.finish(fate_after(&error));
        return Attempt::Failed(error);
    }
    let tx = Tx {
        backend,
        conn: checkout.conn.take(),
        state: TxState::Open,
        lost: None,
        aborted: None,
        hooks: Vec::new(),
    };
    let (mut tx, result) = body(tx).await;
    let (state, lost, aborted) = (tx.state, tx.lost.take(), tx.aborted.take());
    let hooks = std::mem::take(&mut tx.hooks);
    checkout.conn = tx.conn.take();
    drop(tx);
    let Some(conn) = checkout.conn.as_mut() else {
        return Attempt::Failed(checkout_lost());
    };

    if let Some(lost) = lost {
        checkout.finish(ConnFate::Destroy);
        return Attempt::Failed(lost);
    }
    let failure = match (result, state) {
        (Ok(value), TxState::Committed) => {
            checkout.finish(ConnFate::Reuse);
            return Attempt::Done(value, hooks);
        }
        (Ok(value), TxState::RolledBack) => {
            checkout.finish(ConnFate::Reuse);
            return Attempt::Done(value, Vec::new());
        }
        (Ok(value), TxState::Open) => match aborted {
            // A swallowed statement error aborted the transaction: COMMIT would only roll it back.
            Some(swallowed) => swallowed,
            None => match backend.control(conn, TxVerb::Commit).await {
                Ok(()) => {
                    checkout.finish(ConnFate::Reuse);
                    return Attempt::Done(value, hooks);
                }
                Err(error) if error.class == FailureClass::LostReply => {
                    checkout.finish(ConnFate::Destroy);
                    return Attempt::Failed(error);
                }
                Err(error) => error,
            },
        },
        (Err(error), TxState::Committed | TxState::RolledBack) => {
            checkout.finish(ConnFate::Reuse);
            return Attempt::Failed(error);
        }
        (Err(error), TxState::Open) => error,
    };
    if failure.class == FailureClass::StalePlan {
        backend.reset_plans(conn).await;
    }
    let fate = match backend.control(conn, TxVerb::Rollback).await {
        Ok(()) => ConnFate::Reuse,
        Err(rollback) => {
            tracing::warn!(code = ?rollback.code, "rollback failed; destroying the connection");
            ConnFate::Destroy
        }
    };
    checkout.finish(fate);
    Attempt::Failed(failure)
}

/// Runs `statement` on a connection outside any transaction.
///
/// # Errors
/// Returns the statement's failure or the failure to obtain a connection.
pub async fn with_connection<B, T>(
    backend: &B,
    statement: impl AsyncFnOnce(&mut B::Conn) -> Result<T, DbError>,
) -> Result<T, DbError>
where
    B: TxBackend,
{
    let conn = backend.acquire().await?;
    let mut checkout = Checkout {
        backend,
        conn: Some(conn),
    };
    let Some(conn) = checkout.conn.as_mut() else {
        return Err(checkout_lost());
    };
    let result = statement(conn).await;
    checkout.finish(result.as_ref().err().map_or(ConnFate::Reuse, fate_after));
    result
}

fn fate_after(error: &DbError) -> ConnFate {
    match error.class {
        FailureClass::LostReply => ConnFate::Destroy,
        FailureClass::Retryable
        | FailureClass::StalePlan
        | FailureClass::Unavailable
        | FailureClass::Conflict
        | FailureClass::Fatal => ConnFate::Reuse,
    }
}

fn run_hooks(hooks: Vec<Hook>) {
    for hook in hooks {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(hook)).is_err() {
            tracing::warn!("after-commit hook panicked");
        }
    }
}

#[cfg(test)]
#[path = "test/txn.rs"]
mod tests;
