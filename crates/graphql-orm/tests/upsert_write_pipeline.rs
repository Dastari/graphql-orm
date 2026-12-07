//! Generated GraphQL `upsert` pipeline regression tests (#724):
//! entity/row/field authorization on both create and update branches,
//! `before_upsert` transforms, ignored-field omission, hook ordering,
//! `upsert_acknowledge`, DB-error and cancellation rollback, and multi-backend
//! parity across SQLite, PostgreSQL, and SQL Server.
#![cfg(any(
    all(feature = "sqlite", not(any(feature = "postgres", feature = "mssql"))),
    all(feature = "postgres", not(any(feature = "sqlite", feature = "mssql"))),
    all(feature = "mssql", not(any(feature = "sqlite", feature = "postgres")))
))]

#[cfg(feature = "mssql")]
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
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
struct Payload {
    tag: String,
    #[serde(skip)]
    input_lease: Option<Arc<InputLease>>,
}

#[derive(Debug)]
struct InputLease(Arc<AtomicBool>);

impl Drop for InputLease {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[cfg_attr(
    not(feature = "mssql"),
    graphql_entity(
        table = "upsert_pipeline_records",
        plural = "UpsertPipelineRecords",
        auth = "required",
        notify_with = "notify_upsert",
        mutation_error_codes,
        write_policy = "upsert.write",
        upsert = "code",
        upsert_acknowledge = true,
        mutation_shapes = "upsert"
    )
)]
#[cfg_attr(
    feature = "mssql",
    graphql_entity(
        schema_policy = "external_writable",
        table = "upsert_pipeline_records",
        plural = "UpsertPipelineRecords",
        auth = "required",
        notify_with = "notify_upsert",
        mutation_error_codes,
        write_policy = "upsert.write",
        upsert = "code",
        upsert_acknowledge = true,
        mutation_shapes = "upsert"
    )
)]
#[graphql_orm(operation_authorization(categories = ["upsert"], all_scopes = ["records.upsert"]))]
struct UpsertPipelineRecord {
    #[primary_key]
    #[sortable]
    #[filterable(type = "string")]
    #[graphql_orm(auto_generated = false)]
    id: String,
    #[unique]
    #[sortable]
    #[filterable(type = "string")]
    code: String,
    #[graphql_orm(write_policy = "upsert.label")]
    label: String,
    #[graphql_orm(write_policy = "upsert.note")]
    note: Option<String>,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    payload: Option<Payload>,
    #[graphql_orm(version = "managed", default = "0")]
    version: i64,
}

#[cfg(not(feature = "mssql"))]
schema_roots! { query_custom_ops: [], entities: [UpsertPipelineRecord] }
#[cfg(feature = "mssql")]
schema_roots! {
    backend: "mssql",
    schema_policy: "external_writable",
    generated_mutations: "allowlist",
    generated_mutation_allowlist: [UpsertPipelineRecord],
    query_custom_ops: [],
    entities: [UpsertPipelineRecord],
}

const TARGET: &str =
    "SELECT id, code, label, note, version FROM upsert_pipeline_records WHERE code = 'existing'";
const CREATED: &str =
    "SELECT id, code, label, note, version FROM upsert_pipeline_records WHERE code = 'fresh'";
const TIMEOUT: Duration = Duration::from_secs(10);

fn upsert_subject() -> AuthSubject {
    AuthSubject::builder("upsert-test")
        .scopes(vec!["records.upsert".to_owned()])
        .build()
}

fn upsert_mutation(id: &str, code: &str, label: &str, note: Option<&str>) -> String {
    let note_part = match note {
        Some(value) => format!(r#", note: "{value}""#),
        None => String::new(),
    };
    format!(
        r#"mutation {{
            upsertUpsertPipelineRecord(input: {{
                id: "{id}",
                code: "{code}",
                label: "{label}"{note_part},
                payload: {{ tag: "payload" }}
            }}) {{
                success
                error
                action
                upsertPipelineRecord {{ id code label note version }}
            }}
        }}"#
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Commit,
    IgnoreDeniedNote,
    Acknowledge,
    RefuseAssurance,
    RefuseEntity,
    RefuseTransform,
    RefuseLabelField,
    RefuseBefore,
    RefuseWrittenRow,
    RefuseAfter,
    CancelAfter,
    TriggerDbError,
    #[cfg(feature = "sqlite")]
    CancelDuringCommit,
    PauseDispatch,
    ReadPostImage,
}

#[derive(Default)]
struct Probe {
    entered_after: Notify,
    dropped_after: Notify,
    deferred_after: Notify,
    entered_deferred: Notify,
    release_deferred: Notify,
    calls: Mutex<Vec<&'static str>>,
    last_before_changes: Mutex<Vec<String>>,
    last_after_changes: Mutex<Vec<String>>,
    input_lease_held: Arc<AtomicBool>,
}

