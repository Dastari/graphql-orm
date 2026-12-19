//! Non-sensitive internal-error causes and the transaction observer (#1622).
//!
//! A host that sees `SERVICE_UNAVAILABLE` can tell a lock timeout from a pool
//! timeout or a driver failure without `GRAPHQL_ORM_LOG_INTERNAL_ERRORS`, and a
//! registered observer reports how long each ORM-managed transaction waited for
//! and held the write lock.

#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

mod nowait;
mod prepared_create;

use graphql_orm::db::{
    TransactionObservation, TransactionOperationLabels, TransactionOutcome,
    with_transaction_operation,
};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::errors::{InternalErrorCause, OrmErrorCode, OrmPublicError};
use graphql_orm::prelude::*;
use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePool, SqlitePoolOptions};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    backend = "sqlite",
    table = "observed_notes",
    plural = "ObservedNotes",
    policy = "open"
)]
struct ObservedNote {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    #[filterable(type = "string")]
    id: String,
    label: String,
}

schema_roots! { backend: "sqlite", query_custom_ops: [], entities: [ObservedNote] }

/// A value no event field may ever carry: it is the inserted row's label.
const SECRET_LABEL: &str = "synthetic-secret-label";
/// Busy timeout of the connection under test when it is expected to give up.
const SHORT_BUSY: Duration = Duration::from_millis(200);
/// How long a competing writer holds the lock in the contention tests.
const HOLD: Duration = Duration::from_millis(400);

// ---------------------------------------------------------------------------
// Event capture
// ---------------------------------------------------------------------------

type Fields = BTreeMap<String, String>;

/// Records every `graphql_orm::internal_error` event on this thread.
#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<Fields>>>);

impl Capture {
    fn install(&self) -> tracing::subscriber::DefaultGuard {
        tracing::subscriber::set_default(self.clone())
    }

    fn events(&self) -> Vec<Fields> {
        self.0.lock().unwrap().clone()
    }

    /// The single internal-error event recorded since the capture began.
    fn only(&self) -> Fields {
        let events = self.events();
        assert_eq!(events.len(), 1, "{events:#?}");
        events.into_iter().next().unwrap()
    }
}

struct Visitor<'a>(&'a mut Fields);

impl tracing::field::Visit for Visitor<'_> {
    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        self.0.insert(field.name().to_string(), value.to_string());
    }
    fn record_bool(&mut self, field: &tracing::field::Field, value: bool) {
        self.0.insert(field.name().to_string(), value.to_string());
    }
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        self.0
            .insert(field.name().to_string(), format!("{value:?}"));
    }
}

impl tracing::Subscriber for Capture {
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target() == "graphql_orm::internal_error"
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields::new();
        event.record(&mut Visitor(&mut fields));
        self.0.lock().unwrap().push(fields);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// The classification is present; the diagnostic and anything private is not.
fn assert_classified(event: &Fields, code: &str, cause: &str, retryable: bool) {
    assert!(
        std::env::var_os("GRAPHQL_ORM_LOG_INTERNAL_ERRORS").is_none(),
        "these tests run without the detail opt-in"
    );
    assert_eq!(
        event.get("code").map(String::as_str),
        Some(code),
        "{event:?}"
    );
    assert_eq!(
        event.get("cause").map(String::as_str),
        Some(cause),
        "{event:?}"
    );
    assert_eq!(
        event.get("retryable").map(String::as_str),
        Some(if retryable { "true" } else { "false" }),
        "{event:?}"
    );
    assert!(!event.contains_key("detail"), "{event:?}");
    let rendered = format!("{event:?}").to_ascii_lowercase();
    for private in [
        "observed_notes",
        "missing_notes",
        "locked",
        "insert",
        "select",
        "private hook text",
        SECRET_LABEL,
    ] {
        assert!(!rendered.contains(private), "{private} leaked: {event:?}");
    }
}

// ---------------------------------------------------------------------------
// Observer capture
// ---------------------------------------------------------------------------

#[derive(Clone, Default)]
struct Observed(Arc<Mutex<Vec<TransactionObservation>>>);

impl Observed {
    fn observer(&self) -> impl Fn(&TransactionObservation) + Send + Sync + 'static {
        let seen = self.0.clone();
        move |observation: &TransactionObservation| seen.lock().unwrap().push(observation.clone())
    }

