//! Create-side acknowledge without write: idempotent create replays (#1618).
//!
//! - `create_acknowledge = true` lets the `Before` hook of a generated GraphQL
//!   create name the key of an earlier row with
//!   `MutationContext::acknowledge_create_without_write::<E>(key)`. The create
//!   then inserts nothing, runs no `After` hook, emits no `Changed` event and
//!   calls no `notify_with` handler, but commits what the hook wrote.
//! - The payload reports `replayed: true`. Its row is re-read from the
//!   database by the acknowledged key after the commit, under the read
//!   policy, with or without a SQL predicate. A hidden row is withheld.
//! - A key that names no row rolls the create back. Every misuse is refused
//!   with `CONFLICT` and leaves the transaction unable to commit.
//! - Standard single-key, composite-key (#1617) and append-only (single and
//!   composite key) creates share the contract. Entities without the option
//!   keep their result type unchanged.
#![cfg(all(feature = "sqlite", not(any(feature = "postgres", feature = "_mssql"))))]

use graphql_orm::async_graphql::InputObject;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::orm::{
    ChangeAction, MutationEvent, MutationPhase, ReadPredicate, ReadPredicateOp, SqlValue,
};
use graphql_orm::prelude::*;
use sqlx::Row as _;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The client's idempotency key: a transient create argument, never stored
/// in the entity's table.
#[derive(InputObject, Clone)]
pub struct IdempotencyKey {
    pub key: String,
}

/// A standard single-key entity.
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    table = "replay_tickets",
    plural = "ReplayTickets",
    default_sort = "title ASC",
    upsert = "slug",
    create_acknowledge = true,
    transient_input(
        type = "IdempotencyKey",
        on = "create",
        name = "idempotency",
        required = false
    ),
    notify_with = "notify_ticket"
)]
struct ReplayTicket {
    #[primary_key]
    #[filterable(type = "string")]
    id: String,
    #[unique]
    #[filterable(type = "string")]
    slug: String,
    #[filterable(type = "string")]
    #[sortable]
    title: String,
    #[filterable(type = "string")]
    owner_user_id: String,
}

/// A composite-key entity with generated create, update and delete (#1617).
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    table = "replay_lines",
    plural = "ReplayLines",
    default_sort = "batch_no ASC, line_no ASC",
    mutation_shapes = "create,update,delete",
    create_acknowledge = true,
    transient_input(
        type = "IdempotencyKey",
        on = "create",
        name = "idempotency",
        required = false
    )
)]
struct ReplayLine {
    #[primary_key]
    #[sortable]
    batch_no: String,
    #[primary_key]
    #[sortable]
    line_no: i32,
    note: String,
    owner_user_id: String,
}

/// A single-key append-only entity.
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    table = "replay_events",
    plural = "ReplayEvents",
    append_only = true,
    create_acknowledge = true,
    transient_input(type = "IdempotencyKey", on = "create", name = "idempotency")
)]
struct ReplayEvent {
    #[primary_key]
    #[sortable]
    id: String,
    kind: String,
    owner_user_id: String,
}

/// A composite-key append-only entity.
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    table = "replay_entries",
    plural = "ReplayEntries",
    append_only = true,
    create_acknowledge = true,
    transient_input(type = "IdempotencyKey", on = "create", name = "idempotency")
)]
struct ReplayEntry {
    #[primary_key]
    #[sortable]
    stream: String,
    #[primary_key]
    seq: i32,
    body: String,
    owner_user_id: String,
}

/// No `create_acknowledge`: its result keeps its shape and its create hook
/// cannot acknowledge.
#[derive(GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug)]
#[graphql_entity(
    table = "plain_memos",
    plural = "PlainMemos",
    default_sort = "body ASC",
    transient_input(
        type = "IdempotencyKey",
        on = "create",
        name = "idempotency",
        required = false
    )
)]
struct PlainMemo {
    #[primary_key]
    id: String,
    #[sortable]
    body: String,
    owner_user_id: String,
}

schema_roots! {
    query_custom_ops: [],
    entities: [ReplayTicket, ReplayLine, ReplayEvent, ReplayEntry, PlainMemo],
}

/// Counts `notify_with` calls for tickets.
#[derive(Clone, Default)]
struct Notified(Arc<AtomicUsize>);

