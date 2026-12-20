//! No-wait writer admission, connection hygiene and transaction parity (#1651).

use super::*;
use TryTransactionOutcome::{Committed, Contended};
use graphql_orm::futures::FutureExt as _;
use sqlx::Connection as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use tokio::sync::Notify;
use tokio::time::timeout;

const BUSY: Duration = Duration::from_secs(5);
const PROMPT: Duration = Duration::from_secs(1);

// Return raw fixture checkouts explicitly, just as the transaction runners do.
async fn execute_fixture(db: &Database, statement: &str) {
    let mut connection = db.pool().acquire().await.unwrap();
    sqlx::query(statement)
        .execute(&mut *connection)
        .await
        .unwrap();
    connection.return_to_pool().await;
}

async fn busy_timeout(connection: &mut sqlx::SqliteConnection) -> i64 {
    sqlx::query_scalar("PRAGMA busy_timeout")
        .persistent(false)
        .fetch_one(connection)
        .await
        .unwrap()
}

fn never<'a>(_: &'a mut MutationContext<'_>) -> BoxFuture<'a, Result<(), OrmPublicError>> {
    panic!("unexpected callback entry")
}

fn assert_failed(observed: &Observed, cause: InternalErrorCause) {
    let event = observed.only();
    assert_eq!(event.mode, TransactionMode::StateMachine);
    assert_eq!(event.outcome, TransactionOutcome::BeginFailed);
    assert_eq!(event.cause, Some(cause));
    assert_eq!(event.hold_duration, None);
}

fn ok<'a>(_: &'a mut MutationContext<'_>) -> BoxFuture<'a, Result<(), OrmPublicError>> {
    Box::pin(async { Ok(()) })
}

async fn assert_first_attempt_commits(pool: SqlitePool) {
    assert_eq!(pool.size(), 0);
    let observed = Observed::default();
    let db = Database::new(pool).with_transaction_observer(observed.observer());
    assert_eq!(
        db.try_state_machine_transaction(ok).await.unwrap(),
        Committed(())
    );
    assert_eq!(observed.only().outcome, TransactionOutcome::Committed);
}

#[tokio::test]
async fn lazy_pool_opens_a_connection_on_first_attempt() {
    let file = File::new().await;
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .connect_lazy_with(SqliteConnectOptions::new().filename(&file.0));
    assert_first_attempt_commits(pool).await;
}

