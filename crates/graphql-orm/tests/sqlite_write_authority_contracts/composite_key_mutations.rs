//! Generated GraphQL create, update and delete for composite-key entities (#1617).
//!
//! - `mutation_shapes` opts a writable composite-key entity into exactly the
//!   selected `create`, `update` and `delete` roots. Without it the entity keeps
//!   no generated GraphQL writes, even with `repository_mutations = true`.
//! - `update` and `delete` address one row by the complete `<Entity>KeyInput`,
//!   lock it, check the row policy on the locked preimage, and run hooks and
//!   input transforms in the same transaction as the exact-key DML.
//! - Hook events, the write authority and `Changed` events carry the complete
//!   composite key id.
#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::orm::{
    ChangeAction, MutationEvent, MutationPhase, SqlValue, composite_key_id,
};
use graphql_orm::prelude::*;
use std::sync::{Arc, Mutex};

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "ledger_lines",
    plural = "LedgerLines",
    default_sort = "batch_no ASC, line_no ASC",
    mutation_shapes = "create,update,delete"
)]
struct LedgerLine {
    #[primary_key]
    #[filterable(type = "string")]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[filterable(type = "number")]
    #[sortable]
    line_no: i32,
    #[filterable(type = "string")]
    note: String,
    #[filterable(type = "string")]
    owner_user_id: String,
    #[graphql_orm(write_policy = "line.restricted")]
    restricted: Option<String>,
    #[graphql_orm(version = "managed", default = "0")]
    version: i64,
}

/// Selects only `create`: no update or delete root is generated.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "create_only_lines",
    plural = "CreateOnlyLines",
    default_sort = "batch_no ASC, line_no ASC",
    mutation_shapes = "create"
)]
struct CreateOnlyLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    line_no: i32,
    owner_user_id: String,
}

/// `repository_mutations` alone keeps the composite entity read-only on GraphQL.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "repository_lines",
    plural = "RepositoryLines",
    default_sort = "batch_no ASC, line_no ASC",
    repository_mutations = true
)]
struct RepositoryLine {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[sortable]
    line_no: i32,
    owner_user_id: String,
}

/// Composite append-only creates keep their existing surface next to the new one.
#[derive(GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize)]
#[graphql_entity(table = "ledger_events", plural = "LedgerEvents", append_only = true)]
struct LedgerEvent {
    #[primary_key]
    #[sortable]
    id: i32,
    #[primary_key]
    sequence: i32,
    owner_user_id: String,
}

schema_roots! {
    query_custom_ops: [],
    entities: [LedgerLine, CreateOnlyLine, RepositoryLine, LedgerEvent],
}

fn actor(ctx: Option<&async_graphql::Context<'_>>) -> Option<String> {
    ctx.and_then(|ctx| ctx.data_opt::<String>().cloned())
}

fn owner(row: &(dyn std::any::Any + Send + Sync)) -> Option<&str> {
    if let Some(line) = row.downcast_ref::<LedgerLine>() {
        Some(&line.owner_user_id)
    } else if let Some(line) = row.downcast_ref::<CreateOnlyLine>() {
        Some(&line.owner_user_id)
    } else if let Some(line) = row.downcast_ref::<RepositoryLine>() {
        Some(&line.owner_user_id)
    } else {
        row.downcast_ref::<LedgerEvent>()
            .map(|event| event.owner_user_id.as_str())
    }
}

/// Owners read and write their own rows. `reader` reads every row and writes none.
/// A `LedgerLine` whose note is `write-only` is writable by its owner but
/// readable by nobody, so its post-image is withheld from mutation output.
#[derive(Clone, Default)]
struct OwnerPolicy;

impl graphql_orm::graphql::orm::RowPolicy for OwnerPolicy {
    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a graphql_orm::db::Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            if row
                .downcast_ref::<LedgerLine>()
                .is_some_and(|line| line.note == "write-only")
            {
                return Ok(false);
            }
            let actor = actor(ctx);
            Ok(actor.as_deref() == Some("reader") || actor.as_deref() == owner(row))
        })
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a graphql_orm::db::Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move { Ok(actor(ctx).as_deref() == owner(row)) })
    }
}