    fn take(&self) -> Vec<TransactionObservation> {
        std::mem::take(&mut *self.0.lock().unwrap())
    }

    fn only(&self) -> TransactionObservation {
        let seen = self.take();
        assert_eq!(seen.len(), 1, "{seen:#?}");
        seen.into_iter().next().unwrap()
    }
}

// ---------------------------------------------------------------------------
// Fixture
// ---------------------------------------------------------------------------

/// A WAL database file, removed on drop.
struct File(PathBuf);

impl Drop for File {
    fn drop(&mut self) {
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let _ = std::fs::remove_file(format!("{}{suffix}", self.0.display()));
        }
    }
}

impl File {
    async fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "graphql-orm-observability-{}.sqlite3",
            graphql_orm::uuid::Uuid::new_v4().simple()
        ));
        let file = Self(path);
        let pool = file.pool(Duration::from_secs(30), 1).await;
        sqlx::raw_sql("CREATE TABLE observed_notes (id TEXT PRIMARY KEY, label TEXT NOT NULL)")
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        file
    }

    async fn pool(&self, busy_timeout: Duration, connections: u32) -> SqlitePool {
        let options = SqliteConnectOptions::from_str(&format!("sqlite://{}", self.0.display()))
            .unwrap()
            .create_if_missing(true)
            .journal_mode(SqliteJournalMode::Wal)
            .busy_timeout(busy_timeout);
        SqlitePoolOptions::new()
            .max_connections(connections)
            .connect_with(options)
            .await
            .unwrap()
    }

    async fn database(&self, busy_timeout: Duration, observed: Option<&Observed>) -> Database {
        let db = Database::new(self.pool(busy_timeout, 2).await);
        match observed {
            Some(observed) => db.with_transaction_observer(observed.observer()),
            None => db,
        }
    }
}

/// Another connection takes the write lock with `BEGIN IMMEDIATE` and writes.
async fn hold_write_lock(holder: &SqlitePool) -> sqlx::Transaction<'static, sqlx::Sqlite> {
    let mut tx = holder.begin_with("BEGIN IMMEDIATE").await.unwrap();
    sqlx::query("INSERT INTO observed_notes (id, label) VALUES ('holder', 'holder')")
        .execute(&mut *tx)
        .await
        .unwrap();
    tx
}

/// The generated schema, with an authenticated caller.
fn schema(db: &Database) -> __GomSchemaBuilder {
    schema_builder(db.clone()).data(AuthSubject::new("observer-test"))
}

fn create(id: &str) -> String {
    format!(
        r#"mutation {{ createObservedNote(input: {{ id: "{id}", label: "{SECRET_LABEL}" }}) {{ success }} }}"#
    )
}

fn error_code(response: &async_graphql::Response) -> Option<String> {
    response.errors.first().and_then(|error| {
        error
            .extensions
            .as_ref()
            .and_then(|extensions| extensions.get("code"))
            .map(|code| code.to_string().trim_matches('"').to_string())
    })
}

async fn notes(db: &Database) -> i64 {
    sqlx::query_scalar("SELECT COUNT(*) FROM observed_notes WHERE id <> 'holder'")
        .fetch_one(db.pool())
        .await
        .unwrap()
}

// ---------------------------------------------------------------------------
// Causes on `graphql_orm::internal_error`
// ---------------------------------------------------------------------------

/// The reproduction from #1622: connection A holds `BEGIN IMMEDIATE` past the
/// busy timeout of connection B, whose generated create fails.
#[tokio::test]
async fn a_lock_timeout_is_classified_without_the_detail_opt_in() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = file.database(SHORT_BUSY, Some(&observed)).await;
    let holder = file.pool(Duration::from_secs(30), 1).await;
    let held = hold_write_lock(&holder).await;

    let capture = Capture::default();
    let response = {
        let _guard = capture.install();
        schema(&db)
            .extension(TransactionOperationLabels)
            .finish()
            .execute(create("blocked"))
            .await
    };
    held.rollback().await.unwrap();

    assert_eq!(
        error_code(&response).as_deref(),
        Some("SERVICE_UNAVAILABLE"),
        "{response:?}"
    );
    assert_eq!(response.errors[0].message, "service unavailable");
    assert_classified(&capture.only(), "SERVICE_UNAVAILABLE", "lock_timeout", true);
    assert_eq!(notes(&db).await, 0);

    // The blocked write never held the lock, and waited for the busy timeout.
    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::RolledBack);
    assert_eq!(observation.mode, TransactionMode::Default);
    assert_eq!(observation.hold_duration, None, "{observation:?}");
    assert!(observation.lock_wait >= SHORT_BUSY / 2, "{observation:?}");
    assert_eq!(observation.operation.as_deref(), Some("createObservedNote"));
}