#[tokio::test]
async fn reaped_pool_reopens_a_connection_on_first_attempt() {
    let file = File::new().await;
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .min_connections(0)
        .idle_timeout(Duration::from_millis(100))
        .connect_with(SqliteConnectOptions::new().filename(&file.0))
        .await
        .unwrap();
    assert_eq!(pool.size(), 1);
    timeout(Duration::from_secs(5), async {
        while pool.size() != 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("idle connection reaped");
    assert_first_attempt_commits(pool).await;
}

#[tokio::test]
async fn lost_pool_permit_race_is_bounded() {
    let file = File::new().await;
    // A child pool reports spare capacity but shares the parent's permits.
    // Hold the only permit to model losing it between size() and acquire().
    let parent = file.pool(BUSY, 1).await;
    let mut held = parent.acquire().await.unwrap();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .parent(parent.clone())
        .connect_lazy_with(SqliteConnectOptions::new().filename(&file.0));
    let db = Database::new(pool);
    assert_eq!(
        timeout(PROMPT, db.try_state_machine_transaction(never))
            .await
            .unwrap()
            .unwrap(),
        Contended
    );
    held.return_to_pool().await;
    assert_eq!(
        db.try_state_machine_transaction(ok).await.unwrap(),
        Committed(())
    );
}

#[tokio::test]
async fn closing_during_growth_is_a_pool_error() {
    let file = File::new().await;
    let opening = Arc::new(Notify::new());
    let started = opening.clone();
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .after_connect(move |_, _| {
            started.notify_one();
            Box::pin(std::future::pending())
        })
        .connect_lazy_with(SqliteConnectOptions::new().filename(&file.0));
    let db = Database::new(pool);
    let (result, ()) = timeout(PROMPT, async {
        tokio::join!(db.try_state_machine_transaction(never), async {
            opening.notified().await;
            db.pool().close().await;
        })
    })
    .await
    .unwrap();
    assert_eq!(
        result.unwrap_err().public_error().cause(),
        Some(InternalErrorCause::PoolClosed)
    );
}

#[tokio::test]
async fn checked_out_connection_only_blocks_growth_at_capacity() {
    let file = File::new().await;
    let db = Database::new(file.pool(BUSY, 2).await);
    let _first = db.pool().acquire().await.unwrap();
    assert_eq!(
        db.try_state_machine_transaction(ok).await.unwrap(),
        Committed(())
    );
    let _second = db.pool().acquire().await.unwrap();
    assert_eq!(
        db.try_state_machine_transaction(never)
            .now_or_never()
            .unwrap()
            .unwrap(),
        Contended
    );
}

async fn assert_sequential_writes(db: Database, blocking_first: bool) {
    for iteration in 0..50 {
        if blocking_first {
            db.transaction(TransactionMode::StateMachine, ok)
                .await
                .unwrap();
        } else {
            assert_eq!(
                db.try_state_machine_transaction(ok).await.unwrap(),
                Committed(())
            );
        }
        assert_eq!(
            db.try_state_machine_transaction(ok).await.unwrap(),
            Committed(()),
            "iteration {iteration}"
        );
        assert_eq!(db.pool().num_idle(), 1);
        assert_eq!(db.pool().size(), 1);
    }
}

#[tokio::test]
async fn memory_nowait_immediately_after_blocking_write() {
    assert_sequential_writes(
        Database::connect_sqlite("sqlite::memory:").await.unwrap(),
        true,
    )
    .await;
}

#[tokio::test]
async fn memory_nowait_immediately_after_nowait_write() {
    assert_sequential_writes(
        Database::connect_sqlite("sqlite::memory:").await.unwrap(),
        false,
    )
    .await;
}

#[tokio::test]
async fn file_nowait_immediately_after_either_write() {
    let file = File::new().await;
    for blocking_first in [true, false] {
        let db = Database::connect_sqlite(format!("sqlite://{}", file.0.display()))
            .await
            .unwrap();
        assert_sequential_writes(db, blocking_first).await;
    }
}

#[tokio::test]
async fn exhausted_pool_is_contended_but_closed_pool_fails() {
    let observed = Observed::default();
    let db = Database::connect_sqlite("sqlite::memory:")
        .await
        .unwrap()
        .with_transaction_observer(observed.observer());
    let held = db.pool().acquire().await.unwrap();
    assert_eq!(
        timeout(PROMPT, db.try_state_machine_transaction(never))
            .await
            .unwrap()
            .unwrap(),
        Contended
    );
    assert_failed(&observed, InternalErrorCause::PoolTimeout);
    drop(held);
    db.pool().close().await;
    let error = db.try_state_machine_transaction(never).await.unwrap_err();
    assert_eq!(
        error.public_error().cause(),
        Some(InternalErrorCause::PoolClosed)
    );
    assert_failed(&observed, InternalErrorCause::PoolClosed);
}

#[tokio::test]
async fn non_lock_begin_failure_is_an_error_and_discards_the_connection() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = Database::new(file.pool(BUSY, 1).await).with_transaction_observer(observed.observer());
    execute_fixture(&db, "PRAGMA query_only = ON").await;
    let error = db.try_state_machine_transaction(never).await.unwrap_err();
    assert_eq!(
        error.public_error().cause(),
        Some(InternalErrorCause::Driver)
    );
    assert_failed(&observed, InternalErrorCause::Driver);
    assert_eq!(db.pool().size(), 0);
    assert_eq!(
        busy_timeout(&mut db.pool().acquire().await.unwrap()).await,
        5000
    );
}

fn note(id: &str) -> CreateObservedNoteInput {
    CreateObservedNoteInput {
        id: id.into(),
        label: SECRET_LABEL.into(),
    }
}

#[tokio::test]
async fn wal_writer_contends_without_wait_then_explicit_retry_commits_once() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = Database::new(file.pool(BUSY, 1).await).with_transaction_observer(observed.observer());
    let writer = Database::new(file.pool(BUSY, 1).await);
    let calls = AtomicUsize::new(0);
    // A connection-local marker distinguishes reuse from replacement.
    execute_fixture(&db, "CREATE TEMP TABLE marker (v INTEGER)").await;

    for (write, millis) in [(false, 5000), (true, 4321)] {
        if write {
            execute_fixture(&db, "PRAGMA busy_timeout = 4321").await;
        }
        let (ready, held) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        let holder = writer.clone();
        let task = tokio::spawn(async move {
            holder
                .transaction(TransactionMode::StateMachine, |tx| {
                    Box::pin(async move {
                        if write {
                            tx.insert::<ObservedNote>(note("holder")).await?;
                        }
                        ready.send(()).unwrap();
                        released.await.unwrap();
                        Ok(())
                    })
                })
                .await
                .unwrap();
        });
        held.await.unwrap();
        let start = std::time::Instant::now();
        let attempt = timeout(
            PROMPT,
            db.try_state_machine_transaction(|_| {
                calls.fetch_add(1, Ordering::SeqCst);
                Box::pin(async { Ok(()) })
            }),
        )
        .await
        .expect("must skip busy timeout")
        .unwrap();
        assert_eq!(attempt, Contended);
        assert!(start.elapsed() < PROMPT);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        assert_failed(&observed, InternalErrorCause::LockTimeout);
        assert_eq!(db.pool().num_idle(), 1);
        {
            let mut conn = db.pool().acquire().await.unwrap();
            assert_eq!(busy_timeout(&mut conn).await, millis);
            assert!(!conn.is_in_transaction());
            sqlx::query("SELECT * FROM marker")
                .execute(&mut *conn)
                .await
                .unwrap();
        }
        if write {
            // Ordinary StateMachine still waits on this very same connection.
            let blocking = db.transaction(TransactionMode::StateMachine, |_| {
                Box::pin(async { Ok(()) })
            });
            tokio::pin!(blocking);
            assert!(
                timeout(Duration::from_millis(120), &mut blocking)
                    .await
                    .is_err()
            );
            release.send(()).unwrap();
            blocking.await.unwrap();
            assert_eq!(observed.only().outcome, TransactionOutcome::Committed);
        } else {
            release.send(()).unwrap();
        }
        task.await.unwrap();
    }

    let result = db
        .try_state_machine_transaction(|tx| {
            calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                assert_eq!(tx.transaction_mode(), TransactionMode::StateMachine);
                assert_eq!(busy_timeout(tx.executor()?).await, 4321);
                sqlx::query("SELECT * FROM marker")
                    .execute(tx.executor()?)
                    .await?;
                tx.insert::<ObservedNote>(note("retry")).await?;
                Ok(42)
            })
        })
        .await
        .unwrap();
    assert_eq!(result, Committed(42));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(notes(&db).await, 1);
    let event = observed.only();
    assert_eq!(event.outcome, TransactionOutcome::Committed);
    assert!(event.hold_duration.is_some());
    assert_eq!(
        busy_timeout(&mut db.pool().acquire().await.unwrap()).await,
        4321
    );
}