#[derive(Clone)]
struct AllowEntities;

impl EntityPolicy for AllowEntities {
    fn can_access_entity<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessKind,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

/// Only `admin` may write a field declaring `line.restricted`.
#[derive(Clone)]
struct RestrictedFields;

impl FieldPolicy for RestrictedFields {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_field<'a>(
        &'a self,
        ctx: &'a async_graphql::Context<'_>,
        _: &'a Database,
        _: &'static str,
        _: &'static str,
        policy: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        value: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            // A keyed field is asked about even when the write leaves it unset.
            let supplied = value.is_some_and(|value| {
                value.downcast_ref::<String>().is_some()
                    || value
                        .downcast_ref::<Option<String>>()
                        .is_some_and(Option::is_some)
            });
            Ok(policy != Some("line.restricted")
                || !supplied
                || ctx.data_opt::<String>().map(String::as_str) == Some("admin"))
        })
    }
}

/// Rewrites marked notes, proving the transform runs on the generated path.
struct NoteTransform;

impl WriteInputTransform for NoteTransform {
    fn before_create<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        _entity_name: &'static str,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            if let Some(input) = input.downcast_mut::<CreateLedgerLineInput>()
                && input.note == "transform-me"
            {
                input.note = "transformed-on-create".to_owned();
            }
            Ok(())
        })
    }

    fn before_update<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database,
        _entity_name: &'static str,
        existing: Option<&'a (dyn std::any::Any + Send + Sync)>,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            let existing = existing.and_then(|row| row.downcast_ref::<LedgerLine>());
            if let (Some(existing), Some(input)) =
                (existing, input.downcast_mut::<UpdateLedgerLineInput>())
                && input.note.as_deref() == Some("transform-me")
            {
                input.note = Some(format!("transformed-from-{}", existing.note));
            }
            Ok(())
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Seen {
    phase: MutationPhase,
    action: ChangeAction,
    entity: &'static str,
    id: String,
}

/// Records every hook event and writes a journal row in the same transaction.
#[derive(Clone, Default)]
struct Journal(Arc<Mutex<Vec<Seen>>>);

impl MutationHook for Journal {
    fn on_mutation<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        mutation: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            self.0.lock().expect("journal").push(Seen {
                phase: event.phase.clone(),
                action: event.action,
                entity: event.entity_name,
                id: event.id.clone(),
            });
            if event.phase == MutationPhase::After {
                mutation
                    .execute(
                        "INSERT INTO line_journal (event_id) VALUES (?)",
                        &[SqlValue::String(event.id.clone())],
                    )
                    .await
                    .map_err(graphql_orm::graphql::errors::graphql_error_from_sqlx)?;
            }
            if event.id.contains("fail-after") && event.phase == MutationPhase::After {
                return Err(async_graphql::Error::new("hook refused the write"));
            }
            Ok(())
        })
    }
}

async fn database() -> (Database, sqlx::SqlitePool, Journal) {
    database_with_entity_policy(true).await
}

async fn database_with_entity_policy(entity_policy: bool) -> (Database, sqlx::SqlitePool, Journal) {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    for ddl in [
        "CREATE TABLE ledger_lines (batch_no TEXT NOT NULL, line_no INTEGER NOT NULL, note TEXT NOT NULL, owner_user_id TEXT NOT NULL, restricted TEXT, version INTEGER NOT NULL DEFAULT 0, PRIMARY KEY (batch_no, line_no))",
        "CREATE TABLE create_only_lines (batch_no TEXT NOT NULL, line_no INTEGER NOT NULL, owner_user_id TEXT NOT NULL, PRIMARY KEY (batch_no, line_no))",
        "CREATE TABLE repository_lines (batch_no TEXT NOT NULL, line_no INTEGER NOT NULL, owner_user_id TEXT NOT NULL, PRIMARY KEY (batch_no, line_no))",
        "CREATE TABLE ledger_events (id INTEGER NOT NULL, sequence INTEGER NOT NULL, owner_user_id TEXT NOT NULL, PRIMARY KEY (id, sequence))",
        "CREATE TABLE line_journal (event_id TEXT NOT NULL)",
    ] {
        sqlx::query(ddl).execute(&pool).await.unwrap();
    }
    let journal = Journal::default();
    let mut db = Database::new(pool.clone());
    if entity_policy {
        db.set_entity_policy(AllowEntities);
    }
    db.set_row_policy(OwnerPolicy);
    db.set_field_policy(RestrictedFields);
    db.set_write_input_transform(NoteTransform);
    db.set_mutation_hook(journal.clone());
    (db, pool, journal)
}