impl Probe {
    fn assert_input_lease_held(&self) {
        assert!(
            self.input_lease_held.load(Ordering::SeqCst),
            "the transformed upsert input was dropped early"
        );
    }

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

#[derive(Debug)]
struct Policy;

impl EntityPolicy for Policy {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if let Some(ctx) = ctx
                && ctx.item.node.name.node.as_str() == "upsertUpsertPipelineRecord"
                && surface == EntityAccessSurface::GraphqlMutation
            {
                let probe = ctx.data_unchecked::<Arc<Probe>>();
                if kind == EntityAccessKind::Write {
                    probe.record("entity");
                    return Ok(ctx.data_opt::<Mode>() != Some(&Mode::RefuseEntity));
                }
                if kind == EntityAccessKind::Read {
                    probe.assert_input_lease_held();
                }
            }
            Ok(true)
        })
    }
}

impl FieldPolicy for Policy {
    fn ignore_denied_field_write(&self, entity: &'static str, field: &'static str) -> bool {
        entity == "UpsertPipelineRecord" && field == "note"
    }

    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        field: &'static str,
        _: Option<&'static str>,
        record: Option<&'a (dyn Any + Send + Sync)>,
        value: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let probe = ctx.data_unchecked::<Arc<Probe>>();
            let mode = *ctx.data_unchecked::<Mode>();
            match field {
                "label" => {
                    let expected = if mode == Mode::TriggerDbError {
                        "db_error"
                    } else {
                        "transformed"
                    };
                    assert_eq!(value.unwrap().downcast_ref::<String>().unwrap(), expected);
                    if let Some(existing) = record {
                        let existing = existing.downcast_ref::<UpsertPipelineRecord>().unwrap();
                        assert_eq!(existing.code, "existing");
                    }
                    probe.record("field-label");
                    Ok(mode != Mode::RefuseLabelField)
                }
                "note" => {
                    probe.record("field-note");
                    Ok(mode != Mode::IgnoreDeniedNote)
                }
                _ => Ok(true),
            }
        })
    }
}

impl WriteInputTransform for Policy {
    fn before_upsert_with_context<'a>(
        &'a self,
        ctx: &'a mut WriteInputContext<'_, '_>,
        input: &'a mut (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let ctx = ctx.graphql_ctx().unwrap();
            let probe = ctx.data_unchecked::<Arc<Probe>>();
            let mode = *ctx.data_unchecked::<Mode>();
            probe.record("transform");
            if mode == Mode::RefuseTransform {
                return Err(async_graphql::Error::new("upsert transform refused")
                    .extend_with(|_, ext| ext.set("code", "UPSERT_TRANSFORM_REFUSED")));
            }
            let input = input
                .downcast_mut::<CreateUpsertPipelineRecordInput>()
                .unwrap();
            input.label = if mode == Mode::TriggerDbError {
                "db_error".into()
            } else {
                "transformed".into()
            };
            assert!(!probe.input_lease_held.swap(true, Ordering::SeqCst));
            input.payload.as_mut().unwrap().input_lease =
                Some(Arc::new(InputLease(Arc::clone(&probe.input_lease_held))));
            Ok(())
        })
    }
}