// Own the attempt so leaving select! cancels it before the worker resumes.
async fn cancel_at<T: std::fmt::Debug>(
    attempt: impl Future<Output = T>,
    signal: impl Future<Output = ()>,
) {
    tokio::select! {
        result = attempt => panic!("completed before cancellation: {result:?}"),
        () = signal => {},
        () = tokio::time::sleep(BUSY) => panic!("never reached cancellation point"),
    }
}

pub(super) async fn cancel_during_timeout_change<T: std::fmt::Debug>(
    db: &Database,
    attempt: impl Future<Output = T>,
    after_cancel: impl FnOnce(),
) {
    let (paused, resume) = pause_timeout_change(db.pool(), false).await;
    cancel_at(attempt, paused.notified()).await;
    assert_eq!(db.pool().size(), 0, "cancelled lease was not detached");
    after_cancel();
    resume
        .send(())
        .expect("worker timed out before cancellation");
    assert_clean_after_cancellation(db).await;
}

pub(super) async fn pause_timeout_change(
    pool: &SqlitePool,
    restoring: bool,
) -> (Arc<Notify>, std::sync::mpsc::Sender<()>) {
    let mut conn = pool.acquire().await.unwrap();
    // Measure the statements preceding the target PRAGMA on this SQLite build.
    // Counting async polls can skip that entire interval on a fast worker.
    let steps = Arc::new(AtomicUsize::new(0));
    let counter = steps.clone();
    conn.lock_handle()
        .await
        .unwrap()
        .set_progress_handler(1, move || {
            counter.fetch_add(1, Ordering::Relaxed);
            true
        });
    assert_eq!(busy_timeout(&mut conn).await, 5000);
    let mut remaining = steps.load(Ordering::Relaxed);
    if restoring {
        sqlx::query_scalar::<_, i64>("PRAGMA busy_timeout = 0")
            .persistent(false)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        let tx = conn.begin_with("BEGIN IMMEDIATE").await.unwrap();
        remaining = steps.load(Ordering::Relaxed);
        tx.rollback().await.unwrap();
        sqlx::query("PRAGMA busy_timeout = 5000")
            .execute(&mut *conn)
            .await
            .unwrap();
    }
    let paused = Arc::new(Notify::new());
    let signal = paused.clone();
    let (resume, worker) = std::sync::mpsc::channel::<()>();
    {
        let mut handle = conn.lock_handle().await.unwrap();
        assert!(remaining > 0);
        let mut pause = Some(worker);
        handle.set_progress_handler(1, move || {
            if remaining > 0 {
                remaining -= 1;
            } else if let Some(worker) = pause.take() {
                signal.notify_one();
                let _ = worker.recv_timeout(BUSY);
            }
            true
        });
    }
    conn.return_to_pool().await;
    (paused, resume)
}