async fn notify_ticket(
    ctx: &async_graphql::Context<'_>,
    _: &<DefaultBackend as OrmBackend>::Pool,
    _: &ReplayTicket,
    _: ChangeAction,
) -> async_graphql::Result<()> {
    ctx.data_unchecked::<Notified>()
        .0
        .fetch_add(1, Ordering::SeqCst);
    Ok(())
}

/// Request data: the hook misuses the acknowledgement in one way.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Misuse {
    /// Acknowledge from the `After` hook of a create.
    After,
    /// Acknowledge twice in one `Before` hook.
    Twice,
    /// Acknowledge a ticket create with another entity's key of the same type.
    WrongEntity,
    /// Acknowledge with a key that names no row.
    Nonexistent,
    /// Acknowledge an update.
    Update,
    /// Acknowledge a delete.
    Delete,
    /// Acknowledge an upsert's insert branch.
    Upsert,
    /// Acknowledge a create of an entity without `create_acknowledge`,
    /// returning the refusal instead of swallowing it.
    Unopted,
}

/// Request data: an acknowledging hook defers a title change that runs after
/// the commit and before the payload is released.
#[derive(Clone, Copy)]
struct TouchAfterCommit;

/// Request data: how the read policy hides tickets from other owners.
#[derive(Clone, Copy, Debug, PartialEq)]
enum View {
    /// A complete SQL predicate `owner_user_id = actor`.
    Predicate,
    /// No SQL predicate: only the residual `can_read_row` callback.
    Residual,
}

fn actor(ctx: Option<&async_graphql::Context<'_>>) -> String {
    ctx.and_then(|ctx| ctx.data_opt::<String>().cloned())
        .unwrap_or_default()
}

fn view(ctx: Option<&async_graphql::Context<'_>>) -> Option<View> {
    ctx.and_then(|ctx| ctx.data_opt::<View>().copied())
}

struct Owners;

impl RowPolicy for Owners {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        entity: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async move {
            if entity != "ReplayTicket" {
                return Ok(ReadVisibility::Unrestricted);
            }
            Ok(match view(ctx) {
                Some(View::Predicate) => {
                    ReadVisibility::Complete(ReadPredicate::column::<DefaultBackend, ReplayTicket>(
                        "owner_user_id",
                        ReadPredicateOp::Eq,
                        SqlValue::String(actor(ctx)),
                    )?)
                }
                Some(View::Residual) => ReadVisibility::CallbackOnly,
                None => ReadVisibility::Unrestricted,
            })
        })
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async move {
            Ok(match row.downcast_ref::<ReplayTicket>() {
                Some(ticket) if view(ctx).is_some() => ticket.owner_user_id == actor(ctx),
                _ => true,
            })
        })
    }

    fn can_write_row<'a>(
        &'a self,
        _: Option<&'a async_graphql::Context<'_>>,
        _: &'a Database,
        _: &'static str,
        _: Option<&'static str>,
        _: EntityAccessSurface,
        _: &'a (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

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

fn hook_error(error: graphql_orm::Error) -> async_graphql::Error {
    graphql_orm::graphql::errors::graphql_error_from_sqlx(error)
}

/// Keeps an idempotency ledger in the write transaction: the `After` hook of
/// a first create records the created key, and the `Before` hook of a retry
/// acknowledges it. Every `Before` hook of a keyed create writes an audit row.
#[derive(Clone, Default)]
struct Ledger(Arc<Mutex<Vec<String>>>);

impl Ledger {
    fn seen(&self) -> Vec<String> {
        self.0.lock().expect("ledger").clone()
    }

    fn clear(&self) {
        self.0.lock().expect("ledger").clear();
    }
}