impl AssuranceRequirementEvaluator for Policy {
    fn enforce(
        &self,
        check: &AssuranceCheck<'_>,
        _: AssuranceActorClass,
        _: &str,
    ) -> async_graphql::Result<()> {
        check.data_opt::<Arc<Probe>>().unwrap().record("assurance");
        if check.data_opt::<Mode>() == Some(&Mode::RefuseAssurance) {
            return Err(async_graphql::Error::new("assurance refused")
                .extend_with(|_, ext| ext.set("code", "STEP_UP_REQUIRED")));
        }
        Ok(())
    }
}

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
        Box::pin(async { Ok(row.downcast_ref::<UpsertPipelineRecord>().unwrap().code != "hidden") })
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            let record = row.downcast_ref::<UpsertPipelineRecord>().unwrap();
            let ctx = ctx.unwrap();
            let probe = ctx.data_unchecked::<Arc<Probe>>();
            let mode = *ctx.data_unchecked::<Mode>();
            if record.label == "transformed" {
                probe.record("written-row");
                return Ok(mode != Mode::RefuseWrittenRow);
            }
            probe.record("row-preimage");
            Ok(record.code != "hidden")
        })
    }

    fn can_write_post_image<'a>(
        &'a self,
        authority: graphql_orm::graphql::auth::PolicyAuthority<'a>,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database,
        entity: &'static str,
        policy: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
        mut reader: graphql_orm::graphql::orm::PostImageReader<'a, '_>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        if ctx.and_then(|ctx| ctx.data_opt::<Mode>()) != Some(&Mode::ReadPostImage) {
            return self
                .can_write_row_with_authority(authority, ctx, db, entity, policy, surface, row);
        }
        Box::pin(async move {
            let written = row.downcast_ref::<UpsertPipelineRecord>().unwrap();
            let visible = reader
                .query::<UpsertPipelineRecord>()
                .fetch_all()
                .await
                .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
            Ok(visible
                .iter()
                .any(|record| record.code == written.code && record.label == written.label))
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
            probe.assert_input_lease_held();

            let created = event.action == ChangeAction::Created;
            let after = matches!(event.phase, MutationPhase::After);
            assert_eq!(event.before_state.is_some(), !created);
            assert_eq!(event.after_state.is_some(), after);

            let change_names: Vec<String> = event.changes.iter().map(|c| c.field.clone()).collect();
            if after {
                *probe.last_after_changes.lock().unwrap() = change_names;
            } else {
                *probe.last_before_changes.lock().unwrap() = change_names;
            }

            let sql = if created { CREATED } else { TARGET };
            let rows = tx.fetch_rows(sql, &[]).await.unwrap();
            if created {
                assert_eq!(event.id, "fresh-id");
                assert_eq!(rows.len(), usize::from(after));
            } else {
                assert_eq!(event.id, "target-id");
                assert_eq!(rows.len(), 1);
                assert_eq!(
                    DefaultBackend::try_get_string(&rows[0], "label").unwrap(),
                    if after { "transformed" } else { "original" }
                );
                assert_eq!(
                    DefaultBackend::try_get_i64(&rows[0], "version").unwrap(),
                    if after { 8 } else { 7 }
                );
            }

            probe.record(if after { "after" } else { "before" });

            if !after && mode == Mode::Acknowledge {
                tx.acknowledge_without_write()
                    .map_err(graphql_orm::graphql::errors::OrmPublicError::into_graphql_error)?;
                return Ok(());
            }

            let deferred = Arc::clone(probe);
            tx.defer(move |_| async move {
                if mode == Mode::Commit || mode == Mode::IgnoreDeniedNote {
                    deferred.assert_input_lease_held();
                }
                if after && mode == Mode::PauseDispatch {
                    deferred.entered_deferred.notify_one();
                    deferred.release_deferred.notified().await;
                }
                deferred.record(if after {
                    "deferred-after"
                } else {
                    "deferred-before"
                });
                if after {
                    deferred.deferred_after.notify_one();
                }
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
                return Err(async_graphql::Error::new("upsert hook refused")
                    .extend_with(|_, ext| ext.set("code", "UPSERT_HOOK_REFUSED")));
            }
            Ok(())
        })
    }
}

async fn notify_upsert(
    ctx: &async_graphql::Context<'_>,
    pool: &<DefaultBackend as OrmBackend>::Pool,
    row: &UpsertPipelineRecord,
    action: ChangeAction,
) -> async_graphql::Result<()> {
    let probe = ctx.data_unchecked::<Arc<Probe>>();
    probe.assert_input_lease_held();
    let created = action == ChangeAction::Created;
    let sql = if created { CREATED } else { TARGET };
    let rows = DefaultBackend::fetch_rows(pool, sql, &[]).await.unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(row.label, "transformed");
    assert_eq!(row.version, if created { 0 } else { 8 });
    probe.record("notify");
    Ok(())
}

#[cfg(all(feature = "change-journal", not(feature = "mssql")))]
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
    #[cfg(feature = "mssql")]
    _server: owned_mssql::OwnedSqlServer,
    #[cfg(feature = "sqlite")]
    _file: SqliteFile,
}

#[cfg(feature = "sqlite")]
struct SqliteFile(std::path::PathBuf);

#[cfg(feature = "sqlite")]
impl SqliteFile {
    fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        Self(std::env::temp_dir().join(format!(
            "graphql-orm-upsert-pipeline-{}-{}.sqlite",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        )))
    }
}

#[cfg(feature = "sqlite")]
impl Drop for SqliteFile {
    fn drop(&mut self) {
        for suffix in ["", "-journal", "-wal", "-shm"] {
            let mut path = self.0.clone().into_os_string();
            path.push(suffix);
            let _ = std::fs::remove_file(path);
        }
    }
}

async fn database() -> Fixture {
    database_with_connections(1).await
}