#[tokio::test]
async fn a_pool_timeout_is_classified() {
    let pool = SqlitePoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_millis(100))
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::raw_sql("CREATE TABLE observed_notes (id TEXT PRIMARY KEY, label TEXT NOT NULL)")
        .execute(&pool)
        .await
        .unwrap();
    let observed = Observed::default();
    let db = Database::new(pool.clone()).with_transaction_observer(observed.observer());
    let schema = schema(&db).finish();
    let lease = pool.acquire().await.unwrap();

    let capture = Capture::default();
    let response = {
        let _guard = capture.install();
        schema.execute(create("starved")).await
    };
    drop(lease);
    assert_eq!(
        error_code(&response).as_deref(),
        Some("SERVICE_UNAVAILABLE")
    );
    assert_classified(
        &capture.only(),
        "SERVICE_UNAVAILABLE",
        "pool_timeout",
        false,
    );

    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::BeginFailed);
    assert_eq!(observation.cause, Some(InternalErrorCause::PoolTimeout));
    assert_eq!(observation.hold_duration, None);
}

#[tokio::test]
async fn a_driver_failure_is_classified() {
    let db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .unwrap();
    // No table: the database refuses the statement and names it in its message.
    let capture = Capture::default();
    let response = {
        let _guard = capture.install();
        schema(&db).finish().execute(create("missing")).await
    };
    assert_eq!(error_code(&response).as_deref(), Some("INTERNAL_ERROR"));
    assert_eq!(response.errors[0].message, "internal error");
    assert_classified(&capture.only(), "INTERNAL_ERROR", "driver", false);
}

struct FailingHook;

impl MutationHook for FailingHook {
    fn on_mutation<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a mut MutationContext<'_>,
        _: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async { Err(async_graphql::Error::new("private hook text")) })
    }
}

#[tokio::test]
async fn a_callback_failure_is_classified() {
    let file = File::new().await;
    let observed = Observed::default();
    let mut db = file
        .database(Duration::from_secs(30), Some(&observed))
        .await;
    db.set_mutation_hook(FailingHook);
    let capture = Capture::default();
    let response = {
        let _guard = capture.install();
        schema(&db).finish().execute(create("hooked")).await
    };
    assert_eq!(error_code(&response).as_deref(), Some("INTERNAL_ERROR"));
    assert_eq!(response.errors[0].message, "internal error");
    assert_classified(&capture.only(), "INTERNAL_ERROR", "callback", false);
    assert_eq!(notes(&db).await, 0);
    let observation = observed.only();
    assert!(
        matches!(
            observation.outcome,
            TransactionOutcome::RolledBack | TransactionOutcome::Dropped
        ),
        "{observation:?}"
    );
}

#[test]
fn causes_have_a_finite_static_vocabulary() {
    use InternalErrorCause::*;
    let causes = [
        (LockTimeout, "lock_timeout"),
        (TransactionConflict, "transaction_conflict"),
        (PoolTimeout, "pool_timeout"),
        (PoolClosed, "pool_closed"),
        (Driver, "driver"),
        (Callback, "callback"),
        (Other, "other"),
    ];
    for (cause, wire) in causes {
        assert_eq!(cause.as_str(), wire);
        assert_eq!(cause.to_string(), wire);
    }
    let public = OrmPublicError::from_sqlx(&sqlx::Error::PoolTimedOut);
    assert_eq!(public.cause(), Some(PoolTimeout));
    let public = OrmPublicError::from_sqlx(&sqlx::Error::PoolClosed);
    assert_eq!(public.cause(), Some(PoolClosed));
    let public = OrmPublicError::from_sqlx(&sqlx::Error::Protocol("SELECT secret".into()));
    assert_eq!(public.cause(), Some(Driver));
    assert_eq!(OrmPublicError::internal("anything").cause(), None);
    assert_eq!(OrmPublicError::new(OrmErrorCode::Forbidden).cause(), None);
}