impl MutationHook for Ledger {
    fn on_mutation<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        hook_ctx: &'a mut MutationContext<'_>,
        event: &'a MutationEvent,
    ) -> BoxFuture<'a, async_graphql::Result<()>> {
        Box::pin(async move {
            self.0.lock().expect("ledger").push(format!(
                "{:?} {:?} {}",
                event.phase, event.action, event.entity_name
            ));
            if let Some(misuse) = ctx.and_then(|ctx| ctx.data_opt::<Misuse>().copied()) {
                return misuse_step(misuse, hook_ctx, event).await;
            }
            if event.action != ChangeAction::Created {
                return Ok(());
            }
            let Some(key) = hook_ctx
                .transient_input::<IdempotencyKey>()
                .map(|key| key.key.clone())
            else {
                return Ok(());
            };
            if event.phase == MutationPhase::After {
                // An acknowledgement belongs to the `Before` hook.
                assert!(!hook_ctx.can_acknowledge_create_without_write::<ReplayTicket>());
                let (k1, k2) = created_key(event)?;
                hook_ctx
                    .execute(
                        "INSERT INTO replay_ledger (idem, entity, k1, k2) VALUES (?, ?, ?, ?)",
                        &[
                            SqlValue::String(key),
                            SqlValue::String(event.entity_name.to_owned()),
                            SqlValue::String(k1),
                            SqlValue::Int(k2),
                        ],
                    )
                    .await
                    .map_err(hook_error)?;
                return Ok(());
            }
            hook_ctx
                .execute(
                    "INSERT INTO replay_audit (idem, entity) VALUES (?, ?)",
                    &[
                        SqlValue::String(key.clone()),
                        SqlValue::String(event.entity_name.to_owned()),
                    ],
                )
                .await
                .map_err(hook_error)?;
            let rows = hook_ctx
                .fetch_rows(
                    "SELECT k1, k2 FROM replay_ledger WHERE idem = ? AND entity = ?",
                    &[
                        SqlValue::String(key),
                        SqlValue::String(event.entity_name.to_owned()),
                    ],
                )
                .await
                .map_err(hook_error)?;
            let Some(row) = rows.first() else {
                return Ok(());
            };
            let k1: String = row.get("k1");
            let k2: i64 = row.get("k2");
            let k2 = i32::try_from(k2).expect("small key");
            match event.entity_name {
                "ReplayTicket" => {
                    assert!(hook_ctx.can_acknowledge_create_without_write::<ReplayTicket>());
                    assert!(!hook_ctx.can_acknowledge_create_without_write::<ReplayEvent>());
                    if ctx.is_some_and(|ctx| ctx.data_opt::<TouchAfterCommit>().is_some()) {
                        let id = k1.clone();
                        hook_ctx.defer(move |db: Database| async move {
                            sqlx::query(
                                "UPDATE replay_tickets SET title = 'After commit' WHERE id = ?",
                            )
                            .bind(id)
                            .execute(db.pool())
                            .await
                            .map(|_| ())
                        });
                    }
                    hook_ctx.acknowledge_create_without_write::<ReplayTicket>(k1)?;
                }
                "ReplayLine" => {
                    hook_ctx.acknowledge_create_without_write::<ReplayLine>(ReplayLineKey {
                        batch_no: k1,
                        line_no: k2,
                    })?
                }
                "ReplayEvent" => hook_ctx.acknowledge_create_without_write::<ReplayEvent>(k1)?,
                "ReplayEntry" => {
                    hook_ctx.acknowledge_create_without_write::<ReplayEntry>(ReplayEntryKey {
                        stream: k1,
                        seq: k2,
                    })?
                }
                other => panic!("unexpected ledger entity {other}"),
            }
            Ok(())
        })
    }
}

/// The complete key of a created row, as ledger columns.
fn created_key(event: &MutationEvent) -> async_graphql::Result<(String, i64)> {
    Ok(match event.entity_name {
        "ReplayTicket" => (event.after::<ReplayTicket>()?.expect("row").id.clone(), 0),
        "ReplayLine" => {
            let line = event.after::<ReplayLine>()?.expect("row");
            (line.batch_no.clone(), i64::from(line.line_no))
        }
        "ReplayEvent" => (event.after::<ReplayEvent>()?.expect("row").id.clone(), 0),
        "ReplayEntry" => {
            let entry = event.after::<ReplayEntry>()?.expect("row");
            (entry.stream.clone(), i64::from(entry.seq))
        }
        other => panic!("unexpected created entity {other}"),
    })
}

/// The id of the one stored ticket with `slug`.
async fn existing_ticket(
    hook_ctx: &mut MutationContext<'_>,
    slug: &str,
) -> async_graphql::Result<String> {
    let rows = hook_ctx
        .fetch_rows(
            "SELECT id FROM replay_tickets WHERE slug = ?",
            &[SqlValue::String(slug.to_owned())],
        )
        .await
        .map_err(hook_error)?;
    Ok(rows.first().expect("seeded ticket").get("id"))
}