fn schema(db: &Database, actor: &str) -> AppSchema {
    schema_builder(db.clone())
        .data(actor.to_string())
        .data(graphql_orm::graphql::auth::AuthSubject::new(actor))
        .finish()
}

async fn run(schema: &AppSchema, query: impl Into<String>) -> serde_json::Value {
    serde_json::to_value(schema.execute(query.into()).await).unwrap()
}

fn error_code(response: &serde_json::Value) -> Option<&str> {
    response["errors"][0]["extensions"]["code"].as_str()
}

fn line_id(batch_no: &str, line_no: i64) -> String {
    composite_key_id(&[
        SqlValue::String(batch_no.to_owned()),
        SqlValue::Int(line_no),
    ])
}

async fn stored_note(pool: &sqlx::SqlitePool, batch_no: &str, line_no: i32) -> Option<String> {
    sqlx::query_scalar("SELECT note FROM ledger_lines WHERE batch_no = ? AND line_no = ?")
        .bind(batch_no)
        .bind(line_no)
        .fetch_optional(pool)
        .await
        .unwrap()
}

async fn journal_ids(pool: &sqlx::SqlitePool) -> Vec<String> {
    sqlx::query_scalar("SELECT event_id FROM line_journal")
        .fetch_all(pool)
        .await
        .unwrap()
}

async fn create_line(schema: &AppSchema, batch_no: &str, line_no: i32, owner: &str) {
    let response = run(
        schema,
        format!(
            r#"mutation {{ createLedgerLine(input: {{ batchNo: "{batch_no}", lineNo: {line_no}, note: "first", ownerUserId: "{owner}" }}) {{ success ledgerLine {{ batchNo lineNo note version }} }} }}"#
        ),
    )
    .await;
    assert_eq!(
        response["data"]["createLedgerLine"]["success"], true,
        "{response}"
    );
}

#[tokio::test]
async fn selected_shapes_generate_key_addressed_roots_and_omitting_them_keeps_composites_read_only()
{
    let (db, _, _) = database().await;
    let sdl = schema(&db, "actor-a").sdl();
    for expected in [
        "createLedgerLine(",
        "updateLedgerLine(",
        "deleteLedgerLine(",
        "key: LedgerLineKeyInput!",
        "input LedgerLineKeyInput {",
        "createCreateOnlyLine(",
        "createLedgerEvent(",
    ] {
        assert!(sdl.contains(expected), "missing {expected}:\n{sdl}");
    }
    for absent in [
        "upsertLedgerLine",
        "updateLedgerLines",
        "deleteLedgerLines",
        "updateCreateOnlyLine",
        "deleteCreateOnlyLine",
        "createRepositoryLine",
        "updateRepositoryLine",
        "deleteRepositoryLine",
        "updateLedgerEvent",
        "deleteLedgerEvent",
        "gomLedgerLineWritesUnavailable",
    ] {
        assert!(!sdl.contains(absent), "unexpected {absent}:\n{sdl}");
    }
    // Key immutability: no key component is an update input field.
    let update_input = sdl
        .split("input UpdateLedgerLineInput {")
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .expect("update input");
    assert!(!update_input.contains("batchNo"), "{update_input}");
    assert!(!update_input.contains("lineNo"), "{update_input}");
    assert!(update_input.contains("note"), "{update_input}");

    let catalog = graphql_orm_operation_catalog();
    let mut writes: Vec<_> = catalog
        .operations()
        .iter()
        .filter(|op| op.kind() == graphql_orm::graphql::orm::GraphqlOperationKind::Mutation)
        .map(|op| op.field_name().to_owned())
        .collect();
    writes.sort();
    assert_eq!(
        writes,
        [
            "createCreateOnlyLine",
            "createLedgerEvent",
            "createLedgerLine",
            "deleteLedgerLine",
            "gomRepositoryLineWritesUnavailable",
            "updateLedgerLine",
        ]
    );
    let update = catalog
        .operations()
        .iter()
        .find(|op| op.field_name() == "updateLedgerLine")
        .expect("update descriptor");
    let arguments: Vec<_> = update
        .arguments()
        .iter()
        .map(|argument| (argument.graphql_name(), argument.graphql_type()))
        .collect();
    assert_eq!(
        arguments,
        [
            ("key", "LedgerLineKeyInput!"),
            ("input", "UpdateLedgerLineInput!"),
            ("expectedVersion", "Int"),
        ]
    );
    let signature = |field: &str| {
        let operation = catalog
            .operations()
            .iter()
            .find(|op| op.field_name() == field)
            .unwrap_or_else(|| panic!("{field} descriptor"));
        operation
            .arguments()
            .iter()
            .map(|argument| (argument.graphql_name(), argument.graphql_type()))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        signature("deleteLedgerLine"),
        [("key", "LedgerLineKeyInput!"), ("expectedVersion", "Int")]
    );
    assert_eq!(
        signature("createLedgerLine"),
        [("input", "CreateLedgerLineInput!")]
    );
}

