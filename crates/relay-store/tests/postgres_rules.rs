#![allow(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used,
    clippy::unreachable
)]

//! Transaction rules that only a real PostgreSQL server can confirm: deadlocks
//! and lock timeouts raised by the server, sessions it terminates, replies that
//! arrive after the client gave up, cached plans invalidated by a schema
//! change, advisory locks, and session settings.

mod support;

use std::num::NonZeroU32;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use pretty_assertions::assert_eq;
use relay_proto::LeaseKind;
use relay_store::txn::{Tx, TxFuture, run_transaction};
use relay_store::{
    AssignOutcome, DbError, FailureClass, MaintenancePolicy, PgBackend, PoolSettings,
    PostgresStore, RelayStore, ResolveOutcome, RetryPolicy, StoreError,
};
use sqlx::{Connection as _, PgConnection, Row as _};
use support::*;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

type PgTx<'e> = Tx<'e, PgBackend>;

async fn store(settings: &PoolSettings) -> (Arc<PostgresStore>, String) {
    let url = fresh_postgres_database().await;
    (
        Arc::new(
            PostgresStore::connect(&url, settings)
                .await
                .expect("open postgres"),
        ),
        url,
    )
}

async fn admin(url: &str) -> PgConnection {
    PgConnection::connect(url).await.expect("admin connection")
}

async fn run(conn: &mut PgConnection, sql: &str) {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .execute(conn)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

async fn scalar(conn: &mut PgConnection, sql: &str) -> i64 {
    sqlx::query(sqlx::AssertSqlSafe(sql.to_owned()))
        .fetch_one(conn)
        .await
        .expect(sql)
        .get(0)
}

async fn exec(tx: &mut PgTx<'_>, sql: &'static str, params: &[&str]) -> Result<u64, DbError> {
    let backend = tx.backend();
    tx.run(async |conn| {
        let mut query = sqlx::query(sql);
        for param in params {
            query = query.bind(*param);
        }
        backend
            .guard(query.execute(&mut **conn))
            .await
            .map(|done| done.rows_affected())
    })
    .await
}

async fn backend_pid(tx: &mut PgTx<'_>) -> Result<i32, DbError> {
    let backend = tx.backend();
    tx.run(async |conn| {
        backend
            .guard(sqlx::query("SELECT pg_backend_pid()").fetch_one(&mut **conn))
            .await
            .map(|row| row.get(0))
    })
    .await
}

/// The guarded counter write used as a transaction's final write.
async fn bump(tx: &mut PgTx<'_>, id: &'static str) -> Result<bool, DbError> {
    let backend = tx.backend();
    tx.commit_with_final_write(async |conn| {
        backend
            .guard(sqlx::query(COUNTER_UPDATE).bind(id).execute(&mut **conn))
            .await
            .map(|done| done.rows_affected())
    })
    .await
}

/// Future of a transaction whose body borrows the attempt as `$tx`.
macro_rules! transaction {
    ($store:expr, $policy:expr, |$tx:ident| $body:expr) => {
        run_transaction(
            $store.backend(),
            &$policy,
            |mut attempt| -> TxFuture<'_, PgBackend, _> {
                Box::pin(async move {
                    let result = {
                        let $tx = &mut attempt;
                        async { $body }.await
                    };
                    (attempt, result)
                })
            },
        )
    };
}

const COUNTER_UPDATE: &str = "UPDATE counters SET n = n + 1 WHERE id = $1 AND n + 1 <= cap";

async fn counters(url: &str) -> PgConnection {
    let mut conn = admin(url).await;
    run(
        &mut conn,
        "CREATE TABLE counters (id TEXT PRIMARY KEY, n BIGINT NOT NULL, cap BIGINT NOT NULL)",
    )
    .await;
    run(
        &mut conn,
        "CREATE TABLE counter_log (id TEXT NOT NULL, note TEXT NOT NULL)",
    )
    .await;
    run(
        &mut conn,
        "INSERT INTO counters (id, n, cap) VALUES ('a', 0, 2), ('b', 0, 2)",
    )
    .await;
    conn
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn final_write_rolls_back_over_cap_and_lets_the_caller_read_outside_the_transaction() {
    let (store, url) = store(&PoolSettings::default()).await;
    let mut admin = counters(&url).await;
    run(&mut admin, "UPDATE counters SET n = 2 WHERE id = 'a'").await;
    let attempts = &AtomicU32::new(0);
    let read = transaction!(store, RetryPolicy::DEFAULT, |tx| {
        attempts.fetch_add(1, Ordering::SeqCst);
        exec(
            tx,
            "INSERT INTO counter_log (id, note) VALUES ($1, $2)",
            &["a", "x"],
        )
        .await?;
        let committed = bump(tx, "a").await?;
        if committed {
            return Ok("committed");
        }
        // Already rolled back, so this runs outside the aborted transaction.
        let found = exec(tx, "UPDATE counters SET cap = cap WHERE id = $1", &["a"]).await?;
        Ok(if found > 0 { "over-cap" } else { "missing" })
    })
    .await;
    assert_eq!(read, Ok("over-cap"));
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        scalar(&mut admin, "SELECT n FROM counters WHERE id = 'a'").await,
        2
    );
    assert_eq!(
        scalar(&mut admin, "SELECT count(*) FROM counter_log").await,
        0
    );
}