async fn misuse_step(
    misuse: Misuse,
    hook_ctx: &mut MutationContext<'_>,
    event: &MutationEvent,
) -> async_graphql::Result<()> {
    let before = event.phase == MutationPhase::Before;
    match (misuse, event.action) {
        (Misuse::After, ChangeAction::Created) if !before => {
            let id = event.after::<ReplayTicket>()?.expect("row").id.clone();
            assert!(!hook_ctx.can_acknowledge_create_without_write::<ReplayTicket>());
            // A hook that swallows the refusal still cannot commit.
            assert!(
                hook_ctx
                    .acknowledge_create_without_write::<ReplayTicket>(id)
                    .is_err()
            );
        }
        (Misuse::Twice, ChangeAction::Created) if before => {
            let id = existing_ticket(hook_ctx, "seed").await?;
            hook_ctx
                .execute(
                    "INSERT INTO replay_audit (idem, entity) VALUES ('twice', 'ReplayTicket')",
                    &[],
                )
                .await
                .map_err(hook_error)?;
            hook_ctx.acknowledge_create_without_write::<ReplayTicket>(id.clone())?;
            let _ = hook_ctx.acknowledge_create_without_write::<ReplayTicket>(id);
        }
        (Misuse::WrongEntity, ChangeAction::Created) if before => {
            let id = existing_ticket(hook_ctx, "seed").await?;
            // The same key type, but not the entity being created.
            let _ = hook_ctx.acknowledge_create_without_write::<ReplayEvent>(id);
        }
        (Misuse::Nonexistent, ChangeAction::Created) if before => {
            hook_ctx
                .execute(
                    "INSERT INTO replay_audit (idem, entity) VALUES ('missing', 'ReplayTicket')",
                    &[],
                )
                .await
                .map_err(hook_error)?;
            hook_ctx
                .acknowledge_create_without_write::<ReplayTicket>("no-such-ticket".to_owned())?;
        }
        (Misuse::Update, ChangeAction::Updated) | (Misuse::Delete, ChangeAction::Deleted)
            if before =>
        {
            assert!(!hook_ctx.can_acknowledge_create_without_write::<ReplayTicket>());
            let _ = hook_ctx.acknowledge_create_without_write::<ReplayTicket>(event.id.clone());
            // The upsert acknowledgement is not armed either.
            assert!(!hook_ctx.can_acknowledge_without_write());
        }
        (Misuse::Upsert, ChangeAction::Created) if before => {
            let id = existing_ticket(hook_ctx, "seed").await?;
            assert!(!hook_ctx.can_acknowledge_create_without_write::<ReplayTicket>());
            let _ = hook_ctx.acknowledge_create_without_write::<ReplayTicket>(id);
        }
        (Misuse::Unopted, ChangeAction::Created) if before => {
            let id = existing_ticket(hook_ctx, "seed").await?;
            assert!(!hook_ctx.can_acknowledge_create_without_write::<ReplayTicket>());
            hook_ctx.acknowledge_create_without_write::<ReplayTicket>(id)?;
        }
        _ => {}
    }
    Ok(())
}

struct Fixture {
    db: Database,
    pool: sqlx::SqlitePool,
    ledger: Ledger,
    notified: Notified,
}

async fn fixture() -> Fixture {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    for ddl in [
        "CREATE TABLE replay_tickets (id TEXT NOT NULL PRIMARY KEY, slug TEXT NOT NULL UNIQUE, title TEXT NOT NULL, owner_user_id TEXT NOT NULL)",
        "CREATE TABLE replay_lines (batch_no TEXT NOT NULL, line_no INTEGER NOT NULL, note TEXT NOT NULL, owner_user_id TEXT NOT NULL, PRIMARY KEY (batch_no, line_no))",
        "CREATE TABLE replay_events (id TEXT NOT NULL PRIMARY KEY, kind TEXT NOT NULL, owner_user_id TEXT NOT NULL)",
        "CREATE TABLE replay_entries (stream TEXT NOT NULL, seq INTEGER NOT NULL, body TEXT NOT NULL, owner_user_id TEXT NOT NULL, PRIMARY KEY (stream, seq))",
        "CREATE TABLE plain_memos (id TEXT NOT NULL PRIMARY KEY, body TEXT NOT NULL, owner_user_id TEXT NOT NULL)",
        "CREATE TABLE replay_ledger (idem TEXT NOT NULL, entity TEXT NOT NULL, k1 TEXT NOT NULL, k2 INTEGER NOT NULL, PRIMARY KEY (idem, entity))",
        "CREATE TABLE replay_audit (idem TEXT NOT NULL, entity TEXT NOT NULL)",
    ] {
        sqlx::query(ddl).execute(&pool).await.unwrap();
    }
    let ledger = Ledger::default();
    let mut db = Database::new(pool.clone());
    db.set_entity_policy(AllowEntities);
    db.set_row_policy(Owners);
    db.set_mutation_hook(ledger.clone());
    Fixture {
        db,
        pool,
        ledger,
        notified: Notified::default(),
    }
}