#[tokio::test]
async fn create_update_and_delete_run_the_full_pipeline_with_complete_key_ids() {
    let (db, pool, journal) = database().await;
    let actor_a = schema(&db, "actor-a");
    let mut events = db
        .ensure_event_sender::<graphql_orm::graphql::subscriptions::SubscriptionEvent<LedgerLineChangedEvent>>()
        .subscribe();

    let created = run(
        &actor_a,
        r#"mutation { createLedgerLine(input: { batchNo: "B-1", lineNo: 2, note: "transform-me", ownerUserId: "actor-a" }) { success ledgerLine { batchNo lineNo note version } } }"#,
    )
    .await;
    assert_eq!(
        created["data"]["createLedgerLine"]["ledgerLine"]["note"], "transformed-on-create",
        "{created}"
    );
    let event = events.try_recv().expect("created event");
    assert_eq!(event.event.action, ChangeAction::Created);
    assert_eq!(event.event.id, line_id("B-1", 2));
    assert_eq!(event.event.key.batch_no, "B-1");
    assert_eq!(event.event.key.line_no, 2);

    let updated = run(
        &actor_a,
        r#"mutation { updateLedgerLine(key: { batchNo: "B-1", lineNo: 2 }, input: { note: "transform-me" }, expectedVersion: 0) { success error ledgerLine { batchNo lineNo note version } } }"#,
    )
    .await;
    assert_eq!(
        updated["data"]["updateLedgerLine"]["ledgerLine"]["note"],
        "transformed-from-transformed-on-create",
        "{updated}"
    );
    assert_eq!(
        updated["data"]["updateLedgerLine"]["ledgerLine"]["version"], 1,
        "{updated}"
    );
    let event = events.try_recv().expect("updated event");
    assert_eq!(event.event.action, ChangeAction::Updated);
    assert_eq!(event.event.id, line_id("B-1", 2));

    let stale = run(
        &actor_a,
        r#"mutation { updateLedgerLine(key: { batchNo: "B-1", lineNo: 2 }, input: { note: "stale" }, expectedVersion: 0) { success } }"#,
    )
    .await;
    assert_eq!(error_code(&stale), Some("CONFLICT"), "{stale}");

    let deleted = run(
        &actor_a,
        r#"mutation { deleteLedgerLine(key: { batchNo: "B-1", lineNo: 2 }) { success ledgerLine { batchNo } } }"#,
    )
    .await;
    assert_eq!(
        deleted["data"]["deleteLedgerLine"]["success"], true,
        "{deleted}"
    );
    assert_eq!(stored_note(&pool, "B-1", 2).await, None);
    let event = events.try_recv().expect("deleted event");
    assert_eq!(event.event.action, ChangeAction::Deleted);
    assert_eq!(event.event.id, line_id("B-1", 2));

    let expected_id = line_id("B-1", 2);
    let seen = journal.0.lock().expect("journal").clone();
    let ledger: Vec<_> = seen
        .iter()
        .filter(|seen| seen.entity == "LedgerLine")
        .map(|seen| (seen.phase.clone(), seen.action, seen.id.as_str()))
        .collect();
    assert_eq!(
        ledger,
        [
            (
                MutationPhase::Before,
                ChangeAction::Created,
                expected_id.as_str()
            ),
            (
                MutationPhase::After,
                ChangeAction::Created,
                expected_id.as_str()
            ),
            (
                MutationPhase::Before,
                ChangeAction::Updated,
                expected_id.as_str()
            ),
            (
                MutationPhase::After,
                ChangeAction::Updated,
                expected_id.as_str()
            ),
            (
                MutationPhase::Before,
                ChangeAction::Deleted,
                expected_id.as_str()
            ),
            (
                MutationPhase::After,
                ChangeAction::Deleted,
                expected_id.as_str()
            ),
        ],
        "every hook event carries the complete composite key id"
    );
    assert_eq!(
        journal_ids(&pool).await,
        [expected_id.clone(), expected_id.clone(), expected_id],
        "After hooks wrote their journal rows in the committed transactions"
    );
}

