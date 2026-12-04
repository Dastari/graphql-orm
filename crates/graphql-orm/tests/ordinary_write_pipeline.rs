//! Ordinary generated single-row writes must roll back when their After
//! hook refuses or the GraphQL execution future is dropped.
#![cfg(any(
    all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))),
    all(feature = "postgres", not(any(feature = "sqlite", feature = "_mssql"))),
    all(feature = "_mssql", not(any(feature = "sqlite", feature = "postgres")))
))]

#[cfg(feature = "_mssql")]
#[allow(dead_code)]
#[path = "support/owned_mssql.rs"]
mod owned_mssql;
#[cfg(feature = "postgres")]
#[path = "support/owned_postgres.rs"]
mod owned_postgres;

use graphql_orm::async_graphql::ErrorExtensions;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::prelude::*;
use std::any::Any;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    not(feature = "_mssql"),
    graphql_entity(
        table = "ordinary_write_records",
        plural = "OrdinaryWriteRecords",
        auth = "required",
        notify_with = "notify_write",
        mutation_error_codes,
        mutation_shapes = "delete,update"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        schema_policy = "external_writable",
        table = "ordinary_write_records",
        plural = "OrdinaryWriteRecords",
        auth = "required",
        notify_with = "notify_write",
        mutation_error_codes,
        mutation_shapes = "delete,update"
    )
)]
struct OrdinaryWriteRecord {
    #[primary_key]
    #[sortable]
    #[filterable(type = "string")]
    #[graphql_orm(auto_generated = false)]
    id: String,
    label: String,
    #[graphql_orm(version = "managed", default = "0")]
    version: i64,
}

#[cfg(not(feature = "_mssql"))]
schema_roots! { query_custom_ops: [], entities: [OrdinaryWriteRecord] }
#[cfg(feature = "_mssql")]
schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    generated_mutations: "allowlist",
    generated_mutation_allowlist: [OrdinaryWriteRecord],
    query_custom_ops: [],
    entities: [OrdinaryWriteRecord],
}

const TARGET: &str = "SELECT id, label, version FROM ordinary_write_records WHERE id = 'target'";
const TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Commit,
    RefuseBefore,
    RefuseAfter,
    RefuseWrittenRow,
    CancelAfter,
    ChangeVersionBefore,
}

#[derive(Default)]
struct Probe {
    entered_after: Notify,
    dropped_after: Notify,
    calls: Mutex<Vec<&'static str>>,
}

impl Probe {
    fn record(&self, call: &'static str) {
        self.calls.lock().unwrap().push(call);
    }

    fn take_calls(&self) -> Vec<&'static str> {
        std::mem::take(&mut *self.calls.lock().unwrap())
    }
}

struct ReportDrop<'a>(&'a Notify);

impl Drop for ReportDrop<'_> {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

struct Policy;
impl RowPolicy for Policy {
    fn can_read_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(row.downcast_ref::<OrdinaryWriteRecord>().unwrap().id != "hidden") })
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database,
        entity: &'static str,
        policy: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if ctx.and_then(|ctx| ctx.data_opt::<Mode>()) == Some(&Mode::RefuseWrittenRow)
                && row.downcast_ref::<OrdinaryWriteRecord>().unwrap().label == "changed"
            {
                return Ok(false);
            }
            self.can_read_row(ctx, db, entity, policy, surface, row)
                .await
        })
    }
}

impl MutationHook for Policy {
    fn on_mutation<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        tx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let ctx = ctx.unwrap();
            let probe = ctx.data_unchecked::<Arc<Probe>>();
            let mode = *ctx.data_unchecked::<Mode>();
            assert_eq!(event.id, "target");
            assert!(event.before_state.is_some());
            let after = matches!(event.phase, MutationPhase::After);
            let rows = tx.fetch_rows(TARGET, &[]).await.unwrap();
            match event.action {
                ChangeAction::Deleted => {
                    assert!(event.after_state.is_none());
                    assert_eq!(
                        rows.len(),
                        usize::from(!after),
                        "target inside hook transaction"
                    );
                }
                ChangeAction::Updated => {
                    assert_eq!(event.after_state.is_some(), after);
                    assert_eq!(rows.len(), 1);
                    assert_eq!(
                        DefaultBackend::try_get_string(&rows[0], "label").unwrap(),
                        if after { "changed" } else { "original" }
                    );
                    assert_eq!(
                        DefaultBackend::try_get_i64(&rows[0], "version").unwrap(),
                        if after { 8 } else { 7 }
                    );
                }
                other => panic!("unexpected action: {other:?}"),
            }
            let phase = if after { "after" } else { "before" };
            probe.record(phase);
            // Both hooks can register work. A failure or cancellation must
            // discard everything queued in either phase.
            let deferred = Arc::clone(probe);
            tx.defer(move |_| async move {
                deferred.record(if after {
                    "deferred-after"
                } else {
                    "deferred-before"
                });
                Ok::<(), std::convert::Infallible>(())
            });
            if after && mode == Mode::CancelAfter {
                let _drop = ReportDrop(&probe.dropped_after);
                probe.entered_after.notify_one();
                std::future::pending::<()>().await;
            }
            if matches!(
                (after, mode),
                (false, Mode::RefuseBefore) | (true, Mode::RefuseAfter)
            ) {
                let code = match event.action {
                    ChangeAction::Deleted => "DELETE_HOOK_REFUSED",
                    _ => "UPDATE_HOOK_REFUSED",
                };
                return Err(async_graphql::Error::new("write hook refused")
                    .extend_with(|_, ext| ext.set("code", code)));
            }
            if !after && mode == Mode::ChangeVersionBefore {
                tx.execute(
                    "UPDATE ordinary_write_records SET version = 8 WHERE id = 'target'",
                    &[],
                )
                .await
                .unwrap();
            }
            Ok(())
        })
    }
}