impl Fixture {
    fn schema(&self, actor: &str) -> AppSchema {
        self.schema_with(actor, |builder| builder)
    }

    fn schema_with(
        &self,
        actor: &str,
        extra: impl FnOnce(
            async_graphql::SchemaBuilder<QueryRoot, MutationRoot, SubscriptionRoot>,
        )
            -> async_graphql::SchemaBuilder<QueryRoot, MutationRoot, SubscriptionRoot>,
    ) -> AppSchema {
        extra(
            schema_builder(self.db.clone())
                .data(actor.to_owned())
                .data(graphql_orm::graphql::auth::AuthSubject::new(actor))
                .data(self.notified.clone()),
        )
        .finish()
    }

    async fn count(&self, table: &str) -> i64 {
        sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    async fn audit(&self, idem: &str) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM replay_audit WHERE idem = ?")
            .bind(idem)
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }

    fn notified(&self) -> usize {
        self.notified.0.load(Ordering::SeqCst)
    }

    /// Seed one ticket with slug `seed` through the generated create.
    async fn seed_ticket(&self) -> String {
        let response = run(
            &self.schema("owner-a"),
            r#"mutation { createReplayTicket(input: { slug: "seed", title: "seed", ownerUserId: "owner-a" }) { success replayed replayTicket { id } } }"#,
        )
        .await;
        assert_eq!(
            response["data"]["createReplayTicket"]["replayed"], false,
            "{response}"
        );
        response["data"]["createReplayTicket"]["replayTicket"]["id"]
            .as_str()
            .expect("seeded id")
            .to_owned()
    }
}

async fn run(schema: &AppSchema, query: impl Into<String>) -> serde_json::Value {
    serde_json::to_value(schema.execute(query.into()).await).unwrap()
}

fn error_code(response: &serde_json::Value) -> Option<&str> {
    response["errors"][0]["extensions"]["code"].as_str()
}

fn type_block<'a>(sdl: &'a str, name: &str) -> &'a str {
    sdl.split(&format!("type {name} {{"))
        .nth(1)
        .and_then(|rest| rest.split('}').next())
        .unwrap_or_else(|| panic!("type {name} in SDL"))
}

#[tokio::test]
async fn opted_in_results_report_replayed_and_others_keep_their_shape() {
    let fixture = fixture().await;
    let sdl = fixture.schema("owner-a").sdl();
    for result in [
        "ReplayTicketResult",
        "ReplayLineResult",
        "ReplayEventResult",
        "ReplayEntryResult",
    ] {
        assert!(
            type_block(&sdl, result).contains("replayed: Boolean!"),
            "{result}:\n{sdl}"
        );
    }
    for result in ["PlainMemoResult", "UpsertReplayTicketResult"] {
        assert!(
            !type_block(&sdl, result).contains("replayed"),
            "{result}:\n{sdl}"
        );
    }
}