// ---------------------------------------------------------------------------
// Transaction observer
// ---------------------------------------------------------------------------

#[tokio::test]
async fn committed_and_rolled_back_transactions_are_observed() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = file
        .database(Duration::from_secs(30), Some(&observed))
        .await;

    // A generated create commits.
    let response = schema(&db)
        .extension(TransactionOperationLabels)
        .finish()
        .execute(create("committed"))
        .await;
    assert!(response.errors.is_empty(), "{response:?}");
    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::Committed);
    assert_eq!(observation.mode, TransactionMode::Default);
    assert!(observation.hold_duration.is_some(), "{observation:?}");
    assert_eq!(observation.cause, None);
    assert_eq!(observation.operation.as_deref(), Some("createObservedNote"));

    // A `StateMachine` transaction holds the lock while its callback runs.
    let held_for = Duration::from_millis(150);
    with_transaction_operation("reviewed-step", async {
        db.transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                tx.insert::<ObservedNote>(CreateObservedNoteInput {
                    id: "machine".into(),
                    label: SECRET_LABEL.into(),
                })
                .await?;
                tokio::time::sleep(held_for).await;
                Ok(())
            })
        })
        .await
        .unwrap();
    })
    .await;
    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::Committed);
    assert_eq!(observation.mode, TransactionMode::StateMachine);
    assert!(
        observation.hold_duration.unwrap() >= held_for,
        "{observation:?}"
    );
    assert_eq!(observation.operation.as_deref(), Some("reviewed-step"));

    // A refused callback rolls back.
    let refused = db
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                tx.insert::<ObservedNote>(CreateObservedNoteInput {
                    id: "refused".into(),
                    label: SECRET_LABEL.into(),
                })
                .await?;
                Err::<(), _>(OrmPublicError::new(OrmErrorCode::Conflict))
            })
        })
        .await;
    assert!(refused.is_err());
    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::RolledBack);
    assert!(observation.hold_duration.is_some(), "{observation:?}");
    assert_eq!(observation.operation, None);
    assert_eq!(notes(&db).await, 2);
}

#[tokio::test]
async fn lock_wait_and_hold_reflect_a_competing_writer() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = file
        .database(Duration::from_secs(30), Some(&observed))
        .await;
    let holder = file.pool(Duration::from_secs(30), 1).await;

    for mode in [TransactionMode::StateMachine, TransactionMode::Default] {
        let held = hold_write_lock(&holder).await;
        let release = tokio::spawn(async move {
            tokio::time::sleep(HOLD).await;
            held.rollback().await.unwrap();
        });
        let id = format!("{mode:?}");
        db.transaction(mode, |tx| {
            Box::pin(async move {
                tx.insert::<ObservedNote>(CreateObservedNoteInput {
                    id,
                    label: SECRET_LABEL.into(),
                })
                .await?;
                Ok(())
            })
        })
        .await
        .unwrap();
        release.await.unwrap();
        let observation = observed.only();
        assert_eq!(observation.outcome, TransactionOutcome::Committed);
        assert_eq!(observation.mode, mode);
        if mode == TransactionMode::StateMachine {
            // `BEGIN IMMEDIATE` waited for the competing writer.
            assert!(observation.lock_wait >= HOLD / 2, "{observation:?}");
            assert!(observation.hold_duration.unwrap() < HOLD, "{observation:?}");
        } else {
            // A deferred `BEGIN` takes no lock; the wait happened while it was open.
            assert!(
                observation.hold_duration.unwrap() >= HOLD / 2,
                "{observation:?}"
            );
        }
    }

    // A generated write takes the lock with its first statement, and the
    // observer sees the wait there rather than as holding time.
    let held = hold_write_lock(&holder).await;
    let release = tokio::spawn(async move {
        tokio::time::sleep(HOLD).await;
        held.rollback().await.unwrap();
    });
    let response = schema(&db).finish().execute(create("generated")).await;
    release.await.unwrap();
    assert!(response.errors.is_empty(), "{response:?}");
    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::Committed);
    assert!(observation.lock_wait >= HOLD / 2, "{observation:?}");
    assert!(observation.hold_duration.unwrap() < HOLD, "{observation:?}");
    assert_eq!(notes(&db).await, 3);
}