async fn notify_write(
    ctx: &async_graphql::Context<'_>,
    pool: &<DefaultBackend as OrmBackend>::Pool,
    row: &OrdinaryWriteRecord,
    action: ChangeAction,
) -> async_graphql::Result<()> {
    assert_eq!(row.id, "target");
    let rows = DefaultBackend::fetch_rows(pool, TARGET, &[]).await.unwrap();
    match action {
        ChangeAction::Deleted => {
            assert_eq!(row.version, 7);
            assert!(rows.is_empty());
        }
        ChangeAction::Updated => {
            assert_eq!(row.version, 8);
            assert_eq!(row.label, "changed");
            assert_eq!(rows.len(), 1);
            assert_eq!(
                DefaultBackend::try_get_string(&rows[0], "label").unwrap(),
                row.label
            );
        }
        other => panic!("unexpected action: {other:?}"),
    }
    ctx.data_unchecked::<Arc<Probe>>().record("notify");
    Ok(())
}

async fn rows(db: &Database) -> Vec<(String, i64)> {
    DefaultBackend::fetch_rows(
        db.pool(),
        "SELECT id, version FROM ordinary_write_records ORDER BY id",
        &[],
    )
    .await
    .unwrap()
    .iter()
    .map(|row| {
        (
            DefaultBackend::try_get_string(row, "id").unwrap(),
            DefaultBackend::try_get_i64(row, "version").unwrap(),
        )
    })
    .collect()
}

#[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
async fn journal(db: &Database) -> Vec<graphql_orm::graphql::orm::BackupChange> {
    db.export_changes(graphql_orm::graphql::orm::ChangeWindow {
        after_sequence: None,
        until: i64::MAX,
    })
    .await
    .unwrap()
}

fn assert_error(response: async_graphql::Response, code: &str) {
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(
        response.errors[0]
            .extensions
            .as_ref()
            .and_then(|ext| ext.get("code")),
        Some(&async_graphql::Value::from(code)),
        "{response:?}"
    );
}

struct Fixture {
    db: Database,
    #[cfg(feature = "_mssql")]
    _server: owned_mssql::OwnedSqlServer,
}