#[tokio::test]
async fn exact_key_writes_leave_rows_sharing_a_key_component_untouched() {
    let (db, pool, _) = database().await;
    let actor_a = schema(&db, "actor-a");
    for line_no in [1, 2, 3] {
        create_line(&actor_a, "B-7", line_no, "actor-a").await;
    }
    create_line(&actor_a, "B-8", 2, "actor-a").await;
    let updated = run(
        &actor_a,
        r#"mutation { updateLedgerLine(key: { batchNo: "B-7", lineNo: 2 }, input: { note: "only-this" }) { success } }"#,
    )
    .await;
    assert_eq!(
        updated["data"]["updateLedgerLine"]["success"], true,
        "{updated}"
    );
    let deleted = run(
        &actor_a,
        r#"mutation { deleteLedgerLine(key: { batchNo: "B-7", lineNo: 3 }) { success } }"#,
    )
    .await;
    assert_eq!(
        deleted["data"]["deleteLedgerLine"]["success"], true,
        "{deleted}"
    );
    assert_eq!(stored_note(&pool, "B-7", 1).await.as_deref(), Some("first"));
    assert_eq!(
        stored_note(&pool, "B-7", 2).await.as_deref(),
        Some("only-this")
    );
    assert_eq!(stored_note(&pool, "B-7", 3).await, None);
    assert_eq!(stored_note(&pool, "B-8", 2).await.as_deref(), Some("first"));

    let missing = run(
        &actor_a,
        r#"mutation { updateLedgerLine(key: { batchNo: "B-7", lineNo: 9 }, input: { note: "x" }) { success error } }"#,
    )
    .await;
    assert_eq!(
        missing["data"]["updateLedgerLine"]["success"], false,
        "{missing}"
    );
    assert_eq!(
        missing["data"]["updateLedgerLine"]["error"], "Entity not found",
        "{missing}"
    );
}

#[tokio::test]
async fn composite_graphql_writes_require_an_entity_policy_provider() {
    let (db, pool, journal) = database_with_entity_policy(false).await;
    sqlx::query(
        "INSERT INTO ledger_lines (batch_no, line_no, note, owner_user_id) VALUES ('B-1', 1, 'seeded', 'actor-a')",
    )
    .execute(&pool)
    .await
    .unwrap();
    let actor_a = schema(&db, "actor-a");
    for mutation in [
        r#"mutation { createLedgerLine(input: { batchNo: "B-1", lineNo: 2, note: "new", ownerUserId: "actor-a" }) { success } }"#,
        r#"mutation { updateLedgerLine(key: { batchNo: "B-1", lineNo: 1 }, input: { note: "changed" }) { success } }"#,
        r#"mutation { deleteLedgerLine(key: { batchNo: "B-1", lineNo: 1 }) { success } }"#,
        r#"mutation { createCreateOnlyLine(input: { batchNo: "B-1", lineNo: 1, ownerUserId: "actor-a" }) { success } }"#,
    ] {
        let response = run(&actor_a, mutation).await;
        assert_eq!(
            error_code(&response),
            Some("AUTHORIZATION_MISCONFIGURED"),
            "{mutation}: {response}"
        );
    }
    assert_eq!(
        stored_note(&pool, "B-1", 1).await.as_deref(),
        Some("seeded")
    );
    assert_eq!(stored_note(&pool, "B-1", 2).await, None);
    let create_only_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM create_only_lines")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(create_only_rows, 0);
    assert!(journal.0.lock().unwrap().is_empty());

    // Append-only composite creates predate #1617 and keep working without an
    // EntityPolicy provider.
    let appended = run(
        &actor_a,
        r#"mutation { createLedgerEvent(input: { id: 1, sequence: 1, ownerUserId: "actor-a" }) { success ledgerEvent { id sequence } } }"#,
    )
    .await;
    assert_eq!(
        appended["data"]["createLedgerEvent"]["success"], true,
        "{appended}"
    );
    let events: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM ledger_events")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(events, 1);
}