async fn assert_clean_after_cancellation(db: &Database) {
    let mut conn = timeout(PROMPT, db.pool().acquire()).await.unwrap().unwrap();
    assert!(!conn.is_in_transaction());
    assert_eq!(busy_timeout(&mut conn).await, 5000);
    conn.begin_with("BEGIN IMMEDIATE")
        .await
        .unwrap()
        .rollback()
        .await
        .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM observed_notes")
            .fetch_one(&mut *conn)
            .await
            .unwrap(),
        0
    );
    conn.return_to_pool().await;
}

#[tokio::test]
async fn cancel_during_acquisition_and_callback_never_recycles_dirty_state() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = Database::new(file.pool(BUSY, 1).await).with_transaction_observer(observed.observer());
    cancel_during_timeout_change(&db, db.try_state_machine_transaction(never), || {}).await;
    let event = observed.only();
    assert_eq!(event.outcome, TransactionOutcome::Dropped);
    assert!(event.hold_duration.is_none());

    let written = Arc::new(Notify::new());
    let entered = written.clone();
    let attempt = db.try_state_machine_transaction::<(), _>(|tx| {
        Box::pin(async move {
            assert_eq!(busy_timeout(tx.executor()?).await, 5000);
            tx.insert::<ObservedNote>(note("cancel")).await?;
            entered.notify_one();
            std::future::pending().await
        })
    });
    cancel_at(attempt, written.notified()).await;
    let event = observed.only();
    assert_eq!(event.outcome, TransactionOutcome::Dropped);
    assert!(event.hold_duration.is_some());
    assert_clean_after_cancellation(&db).await;
}

struct Hook(Arc<Mutex<Vec<MutationPhase>>>);

impl MutationHook for Hook {
    fn on_mutation<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        self.0.lock().unwrap().push(event.phase.clone());
        Box::pin(async { Ok(()) })
    }
}

#[tokio::test]
async fn callback_busy_is_an_error_and_only_committed_work_is_published() {
    let file = File::new().await;
    let observed = Observed::default();
    // Keep fixture setup and verification off the runner's single slot.
    let other = Database::new(file.pool(Duration::ZERO, 1).await);
    #[cfg(feature = "change-journal")]
    other
        .clone()
        .with_change_journal()
        .ensure_change_journal_recorder(&graphql_orm_entity_metadata())
        .await
        .unwrap();
    let db = Database::new(file.pool(BUSY, 1).await).with_transaction_observer(observed.observer());
    #[cfg(feature = "change-journal")]
    let db = db.with_change_journal();

    let mut db = db;
    let phases = Arc::new(Mutex::new(Vec::new()));
    db.set_mutation_hook(Hook(phases.clone()));
    let mut changes = db
        .ensure_event_sender::<ObservedNoteChangedEvent>()
        .subscribe();
    let deferred = Arc::new(AtomicUsize::new(0));
    for fail in [true, false] {
        let contender = other.pool().clone();
        let actions = deferred.clone();
        let sender = db.ensure_event_sender::<ObservedNoteChangedEvent>();
        let result = db
            .try_state_machine_transaction(|tx| {
                Box::pin(async move {
                    tx.insert::<ObservedNote>(note(if fail { "abort" } else { "keep" }))
                        .await?;
                    assert!(sender.is_empty());
                    tx.defer(move |_| async move {
                        actions.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, std::convert::Infallible>(())
                    });
                    if fail {
                        // The callback already holds the writer. Generate a real
                        // SQLITE_BUSY on another connection and propagate it unchanged.
                        contender
                            .begin_with("BEGIN IMMEDIATE")
                            .await?
                            .rollback()
                            .await?;
                        panic!("second writer acquired the lock")
                    }
                    Ok(())
                })
            })
            .await;
        assert_eq!(
            std::mem::take(&mut *phases.lock().unwrap()),
            [MutationPhase::Before, MutationPhase::After]
        );
        if fail {
            let error = result.unwrap_err();
            assert!(error.is_retryable());
            assert_eq!(
                error.public_error().cause(),
                Some(InternalErrorCause::LockTimeout)
            );
            assert_eq!(observed.only().outcome, TransactionOutcome::RolledBack);
            assert_eq!(notes(&other).await, 0);
            assert_eq!(deferred.load(Ordering::SeqCst), 0);
        } else {
            assert_eq!(result.unwrap(), Committed(()));
            assert_eq!(observed.only().outcome, TransactionOutcome::Committed);
            assert_eq!(notes(&db).await, 1);
            assert_eq!(deferred.load(Ordering::SeqCst), 1);
            changes.try_recv().expect("published after commit");
        }
        assert!(changes.try_recv().is_err());
    }
    #[cfg(feature = "change-journal")]
    {
        let journal = db
            .export_changes(ChangeWindow {
                after_sequence: None,
                until: i64::MAX,
            })
            .await
            .unwrap();
        assert_eq!(journal.len(), 1);
        assert_eq!(journal[0].primary_key, "keep");
    }
}

