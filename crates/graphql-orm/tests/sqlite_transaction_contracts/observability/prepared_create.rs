//! Standalone create preparation runs once per admitted root, before checkout.
use super::{Arc, BoxFuture, Duration, File, OrmPublicError, SqlitePool};
use graphql_orm::prelude::*;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::SeqCst};
use tokio::sync::{Notify, OwnedMutexGuard};
use tokio::time::timeout;

const LIMIT: Duration = Duration::from_secs(5);

#[derive(async_graphql::InputObject)]
struct Review {
    evidence: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "observed_notes",
    plural = "PreparedNotes",
    auth = "required",
    transient_input(type = "Review", on = "create", prepare_create = "prepare")
)]
struct PreparedNote {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    label: String,
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(
    backend = "sqlite",
    table = "optional_notes",
    plural = "OptionalNotes",
    auth = "required",
    transient_input(
        type = "Review",
        on = "create",
        required = false,
        prepare_create = "prepare_optional"
    )
)]
struct OptionalNote {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    id: String,
    label: String,
}

schema_roots! { query_custom_ops: [], entities: [PreparedNote, OptionalNote] }

struct OptionalDecision;

async fn prepare_optional(
    ctx: &async_graphql::Context<'_>,
    input: &CreateOptionalNoteInput,
    review: Option<&Review>,
) -> async_graphql::Result<OptionalDecision> {
    assert_eq!(input.id, "outer");
    assert!(review.is_none());
    ctx.data_unchecked::<Arc<Probe>>()
        .calls
        .fetch_add(1, SeqCst);
    Ok(OptionalDecision)
}

#[derive(Default)]
struct Probe {
    lock: Arc<tokio::sync::Mutex<()>>,
    prepared: Notify,
    resume: Notify,
    calls: AtomicUsize,
    hooks: AtomicUsize,
    written: Notify,
    clock: AtomicUsize,
    deny: AtomicBool,
}

// Deliberately neither Debug nor Clone nor serializable.
struct Decision {
    _guard: OwnedMutexGuard<()>,
    id: String,
    private: String,
    expires: usize,
}

async fn prepare(
    ctx: &async_graphql::Context<'_>,
    input: &CreatePreparedNoteInput,
    review: &Review,
) -> async_graphql::Result<Decision> {
    let probe = ctx.data_unchecked::<Arc<Probe>>();
    probe.calls.fetch_add(1, SeqCst);
    let guard = probe.lock.clone().try_lock_owned().unwrap();
    probe.prepared.notify_one();
    match input.id.as_str() {
        "delay" => probe.resume.notified().await,
        "deny" => return Err(async_graphql::Error::new(review.evidence.clone())),
        _ => {}
    }
    Ok(Decision {
        _guard: guard,
        id: input.id.clone(),
        private: format!("private-{}", review.evidence),
        expires: probe.clock.load(SeqCst) + 1,
    })
}

struct Policy(Arc<Probe>);

impl EntityPolicy for Policy {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(!self.0.deny.load(SeqCst)) })
    }
}

struct Hook(Arc<Probe>);

impl MutationHook for Hook {
    fn on_mutation<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        tx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            self.0.hooks.fetch_add(1, SeqCst);
            if event.id == "nested" {
                assert!(tx.create_preparation::<OptionalDecision>().is_none());
                return Ok(());
            }
            if event.id == "outer" {
                assert!(tx.transient_input::<Review>().is_none());
                assert!(tx.create_preparation::<OptionalDecision>().is_some());
                if matches!(event.phase, MutationPhase::Before) {
                    tx.insert::<super::ObservedNote>(super::CreateObservedNoteInput {
                        id: "nested".into(),
                        label: "child".into(),
                    })
                    .await
                    .unwrap();
                    assert!(tx.create_preparation::<OptionalDecision>().is_some());
                }
                return Ok(());
            }
            let decision = tx.create_preparation::<Decision>().unwrap();
            let review = tx.transient_input::<Review>().unwrap();
            assert_eq!(decision.id, event.id);
            assert_eq!(decision.private, format!("private-{}", review.evidence));
            assert_eq!(review.evidence, format!("secret-{}", event.id));
            assert!(!format!("{:?}", event.changes).contains("secret-"));
            assert!(tx.extension::<Decision>().is_none());
            assert!(self.0.lock.try_lock().is_err());
            if matches!(event.phase, MutationPhase::Before) {
                let expired = self.0.clock.load(SeqCst) >= decision.expires;
                if let Some(other) = ctx.unwrap().data_opt::<SqlitePool>() {
                    // Before even the first hook statement the writer must be held.
                    let error = other.begin_with("BEGIN IMMEDIATE").await.unwrap_err();
                    assert_eq!(
                        error.as_database_error().unwrap().code().as_deref(),
                        Some("5")
                    );
                }
                tx.execute("INSERT INTO checks VALUES (1)", &[])
                    .await
                    .unwrap();
                if expired {
                    return Err(OrmPublicError::forbidden().into_graphql_error());
                }
            } else if event.id == "stall" {
                self.0.written.notify_one();
                std::future::pending::<()>().await;
            } else if event.id == "rollback" {
                return Err(OrmPublicError::forbidden().into_graphql_error());
            }
            Ok(())
        })
    }
}