#[tokio::test]
async fn row_policy_on_the_locked_preimage_hides_and_protects_other_rows() {
    let (db, pool, journal) = database().await;
    create_line(&schema(&db, "actor-a"), "B-2", 1, "actor-a").await;
    journal.0.lock().expect("journal").clear();

    // Another owner cannot see the row: absent and unauthorized are the same.
    for mutation in [
        r#"mutation { updateLedgerLine(key: { batchNo: "B-2", lineNo: 1 }, input: { note: "stolen" }) { success error } }"#,
        r#"mutation { deleteLedgerLine(key: { batchNo: "B-2", lineNo: 1 }) { success error } }"#,
    ] {
        let response = run(&schema(&db, "actor-b"), mutation).await;
        let payload = response["data"]
            .as_object()
            .and_then(|data| data.values().next())
            .cloned()
            .unwrap_or_default();
        assert_eq!(payload["success"], false, "{response}");
        assert_eq!(payload["error"], "Entity not found", "{response}");
    }
    // A reader sees the row but may not write it.
    let response = run(
        &schema(&db, "reader"),
        r#"mutation { updateLedgerLine(key: { batchNo: "B-2", lineNo: 1 }, input: { note: "stolen" }) { success } }"#,
    )
    .await;
    assert_eq!(error_code(&response), Some("FORBIDDEN"), "{response}");
    // The post-image must stay writable by the caller.
    let response = run(
        &schema(&db, "actor-a"),
        r#"mutation { updateLedgerLine(key: { batchNo: "B-2", lineNo: 1 }, input: { ownerUserId: "actor-b" }) { success } }"#,
    )
    .await;
    assert_eq!(error_code(&response), Some("FORBIDDEN"), "{response}");
    // A create the caller could not write is refused too.
    let response = run(
        &schema(&db, "actor-a"),
        r#"mutation { createLedgerLine(input: { batchNo: "B-2", lineNo: 5, note: "x", ownerUserId: "actor-b" }) { success } }"#,
    )
    .await;
    assert_eq!(error_code(&response), Some("FORBIDDEN"), "{response}");

    assert_eq!(stored_note(&pool, "B-2", 1).await.as_deref(), Some("first"));
    assert_eq!(stored_note(&pool, "B-2", 5).await, None);
    let owner: String = sqlx::query_scalar(
        "SELECT owner_user_id FROM ledger_lines WHERE batch_no = 'B-2' AND line_no = 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(owner, "actor-a");
    assert!(
        journal_ids(&pool).await.len() == 1,
        "no refused write committed a journal row"
    );
}

#[tokio::test]
async fn field_write_authorization_applies_to_composite_creates_and_updates() {
    let (db, pool, _) = database().await;
    let actor_a = schema(&db, "actor-a");
    create_line(&actor_a, "B-3", 1, "actor-a").await;
    let response = run(
        &actor_a,
        r#"mutation { updateLedgerLine(key: { batchNo: "B-3", lineNo: 1 }, input: { restricted: "x" }) { success } }"#,
    )
    .await;
    assert_eq!(error_code(&response), Some("FORBIDDEN"), "{response}");
    let response = run(
        &actor_a,
        r#"mutation { createLedgerLine(input: { batchNo: "B-3", lineNo: 2, note: "x", ownerUserId: "actor-a", restricted: "x" }) { success } }"#,
    )
    .await;
    assert_eq!(error_code(&response), Some("FORBIDDEN"), "{response}");
    let restricted: Option<String> = sqlx::query_scalar(
        "SELECT restricted FROM ledger_lines WHERE batch_no = 'B-3' AND line_no = 1",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(restricted, None);
    assert_eq!(stored_note(&pool, "B-3", 2).await, None);
}

#[tokio::test]
async fn a_failing_after_hook_rolls_back_the_composite_write() {
    let (db, pool, _) = database().await;
    let actor_a = schema(&db, "actor-a");
    let response = run(
        &actor_a,
        r#"mutation { createLedgerLine(input: { batchNo: "fail-after", lineNo: 1, note: "x", ownerUserId: "actor-a" }) { success } }"#,
    )
    .await;
    assert!(response["errors"].is_array(), "{response}");
    assert_eq!(stored_note(&pool, "fail-after", 1).await, None);
    assert!(journal_ids(&pool).await.is_empty());

    sqlx::query(
        "INSERT INTO ledger_lines (batch_no, line_no, note, owner_user_id) VALUES ('fail-after', 2, 'kept', 'actor-a')",
    )
    .execute(&pool)
    .await
    .unwrap();
    for mutation in [
        r#"mutation { updateLedgerLine(key: { batchNo: "fail-after", lineNo: 2 }, input: { note: "changed" }) { success } }"#,
        r#"mutation { deleteLedgerLine(key: { batchNo: "fail-after", lineNo: 2 }) { success } }"#,
    ] {
        let response = run(&actor_a, mutation).await;
        assert!(response["errors"].is_array(), "{response}");
        assert_eq!(
            stored_note(&pool, "fail-after", 2).await.as_deref(),
            Some("kept")
        );
    }
    assert!(journal_ids(&pool).await.is_empty());
}

#[tokio::test]
async fn create_only_and_append_only_composites_keep_their_own_surfaces() {
    let (db, pool, journal) = database().await;
    let actor_a = schema(&db, "actor-a");
    let created = run(
        &actor_a,
        r#"mutation { createCreateOnlyLine(input: { batchNo: "C-1", lineNo: 4, ownerUserId: "actor-a" }) { success createOnlyLine { batchNo lineNo } } }"#,
    )
    .await;
    assert_eq!(
        created["data"]["createCreateOnlyLine"]["success"], true,
        "{created}"
    );
    let appended = run(
        &actor_a,
        r#"mutation { createLedgerEvent(input: { id: 3, sequence: 9, ownerUserId: "actor-a" }) { success ledgerEvent { id sequence } } }"#,
    )
    .await;
    assert_eq!(
        appended["data"]["createLedgerEvent"]["success"], true,
        "{appended}"
    );
    let refused = run(
        &actor_a,
        r#"mutation { updateCreateOnlyLine(key: { batchNo: "C-1", lineNo: 4 }, input: { ownerUserId: "x" }) { success } }"#,
    )
    .await;
    assert!(refused["errors"].is_array(), "{refused}");
    let ids: Vec<_> = journal
        .0
        .lock()
        .expect("journal")
        .iter()
        .filter(|seen| seen.phase == MutationPhase::After)
        .map(|seen| seen.id.clone())
        .collect();
    assert_eq!(
        ids,
        [
            line_id("C-1", 4),
            composite_key_id(&[SqlValue::Int(3), SqlValue::Int(9)]),
        ]
    );
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM create_only_lines")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(count, 1);
}

#[tokio::test]
async fn expected_version_is_checked_only_after_the_row_is_found_and_visible() {
    let (db, pool, journal) = database().await;
    create_line(&schema(&db, "actor-a"), "B-4", 1, "actor-a").await;
    journal.0.lock().expect("journal").clear();

    // A wrong expectedVersion on a hidden row reports exactly what it reports
    // on a missing row: expectedVersion is not an existence oracle.
    for (field, mutation) in [
        (
            "updateLedgerLine",
            r#"updateLedgerLine(key: { batchNo: "B-4", lineNo: LINE }, input: { note: "stolen" }, expectedVersion: 99) { success error ledgerLine { note } }"#,
        ),
        (
            "deleteLedgerLine",
            r#"deleteLedgerLine(key: { batchNo: "B-4", lineNo: LINE }, expectedVersion: 99) { success error ledgerLine { note } }"#,
        ),
    ] {
        let hidden = run(
            &schema(&db, "actor-b"),
            format!("mutation {{ {} }}", mutation.replace("LINE", "1")),
        )
        .await;
        let missing = run(
            &schema(&db, "actor-b"),
            format!("mutation {{ {} }}", mutation.replace("LINE", "9")),
        )
        .await;
        assert_eq!(hidden, missing, "{field}: {hidden} vs {missing}");
        assert_eq!(hidden["data"][field]["success"], false, "{hidden}");
        assert_eq!(
            hidden["data"][field]["error"], "Entity not found",
            "{hidden}"
        );
        assert!(hidden["errors"].is_null(), "{hidden}");
    }
    assert_eq!(stored_note(&pool, "B-4", 1).await.as_deref(), Some("first"));
    assert!(journal.0.lock().expect("journal").is_empty());
}

#[tokio::test]
async fn composite_delete_compares_the_expected_version() {
    let (db, pool, journal) = database().await;
    let actor_a = schema(&db, "actor-a");
    create_line(&actor_a, "B-5", 1, "actor-a").await;
    journal.0.lock().expect("journal").clear();

    let stale = run(
        &actor_a,
        r#"mutation { deleteLedgerLine(key: { batchNo: "B-5", lineNo: 1 }, expectedVersion: 3) { success } }"#,
    )
    .await;
    assert_eq!(error_code(&stale), Some("CONFLICT"), "{stale}");
    assert_eq!(stored_note(&pool, "B-5", 1).await.as_deref(), Some("first"));
    assert!(
        journal.0.lock().expect("journal").is_empty(),
        "a version conflict runs no hook"
    );

    let deleted = run(
        &actor_a,
        r#"mutation { deleteLedgerLine(key: { batchNo: "B-5", lineNo: 1 }, expectedVersion: 0) { success ledgerLine { batchNo lineNo version } } }"#,
    )
    .await;
    assert_eq!(
        deleted["data"]["deleteLedgerLine"]["success"], true,
        "{deleted}"
    );
    assert_eq!(stored_note(&pool, "B-5", 1).await, None);
    // One journal row from the create, one from the committed delete.
    assert_eq!(
        journal_ids(&pool).await,
        [line_id("B-5", 1), line_id("B-5", 1)]
    );
}

#[tokio::test]
async fn an_unreadable_post_image_commits_but_is_withheld_from_the_output() {
    let (db, pool, _) = database().await;
    let actor_a = schema(&db, "actor-a");
    create_line(&actor_a, "B-6", 1, "actor-a").await;

    let updated = run(
        &actor_a,
        r#"mutation { updateLedgerLine(key: { batchNo: "B-6", lineNo: 1 }, input: { note: "write-only" }) { success error ledgerLine { note } } }"#,
    )
    .await;
    assert_eq!(
        updated["data"]["updateLedgerLine"]["success"], true,
        "{updated}"
    );
    assert!(
        updated["data"]["updateLedgerLine"]["ledgerLine"].is_null(),
        "{updated}"
    );
    assert_eq!(
        stored_note(&pool, "B-6", 1).await.as_deref(),
        Some("write-only")
    );

    let created = run(
        &actor_a,
        r#"mutation { createLedgerLine(input: { batchNo: "B-6", lineNo: 2, note: "write-only", ownerUserId: "actor-a" }) { success ledgerLine { note } } }"#,
    )
    .await;
    assert_eq!(
        created["data"]["createLedgerLine"]["success"], true,
        "{created}"
    );
    assert!(
        created["data"]["createLedgerLine"]["ledgerLine"].is_null(),
        "{created}"
    );
    assert_eq!(
        stored_note(&pool, "B-6", 2).await.as_deref(),
        Some("write-only")
    );
}