#[tokio::test]
async fn nested_attempt_is_rejected_and_panic_rolls_back() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = Database::new(file.pool(BUSY, 1).await).with_transaction_observer(observed.observer());
    let outer = db.clone();
    let nested = db.clone();
    let task = tokio::spawn(async move {
        outer
            .try_state_machine_transaction::<(), _>(|tx| {
                Box::pin(async move {
                    // Nested scope rejection takes priority over the exhausted pool.
                    let error = nested
                        .try_state_machine_transaction(never)
                        .await
                        .unwrap_err();
                    assert_eq!(error.public_error().code, OrmErrorCode::Conflict);
                    tx.insert::<ObservedNote>(note("panic")).await?;
                    panic!("abort after insert");
                })
            })
            .await
    });
    let panic = task.await.unwrap_err().into_panic();
    assert_eq!(panic.downcast_ref::<&str>(), Some(&"abort after insert"));
    assert_eq!(observed.only().outcome, TransactionOutcome::Dropped);
    assert_eq!(notes(&db).await, 0);
    assert_eq!(
        busy_timeout(&mut db.pool().acquire().await.unwrap()).await,
        5000
    );
}

async fn memory_notes() -> Database {
    let db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    sqlx::query("CREATE TABLE observed_notes (id TEXT PRIMARY KEY, label TEXT NOT NULL)")
        .execute(db.pool())
        .await
        .unwrap();
    db
}

#[tokio::test]
async fn memory_nowait_after_generated_query() {
    let db = memory_notes().await;
    let schema = schema(&db).finish();
    for iteration in 0..50 {
        let response = schema
            .execute("{ observedNotes { edges { node { id } } } }")
            .await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(
            db.try_state_machine_transaction(ok).await.unwrap(),
            Committed(()),
            "iteration {iteration}"
        );
    }
}

#[tokio::test]
async fn memory_nowait_after_generated_create() {
    let db = memory_notes().await;
    let schema = schema(&db).finish();
    for iteration in 0..50 {
        let response = schema.execute(create(&iteration.to_string())).await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(
            db.try_state_machine_transaction(ok).await.unwrap(),
            Committed(()),
            "iteration {iteration}"
        );
    }
}

#[tokio::test]
async fn memory_nowait_after_default_transaction() {
    let db = memory_notes().await;
    for iteration in 0..50 {
        db.transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.insert::<ObservedNote>(note(&iteration.to_string()))
                    .await?;
                Ok(())
            })
        })
        .await
        .unwrap();
        assert_eq!(
            db.try_state_machine_transaction(ok).await.unwrap(),
            Committed(()),
            "iteration {iteration}"
        );
    }
}

#[tokio::test(flavor = "current_thread")]
async fn memory_nowait_after_refresh_commits_without_retry() {
    let db = memory_notes().await;
    for _ in 0..50 {
        let mut attempts = 0;
        loop {
            attempts += 1;
            let rows = EntityQuery::<ObservedNote>::new()
                .fetch_all(&db)
                .await
                .unwrap();
            let result = db
                .try_state_machine_transaction(|_| Box::pin(async move { Ok(rows.len()) }))
                .await
                .unwrap();
            match result {
                Committed(count) => {
                    assert_eq!(count, 0);
                    assert_eq!(attempts, 1);
                    break;
                }
                Contended => assert!(attempts < 1000, "refresh loop made no progress"),
            }
        }
    }
}