async fn database() -> Fixture {
    #[cfg(feature = "sqlite")]
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    #[cfg(feature = "postgres")]
    let pool = owned_postgres::OwnedPostgres::pool("ordinary-write", 1)
        .await
        .unwrap();
    #[cfg(feature = "_mssql")]
    let owned = owned_mssql::OwnedSqlServer::start().await.unwrap();
    #[cfg(feature = "_mssql")]
    let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable_with(
        &owned.connection_string,
        graphql_orm::db::mssql::MssqlPoolOptions::new()
            .max_connections(1)
            .query_timeout(Some(TIMEOUT)),
    )
    .await
    .unwrap();

    for sql in [
        "CREATE TABLE ordinary_write_records (id VARCHAR(40) NOT NULL PRIMARY KEY, version BIGINT NOT NULL, label VARCHAR(40) NOT NULL)",
        "INSERT INTO ordinary_write_records VALUES ('target', 7, 'original'), ('hidden', 4, 'hidden')",
    ] {
        <DefaultBackend as WriteBackend>::execute_with_binds(&pool, sql, &[])
            .await
            .unwrap();
    }
    #[cfg(not(feature = "_mssql"))]
    let db = Database::new(pool);
    #[cfg(feature = "_mssql")]
    let db = Database::builder(pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
    let db = db.with_change_journal();
    let mut db = db.with_request_authority_propagated_to_hooks(true);
    db.set_row_policy(Policy);
    db.set_mutation_hook(Policy);
    #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
    db.ensure_change_journal_recorder(&graphql_orm_entity_metadata())
        .await
        .unwrap();

    Fixture {
        db,
        #[cfg(feature = "_mssql")]
        _server: owned,
    }
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn ordinary_delete_refusal_and_cancellation_roll_back() {
    let fixture = database().await;
    let db = fixture.db;
    let mut events = db
        .ensure_event_sender::<OrdinaryWriteRecordChangedEvent>()
        .subscribe();
    let probe = Arc::new(Probe::default());
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let request = |key, version, mode| {
        async_graphql::Request::new(format!(
            r#"mutation {{ deleteOrdinaryWriteRecord(id: "{key}", expectedVersion: {version}) {{ success error errorCode }} }}"#
        ))
        .data(mode)
        .data(AuthSubject::new("delete-test"))
    };

    let guard = DependentDeleteGuard::new("OrdinaryWriteRecord".into(), Default::default());
    let response = schema
        .execute(
            async_graphql::Request::new(
                r#"mutation { deleteOrdinaryWriteRecord(id: "target") { success } }"#,
            )
            .data(guard.clone()),
        )
        .await;
    assert_eq!(response.errors.len(), 1, "{response:?}");
    assert_eq!(
        response.errors[0].message,
        "Dependent delete effect plan unavailable"
    );
    assert!(!guard.was_committed());

    for key in ["missing", "hidden"] {
        let response = schema.execute(request(key, 7, Mode::Commit)).await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(
            response.data.into_json().unwrap()["deleteOrdinaryWriteRecord"],
            serde_json::json!({"success": false, "error": "Entity not found", "errorCode": "NOT_FOUND"})
        );
    }
    assert_error(
        schema.execute(request("target", 6, Mode::Commit)).await,
        "CONFLICT",
    );
    assert!(probe.take_calls().is_empty());

    for (mode, calls) in [
        (Mode::RefuseBefore, &["before"][..]),
        (Mode::RefuseAfter, &["before", "after"][..]),
        (Mode::CancelAfter, &["before", "after"][..]),
        (Mode::ChangeVersionBefore, &["before"][..]),
    ] {
        if mode == Mode::CancelAfter {
            {
                let execution = schema.execute(request("target", 7, mode));
                tokio::pin!(execution);
                tokio::select! {
                    response = &mut execution => panic!("delete completed early: {response:?}"),
                    entered = tokio::time::timeout(TIMEOUT, probe.entered_after.notified()) => entered.unwrap(),
                }
                assert!(
                    events.try_recv().is_err(),
                    "event published while the After hook was pending"
                );
            }
            tokio::time::timeout(TIMEOUT, probe.dropped_after.notified())
                .await
                .unwrap();
        } else if mode == Mode::ChangeVersionBefore {
            let response = schema.execute(request("target", 7, mode)).await;
            assert_eq!(response.errors.len(), 1, "{response:?}");
            assert_eq!(
                response.errors[0].message,
                "authorized delete did not affect the exact locked row"
            );
        } else {
            assert_error(
                schema.execute(request("target", 7, mode)).await,
                "DELETE_HOOK_REFUSED",
            );
        }
        // The only pool slot must accept another transaction and expose the
        // original rows after each refusal or cancellation.
        tokio::time::timeout(TIMEOUT, async {
            let tx = MutationContext::begin(&db, TransactionMode::StateMachine)
                .await
                .unwrap();
            tx.rollback().await.unwrap();
            assert_eq!(
                rows(&db).await,
                [("hidden".to_owned(), 4), ("target".to_owned(), 7)]
            );
        })
        .await
        .unwrap();
        assert!(events.try_recv().is_err());
        assert_eq!(probe.take_calls(), calls);
        #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
        assert!(journal(&db).await.is_empty());
    }

    let response =
        tokio::time::timeout(TIMEOUT, schema.execute(request("target", 7, Mode::Commit)))
            .await
            .unwrap();
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json().unwrap()["deleteOrdinaryWriteRecord"]["success"],
        true
    );
    assert_eq!(rows(&db).await, [("hidden".to_owned(), 4)]);
    assert_eq!(events.try_recv().unwrap().action, ChangeAction::Deleted);
    assert!(events.try_recv().is_err());
    assert_eq!(
        probe.take_calls(),
        [
            "before",
            "after",
            "deferred-before",
            "deferred-after",
            "notify"
        ]
    );
    #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
    {
        let entries = journal(&db).await;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].primary_key, "target");
        assert_eq!(
            entries[0].action,
            graphql_orm::graphql::orm::BackupChangeAction::Delete
        );
    }
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "_mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn ordinary_update_refusal_and_cancellation_roll_back() {
    let fixture = database().await;
    let db = fixture.db;
    let mut events = db
        .ensure_event_sender::<OrdinaryWriteRecordChangedEvent>()
        .subscribe();
    let probe = Arc::new(Probe::default());
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let request = |key, version, mode| {
        async_graphql::Request::new(format!(
            r#"mutation {{ updateOrdinaryWriteRecord(id: "{key}", input: {{ label: "changed" }}, expectedVersion: {version}) {{ success error errorCode ordinaryWriteRecord {{ label }} }} }}"#
        ))
        .data(mode)
        .data(AuthSubject::new("update-test"))
    };
    for key in ["missing", "hidden"] {
        let response = schema.execute(request(key, 7, Mode::Commit)).await;
        assert!(response.errors.is_empty(), "{response:?}");
        assert_eq!(
            response.data.into_json().unwrap()["updateOrdinaryWriteRecord"],
            serde_json::json!({"success": false, "error": "Entity not found", "errorCode": "NOT_FOUND", "ordinaryWriteRecord": null})
        );
    }
    assert_error(
        schema.execute(request("target", 6, Mode::Commit)).await,
        "CONFLICT",
    );
    assert!(probe.take_calls().is_empty());

    for (mode, calls) in [
        (Mode::RefuseBefore, &["before"][..]),
        (Mode::RefuseWrittenRow, &["before"][..]),
        (Mode::RefuseAfter, &["before", "after"][..]),
        (Mode::CancelAfter, &["before", "after"][..]),
        (Mode::ChangeVersionBefore, &["before"][..]),
    ] {
        if mode == Mode::CancelAfter {
            {
                let execution = schema.execute(request("target", 7, mode));
                tokio::pin!(execution);
                tokio::select! {
                    response = &mut execution => panic!("update completed early: {response:?}"),
                    entered = tokio::time::timeout(TIMEOUT, probe.entered_after.notified()) => entered.unwrap(),
                }
                assert!(events.try_recv().is_err());
            }
            tokio::time::timeout(TIMEOUT, probe.dropped_after.notified())
                .await
                .unwrap();
        } else if mode == Mode::RefuseWrittenRow {
            assert_error(
                schema.execute(request("target", 7, mode)).await,
                "FORBIDDEN",
            );
        } else if mode == Mode::ChangeVersionBefore {
            let response = schema.execute(request("target", 7, mode)).await;
            assert_eq!(response.errors.len(), 1, "{response:?}");
            assert_eq!(
                response.errors[0].message,
                "authorized update did not affect the exact locked row"
            );
        } else {
            assert_error(
                schema.execute(request("target", 7, mode)).await,
                "UPDATE_HOOK_REFUSED",
            );
        }
        tokio::time::timeout(TIMEOUT, async {
            let mut tx = MutationContext::begin(&db, TransactionMode::StateMachine)
                .await
                .unwrap();
            let rows = tx.fetch_rows(TARGET, &[]).await.unwrap();
            assert_eq!(rows.len(), 1);
            assert_eq!(
                DefaultBackend::try_get_string(&rows[0], "label").unwrap(),
                "original"
            );
            assert_eq!(DefaultBackend::try_get_i64(&rows[0], "version").unwrap(), 7);
            tx.rollback().await.unwrap();
        })
        .await
        .unwrap();
        assert!(events.try_recv().is_err());
        assert_eq!(probe.take_calls(), calls);
        #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
        assert!(journal(&db).await.is_empty());
    }

    let response =
        tokio::time::timeout(TIMEOUT, schema.execute(request("target", 7, Mode::Commit)))
            .await
            .unwrap();
    assert!(response.errors.is_empty(), "{response:?}");
    assert_eq!(
        response.data.into_json().unwrap()["updateOrdinaryWriteRecord"],
        serde_json::json!({"success": true, "error": null, "errorCode": null, "ordinaryWriteRecord": {"label": "changed"}})
    );
    assert_eq!(events.try_recv().unwrap().action, ChangeAction::Updated);
    assert!(events.try_recv().is_err());
    assert_eq!(
        probe.take_calls(),
        [
            "before",
            "after",
            "deferred-before",
            "deferred-after",
            "notify"
        ]
    );
    #[cfg(all(feature = "change-journal", not(feature = "_mssql")))]
    {
        let entries = journal(&db).await;
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].primary_key, "target");
        assert_eq!(
            entries[0].action,
            graphql_orm::graphql::orm::BackupChangeAction::Update
        );
    }
}