#[tokio::test]
async fn a_begin_that_times_out_on_the_lock_is_observed() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = file.database(SHORT_BUSY, Some(&observed)).await;
    let holder = file.pool(Duration::from_secs(30), 1).await;
    let held = hold_write_lock(&holder).await;

    let capture = Capture::default();
    let result = {
        let _guard = capture.install();
        with_transaction_operation(String::from("nightly-import"), async {
            db.transaction(TransactionMode::StateMachine, |_| {
                Box::pin(async { Ok::<_, OrmPublicError>(()) })
            })
            .await
        })
        .await
    };
    held.rollback().await.unwrap();
    let error = match result {
        Err(graphql_orm::graphql::orm::TransactionError::Retryable(error)) => error,
        other => panic!("expected a retryable lock timeout: {:?}", other.err()),
    };
    assert_eq!(error.code, OrmErrorCode::ServiceUnavailable);
    assert_eq!(error.cause(), Some(InternalErrorCause::LockTimeout));

    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::BeginFailed);
    assert_eq!(observation.cause, Some(InternalErrorCause::LockTimeout));
    assert_eq!(observation.hold_duration, None);
    assert!(observation.lock_wait >= SHORT_BUSY / 2, "{observation:?}");
    assert_eq!(observation.operation.as_deref(), Some("nightly-import"));

    // The host renders the error itself; the event still carries only the class.
    let _ = {
        let _guard = capture.install();
        error.into_graphql_error()
    };
    assert_classified(&capture.only(), "SERVICE_UNAVAILABLE", "lock_timeout", true);
}

#[tokio::test]
async fn an_abandoned_transaction_is_observed_as_dropped() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = file
        .database(Duration::from_secs(30), Some(&observed))
        .await;
    let abandoned = tokio::time::timeout(
        Duration::from_millis(100),
        db.transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.insert::<ObservedNote>(CreateObservedNoteInput {
                    id: "abandoned".into(),
                    label: SECRET_LABEL.into(),
                })
                .await?;
                std::future::pending::<()>().await;
                Ok(())
            })
        }),
    )
    .await;
    assert!(abandoned.is_err());
    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::Dropped);
    assert!(observation.hold_duration.is_some(), "{observation:?}");
}

#[tokio::test]
async fn a_panicking_observer_never_changes_the_transaction() {
    let file = File::new().await;
    let db = file
        .database(Duration::from_secs(30), None)
        .await
        .with_transaction_observer(|_: &TransactionObservation| panic!("observer failure"));
    let response = schema(&db).finish().execute(create("kept")).await;
    assert!(response.errors.is_empty(), "{response:?}");
    db.transaction(TransactionMode::StateMachine, |tx| {
        Box::pin(async move {
            tx.insert::<ObservedNote>(CreateObservedNoteInput {
                id: "kept-too".into(),
                label: SECRET_LABEL.into(),
            })
            .await?;
            Ok(())
        })
    })
    .await
    .unwrap();
    assert_eq!(notes(&db).await, 2);
}

// ---------------------------------------------------------------------------
// Review follow-ups (#1622)
// ---------------------------------------------------------------------------

/// A commit SQLite refuses reports `CommitFailed`, and its internal-error
/// event says the outcome is unknown and never that it is safe to retry.
#[tokio::test]
async fn a_failed_commit_is_observed_and_never_retryable() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = file
        .database(Duration::from_secs(30), Some(&observed))
        .await;
    sqlx::raw_sql(
        "CREATE TABLE commit_parent (id INTEGER PRIMARY KEY);
         CREATE TABLE commit_child (
             id INTEGER PRIMARY KEY,
             parent_id INTEGER NOT NULL
                 REFERENCES commit_parent(id) DEFERRABLE INITIALLY DEFERRED
         );",
    )
    .execute(db.pool())
    .await
    .unwrap();

    for mode in [TransactionMode::StateMachine, TransactionMode::Default] {
        let result = with_transaction_operation("deferred-check", async {
            db.transaction(mode, |tx| {
                Box::pin(async move {
                    // The deferred foreign key fails only at `COMMIT`.
                    tx.execute(
                        "INSERT INTO commit_child (id, parent_id) VALUES (1, 404)",
                        &[],
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(())
                })
            })
            .await
        })
        .await;
        let error = match result {
            Err(
                graphql_orm::graphql::orm::TransactionError::Failed(error)
                | graphql_orm::graphql::orm::TransactionError::Retryable(error),
            ) => error,
            other => panic!("expected a failed commit: {:?}", other.err()),
        };
        assert!(!error.is_retryable(), "{error:?}");
        assert_eq!(error.cause(), Some(InternalErrorCause::Driver));

        let observation = observed.only();
        assert_eq!(observation.outcome, TransactionOutcome::CommitFailed);
        assert_eq!(observation.mode, mode);
        assert_eq!(observation.cause, Some(InternalErrorCause::Driver));
        assert!(observation.hold_duration.is_some(), "{observation:?}");
        assert_eq!(observation.operation.as_deref(), Some("deferred-check"));

        let capture = Capture::default();
        let _ = {
            let _guard = capture.install();
            error.into_graphql_error()
        };
        let event = capture.only();
        assert_classified(&event, "INTERNAL_ERROR", "driver", false);
        assert_eq!(
            event.get("outcome").map(String::as_str),
            Some("unknown"),
            "{event:?}"
        );
    }
    let children: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM commit_child")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(children, 0);
}