#[tokio::test]
async fn memory_nowait_after_rollback() {
    let db = memory_notes().await;
    db.transaction::<(), _>(TransactionMode::Default, |_| {
        Box::pin(async { Err(OrmPublicError::new(OrmErrorCode::Conflict)) })
    })
    .await
    .unwrap_err();
    assert_eq!(
        db.try_state_machine_transaction(ok).await.unwrap(),
        Committed(())
    );
    let schema = schema(&db).finish();
    assert!(schema.execute(create("duplicate")).await.errors.is_empty());
    assert!(!schema.execute(create("duplicate")).await.errors.is_empty());
    assert_eq!(
        db.try_state_machine_transaction(ok).await.unwrap(),
        Committed(())
    );
}

#[tokio::test]
async fn single_slot_nowait_after_read_snapshot() {
    let file = File::new().await;
    let db = Database::new(file.pool(BUSY, 1).await);
    db.read_snapshot_transaction(|_| Box::pin(async { Ok(()) }))
        .await
        .unwrap();
    assert_eq!(
        db.try_state_machine_transaction(ok).await.unwrap(),
        Committed(())
    );
    db.transaction(TransactionMode::ReadSnapshot, ok)
        .await
        .unwrap();
    assert_eq!(
        db.try_state_machine_transaction(ok).await.unwrap(),
        Committed(())
    );
}

#[tokio::test]
async fn cancelling_during_checkout_return_preserves_private_memory() {
    use graphql_orm::graphql::orm::{execute_with_binds, fetch_rows};
    let returning = Arc::new(Notify::new());
    let resume = Arc::new(Notify::new());
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .test_before_acquire(false)
        .after_release({
            let returning = returning.clone();
            let resume = resume.clone();
            move |_, _| {
                let returning = returning.clone();
                let resume = resume.clone();
                Box::pin(async move {
                    returning.notify_one();
                    resume.notified().await;
                    Ok(true)
                })
            }
        })
        .connect_with(
            SqliteConnectOptions::new()
                .in_memory(true)
                .shared_cache(false),
        )
        .await
        .unwrap();

    // Drop the caller while SQLx is returning the only copy of the database.
    {
        let create =
            execute_with_binds::<SqliteBackend>("CREATE TABLE marker(id INTEGER)", &[], &pool);
        tokio::select! {
            result = create => panic!("returned before release completed: {result:?}"),
            () = returning.notified() => {}
            () = tokio::time::sleep(PROMPT) => panic!("return did not start"),
        }
    }
    resume.notify_one();
    timeout(PROMPT, async {
        let read = fetch_rows::<SqliteBackend>(&pool, "SELECT * FROM marker", &[]);
        let (rows, ()) = tokio::join!(read, async {
            returning.notified().await;
            resume.notify_one();
        });
        assert!(rows.unwrap().is_empty());
        pool.close().await;
    })
    .await
    .expect("cancelled return leaked the checkout");
}

#[tokio::test]
async fn closing_pool_during_default_transaction_finishes() {
    let db = Database::connect_sqlite("sqlite::memory:").await.unwrap();
    let (entered, ready) = tokio::sync::oneshot::channel();
    let pool = db.pool().clone();
    timeout(PROMPT, async {
        let transaction = db.transaction(TransactionMode::Default, |_| {
            Box::pin(async move {
                entered.send(()).unwrap();
                pool.close_event().await;
                Ok(())
            })
        });
        let (result, ()) = tokio::join!(transaction, async {
            ready.await.unwrap();
            db.pool().close().await;
        });
        result.unwrap();
    })
    .await
    .expect("pool close waited forever for the checkout");
}

const UPDATE: &str =
    r#"mutation { updateObservedNote(id: "one", input: { label: "changed" }) { success } }"#;

fn no_wait(query: impl Into<String>) -> async_graphql::Request {
    async_graphql::Request::new(query).data(SqliteMutationNoWait)
}

struct Admission(Arc<Mutex<Vec<u32>>>);

impl EntityPolicy for Admission {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if kind == EntityAccessKind::Write && surface == EntityAccessSurface::GraphqlMutation {
            self.0
                .lock()
                .unwrap()
                .push(*ctx.unwrap().data_unchecked::<u32>());
        }
        Box::pin(async { Ok(true) })
    }
}