async fn database_with_connections(connections: u32) -> Fixture {
    #[cfg(feature = "sqlite")]
    let file = SqliteFile::new();
    #[cfg(feature = "sqlite")]
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(connections)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&file.0)
                .create_if_missing(true),
        )
        .await
        .unwrap();
    #[cfg(feature = "postgres")]
    let pool = owned_postgres::OwnedPostgres::pool("upsert-pipeline", connections)
        .await
        .unwrap();
    #[cfg(feature = "mssql")]
    let owned = owned_mssql::OwnedSqlServer::start().await.unwrap();
    #[cfg(feature = "mssql")]
    let pool = graphql_orm::db::mssql::MssqlPool::connect_ado_external_writable_with(
        &owned.connection_string,
        graphql_orm::db::mssql::MssqlPoolOptions::new()
            .max_connections(connections as usize)
            .query_timeout(Some(TIMEOUT)),
    )
    .await
    .unwrap();

    let payload_type = if cfg!(feature = "postgres") {
        "JSONB"
    } else {
        "VARCHAR(200)"
    };
    let create_table = format!(
        "CREATE TABLE upsert_pipeline_records (\
            id VARCHAR(40) NOT NULL PRIMARY KEY, \
            code VARCHAR(40) NOT NULL UNIQUE, \
            label VARCHAR(40) NOT NULL CHECK (label <> 'db_error'), \
            note VARCHAR(40) NULL, \
            payload {payload_type} NULL, \
            version BIGINT NOT NULL\
        )"
    );
    for sql in [
        create_table.as_str(),
        "INSERT INTO upsert_pipeline_records (id, code, label, note, version) VALUES \
         ('target-id', 'existing', 'original', 'kept', 7), \
         ('hidden-id', 'hidden', 'secret', 'kept', 4)",
    ] {
        <DefaultBackend as WriteBackend>::execute_with_binds(&pool, sql, &[])
            .await
            .unwrap();
    }

    #[cfg(not(feature = "mssql"))]
    let db = Database::new(pool);
    #[cfg(feature = "mssql")]
    let db = Database::builder(pool)
        .schema_policy(SchemaPolicy::ExternalWritable)
        .build();
    #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
    let db = db.with_change_journal();
    let mut db = db.with_request_authority_propagated_to_hooks(true);
    db.set_entity_policy(Policy);
    db.set_field_policy(Policy);
    db.set_write_input_transform(Policy);
    db.set_mutation_hook(Policy);
    #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
    db.ensure_change_journal_recorder(&graphql_orm_entity_metadata())
        .await
        .unwrap();

    Fixture {
        db,
        #[cfg(feature = "mssql")]
        _server: owned,
        #[cfg(feature = "sqlite")]
        _file: file,
    }
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn upsert_create_and_update_authorization_hooks_and_rollback() {
    let fixture = database().await;
    let mut db = fixture.db;
    let probe = Arc::new(Probe::default());

    let mut assurance = OperationAssuranceRegistry::builder(
        graphql_orm_operation_catalog(),
        AssuranceSchemaConfig::legacy(),
    );
    assurance
        .require(
            GraphqlOperationKind::Mutation,
            "upsertUpsertPipelineRecord",
            "upsert.assured",
        )
        .unwrap();
    let assurance = Arc::new(assurance.build().unwrap());
    let build_schema = |db: Database| {
        schema_builder(db)
            .data(Arc::clone(&probe))
            .data(AssuranceEnforcement::new(
                Arc::clone(&assurance),
                Arc::new(Policy),
            ))
            .finish()
    };

    let create_query = upsert_mutation("fresh-id", "fresh", "initial", Some("fresh-note"));
    let update_query = upsert_mutation("ignored-id", "existing", "initial", Some("updated-note"));
    let hidden_query = upsert_mutation("ignored-id", "hidden", "initial", Some("updated-note"));

    let make_req = |query: &str, mode: Mode, subject: Option<AuthSubject>| {
        let req = async_graphql::Request::new(query).data(mode);
        match subject {
            Some(subject) => req.data(subject),
            None => req,
        }
    };

    // Missing row-policy provider refuses during entity admission.
    assert_error(
        build_schema(db.clone())
            .execute(make_req(
                &create_query,
                Mode::Commit,
                Some(upsert_subject()),
            ))
            .await,
        "AUTHORIZATION_MISCONFIGURED",
    );
    assert_eq!(probe.take_calls(), ["assurance", "entity"]);

    db.set_row_policy(Policy);
    let schema = build_schema(db.clone());
    let mut events = db
        .ensure_event_sender::<UpsertPipelineRecordChangedEvent>()
        .subscribe();

    // Request admission gates: unauthenticated and missing scope.
    assert_error(
        schema
            .execute(make_req(&create_query, Mode::Commit, None))
            .await,
        "UNAUTHENTICATED",
    );
    assert_error(
        schema
            .execute(make_req(
                &create_query,
                Mode::Commit,
                Some(AuthSubject::new("no-scope")),
            ))
            .await,
        "FORBIDDEN",
    );
    assert!(probe.take_calls().is_empty());

    // Preimage row write policy refusal on update branch (hidden row).
    assert_error(
        schema
            .execute(make_req(
                &hidden_query,
                Mode::Commit,
                Some(upsert_subject()),
            ))
            .await,
        "FORBIDDEN",
    );
    assert!(!probe.input_lease_held.load(Ordering::SeqCst));
    assert_eq!(
        probe.take_calls(),
        ["assurance", "entity", "transform", "row-preimage"]
    );
    assert!(events.try_recv().is_err());

    // --- CREATE BRANCH REFUSALS, DB ERROR, AND CANCELLATION ---
    let create_prepare = [
        "assurance",
        "entity",
        "transform",
        "field-label",
        "field-note",
    ];
    let create_before = [
        "assurance",
        "entity",
        "transform",
        "field-label",
        "field-note",
        "entity",
        "before",
    ];
    let create_written = [
        "assurance",
        "entity",
        "transform",
        "field-label",
        "field-note",
        "entity",
        "before",
        "written-row",
    ];
    let create_after = [
        "assurance",
        "entity",
        "transform",
        "field-label",
        "field-note",
        "entity",
        "before",
        "written-row",
        "entity",
        "after",
    ];
    for (mode, expected_code, expected_calls) in [
        (
            Mode::RefuseAssurance,
            Some("STEP_UP_REQUIRED"),
            &create_prepare[..1],
        ),
        (Mode::RefuseEntity, Some("FORBIDDEN"), &create_prepare[..2]),
        (
            Mode::RefuseTransform,
            Some("UPSERT_TRANSFORM_REFUSED"),
            &create_prepare[..3],
        ),
        (
            Mode::RefuseLabelField,
            Some("FORBIDDEN"),
            &create_prepare[..4],
        ),
        (
            Mode::RefuseBefore,
            Some("UPSERT_HOOK_REFUSED"),
            &create_before[..],
        ),
        (Mode::TriggerDbError, None, &create_before[..]),
        (
            Mode::RefuseWrittenRow,
            Some("FORBIDDEN"),
            &create_written[..],
        ),
        (
            Mode::RefuseAfter,
            Some("UPSERT_HOOK_REFUSED"),
            &create_after[..],
        ),
        (Mode::CancelAfter, None, &create_after[..]),
    ] {
        if mode == Mode::CancelAfter {
            {
                let execution =
                    schema.execute(make_req(&create_query, mode, Some(upsert_subject())));
                tokio::pin!(execution);
                tokio::select! {
                    response = &mut execution => panic!("upsert create completed early: {response:?}"),
                    entered = tokio::time::timeout(TIMEOUT, probe.entered_after.notified()) => entered.unwrap(),
                }
                assert!(events.try_recv().is_err());
            }
            tokio::time::timeout(TIMEOUT, probe.dropped_after.notified())
                .await
                .unwrap();
        } else if let Some(code) = expected_code {
            assert_error(
                schema
                    .execute(make_req(&create_query, mode, Some(upsert_subject())))
                    .await,
                code,
            );
        } else {
            // DB CHECK constraint violation rolls back cleanly.
            let response = schema
                .execute(make_req(&create_query, mode, Some(upsert_subject())))
                .await;
            assert_eq!(response.errors.len(), 1, "{response:?}");
        }
        let persisted =
            tokio::time::timeout(TIMEOUT, DefaultBackend::fetch_rows(db.pool(), CREATED, &[]))
                .await
                .unwrap()
                .unwrap();
        assert!(persisted.is_empty(), "create branch must roll back");
        assert!(!probe.input_lease_held.load(Ordering::SeqCst));
        assert!(events.try_recv().is_err());
        assert_eq!(probe.take_calls(), expected_calls);
        #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
        assert!(journal(&db).await.is_empty());
    }

    // --- UPDATE BRANCH REFUSALS, DB ERROR, AND CANCELLATION ---
    let update_prepare = [
        "assurance",
        "entity",
        "transform",
        "row-preimage",
        "field-label",
        "field-note",
    ];
    let update_before = [
        "assurance",
        "entity",
        "transform",
        "row-preimage",
        "field-label",
        "field-note",
        "entity",
        "before",
    ];
    let update_written = [
        "assurance",
        "entity",
        "transform",
        "row-preimage",
        "field-label",
        "field-note",
        "entity",
        "before",
        "written-row",
    ];
    let update_after = [
        "assurance",
        "entity",
        "transform",
        "row-preimage",
        "field-label",
        "field-note",
        "entity",
        "before",
        "written-row",
        "entity",
        "after",
    ];
    for (mode, expected_code, expected_calls) in [
        (
            Mode::RefuseLabelField,
            Some("FORBIDDEN"),
            &update_prepare[..5],
        ),
        (
            Mode::RefuseBefore,
            Some("UPSERT_HOOK_REFUSED"),
            &update_before[..],
        ),
        (Mode::TriggerDbError, None, &update_before[..]),
        (
            Mode::RefuseWrittenRow,
            Some("FORBIDDEN"),
            &update_written[..],
        ),
        (
            Mode::RefuseAfter,
            Some("UPSERT_HOOK_REFUSED"),
            &update_after[..],
        ),
        (Mode::CancelAfter, None, &update_after[..]),
    ] {
        if mode == Mode::CancelAfter {
            {
                let execution =
                    schema.execute(make_req(&update_query, mode, Some(upsert_subject())));
                tokio::pin!(execution);
                tokio::select! {
                    response = &mut execution => panic!("upsert update completed early: {response:?}"),
                    entered = tokio::time::timeout(TIMEOUT, probe.entered_after.notified()) => entered.unwrap(),
                }
                assert!(events.try_recv().is_err());
            }
            tokio::time::timeout(TIMEOUT, probe.dropped_after.notified())
                .await
                .unwrap();
        } else if let Some(code) = expected_code {
            assert_error(
                schema
                    .execute(make_req(&update_query, mode, Some(upsert_subject())))
                    .await,
                code,
            );
        } else {
            let response = schema
                .execute(make_req(&update_query, mode, Some(upsert_subject())))
                .await;
            assert_eq!(response.errors.len(), 1, "{response:?}");
        }
        let persisted =
            tokio::time::timeout(TIMEOUT, DefaultBackend::fetch_rows(db.pool(), TARGET, &[]))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(persisted.len(), 1);
        assert_eq!(
            DefaultBackend::try_get_string(&persisted[0], "label").unwrap(),
            "original"
        );
        assert_eq!(
            DefaultBackend::try_get_string(&persisted[0], "note").unwrap(),
            "kept"
        );
        assert_eq!(
            DefaultBackend::try_get_i64(&persisted[0], "version").unwrap(),
            7
        );
        assert!(!probe.input_lease_held.load(Ordering::SeqCst));
        assert!(events.try_recv().is_err());
        assert_eq!(probe.take_calls(), expected_calls);
        #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
        assert!(journal(&db).await.is_empty());
    }

    // --- CREATE BRANCH COMMIT ---
    let response = schema
        .execute(make_req(
            &create_query,
            Mode::Commit,
            Some(upsert_subject()),
        ))
        .await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert!(!probe.input_lease_held.load(Ordering::SeqCst));
    assert_eq!(
        response.data.into_json().unwrap()["upsertUpsertPipelineRecord"],
        serde_json::json!({
            "success": true,
            "error": null,
            "action": "CREATED",
            "upsertPipelineRecord": {
                "id": "fresh-id",
                "code": "fresh",
                "label": "transformed",
                "note": "fresh-note",
                "version": 0
            }
        })
    );
    assert_eq!(events.try_recv().unwrap().action, ChangeAction::Created);
    assert!(events.try_recv().is_err());
    assert_eq!(
        probe.take_calls(),
        [
            create_after.as_slice(),
            &["deferred-before", "deferred-after", "notify"]
        ]
        .concat()
    );

    // --- UPDATE BRANCH COMMIT WITH IGNORED DENIED FIELD (`note`) ---
    let response = schema
        .execute(make_req(
            &update_query,
            Mode::IgnoreDeniedNote,
            Some(upsert_subject()),
        ))
        .await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert!(!probe.input_lease_held.load(Ordering::SeqCst));
    assert_eq!(
        response.data.into_json().unwrap()["upsertUpsertPipelineRecord"],
        serde_json::json!({
            "success": true,
            "error": null,
            "action": "UPDATED",
            "upsertPipelineRecord": {
                "id": "target-id",
                "code": "existing",
                "label": "transformed",
                "note": "kept",
                "version": 8
            }
        })
    );
    assert_eq!(events.try_recv().unwrap().action, ChangeAction::Updated);
    assert!(events.try_recv().is_err());
    assert_eq!(
        probe.take_calls(),
        [
            update_after.as_slice(),
            &["deferred-before", "deferred-after", "notify"]
        ]
        .concat()
    );
    // Denied & ignored `note` column must be omitted from hook changes on update.
    assert!(
        !probe
            .last_before_changes
            .lock()
            .unwrap()
            .iter()
            .any(|f| f == "note")
    );
    assert!(
        !probe
            .last_after_changes
            .lock()
            .unwrap()
            .iter()
            .any(|f| f == "note")
    );

    #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
    {
        let entries = journal(&db).await;
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].primary_key, "fresh-id");
        assert_eq!(
            entries[0].action,
            graphql_orm::graphql::orm::BackupChangeAction::Create
        );
        assert_eq!(entries[1].primary_key, "target-id");
        assert_eq!(
            entries[1].action,
            graphql_orm::graphql::orm::BackupChangeAction::Update
        );
    }
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn upsert_acknowledge_commits_unchanged_without_dml_after_hook_or_notification() {
    let fixture = database().await;
    let mut db = fixture.db;
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let mut events = db
        .ensure_event_sender::<UpsertPipelineRecordChangedEvent>()
        .subscribe();
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();

    let update_query = upsert_mutation("ignored-id", "existing", "initial", Some("updated-note"));
    let response = schema
        .execute(
            async_graphql::Request::new(update_query)
                .data(Mode::Acknowledge)
                .data(upsert_subject()),
        )
        .await;
    assert!(response.errors.is_empty(), "{response:?}");
    assert!(!probe.input_lease_held.load(Ordering::SeqCst));
    assert_eq!(
        response.data.into_json().unwrap()["upsertUpsertPipelineRecord"],
        serde_json::json!({
            "success": true,
            "error": null,
            "action": null,
            "upsertPipelineRecord": {
                "id": "target-id",
                "code": "existing",
                "label": "original",
                "note": "kept",
                "version": 7
            }
        })
    );
    assert!(events.try_recv().is_err());
    assert_eq!(
        probe.take_calls(),
        [
            "entity",
            "transform",
            "row-preimage",
            "field-label",
            "field-note",
            "entity",
            "before",
        ]
    );
    let persisted = DefaultBackend::fetch_rows(db.pool(), TARGET, &[])
        .await
        .unwrap();
    assert_eq!(
        DefaultBackend::try_get_string(&persisted[0], "label").unwrap(),
        "original"
    );
    assert_eq!(
        DefaultBackend::try_get_i64(&persisted[0], "version").unwrap(),
        7
    );
    #[cfg(all(feature = "change-journal", not(feature = "mssql")))]
    assert!(journal(&db).await.is_empty());
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn upsert_post_image_policy_can_read_its_uncommitted_write() {
    let fixture = database_with_connections(2).await;
    let mut db = fixture.db.clone();
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();

    for (query, check_sql, expected_version) in [
        (
            upsert_mutation("fresh-id", "fresh", "initial", Some("n")),
            CREATED,
            0_i64,
        ),
        (
            upsert_mutation("ignored-id", "existing", "initial", Some("n")),
            TARGET,
            8_i64,
        ),
    ] {
        let response = schema
            .execute(
                async_graphql::Request::new(query)
                    .data(Mode::ReadPostImage)
                    .data(upsert_subject()),
            )
            .await;
        assert!(response.errors.is_empty(), "{response:?}");
        let rows = DefaultBackend::fetch_rows(db.pool(), check_sql, &[])
            .await
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(
            DefaultBackend::try_get_i64(&rows[0], "version").unwrap(),
            expected_version
        );
        assert!(probe.take_calls().contains(&"after"));
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn cancelling_upsert_during_commit_keeps_the_queued_event() {
    let fixture = database().await;
    let mut db = fixture.db.clone();
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let mut events = db
        .ensure_event_sender::<UpsertPipelineRecordChangedEvent>()
        .subscribe();
    let mut subscriptions = db
        .ensure_event_sender::<graphql_orm::graphql::subscriptions::SubscriptionEvent<UpsertPipelineRecordChangedEvent>>()
        .subscribe();
    let committing = Arc::new(Notify::new());
    let (release_commit, finish_commit) = std::sync::mpsc::channel();
    {
        let mut conn = db.pool().acquire().await.unwrap();
        let committing = Arc::clone(&committing);
        conn.lock_handle().await.unwrap().set_commit_hook(move || {
            committing.notify_one();
            finish_commit.recv_timeout(TIMEOUT).is_ok()
        });
    }

    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let request =
        async_graphql::Request::new(upsert_mutation("fresh-id", "fresh", "initial", Some("n")))
            .data(Mode::CancelDuringCommit)
            .data(upsert_subject());
    {
        let execution = schema.execute(request);
        tokio::pin!(execution);
        tokio::select! {
            response = &mut execution => panic!("upsert completed early: {response:?}"),
            entered = tokio::time::timeout(TIMEOUT, committing.notified()) => entered.unwrap(),
        }
        probe.assert_input_lease_held();
        assert!(events.try_recv().is_err());
    }
    assert!(!probe.input_lease_held.load(Ordering::SeqCst));
    assert_eq!(db.detached_writes_in_flight(), 1);
    release_commit.send(()).unwrap();

    let persisted =
        tokio::time::timeout(TIMEOUT, DefaultBackend::fetch_rows(db.pool(), CREATED, &[]))
            .await
            .unwrap()
            .unwrap();
    assert_eq!(persisted.len(), 1);
    tokio::time::timeout(TIMEOUT, events.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(TIMEOUT, subscriptions.recv())
        .await
        .unwrap()
        .unwrap();
    tokio::time::timeout(TIMEOUT, probe.deferred_after.notified())
        .await
        .unwrap();
    assert!(events.try_recv().is_err());
    assert!(
        probe
            .take_calls()
            .ends_with(&["deferred-before", "deferred-after"])
    );
    tokio::time::timeout(TIMEOUT, db.drain_detached_writes())
        .await
        .unwrap();
    assert_eq!(db.detached_writes_in_flight(), 0);
}

#[cfg(feature = "sqlite")]
#[derive(Clone, Default)]
struct OrmTrace(Arc<Mutex<Vec<(tracing::Level, String)>>>);

#[cfg(feature = "sqlite")]
impl OrmTrace {
    fn errors(&self) -> Vec<String> {
        self.0
            .lock()
            .unwrap()
            .iter()
            .filter(|(level, _)| *level == tracing::Level::ERROR)
            .map(|(_, message)| message.clone())
            .collect()
    }
}

#[cfg(feature = "sqlite")]
impl tracing::Subscriber for OrmTrace {
    fn register_callsite(
        &self,
        _: &'static tracing::Metadata<'static>,
    ) -> tracing::subscriber::Interest {
        tracing::subscriber::Interest::sometimes()
    }
    fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
        metadata.target().starts_with("graphql_orm::")
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        self.0
            .lock()
            .unwrap()
            .push((*event.metadata().level(), message.0));
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn failed_upsert_commit_after_cancellation_dispatches_nothing_and_is_logged() {
    let trace = OrmTrace::default();
    let _trace = tracing::subscriber::set_default(trace.clone());
    let fixture = database().await;
    let mut db = fixture.db.clone();
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let mut events = db
        .ensure_event_sender::<UpsertPipelineRecordChangedEvent>()
        .subscribe();
    let committing = Arc::new(Notify::new());
    let (refuse_commit, finish_commit) = std::sync::mpsc::channel::<()>();
    {
        let mut conn = db.pool().acquire().await.unwrap();
        let committing = Arc::clone(&committing);
        conn.lock_handle().await.unwrap().set_commit_hook(move || {
            committing.notify_one();
            finish_commit.recv_timeout(TIMEOUT).is_ok()
        });
    }

    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let request =
        async_graphql::Request::new(upsert_mutation("fresh-id", "fresh", "initial", Some("n")))
            .data(Mode::CancelDuringCommit)
            .data(upsert_subject());
    {
        let execution = schema.execute(request);
        tokio::pin!(execution);
        tokio::select! {
            response = &mut execution => panic!("upsert completed early: {response:?}"),
            entered = tokio::time::timeout(TIMEOUT, committing.notified()) => entered.unwrap(),
        }
    }
    assert_eq!(db.detached_writes_in_flight(), 1);
    drop(refuse_commit);

    tokio::time::timeout(TIMEOUT, db.drain_detached_writes())
        .await
        .unwrap();
    assert_eq!(db.detached_writes_in_flight(), 0);
    assert!(events.try_recv().is_err());
    let calls = probe.take_calls();
    assert!(!calls.contains(&"deferred-before"), "{calls:?}");
    assert!(!calls.contains(&"deferred-after"), "{calls:?}");
    assert!(
        DefaultBackend::fetch_rows(db.pool(), CREATED, &[])
            .await
            .unwrap()
            .is_empty()
    );
    let errors = trace.errors();
    assert_eq!(errors.len(), 1, "{errors:?}");
    assert!(errors[0].contains("did not commit"), "{errors:?}");
}

#[tokio::test]
#[cfg_attr(
    any(feature = "postgres", feature = "mssql"),
    ignore = "requires a test-owned backend container"
)]
async fn cancelling_upsert_after_commit_keeps_in_flight_deferred_work() {
    let fixture = database().await;
    let mut db = fixture.db.clone();
    db.set_row_policy(Policy);
    let probe = Arc::new(Probe::default());
    let schema = schema_builder(db.clone()).data(Arc::clone(&probe)).finish();
    let request =
        async_graphql::Request::new(upsert_mutation("fresh-id", "fresh", "initial", Some("n")))
            .data(Mode::PauseDispatch)
            .data(upsert_subject());
    {
        let execution = schema.execute(request);
        tokio::pin!(execution);
        tokio::select! {
            response = &mut execution => panic!("upsert completed early: {response:?}"),
            entered = tokio::time::timeout(TIMEOUT, probe.entered_deferred.notified()) => entered.unwrap(),
        }
        assert_eq!(
            DefaultBackend::fetch_rows(db.pool(), CREATED, &[])
                .await
                .unwrap()
                .len(),
            1
        );
    }
    probe.release_deferred.notify_one();
    tokio::time::timeout(TIMEOUT, probe.deferred_after.notified())
        .await
        .unwrap();
}