/// Makes the first `times` inserts or updates on `table` fail with `code`.
async fn inject(conn: &mut PgConnection, table: &str, event: &str, code: &str, times: u32) {
    run(conn, &format!("CREATE SEQUENCE {table}_tries")).await;
    run(
        conn,
        &format!(
            "CREATE FUNCTION {table}_inject() RETURNS trigger LANGUAGE plpgsql AS $$
             BEGIN
               IF nextval('{table}_tries') <= {times} THEN
                 RAISE EXCEPTION 'injected' USING ERRCODE = '{code}';
               END IF;
               RETURN NEW;
             END $$"
        ),
    )
    .await;
    run(conn, &format!("CREATE TRIGGER {table}_inject BEFORE {event} ON {table} FOR EACH ROW EXECUTE FUNCTION {table}_inject()")).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn final_write_retries_a_server_deadlock_and_commits_once() {
    let (store, url) = store(&PoolSettings::default()).await;
    let mut admin = counters(&url).await;
    inject(&mut admin, "counters", "UPDATE", "40P01", 1).await;
    let attempts = &AtomicU32::new(0);
    let committed = transaction!(store, RetryPolicy::DEFAULT, |tx| {
        attempts.fetch_add(1, Ordering::SeqCst);
        exec(
            tx,
            "INSERT INTO counter_log (id, note) VALUES ($1, $2)",
            &["a", "retry"],
        )
        .await?;
        bump(tx, "a").await
    })
    .await;
    assert_eq!(committed, Ok(true));
    assert_eq!(attempts.load(Ordering::SeqCst), 2);
    assert_eq!(
        scalar(&mut admin, "SELECT n FROM counters WHERE id = 'a'").await,
        1
    );
    assert_eq!(
        scalar(&mut admin, "SELECT count(*) FROM counter_log").await,
        1
    );
    assert_eq!(
        scalar(&mut admin, "SELECT last_value FROM counters_tries").await,
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn never_retries_when_the_server_ends_the_session_under_the_final_write() {
    let settings = PoolSettings {
        lock_timeout: Duration::from_secs(20),
        statement_timeout: Duration::from_secs(20),
        ..PoolSettings::default()
    };
    let (store, url) = store(&settings).await;
    let mut admin = counters(&url).await;
    let mut blocker = self::admin(&url).await;
    run(&mut blocker, "BEGIN").await;
    run(
        &mut blocker,
        "SELECT n FROM counters WHERE id = 'a' FOR UPDATE",
    )
    .await;

    let attempts = Arc::new(AtomicU32::new(0));
    let pid = Arc::new(AtomicU32::new(0));
    let ours = tokio::spawn({
        let (store, attempts, pid) = (store.clone(), attempts.clone(), pid.clone());
        async move {
            let (attempts, pid) = (&attempts, &pid);
            transaction!(store, RetryPolicy::DEFAULT, |tx| {
                attempts.fetch_add(1, Ordering::SeqCst);
                pid.store(
                    u32::try_from(backend_pid(tx).await?).unwrap(),
                    Ordering::SeqCst,
                );
                bump(tx, "a").await
            })
            .await
        }
    });
    // Wait until our session is parked on the row lock, then end it from outside.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let waiting = scalar(
            &mut admin,
            &format!(
                "SELECT count(*) FROM pg_stat_activity WHERE pid = {} AND wait_event_type = 'Lock'",
                pid.load(Ordering::SeqCst)
            ),
        )
        .await;
        if waiting == 1 {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "our session never waited on the lock"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        scalar(
            &mut admin,
            &format!(
                "SELECT pg_terminate_backend({})::int::bigint",
                pid.load(Ordering::SeqCst)
            )
        )
        .await,
        1
    );
    let error = ours.await.unwrap().unwrap_err();
    assert_eq!(
        (error.class, error.code.as_deref()),
        (FailureClass::LostReply, Some("57P01"))
    );
    run(&mut blocker, "ROLLBACK").await;
    assert_eq!(attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        scalar(&mut admin, "SELECT n FROM counters WHERE id = 'a'").await,
        0
    );
    // The pool replaced the dead session.
    store.ping().await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn a_lock_timeout_is_retried_until_the_lock_is_free() {
    let settings = PoolSettings {
        lock_timeout: Duration::from_millis(100),
        ..PoolSettings::default()
    };
    let (store, url) = store(&settings).await;
    let mut admin = counters(&url).await;
    let mut blocker = self::admin(&url).await;
    run(&mut blocker, "BEGIN").await;
    run(
        &mut blocker,
        "SELECT n FROM counters WHERE id = 'a' FOR UPDATE",
    )
    .await;
    let attempts = Arc::new(AtomicU32::new(0));
    let release = tokio::spawn({
        let attempts = attempts.clone();
        async move {
            while attempts.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            run(&mut blocker, "ROLLBACK").await;
        }
    });
    let patient = RetryPolicy {
        max_attempts: NonZeroU32::new(20).unwrap(),
        ..RetryPolicy::DEFAULT
    };
    let attempts = &attempts;
    let updated = transaction!(store, patient, |tx| {
        attempts.fetch_add(1, Ordering::SeqCst);
        exec(tx, COUNTER_UPDATE, &["a"]).await
    })
    .await;
    release.await.unwrap();
    assert_eq!(updated, Ok(1));
    assert!(attempts.load(Ordering::SeqCst) >= 2);
    assert_eq!(
        scalar(&mut admin, "SELECT n FROM counters WHERE id = 'a'").await,
        1
    );

    // Without patience the same timeout surfaces, classified as retryable.
    let mut blocker = self::admin(&url).await;
    run(&mut blocker, "BEGIN").await;
    run(
        &mut blocker,
        "SELECT n FROM counters WHERE id = 'b' FOR UPDATE",
    )
    .await;
    let error = transaction!(store, RetryPolicy::ONCE, |tx| exec(
        tx,
        COUNTER_UPDATE,
        &["b"]
    )
    .await)
    .await
    .unwrap_err();
    assert_eq!(
        (error.class, error.code.as_deref()),
        (FailureClass::Retryable, Some("55P03"))
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn after_commit_hooks_of_a_retried_attempt_are_dropped() {
    let (store, _url) = store(&PoolSettings::default()).await;
    let ran = Arc::new(std::sync::Mutex::new(Vec::new()));
    let attempts = &AtomicU32::new(0);
    let ran_in = &ran;
    transaction!(store, RetryPolicy::DEFAULT, |tx| {
        let current = attempts.fetch_add(1, Ordering::SeqCst) + 1;
        let ran = Arc::clone(ran_in);
        tx.after_commit(move || ran.lock().unwrap().push(current));
        if current == 1 {
            exec(
                tx,
                "DO $$ BEGIN RAISE EXCEPTION 'serialization' USING ERRCODE = '40001'; END $$",
                &[],
            )
            .await?;
        }
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(*ran.lock().unwrap(), [2]);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn after_commit_hooks_do_not_run_when_commit_would_roll_back_an_aborted_transaction() {
    let (store, url) = store(&PoolSettings::default()).await;
    let mut admin = counters(&url).await;
    let ran = Arc::new(AtomicU32::new(0));
    let ran_in = &ran;
    let outcome = transaction!(store, RetryPolicy::DEFAULT, |tx| {
        let ran = Arc::clone(ran_in);
        tx.after_commit(move || {
            ran.fetch_add(1, Ordering::SeqCst);
        });
        exec(
            tx,
            "INSERT INTO counter_log (id, note) VALUES ($1, $2)",
            &["a", "lost"],
        )
        .await?;
        assert!(exec(tx, "SELECT 1/0", &[]).await.is_err());
        Ok(())
    })
    .await;
    assert_eq!(outcome.unwrap_err().code.as_deref(), Some("22012"));
    assert_eq!(ran.load(Ordering::SeqCst), 0);
    assert_eq!(
        scalar(&mut admin, "SELECT count(*) FROM counter_log").await,
        0
    );
}

/// TCP relay in front of PostgreSQL that can hold the server's replies back
/// while the connection itself stays up.
struct ReplyGate {
    url: String,
    holding: watch::Sender<bool>,
    held: AtomicUsize,
}

async fn open_reply_gate(target_url: &str) -> Arc<ReplyGate> {
    let (prefix, rest) = target_url.split_once('@').expect("url with credentials");
    let (authority, database) = rest.split_once('/').expect("url with database");
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind gate");
    let gate = Arc::new(ReplyGate {
        url: format!("{prefix}@{}/{database}", listener.local_addr().unwrap()),
        holding: watch::Sender::new(false),
        held: AtomicUsize::new(0),
    });
    let upstream_addr = authority.to_owned();
    tokio::spawn({
        let gate = gate.clone();
        async move {
            while let Ok((client, _)) = listener.accept().await {
                let Ok(upstream) = TcpStream::connect(&upstream_addr).await else {
                    continue;
                };
                let (mut client_read, mut client_write) = client.into_split();
                let (mut upstream_read, mut upstream_write) = upstream.into_split();
                tokio::spawn(async move {
                    let mut buf = [0_u8; 8192];
                    while let Ok(n @ 1..) = client_read.read(&mut buf).await {
                        if upstream_write.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
                let gate = gate.clone();
                tokio::spawn(async move {
                    let mut buf = [0_u8; 8192];
                    let mut holding = gate.holding.subscribe();
                    while let Ok(n @ 1..) = upstream_read.read(&mut buf).await {
                        if *holding.borrow_and_update() {
                            gate.held.fetch_add(1, Ordering::SeqCst);
                            if holding.wait_for(|held| !held).await.is_err() {
                                break;
                            }
                        }
                        if client_write.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        }
    });
    gate
}

impl ReplyGate {
    fn hold(&self) {
        self.holding.send_replace(true);
    }

    fn deliver(&self) {
        self.holding.send_replace(false);
    }
}

struct LateReply {
    store: Arc<PostgresStore>,
    gate: Arc<ReplyGate>,
    admin: PgConnection,
}

async fn late_reply_fixture() -> LateReply {
    let url = fresh_postgres_database().await;
    let mut admin = admin(&url).await;
    run(&mut admin, "CREATE TABLE late (id TEXT PRIMARY KEY)").await;
    let gate = open_reply_gate(&url).await;
    // One pooled connection: a connection kept after the failure would serve the next caller.
    let settings = PoolSettings {
        max_connections: NonZeroU32::MIN,
        statement_timeout: Duration::from_millis(300),
        lock_timeout: Duration::from_millis(100),
        ..PoolSettings::default()
    };
    let store = Arc::new(
        PostgresStore::connect(&gate.url, &settings)
            .await
            .expect("open through gate"),
    );
    LateReply { store, gate, admin }
}

impl LateReply {
    /// Starts the next transaction before the late reply is delivered, so on a
    /// kept connection it would run right behind it.
    async fn expect_never_reused(mut self, failed_pid: i32) {
        let next = tokio::spawn({
            let store = self.store.clone();
            async move {
                transaction!(store, RetryPolicy::ONCE, |tx| {
                    let pid = backend_pid(tx).await?;
                    exec(tx, "INSERT INTO late (id) VALUES ($1)", &["next"]).await?;
                    Ok(pid)
                })
                .await
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            self.gate.held.load(Ordering::SeqCst) > 0,
            "the gate held no reply"
        );
        self.gate.deliver();
        let next_pid = next
            .await
            .unwrap()
            .expect("the next transaction runs on a fresh session");
        assert_ne!(next_pid, failed_pid);
        // Nothing of the failed transaction is there, then or later.
        tokio::time::sleep(Duration::from_millis(300)).await;
        let rows: Vec<String> = sqlx::query("SELECT id FROM late ORDER BY id")
            .fetch_all(&mut self.admin)
            .await
            .unwrap()
            .iter()
            .map(|row| row.get(0))
            .collect();
        assert_eq!(rows, ["next"]);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn a_reply_that_comes_after_the_read_timeout_commits_nothing_then_or_later() {
    let fixture = late_reply_fixture().await;
    let (store, gate) = (fixture.store.clone(), fixture.gate.clone());
    let pid = &AtomicU32::new(0);
    let gate_in = &gate;
    let failure = transaction!(store, RetryPolicy::DEFAULT, |tx| {
        pid.store(
            u32::try_from(backend_pid(tx).await?).unwrap(),
            Ordering::SeqCst,
        );
        exec(tx, "INSERT INTO late (id) VALUES ($1)", &["first"]).await?;
        gate_in.hold();
        exec(tx, "INSERT INTO late (id) VALUES ($1)", &["second"]).await?;
        Ok(())
    })
    .await
    .unwrap_err();
    assert_eq!(failure, DbError::read_timeout());
    fixture
        .expect_never_reused(i32::try_from(pid.load(Ordering::SeqCst)).unwrap())
        .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn the_connection_is_not_reused_when_the_late_reply_is_the_rollbacks() {
    let fixture = late_reply_fixture().await;
    let (store, gate) = (fixture.store.clone(), fixture.gate.clone());
    let pid = &AtomicU32::new(0);
    let gate_in = &gate;
    let failure = transaction!(store, RetryPolicy::DEFAULT, |tx| {
        pid.store(
            u32::try_from(backend_pid(tx).await?).unwrap(),
            Ordering::SeqCst,
        );
        exec(tx, "INSERT INTO late (id) VALUES ($1)", &["first"]).await?;
        let divided = exec(tx, "SELECT 1/0", &[]).await;
        gate_in.hold();
        divided.map(|_| ())
    })
    .await
    .unwrap_err();
    assert_eq!(failure.code.as_deref(), Some("22012"));
    fixture
        .expect_never_reused(i32::try_from(pid.load(Ordering::SeqCst)).unwrap())
        .await;
}

async fn note(conn: &mut PgConnection) -> String {
    sqlx::query("SELECT note FROM fruit")
        .fetch_one(conn)
        .await
        .unwrap()
        .get(0)
}

async fn select_size(tx: &mut PgTx<'_>, alias: &'static str) -> Result<u64, DbError> {
    // One distinct statement per alias, so each has its own cached plan.
    let sql: &'static str = match alias {
        "a" => "SELECT size AS a FROM fruit WHERE id = $1::int",
        "b" => "SELECT size AS b FROM fruit WHERE id = $1::int",
        "c" => "SELECT size AS c FROM fruit WHERE id = $1::int",
        "d" => "SELECT size AS d FROM fruit WHERE id = $1::int",
        "e" => "SELECT size AS e FROM fruit WHERE id = $1::int",
        unknown => panic!("no statement for alias {unknown}"),
    };
    let backend = tx.backend();
    tx.run(async |conn| {
        backend
            .guard(sqlx::query(sql).bind("1").fetch_all(&mut **conn))
            .await
            .map(|rows| rows.len() as u64)
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn a_table_change_under_prepared_statements_runs_the_whole_transaction_again() {
    let settings = PoolSettings {
        max_connections: NonZeroU32::MIN,
        ..PoolSettings::default()
    };
    let (older, url) = store(&settings).await;
    let mut newer = admin(&url).await;
    run(
        &mut newer,
        "CREATE TABLE fruit (id INTEGER PRIMARY KEY, size INTEGER, note TEXT)",
    )
    .await;
    run(&mut newer, "INSERT INTO fruit VALUES (1, 10, 'ripe')").await;

    let hidden = &AtomicU32::new(0);
    let runs = &AtomicU32::new(0);
    let reads = |older: Arc<PostgresStore>| async move {
        transaction!(older, RetryPolicy::DEFAULT, |tx| {
            runs.fetch_add(1, Ordering::SeqCst);
            exec(
                tx,
                "UPDATE fruit SET note = $1 WHERE id = $2::int",
                &["seen", "1"],
            )
            .await?;
            for alias in ["a", "b", "c", "d"] {
                select_size(tx, alias).await?;
            }
            Ok(())
        })
        .await
    };
    let hiding = |older: Arc<PostgresStore>| async move {
        transaction!(older, RetryPolicy::DEFAULT, |tx| {
            exec(
                tx,
                "UPDATE fruit SET note = $1 WHERE id = $2::int",
                &["kept", "1"],
            )
            .await?;
            if select_size(tx, "e").await.is_err() {
                hidden.fetch_add(1, Ordering::SeqCst);
            }
            Ok(())
        })
        .await
    };
    for _ in 0..6 {
        reads(older.clone()).await.unwrap();
        hiding(older.clone()).await.unwrap();
    }
    run(&mut newer, "UPDATE fruit SET note = 'ripe'").await;
    run(&mut newer, "ALTER TABLE fruit ALTER COLUMN size TYPE TEXT").await;

    // The body swallows the failure of its stale statement; the transaction is
    // still run again rather than silently lost.
    hiding(older.clone()).await.unwrap();
    assert_eq!(hidden.load(Ordering::SeqCst), 1);
    assert_eq!(note(&mut newer).await, "kept");

    // Several statements of one transaction break at once: it runs again, whole.
    reads(older.clone()).await.unwrap();
    run(
        &mut newer,
        "ALTER TABLE fruit ALTER COLUMN size TYPE BIGINT USING size::bigint",
    )
    .await;
    let before = runs.load(Ordering::SeqCst);
    reads(older.clone()).await.unwrap();
    assert_eq!(
        runs.load(Ordering::SeqCst),
        before + 2,
        "the transaction must run once more, whole"
    );
    assert_eq!(note(&mut newer).await, "seen");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn a_statement_undone_by_its_savepoint_runs_the_transaction_once() {
    let settings = PoolSettings {
        max_connections: NonZeroU32::MIN,
        ..PoolSettings::default()
    };
    let (store, url) = store(&settings).await;
    let mut admin = admin(&url).await;
    run(
        &mut admin,
        "CREATE TABLE fruit (id INTEGER PRIMARY KEY, size INTEGER, note TEXT)",
    )
    .await;
    run(&mut admin, "INSERT INTO fruit VALUES (1, 10, 'ripe')").await;
    const FIND: &str = "SELECT id FROM fruit WHERE size = $1::int";
    let runs = &AtomicU32::new(0);
    let outcome = transaction!(store, RetryPolicy::DEFAULT, |tx| {
        runs.fetch_add(1, Ordering::SeqCst);
        exec(
            tx,
            "UPDATE fruit SET note = $1 WHERE id = $2::int",
            &["kept", "1"],
        )
        .await?;
        let step = tx.savepoint().await?;
        let found = exec(tx, FIND, &["ten"]).await;
        Ok(if tx.settle(step, found).await.is_ok() {
            "ok"
        } else {
            "failed"
        })
    })
    .await;
    assert_eq!((outcome, runs.load(Ordering::SeqCst)), (Ok("failed"), 1));
    assert_eq!(
        sqlx::query("SELECT note FROM fruit")
            .fetch_one(&mut admin)
            .await
            .unwrap()
            .get::<String, _>(0),
        "kept"
    );

    // The transaction's own error after that is its own, too: it is not run again.
    let own = DbError::new(FailureClass::Fatal, None, "changed_my_mind");
    let own_in = &own;
    let failing = transaction!(store, RetryPolicy::DEFAULT, |tx| {
        runs.fetch_add(1, Ordering::SeqCst);
        let step = tx.savepoint().await?;
        let found = exec(tx, FIND, &["ten"]).await;
        assert!(tx.settle(step, found).await.is_err());
        Err::<(), _>(own_in.clone())
    })
    .await;
    assert_eq!(
        (failing, runs.load(Ordering::SeqCst)),
        (Err(own.clone()), 2)
    );
    assert_eq!(
        transaction!(store, RetryPolicy::DEFAULT, |tx| exec(tx, FIND, &["10"])
            .await)
        .await,
        Ok(1)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn placement_commits_once_after_a_transaction_gave_up_on_deadlocks() {
    let (store, url) = store(&PoolSettings::default()).await;
    let mut admin = admin(&url).await;
    cells(store.as_ref(), &["cell-1"]).await;
    // The ticket lease is the placement's last write; three failures exhaust one transaction.
    inject(&mut admin, "leases", "INSERT", "40P01", 3).await;
    let outcome = assign(store.as_ref(), "host-1", false, NOW).await;
    assert_eq!(placed(&outcome), ("cell-1".to_owned(), 1, true));
    assert_eq!(
        scalar(&mut admin, "SELECT last_value FROM leases_tries").await,
        4
    );
    assert_eq!(scalar(&mut admin, "SELECT count(*) FROM leases").await, 1);
    assert_eq!(scalar(&mut admin, "SELECT count(*) FROM routes").await, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn placement_gives_up_after_bounded_retries_and_leaves_the_host_unplaced() {
    // Deadlocks are retried by the transaction (3) and by the store (4); a unique violation never is.
    for (code, injected, tries, class) in [
        ("40P01", 12, 12, FailureClass::Retryable),
        ("23505", 4, 1, FailureClass::Conflict),
    ] {
        let (store, url) = store(&PoolSettings::default()).await;
        let mut admin = admin(&url).await;
        cells(store.as_ref(), &["cell-1"]).await;
        inject(&mut admin, "leases", "INSERT", code, injected).await;
        let error = store
            .assign_route(&assign_input("host-1", false, NOW))
            .await
            .unwrap_err();
        assert!(
            matches!(&error, StoreError::Database(db) if db.class == class && db.code.as_deref() == Some(code)),
            "{error}"
        );
        assert_eq!(
            scalar(&mut admin, "SELECT last_value FROM leases_tries").await,
            tries,
            "{code}"
        );
        assert_eq!(scalar(&mut admin, "SELECT count(*) FROM leases").await, 0);
        assert_eq!(scalar(&mut admin, "SELECT count(*) FROM routes").await, 0);
        assert_eq!(
            store.resolve_route("host-1", HEALTHY_AFTER).await.unwrap(),
            ResolveOutcome::Unknown
        );
        // The host is still placeable once the fault clears.
        run(&mut admin, "DROP TRIGGER leases_inject ON leases").await;
        assert!(matches!(
            assign(store.as_ref(), "host-1", false, NOW).await,
            AssignOutcome::Assigned { .. }
        ));
    }
}

fn maintenance(now_ms: u64) -> MaintenancePolicy {
    MaintenancePolicy {
        now_ms,
        healthy_after_ms: now_ms,
        dead_cell_retention_ms: 1_000,
        revocation_retention_ms: 1_000,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn maintenance_runs_on_one_director_at_a_time() {
    let (first, url) = store(&PoolSettings::default()).await;
    let second = PostgresStore::connect(&url, &PoolSettings::default())
        .await
        .unwrap();
    cells(first.as_ref(), &["cell-1"]).await;
    // Another Director is in the middle of its pass.
    let mut other = admin(&url).await;
    run(&mut other, "BEGIN").await;
    run(
        &mut other,
        "SELECT pg_advisory_xact_lock(7377304608582233090)",
    )
    .await;
    for store in [first.as_ref(), &second] {
        assert!(!store.maintain(&maintenance(NOW)).await.unwrap().ran);
    }
    run(&mut other, "COMMIT").await;
    assert!(first.maintain(&maintenance(NOW)).await.unwrap().ran);
    assert!(second.maintain(&maintenance(NOW)).await.unwrap().ran);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn maintenance_skips_rows_a_heartbeat_holds_instead_of_deadlocking() {
    let (store, url) = store(&PoolSettings::default()).await;
    let mut cells = cells(store.as_ref(), &["cell-1", "cell-2"]).await;
    for host in 0..20 {
        cells[0].join(&format!("host-{host:02}"), None, 1);
    }
    cells[0].beat(store.as_ref(), NOW).await;

    // A heartbeat of another Cell is mid-transaction, holding some endpoint mutexes.
    let mut heartbeat = admin(&url).await;
    run(&mut heartbeat, "BEGIN").await;
    run(
        &mut heartbeat,
        "SELECT 1 FROM route_epochs WHERE endpoint_id < 'host-10' ORDER BY endpoint_id FOR UPDATE",
    )
    .await;

    let later = NOW + 10_000;
    cells[1].beat(store.as_ref(), later).await;
    let started = Instant::now();
    let report = store.maintain(&maintenance(later)).await.unwrap();
    assert!(
        started.elapsed() < Duration::from_millis(900),
        "maintenance waited on a held row"
    );
    assert_eq!((report.ran, report.routes, report.seats), (true, 10, 10));
    run(&mut heartbeat, "COMMIT").await;
    let rest = store.maintain(&maintenance(later)).await.unwrap();
    assert_eq!((rest.routes, rest.seats), (10, 10));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn concurrent_heartbeats_and_placements_over_shared_endpoints_never_deadlock() {
    let (store, _url) = store(&PoolSettings::default()).await;
    let mut a = FakeCell::new("cell-a");
    let mut b = FakeCell::new("cell-b");
    a.beat(store.as_ref(), NOW).await;
    b.beat(store.as_ref(), NOW).await;
    // Both Cells keep claiming the same hosts, in opposite orders, while hosts re-place themselves.
    for round in 0..6_u64 {
        for host in 0..40 {
            a.join(&format!("host-{host:02}"), None, round * 10_000 + 1);
            b.join(
                &format!("host-{:02}", 39 - host),
                None,
                round * 10_000 + 5_000,
            );
        }
        let now = NOW + round;
        let (hb_a, hb_b) = (a.heartbeat(now, false), b.heartbeat(now, false));
        let assigns = (0..10).map(|host| {
            let store = store.clone();
            async move {
                store
                    .assign_route(&assign_input(&format!("host-{host:02}"), true, now))
                    .await
            }
        });
        let (first, second, placements) = tokio::join!(
            store.heartbeat(&hb_a),
            store.heartbeat(&hb_b),
            futures_util::future::join_all(assigns)
        );
        first.expect("heartbeat of cell-a");
        second.expect("heartbeat of cell-b");
        for placement in placements {
            placement.expect("placement");
        }
        a.pending.clear();
        b.pending.clear();
    }
    assert_eq!(store.list_routes().await.unwrap().len(), 40);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn directors_starting_together_migrate_one_after_another() {
    let url = fresh_postgres_database().await;
    let opens = (0..6).map(|_| {
        let url = url.clone();
        tokio::spawn(async move { PostgresStore::connect(&url, &PoolSettings::default()).await })
    });
    for opened in futures_util::future::join_all(opens).await {
        opened
            .unwrap()
            .expect("every Director starts")
            .ping()
            .await
            .unwrap();
    }
    let mut admin = admin(&url).await;
    // Both migration files were applied once, even with six Directors racing.
    assert_eq!(
        scalar(&mut admin, "SELECT count(*) FROM _sqlx_migrations").await,
        2
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn a_schema_migration_is_not_cut_short_by_the_timeouts_that_bound_requests() {
    let url = fresh_postgres_database().await;
    // Every schema statement in this database takes 50 ms, so creating the
    // schema takes many times the statement timeout below.
    let mut admin = admin(&url).await;
    run(
        &mut admin,
        "CREATE FUNCTION slow_ddl() RETURNS event_trigger LANGUAGE plpgsql AS \
         $$ BEGIN PERFORM pg_sleep(0.05); END $$",
    )
    .await;
    run(
        &mut admin,
        "CREATE EVENT TRIGGER slow_ddl ON ddl_command_start EXECUTE FUNCTION slow_ddl()",
    )
    .await;

    // The shortest limits the settings allow.
    let tight = PoolSettings {
        max_connections: NonZeroU32::MIN,
        statement_timeout: Duration::from_millis(50),
        lock_timeout: Duration::from_millis(10),
        ..PoolSettings::default()
    };
    let store = PostgresStore::connect(&url, &tight)
        .await
        .expect("the migration was cut short by a request timeout");
    run(&mut admin, "DROP EVENT TRIGGER slow_ddl").await;
    assert!(
        scalar(
            &mut admin,
            "SELECT count(*) FROM information_schema.tables WHERE table_name = 'cells'"
        )
        .await
            == 1
    );

    // The limits were lifted for the migration only: requests on the pool are still bound by them.
    let shown = transaction!(store, RetryPolicy::ONCE, |tx| {
        let backend = tx.backend();
        tx.run(async |conn| {
            Ok(backend
                .guard(sqlx::query("SHOW statement_timeout").fetch_one(&mut **conn))
                .await?
                .get::<String, _>(0))
        })
        .await
    })
    .await
    .unwrap();
    assert_eq!(shown, "50ms");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn pool_settings_reach_every_session_and_bound_waiting_for_a_connection() {
    let settings = PoolSettings {
        max_connections: NonZeroU32::MIN,
        acquire_timeout: Duration::from_millis(200),
        statement_timeout: Duration::from_millis(1_500),
        lock_timeout: Duration::from_millis(700),
        idle_session_timeout: Some(Duration::from_secs(90)),
    };
    let (store, _url) = store(&settings).await;
    assert_eq!(store.backend().read_limit(), Duration::from_millis(3_500));
    let shown = transaction!(store, RetryPolicy::ONCE, |tx| {
        let backend = tx.backend();
        tx.run(async |conn| {
            let mut shown = Vec::new();
            for setting in [
                "SHOW statement_timeout",
                "SHOW lock_timeout",
                "SHOW idle_session_timeout",
                "SHOW application_name",
            ] {
                shown.push(
                    backend
                        .guard(sqlx::query(setting).fetch_one(&mut **conn))
                        .await?
                        .get::<String, _>(0),
                );
            }
            Ok(shown)
        })
        .await
    })
    .await
    .unwrap();
    assert_eq!(shown, ["1500ms", "700ms", "90s", "fast-relay"]);

    // The server enforces the statement deadline itself.
    let slow = transaction!(store, RetryPolicy::ONCE, |tx| exec(
        tx,
        "SELECT pg_sleep(3)",
        &[]
    )
    .await)
    .await
    .unwrap_err();
    assert_eq!(slow.code.as_deref(), Some("57014"));

    // With the only connection busy, a caller gives up after acquire_timeout and sends nothing.
    let busy = tokio::spawn({
        let store = store.clone();
        async move {
            transaction!(store, RetryPolicy::ONCE, |tx| exec(
                tx,
                "SELECT pg_sleep(1)",
                &[]
            )
            .await)
            .await
        }
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let started = Instant::now();
    let error = store.ping().await.unwrap_err();
    assert!(
        matches!(&error, StoreError::Database(db) if db.class == FailureClass::Unavailable),
        "{error}"
    );
    assert!(error.is_transient());
    assert!(started.elapsed() < Duration::from_millis(900));
    busy.await.unwrap().unwrap();
    store.ping().await.unwrap();
}

#[tokio::test]
#[ignore = "requires FAST_RELAY_TEST_POSTGRES_URL"]
async fn connection_failures_never_show_the_password() {
    let admin = postgres_admin_url();
    let (_, host) = admin.rsplit_once('@').expect("admin url has credentials");
    let (authority, _) = host.split_once('/').expect("admin url has a database");
    let url = format!("postgres://relay:s3cr3t-pw@{authority}/no_such_database_here");
    let error = PostgresStore::connect(&url, &PoolSettings::default())
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("relay:***@"), "{error}");
    assert!(!error.contains("s3cr3t-pw"), "{error}");
}

#[test]
fn pool_settings_are_bounded_before_any_connection_is_made() {
    PoolSettings::default().validate().unwrap();
    let invalid = [
        PoolSettings {
            max_connections: NonZeroU32::new(1_001).unwrap(),
            ..PoolSettings::default()
        },
        PoolSettings {
            acquire_timeout: Duration::from_millis(1),
            ..PoolSettings::default()
        },
        PoolSettings {
            statement_timeout: Duration::from_secs(301),
            ..PoolSettings::default()
        },
        PoolSettings {
            lock_timeout: Duration::from_secs(6),
            ..PoolSettings::default()
        },
        PoolSettings {
            idle_session_timeout: Some(Duration::from_millis(10)),
            ..PoolSettings::default()
        },
    ];
    for settings in invalid {
        assert!(
            matches!(settings.validate(), Err(StoreError::Config(_))),
            "{settings:?}"
        );
    }
    assert!(
        PoolSettings {
            idle_session_timeout: None,
            ..PoolSettings::default()
        }
        .validate()
        .is_ok()
    );
    assert_eq!(LeaseKind::Splice.as_str(), "splice");
}