fn assert_contention(response: &async_graphql::Response, expected: SqliteMutationContention) {
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(
        error_code(response).as_deref(),
        Some("SERVICE_UNAVAILABLE"),
        "{response:?}"
    );
    let error = &response.errors[0];
    assert_eq!(SqliteMutationContention::from_error(error), Some(expected));
    let name = match expected {
        SqliteMutationContention::Pool => "pool",
        SqliteMutationContention::Writer => "writer",
    };
    assert_eq!(
        error
            .extensions
            .as_ref()
            .unwrap()
            .get("sqliteMutationContention"),
        Some(&async_graphql::Value::from(name))
    );
    let wire: async_graphql::ServerError =
        serde_json::from_value(serde_json::to_value(error).unwrap()).unwrap();
    assert_eq!(SqliteMutationContention::from_error(&wire), None);
}

#[tokio::test]
async fn generated_update_refuses_a_held_writer_before_hooks() {
    let file = File::new().await;
    let observed = Observed::default();
    let mut db = Database::new(file.pool(BUSY, 1).await)
        .with_transaction_observer(observed.observer())
        .with_mutation_error_outcome(true);
    let phases = Arc::new(Mutex::new(Vec::new()));
    let admissions = Arc::new(Mutex::new(Vec::new()));
    db.set_entity_policy(Admission(admissions.clone()));
    db.set_mutation_hook(Hook(phases.clone()));
    let mut changes = db
        .ensure_event_sender::<ObservedNoteChangedEvent>()
        .subscribe();
    execute_fixture(&db, "INSERT INTO observed_notes VALUES ('one','original')").await;
    let schema = schema(&db).finish();
    let holder = file.pool(BUSY, 1).await;
    let blocker = holder.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let response = timeout(PROMPT, schema.execute(no_wait(UPDATE).data(1u32)))
        .await
        .expect("writer admission must not queue");
    assert_contention(&response, SqliteMutationContention::Writer);
    assert_eq!(
        response.errors[0]
            .extensions
            .as_ref()
            .unwrap()
            .get("outcome"),
        Some(&async_graphql::Value::from("refused"))
    );
    assert_eq!(*admissions.lock().unwrap(), [1]);
    assert!(phases.lock().unwrap().is_empty());
    assert!(changes.try_recv().is_err());
    assert_failed(&observed, InternalErrorCause::LockTimeout);
    let mut conn = db.pool().acquire().await.unwrap();
    assert_eq!(busy_timeout(&mut conn).await, 5000);
    assert!(!conn.is_in_transaction());
    let label = "SELECT label FROM observed_notes WHERE id = 'one'";
    assert_eq!(
        sqlx::query_scalar::<_, String>(label)
            .fetch_one(&mut *conn)
            .await
            .unwrap(),
        "original"
    );
    conn.return_to_pool().await;
    blocker.rollback().await.unwrap();

    let response = schema.execute(no_wait(UPDATE).data(2u32)).await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(*admissions.lock().unwrap(), [1, 2]);
    assert_eq!(
        *phases.lock().unwrap(),
        [MutationPhase::Before, MutationPhase::After]
    );
    assert_eq!(observed.only().outcome, TransactionOutcome::Committed);
    changes.try_recv().unwrap();
    assert!(changes.try_recv().is_err());
    assert_eq!(
        sqlx::query_scalar::<_, String>(label)
            .fetch_one(db.pool())
            .await
            .unwrap(),
        "changed"
    );
}

#[tokio::test]
async fn generated_single_and_bulk_refuse_pool_exhaustion_but_not_closure() {
    let file = File::new().await;
    let observed = Observed::default();
    let mut db =
        Database::new(file.pool(BUSY, 1).await).with_transaction_observer(observed.observer());
    let phases = Arc::new(Mutex::new(Vec::new()));
    db.set_mutation_hook(Hook(phases.clone()));
    let schema = schema(&db).finish();
    let mut held = db.pool().acquire().await.unwrap();
    for query in [
        &create("one"),
        UPDATE,
        r#"mutation { updateObservedNotes(where: {id: {eq: "one"}}, input: {label: "changed"}) { success } }"#,
        r#"mutation { deleteObservedNotes(where: {id: {eq: "one"}}) { success } }"#,
    ] {
        let response = timeout(PROMPT, schema.execute(no_wait(query)))
            .await
            .unwrap();
        assert_contention(&response, SqliteMutationContention::Pool);
        let event = observed.only();
        assert_eq!(event.outcome, TransactionOutcome::BeginFailed);
        assert_eq!(event.cause, Some(InternalErrorCause::PoolTimeout));
    }
    assert!(phases.lock().unwrap().is_empty());
    held.return_to_pool().await;
    assert_eq!(notes(&db).await, 0);
    db.pool().close().await;
    let response = schema.execute(no_wait(create("closed"))).await;
    assert_eq!(
        SqliteMutationContention::from_error(&response.errors[0]),
        None
    );
    assert_eq!(observed.only().cause, Some(InternalErrorCause::PoolClosed));
}