#[tokio::test]
async fn a_retried_single_key_create_is_acknowledged_without_writing() {
    let fixture = fixture().await;
    let schema = fixture.schema("owner-a");
    let mut events = fixture
        .db
        .ensure_event_sender::<graphql_orm::graphql::subscriptions::SubscriptionEvent<ReplayTicketChangedEvent>>()
        .subscribe();
    let create = r#"mutation { createReplayTicket(input: { slug: "first", title: "Draft", ownerUserId: "owner-a" }, idempotency: { key: "k-1" }) { success error replayed replayTicket { id slug title } } }"#;

    let first = run(&schema, create).await;
    let first = &first["data"]["createReplayTicket"];
    assert_eq!(first["success"], true, "{first}");
    assert_eq!(first["replayed"], false, "{first}");
    let id = first["replayTicket"]["id"].as_str().expect("id").to_owned();
    assert_eq!(
        events.try_recv().expect("created event").event.action,
        ChangeAction::Created
    );
    assert_eq!(fixture.notified(), 1);
    assert_eq!(
        fixture.ledger.seen(),
        ["Before Created ReplayTicket", "After Created ReplayTicket"]
    );
    fixture.ledger.clear();

    // The retry sends a different slug: it is acknowledged before any
    // insert, so not even the unique slug is checked. Its hook's deferred
    // action changes the row after the commit: the payload is the row read
    // from the database after that, not the one the transaction saw.
    let retry = run(
        &fixture.schema_with("owner-a", |builder| builder.data(TouchAfterCommit)),
        r#"mutation { createReplayTicket(input: { slug: "second", title: "Draft", ownerUserId: "owner-a" }, idempotency: { key: "k-1" }) { success error replayed replayTicket { id slug title } } }"#,
    )
    .await;
    let retry = &retry["data"]["createReplayTicket"];
    assert_eq!(retry["success"], true, "{retry}");
    assert_eq!(retry["error"], serde_json::Value::Null, "{retry}");
    assert_eq!(retry["replayed"], true, "{retry}");
    assert_eq!(retry["replayTicket"]["id"], id.as_str(), "{retry}");
    assert_eq!(retry["replayTicket"]["slug"], "first", "{retry}");
    assert_eq!(retry["replayTicket"]["title"], "After commit", "{retry}");

    // No row, no `After` hook, no `Changed` event, no notification...
    assert_eq!(fixture.count("replay_tickets").await, 1);
    assert_eq!(fixture.ledger.seen(), ["Before Created ReplayTicket"]);
    assert!(
        events.try_recv().is_err(),
        "a replay emits no Changed event"
    );
    assert_eq!(fixture.notified(), 1, "a replay calls no notify_with");
    // ...but the hook's own audit write committed.
    assert_eq!(fixture.audit("k-1").await, 2);

    // A replay that does not select the entity still reports itself.
    let unselected = run(
        &schema,
        r#"mutation { createReplayTicket(input: { slug: "third", title: "Draft", ownerUserId: "owner-a" }, idempotency: { key: "k-1" }) { success replayed } }"#,
    )
    .await;
    assert_eq!(
        unselected["data"]["createReplayTicket"]["replayed"], true,
        "{unselected}"
    );
    assert_eq!(fixture.count("replay_tickets").await, 1);

    // Update and delete report `replayed: false`.
    let updated = run(
        &schema,
        format!(
            r#"mutation {{ updateReplayTicket(id: "{id}", input: {{ title: "Final" }}) {{ success replayed }} }}"#
        ),
    )
    .await;
    assert_eq!(
        updated["data"]["updateReplayTicket"],
        serde_json::json!({ "success": true, "replayed": false }),
        "{updated}"
    );
    let deleted = run(
        &schema,
        format!(r#"mutation {{ deleteReplayTicket(id: "{id}") {{ success replayed }} }}"#),
    )
    .await;
    assert_eq!(
        deleted["data"]["deleteReplayTicket"],
        serde_json::json!({ "success": true, "replayed": false }),
        "{deleted}"
    );
}

#[tokio::test]
async fn a_replayed_row_is_re_read_under_the_read_policy_and_never_leaked() {
    for view in [View::Predicate, View::Residual] {
        let fixture = fixture().await;
        let owner = fixture.schema("owner-a");
        let create = |slug: &str| {
            format!(
                r#"mutation {{ createReplayTicket(input: {{ slug: "{slug}", title: "Private", ownerUserId: "owner-a" }}, idempotency: {{ key: "k-hidden" }}) {{ success error replayed replayTicket {{ id title ownerUserId }} }} }}"#
            )
        };
        let first = run(&owner, create("hidden")).await;
        assert_eq!(
            first["data"]["createReplayTicket"]["replayed"], false,
            "{first}"
        );

        // Another caller replays the same idempotency key. The row exists
        // but the read policy hides it: the replay succeeds with no entity.
        let intruder = fixture.schema_with("intruder", |builder| builder.data(view));
        let replay = run(&intruder, create("other")).await;
        assert_eq!(
            replay["data"]["createReplayTicket"],
            serde_json::json!({
                "success": true,
                "error": null,
                "replayed": true,
                "replayTicket": null,
            }),
            "{view:?}: {replay}"
        );
        let text = replay.to_string();
        assert!(!text.contains("Private"), "{view:?} leaked: {text}");
        assert!(!text.contains("owner-a"), "{view:?} leaked: {text}");

        // The owner under the same policy reads the replayed row.
        let owner_view = fixture.schema_with("owner-a", |builder| builder.data(view));
        let visible = run(&owner_view, create("other")).await;
        assert_eq!(
            visible["data"]["createReplayTicket"]["replayed"], true,
            "{visible}"
        );
        assert_eq!(
            visible["data"]["createReplayTicket"]["replayTicket"]["title"], "Private",
            "{view:?}: {visible}"
        );
        assert_eq!(fixture.count("replay_tickets").await, 1);
    }
}

#[tokio::test]
async fn an_acknowledged_key_that_names_no_row_rolls_back() {
    let fixture = fixture().await;
    let schema = fixture.schema_with("owner-a", |builder| builder.data(Misuse::Nonexistent));
    let response = run(
        &schema,
        r#"mutation { createReplayTicket(input: { slug: "ghost", title: "Ghost", ownerUserId: "owner-a" }) { success replayed replayTicket { id } } }"#,
    )
    .await;
    assert_eq!(error_code(&response), Some("CONFLICT"), "{response}");
    assert_eq!(
        response["data"],
        serde_json::Value::Null,
        "no fabricated success: {response}"
    );
    assert_eq!(fixture.count("replay_tickets").await, 0);
    assert_eq!(
        fixture.audit("missing").await,
        0,
        "the hook write rolled back"
    );
}

#[tokio::test]
async fn every_misuse_is_refused_and_cannot_commit() {
    let fixture = fixture().await;
    let seeded = fixture.seed_ticket().await;
    let tickets = fixture.count("replay_tickets").await;
    let create = r#"mutation { createReplayTicket(input: { slug: "misused", title: "Misused", ownerUserId: "owner-a" }) { success replayed replayTicket { id } } }"#;

    for misuse in [Misuse::After, Misuse::Twice, Misuse::WrongEntity] {
        let schema = fixture.schema_with("owner-a", |builder| builder.data(misuse));
        let response = run(&schema, create).await;
        // The hook swallowed the refusal; the refused transaction still
        // cannot commit.
        assert_eq!(
            error_code(&response),
            Some("FORBIDDEN"),
            "{misuse:?}: {response}"
        );
        assert_ne!(
            response["data"]["createReplayTicket"]["success"], true,
            "{misuse:?}: {response}"
        );
        assert_eq!(
            fixture.count("replay_tickets").await,
            tickets,
            "{misuse:?} wrote"
        );
    }
    assert_eq!(
        fixture.audit("twice").await,
        0,
        "a refused replay commits nothing"
    );

    // Updates, deletes and upserts are never acknowledged as creates.
    let update = fixture.schema_with("owner-a", |builder| builder.data(Misuse::Update));
    let response = run(
        &update,
        format!(
            r#"mutation {{ updateReplayTicket(id: "{seeded}", input: {{ title: "changed" }}) {{ success replayed }} }}"#
        ),
    )
    .await;
    assert_ne!(
        response["data"]["updateReplayTicket"]["success"], true,
        "{response}"
    );
    assert_eq!(error_code(&response), Some("FORBIDDEN"), "{response}");
    let title: String = sqlx::query_scalar("SELECT title FROM replay_tickets WHERE id = ?")
        .bind(&seeded)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert_eq!(title, "seed");

    let delete = fixture.schema_with("owner-a", |builder| builder.data(Misuse::Delete));
    let response = run(
        &delete,
        format!(r#"mutation {{ deleteReplayTicket(id: "{seeded}") {{ success replayed }} }}"#),
    )
    .await;
    assert_ne!(
        response["data"]["deleteReplayTicket"]["success"], true,
        "{response}"
    );
    assert_eq!(error_code(&response), Some("FORBIDDEN"), "{response}");
    assert_eq!(fixture.count("replay_tickets").await, tickets);

    let upsert = fixture.schema_with("owner-a", |builder| builder.data(Misuse::Upsert));
    let response = run(
        &upsert,
        r#"mutation { upsertReplayTicket(input: { slug: "upserted", title: "Upserted", ownerUserId: "owner-a" }) { success } }"#,
    )
    .await;
    assert_ne!(
        response["data"]["upsertReplayTicket"]["success"], true,
        "{response}"
    );
    assert_eq!(error_code(&response), Some("FORBIDDEN"), "{response}");
    assert_eq!(fixture.count("replay_tickets").await, tickets);

    // An entity without `create_acknowledge` cannot acknowledge its create.
    let unopted = fixture.schema_with("owner-a", |builder| builder.data(Misuse::Unopted));
    let response = run(
        &unopted,
        r#"mutation { createPlainMemo(input: { body: "memo", ownerUserId: "owner-a" }) { success plainMemo { id } } }"#,
    )
    .await;
    assert_eq!(error_code(&response), Some("CONFLICT"), "{response}");
    assert_eq!(fixture.count("plain_memos").await, 0);
}

#[tokio::test]
async fn composite_key_creates_are_acknowledged_and_their_updates_report_writes() {
    let fixture = fixture().await;
    let schema = fixture.schema("owner-a");
    let create = |note: &str| {
        format!(
            r#"mutation {{ createReplayLine(input: {{ batchNo: "B-1", lineNo: 7, note: "{note}", ownerUserId: "owner-a" }}, idempotency: {{ key: "line-1" }}) {{ success error replayed replayLine {{ batchNo lineNo note }} }} }}"#
        )
    };
    let first = run(&schema, create("first")).await;
    assert_eq!(
        first["data"]["createReplayLine"]["replayed"], false,
        "{first}"
    );
    let retry = run(&schema, create("retry")).await;
    assert_eq!(
        retry["data"]["createReplayLine"],
        serde_json::json!({
            "success": true,
            "error": null,
            "replayed": true,
            "replayLine": { "batchNo": "B-1", "lineNo": 7, "note": "first" },
        }),
        "{retry}"
    );
    assert_eq!(fixture.count("replay_lines").await, 1);
    assert_eq!(fixture.audit("line-1").await, 2);

    let updated = run(
        &schema,
        r#"mutation { updateReplayLine(key: { batchNo: "B-1", lineNo: 7 }, input: { note: "updated" }) { success replayed replayLine { note } } }"#,
    )
    .await;
    assert_eq!(
        updated["data"]["updateReplayLine"],
        serde_json::json!({ "success": true, "replayed": false, "replayLine": { "note": "updated" } }),
        "{updated}"
    );
    let deleted = run(
        &schema,
        r#"mutation { deleteReplayLine(key: { batchNo: "B-1", lineNo: 7 }) { success replayed } }"#,
    )
    .await;
    assert_eq!(
        deleted["data"]["deleteReplayLine"],
        serde_json::json!({ "success": true, "replayed": false }),
        "{deleted}"
    );
}

#[tokio::test]
async fn append_only_creates_are_acknowledged_for_single_and_composite_keys() {
    let fixture = fixture().await;
    let schema = fixture.schema("owner-a");
    let event = r#"mutation { createReplayEvent(input: { kind: "opened", ownerUserId: "owner-a" }, idempotency: { key: "event-1" }) { success replayed replayEvent { id kind } } }"#;
    let first = run(&schema, event).await;
    assert_eq!(
        first["data"]["createReplayEvent"]["replayed"], false,
        "{first}"
    );
    let id = first["data"]["createReplayEvent"]["replayEvent"]["id"].clone();
    let retry = run(&schema, event).await;
    assert_eq!(
        retry["data"]["createReplayEvent"],
        serde_json::json!({
            "success": true,
            "replayed": true,
            "replayEvent": { "id": id, "kind": "opened" },
        }),
        "{retry}"
    );
    assert_eq!(fixture.count("replay_events").await, 1);

    let entry = r#"mutation { createReplayEntry(input: { stream: "S", seq: 1, body: "hello", ownerUserId: "owner-a" }, idempotency: { key: "entry-1" }) { success replayed replayEntry { stream seq body } } }"#;
    let first = run(&schema, entry).await;
    assert_eq!(
        first["data"]["createReplayEntry"]["replayed"], false,
        "{first}"
    );
    let retry = run(&schema, entry).await;
    assert_eq!(
        retry["data"]["createReplayEntry"],
        serde_json::json!({
            "success": true,
            "replayed": true,
            "replayEntry": { "stream": "S", "seq": 1, "body": "hello" },
        }),
        "{retry}"
    );
    assert_eq!(fixture.count("replay_entries").await, 1);
}