/// The builder installs the observer, and `has_transaction_observer` reports it.
#[tokio::test]
async fn the_builder_installs_a_transaction_observer() {
    let file = File::new().await;
    let pool = file.pool(Duration::from_secs(30), 2).await;
    assert!(!Database::new(pool.clone()).has_transaction_observer());

    let observed = Observed::default();
    let db = Database::builder(pool)
        .transaction_observer(observed.observer())
        .build();
    assert!(db.has_transaction_observer());
    assert!(db.clone().has_transaction_observer());

    let response = schema(&db).finish().execute(create("built")).await;
    assert!(response.errors.is_empty(), "{response:?}");
    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::Committed);
    assert_eq!(observation.operation, None);
}

/// The label is the schema's field name: never the client's alias, its
/// arguments or the query text.
#[tokio::test]
async fn operation_labels_use_the_schema_field_name_not_the_alias() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = file
        .database(Duration::from_secs(30), Some(&observed))
        .await;
    let response = schema(&db)
        .extension(TransactionOperationLabels)
        .finish()
        .execute(format!(
            r#"mutation {{ clientChosenAlias: createObservedNote(input: {{ id: "aliased", label: "{SECRET_LABEL}" }}) {{ success }} }}"#
        ))
        .await;
    assert!(response.errors.is_empty(), "{response:?}");
    let observation = observed.only();
    assert_eq!(observation.operation.as_deref(), Some("createObservedNote"));
    let rendered = format!("{observation:?}");
    for private in ["clientChosenAlias", "aliased", SECRET_LABEL, "mutation"] {
        assert!(!rendered.contains(private), "{private} leaked: {rendered}");
    }
}

/// A Before hook whose statement or host connection keeps the write open
/// until the caller gives up.
enum StallingHook {
    /// Run an ORM statement that takes the write lock, then stall.
    Statement(&'static str),
    /// Take the host connection, then stall.
    Executor,
}

impl MutationHook for StallingHook {
    fn on_mutation<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        tx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if event.phase != MutationPhase::Before {
                return Ok(());
            }
            match self {
                Self::Statement(sql) => {
                    tx.execute(sql, &[]).await.map_err(OrmPublicError::from)?;
                }
                Self::Executor => {
                    tx.executor().map_err(OrmPublicError::from)?;
                }
            }
            std::future::pending::<()>().await;
            Ok(())
        })
    }
}

/// A count over a recursive CTE that runs for roughly `target` on this
/// machine, measured on a scratch connection.
async fn slow_statement(pool: &SqlitePool, target: Duration) -> &'static str {
    const PROBE: u64 = 200_000;
    let started = std::time::Instant::now();
    let _: i64 = sqlx::query_scalar(&format!(
        "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {PROBE}) \
         SELECT COUNT(*) FROM c"
    ))
    .fetch_one(pool)
    .await
    .unwrap();
    let per_row = started.elapsed().as_secs_f64() / PROBE as f64;
    let rows = ((target.as_secs_f64() / per_row) as u64).clamp(PROBE, 500_000_000);
    Box::leak(
        format!(
            "WITH RECURSIVE c(x) AS (SELECT 1 UNION ALL SELECT x + 1 FROM c WHERE x < {rows}) \
             SELECT COUNT(*) FROM c"
        )
        .into_boxed_str(),
    )
}