struct DeferThenRefuse(Arc<AtomicUsize>);

impl MutationHook for DeferThenRefuse {
    fn on_mutation<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        tx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if event.phase == MutationPhase::After {
                let actions = self.0.clone();
                tx.defer(move |_| async move {
                    actions.fetch_add(1, Ordering::SeqCst);
                    Ok::<_, std::convert::Infallible>(())
                });
                if *ctx.unwrap().data_unchecked::<bool>() {
                    // The same wire code and label from a callback prove nothing.
                    let mut error =
                        OrmPublicError::new(OrmErrorCode::ServiceUnavailable).into_graphql_error();
                    error
                        .extensions
                        .as_mut()
                        .unwrap()
                        .set("sqliteMutationContention", "writer");
                    return Err(error);
                }
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn generated_hook_refusal_rolls_back_without_signalling_contention() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = file.database(BUSY, Some(&observed)).await;
    #[cfg(feature = "change-journal")]
    let db = {
        let db = db.with_change_journal();
        db.ensure_change_journal_recorder(&graphql_orm_entity_metadata())
            .await
            .unwrap();
        db
    };
    let mut db = db;
    let actions = Arc::new(AtomicUsize::new(0));
    db.set_mutation_hook(DeferThenRefuse(actions.clone()));
    let schema = schema(&db).finish();
    let response = schema.execute(no_wait(create("rollback")).data(true)).await;
    assert_eq!(
        error_code(&response).as_deref(),
        Some("SERVICE_UNAVAILABLE"),
        "{response:?}"
    );
    assert_eq!(
        SqliteMutationContention::from_error(&response.errors[0]),
        None
    );
    assert!(matches!(
        observed.only().outcome,
        TransactionOutcome::RolledBack | TransactionOutcome::Dropped
    ));
    assert_eq!(notes(&db).await, 0);
    assert_eq!(actions.load(Ordering::SeqCst), 0);

    let response = schema.execute(no_wait(create("keep")).data(false)).await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(observed.only().outcome, TransactionOutcome::Committed);
    assert_eq!(actions.load(Ordering::SeqCst), 1);
    #[cfg(feature = "change-journal")]
    {
        let journal = db
            .export_changes(ChangeWindow {
                after_sequence: None,
                until: i64::MAX,
            })
            .await
            .unwrap();
        assert_eq!(journal.len(), 1);
        assert_eq!(journal[0].primary_key, "keep");
    }
}

#[tokio::test]
async fn generated_update_still_waits_by_default() {
    let file = File::new().await;
    let db = Database::new(file.pool(BUSY, 1).await);
    execute_fixture(&db, "INSERT INTO observed_notes VALUES ('one','original')").await;
    let holder = file.pool(BUSY, 1).await;
    let blocker = holder.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let schema = schema(&db).finish();
    let mut pending = Box::pin(schema.execute(UPDATE));
    assert!(timeout(SHORT_BUSY, &mut pending).await.is_err());
    blocker.rollback().await.unwrap();
    let response = pending.await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        sqlx::query_scalar::<_, String>("SELECT label FROM observed_notes")
            .fetch_one(db.pool())
            .await
            .unwrap(),
        "changed"
    );
}

struct StallAfterWrite(Arc<Notify>);

impl MutationHook for StallAfterWrite {
    fn on_mutation<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        tx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if event.phase == MutationPhase::After {
                assert_eq!(
                    busy_timeout(tx.executor().map_err(OrmPublicError::from)?).await,
                    5000
                );
                self.0.notify_one();
                std::future::pending::<()>().await;
            }
            Ok(())
        })
    }
}

#[tokio::test]
async fn generated_cancellation_restores_or_discards_the_owned_lease() {
    let file = File::new().await;
    let mut db = Database::new(file.pool(BUSY, 1).await);
    let written = Arc::new(Notify::new());
    db.set_mutation_hook(StallAfterWrite(written.clone()));
    let schema = schema(&db).finish();
    let attempt = || schema.execute(no_wait(create("cancel")));
    cancel_during_timeout_change(&db, attempt(), || {}).await;
    cancel_at(attempt(), written.notified()).await;
    assert_clean_after_cancellation(&db).await;
}