async fn fixture(file: &File) -> (AppSchema, Arc<Probe>, SqlitePool) {
    let pool = file.pool(LIMIT, 1).await;
    sqlx::query("CREATE TABLE checks (n INTEGER)")
        .execute(&pool)
        .await
        .unwrap();
    let probe = Arc::new(Probe::default());
    let mut db = Database::new(pool.clone());
    db.set_entity_policy(Policy(probe.clone()));
    db.set_mutation_hook(Hook(probe.clone()));
    (schema_builder(db).data(probe.clone()).finish(), probe, pool)
}

fn field(id: &str) -> String {
    format!(
        r#"{id}: createPreparedNote(input: {{ id: "{id}", label: "public" }}, transient: {{ evidence: "secret-{id}" }}) {{ success preparedNote {{ id label }} }}"#
    )
}

fn request(id: &str) -> async_graphql::Request {
    async_graphql::Request::new(format!("mutation {{ {} }}", field(id)))
        .data(AuthSubject::new("tester"))
}

async fn counts(pool: &SqlitePool) -> (i64, i64) {
    sqlx::query_as("SELECT (SELECT count(*) FROM observed_notes), (SELECT count(*) FROM checks)")
        .fetch_one(pool)
        .await
        .unwrap()
}

#[tokio::test]
async fn omitted_optional_argument_prepares_only_the_outer_write() {
    let file = File::new().await;
    let (schema, probe, pool) = fixture(&file).await;
    sqlx::query("CREATE TABLE optional_notes (id TEXT PRIMARY KEY, label TEXT NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();
    let response = schema.execute(async_graphql::Request::new(
        r#"mutation { createOptionalNote(input: { id: "outer", label: "parent" }) { success } }"#,
    ).data(AuthSubject::new("tester"))).await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(probe.calls.load(SeqCst), 1);
    assert_eq!(probe.hooks.load(SeqCst), 4);
    assert_eq!(counts(&pool).await, (1, 0));
}

#[tokio::test]
async fn aliases_keep_distinct_evidence_and_release_before_the_next_invocation() {
    let file = File::new().await;
    let (schema, probe, pool) = fixture(&file).await;
    let response = schema
        .execute(
            async_graphql::Request::new(format!(
                "mutation {{ {} {} }}",
                field("first"),
                field("second")
            ))
            .data(AuthSubject::new("tester")),
        )
        .await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert!(
        !serde_json::to_string(&response)
            .unwrap()
            .contains("secret-")
    );
    assert_eq!(probe.calls.load(SeqCst), 2);
    assert_eq!(probe.hooks.load(SeqCst), 4);
    assert!(probe.lock.try_lock().is_ok());
    assert_eq!(counts(&pool).await, (2, 2));
}

#[tokio::test]
async fn delayed_preparation_leaves_the_pool_and_writer_free_then_rechecks_expiry() {
    let file = File::new().await;
    let (schema, probe, pool) = fixture(&file).await;
    let other = file.pool(Duration::ZERO, 1).await;
    let delayed = request("delay").data(other.clone());
    let attempt = tokio::spawn(async move { schema.execute(delayed).await });
    timeout(LIMIT, probe.prepared.notified()).await.unwrap();
    assert!(probe.lock.try_lock().is_err());
    let mut checkout = timeout(LIMIT, pool.acquire()).await.unwrap().unwrap();
    checkout.return_to_pool().await;
    let writer = timeout(LIMIT, other.begin_with("BEGIN IMMEDIATE"))
        .await
        .unwrap()
        .unwrap();
    probe.resume.notify_one();
    timeout(LIMIT, async {
        while pool.num_idle() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(probe.hooks.load(SeqCst), 0);
    assert!(probe.lock.try_lock().is_err());
    probe.clock.store(1, SeqCst);
    writer.rollback().await.unwrap();
    let response = attempt.await.unwrap();
    assert_eq!(response.errors.len(), 1);
    assert_eq!(probe.hooks.load(SeqCst), 1);
    assert!(probe.lock.try_lock().is_ok());
    assert_eq!(counts(&pool).await, (0, 0));
}

#[tokio::test]
async fn admission_precedes_preparation_and_refusals_are_private() {
    let file = File::new().await;
    let (schema, probe, pool) = fixture(&file).await;
    let response = schema
        .execute(format!("mutation {{ {} }}", field("anonymous")))
        .await;
    assert!(!response.errors.is_empty());
    probe.deny.store(true, SeqCst);
    assert!(!schema.execute(request("blocked")).await.errors.is_empty());
    assert_eq!(probe.calls.load(SeqCst), 0);
    probe.deny.store(false, SeqCst);
    let response = schema.execute(request("deny")).await;
    assert_eq!(response.errors.len(), 1);
    assert!(
        !serde_json::to_string(&response)
            .unwrap()
            .contains("secret-")
    );
    assert_eq!(probe.calls.load(SeqCst), 1);
    assert_eq!(probe.hooks.load(SeqCst), 0);
    assert!(probe.lock.try_lock().is_ok());
    assert_eq!(counts(&pool).await, (0, 0));
}

#[tokio::test]
async fn no_wait_refuses_before_hooks_and_releases_preparation() {
    let file = File::new().await;
    let (schema, probe, pool) = fixture(&file).await;
    let mut held = pool.acquire().await.unwrap();
    let attempt = || schema.execute(request("busy").data(SqliteMutationNoWait));
    let response = timeout(Duration::from_secs(1), attempt()).await.unwrap();
    assert_eq!(
        SqliteMutationContention::from_error(&response.errors[0]),
        Some(SqliteMutationContention::Pool)
    );
    held.return_to_pool().await;
    let other = file.pool(LIMIT, 1).await;
    let writer = other.begin_with("BEGIN IMMEDIATE").await.unwrap();
    let response = timeout(Duration::from_secs(1), attempt()).await.unwrap();
    assert_eq!(
        SqliteMutationContention::from_error(&response.errors[0]),
        Some(SqliteMutationContention::Writer)
    );
    assert_eq!(probe.calls.load(SeqCst), 2);
    assert_eq!(probe.hooks.load(SeqCst), 0);
    assert!(probe.lock.try_lock().is_ok());
    writer.rollback().await.unwrap();
    assert!(attempt().await.errors.is_empty());
    assert!(probe.lock.try_lock().is_ok());
}

#[tokio::test]
async fn cancelling_preparation_drops_the_guard_without_a_transaction() {
    let file = File::new().await;
    let (schema, probe, pool) = fixture(&file).await;
    let attempt = tokio::spawn(async move { schema.execute(request("delay")).await });
    timeout(LIMIT, probe.prepared.notified()).await.unwrap();
    attempt.abort();
    assert!(attempt.await.unwrap_err().is_cancelled());
    assert!(probe.lock.try_lock().is_ok());
    assert_eq!(counts(&pool).await, (0, 0));
}

#[tokio::test]
async fn guard_survives_cancellation_until_the_sqlite_worker_finishes() {
    for id in ["commit", "rollback", "stall"] {
        let file = File::new().await;
        let (schema, probe, pool) = fixture(&file).await;
        let reached = Arc::new(Notify::new());
        let (release, wait) = std::sync::mpsc::channel();
        let pause = {
            let reached = reached.clone();
            move || {
                reached.notify_one();
                let _ = wait.recv_timeout(LIMIT);
            }
        };
        let mut conn = pool.acquire().await.unwrap();
        {
            let mut handle = conn.lock_handle().await.unwrap();
            if id == "commit" {
                handle.set_commit_hook(move || {
                    pause();
                    true
                });
            } else {
                handle.set_rollback_hook(pause);
            }
        }
        conn.return_to_pool().await;
        let attempt = tokio::spawn(async move { schema.execute(request(id)).await });
        if id == "stall" {
            timeout(LIMIT, probe.written.notified()).await.unwrap();
            attempt.abort();
        }
        timeout(LIMIT, reached.notified()).await.unwrap();
        attempt.abort();
        assert!(attempt.await.unwrap_err().is_cancelled());
        assert!(probe.lock.try_lock().is_err(), "{id}");
        release.send(()).unwrap();
        drop(timeout(LIMIT, probe.lock.lock()).await.unwrap());
        let expected = if id == "commit" { (1, 1) } else { (0, 0) };
        assert_eq!(counts(&pool).await, expected);
    }
}

#[tokio::test]
async fn after_refusal_rolls_back_the_insert_and_hook_write() {
    let file = File::new().await;
    let (schema, probe, pool) = fixture(&file).await;
    assert!(!schema.execute(request("rollback")).await.errors.is_empty());
    assert_eq!(probe.hooks.load(SeqCst), 2);
    assert!(probe.lock.try_lock().is_ok());
    assert_eq!(counts(&pool).await, (0, 0));
}

#[tokio::test]
async fn cancellation_during_begin_keeps_the_guard_until_worker_cleanup() {
    let file = File::new().await;
    let (schema, probe, pool) = fixture(&file).await;
    let mut conn = pool.acquire().await.unwrap();
    let reached = Arc::new(Notify::new());
    let signal = reached.clone();
    let (resume, wait) = std::sync::mpsc::channel::<()>();
    let mut pause = Some(wait);
    conn.lock_handle()
        .await
        .unwrap()
        .set_progress_handler(1, move || {
            if let Some(wait) = pause.take() {
                signal.notify_one();
                let _ = wait.recv_timeout(LIMIT);
            }
            true
        });
    conn.return_to_pool().await;
    let attempt = tokio::spawn(async move { schema.execute(request("begin")).await });
    timeout(LIMIT, reached.notified()).await.unwrap();
    attempt.abort();
    assert!(attempt.await.unwrap_err().is_cancelled());
    assert!(probe.lock.try_lock().is_err());
    resume.send(()).unwrap();
    drop(timeout(LIMIT, probe.lock.lock()).await.unwrap());
    assert_eq!(probe.hooks.load(SeqCst), 0);
    assert_eq!(counts(&pool).await, (0, 0));
}

#[tokio::test]
async fn cancelled_no_wait_keeps_the_guard_while_the_detached_worker_finishes() {
    let file = File::new().await;
    let (schema, probe, pool) = fixture(&file).await;
    super::nowait::cancel_during_timeout_change(
        &Database::new(pool),
        schema.execute(request("busy").data(SqliteMutationNoWait)),
        || assert!(probe.lock.try_lock().is_err()),
    )
    .await;
    drop(timeout(LIMIT, probe.lock.lock()).await.unwrap());
    assert_eq!(probe.hooks.load(SeqCst), 0);
}

#[test]
fn drop_outside_tokio_during_no_wait_timeout_restoration() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let file = runtime.block_on(File::new());
    let (schema, probe, pool) = runtime.block_on(fixture(&file));
    let (paused, resume) = runtime.block_on(super::nowait::pause_timeout_change(&pool, true));
    let mut attempt = Box::pin(schema.execute(request("busy").data(SqliteMutationNoWait)));
    runtime.block_on(async {
        tokio::select! {
            response = &mut attempt => panic!("unexpected completion: {response:?}"),
            result = timeout(LIMIT, paused.notified()) => result.unwrap(),
        }
    });
    drop(attempt);
    assert_eq!(pool.size(), 0);
    assert!(probe.lock.try_lock().is_err());
    runtime.block_on(async {
        use sqlx::Connection as _;
        let mut replacement = pool.acquire().await.unwrap();
        sqlx::query("PRAGMA busy_timeout = 0")
            .execute(&mut *replacement)
            .await
            .unwrap();
        let error = replacement.begin_with("BEGIN IMMEDIATE").await.unwrap_err();
        assert_eq!(
            error.as_database_error().unwrap().code().as_deref(),
            Some("5")
        );
        assert!(probe.lock.try_lock().is_err());
        resume.send(()).unwrap();
        drop(timeout(LIMIT, probe.lock.lock()).await.unwrap());
        replacement
            .begin_with("BEGIN IMMEDIATE")
            .await
            .unwrap()
            .rollback()
            .await
            .unwrap();
        replacement.return_to_pool().await;
        assert_eq!(counts(&pool).await, (0, 0));
    });
}

#[test]
fn drop_outside_tokio_during_after_hook_retains_guard_until_rollback() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let file = runtime.block_on(File::new());
    let (schema, probe, pool) = runtime.block_on(fixture(&file));
    let paused = Arc::new(Notify::new());
    let signal = paused.clone();
    let (resume, wait) = std::sync::mpsc::channel();
    let mut attempt = Box::pin(schema.execute(request("stall")));
    runtime.block_on(async {
        let mut conn = pool.acquire().await.unwrap();
        conn.lock_handle()
            .await
            .unwrap()
            .set_rollback_hook(move || {
                signal.notify_one();
                let _ = wait.recv_timeout(LIMIT);
            });
        conn.return_to_pool().await;
        tokio::select! {
            response = &mut attempt => panic!("unexpected completion: {response:?}"),
            result = timeout(LIMIT, probe.written.notified()) => result.unwrap(),
        }
    });
    drop(attempt);
    runtime.block_on(async {
        timeout(LIMIT, paused.notified()).await.unwrap();
        assert!(probe.lock.try_lock().is_err());
        resume.send(()).unwrap();
        drop(timeout(LIMIT, probe.lock.lock()).await.unwrap());
        assert_eq!(counts(&pool).await, (0, 0));
    });
}