/// A leased write cancelled while `BEGIN IMMEDIATE` waits for a competing
/// writer reports the wait it spent.
#[tokio::test]
async fn a_write_cancelled_while_waiting_for_the_lock_reports_its_wait() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = file
        .database(Duration::from_secs(30), Some(&observed))
        .await;
    let holder = file.pool(Duration::from_secs(30), 1).await;
    let held = hold_write_lock(&holder).await;

    let cancelled =
        tokio::time::timeout(HOLD, schema(&db).finish().execute(create("never-locked"))).await;
    assert!(cancelled.is_err(), "the write must still be waiting");
    held.rollback().await.unwrap();

    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::Dropped);
    assert!(observation.lock_wait >= HOLD / 2, "{observation:?}");
    assert_eq!(observation.hold_duration, None, "{observation:?}");
    assert_eq!(notes(&db).await, 0);
}

/// A leased write cancelled while its first statement runs under the lock
/// reports the lock wait before it and the hold since.
#[tokio::test]
async fn a_write_cancelled_mid_statement_reports_its_wait_and_hold() {
    let file = File::new().await;
    let observed = Observed::default();
    let scratch = file.pool(Duration::from_secs(30), 1).await;
    let sql = slow_statement(&scratch, Duration::from_secs(3)).await;
    scratch.close().await;
    let mut db = file
        .database(Duration::from_secs(30), Some(&observed))
        .await;
    db.set_mutation_hook(StallingHook::Statement(sql));
    let holder = file.pool(Duration::from_secs(30), 1).await;
    let held = hold_write_lock(&holder).await;
    let release = tokio::spawn(async move {
        tokio::time::sleep(HOLD).await;
        held.rollback().await.unwrap();
    });

    // Cancelled after the lock was taken, while the statement still runs.
    let running = Duration::from_millis(300);
    let cancelled = tokio::time::timeout(
        HOLD + running,
        schema(&db).finish().execute(create("mid-statement")),
    )
    .await;
    assert!(cancelled.is_err(), "the statement must still be running");
    release.await.unwrap();

    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::Dropped);
    assert!(observation.lock_wait >= HOLD / 2, "{observation:?}");
    let held_for = observation.hold_duration.expect("the lock was held");
    assert!(held_for >= running / 3, "{observation:?}");
}

/// A leased write whose hook took the host connection holds its transaction
/// from when it opened, also when it is cancelled.
#[tokio::test]
async fn a_write_cancelled_after_taking_the_executor_reports_its_hold() {
    let file = File::new().await;
    let observed = Observed::default();
    let mut db = file
        .database(Duration::from_secs(30), Some(&observed))
        .await;
    db.set_mutation_hook(StallingHook::Executor);
    let stalled = Duration::from_millis(200);
    let cancelled =
        tokio::time::timeout(stalled, schema(&db).finish().execute(create("executor"))).await;
    assert!(cancelled.is_err());

    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::Dropped);
    let held_for = observation
        .hold_duration
        .expect("the host held the transaction");
    assert!(held_for >= stalled / 2, "{observation:?}");
}

/// A transaction cancelled before it opened is still observed.
#[tokio::test]
async fn a_transaction_cancelled_while_beginning_is_observed() {
    let file = File::new().await;
    let observed = Observed::default();
    let db = file
        .database(Duration::from_secs(30), Some(&observed))
        .await;
    let holder = file.pool(Duration::from_secs(30), 1).await;
    let held = hold_write_lock(&holder).await;

    let cancelled = tokio::time::timeout(
        HOLD,
        with_transaction_operation("cancelled-begin", async {
            db.transaction(TransactionMode::StateMachine, |_| {
                Box::pin(async { Ok::<_, OrmPublicError>(()) })
            })
            .await
        }),
    )
    .await;
    assert!(
        cancelled.is_err(),
        "`BEGIN IMMEDIATE` must still be waiting"
    );
    held.rollback().await.unwrap();

    let observation = observed.only();
    assert_eq!(observation.outcome, TransactionOutcome::Dropped);
    assert_eq!(observation.mode, TransactionMode::StateMachine);
    assert_eq!(observation.cause, None);
    assert_eq!(observation.hold_duration, None, "{observation:?}");
    assert!(observation.lock_wait >= HOLD / 2, "{observation:?}");
    assert_eq!(observation.operation.as_deref(), Some("cancelled-begin"));
}
