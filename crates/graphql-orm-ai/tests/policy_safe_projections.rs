//! Policy-safe read-only AI projections composed into a host schema (#184).
//!
//! A host lists the projection entities in `schema_roots!` beside its own
//! entities and wraps its entity and row policies in `AiProjectionPolicy`.
//! These tests seed AI rows for two principals directly and check, through
//! generated roots and relations only, that each caller sees exactly its own
//! readable rows, that custody columns never reach the SDL, and that missing
//! authentication or policy wiring fails closed.

#![cfg(all(feature = "sqlite", not(graphql_case_pascal)))]

use std::any::Any;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};
use async_graphql::{Context, Request};
use async_trait::async_trait;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::AuthSubject;
use graphql_orm::graphql::orm::{
    ApplyOptions, AuthorizedScanConfig, EntityAccessKind, EntityAccessSurface, EntityPolicy,
    OrmSchemaModule, ReadVisibility, RowPolicy, WriteBackend,
};
use graphql_orm::prelude::{Database, SqliteBackend};
use graphql_orm_ai::*;
use serde_json::{Value, json};
use uuid::Uuid;

mod host_fixture {
    use graphql_orm::prelude::*;

    /// One ordinary host entity composed beside the AI projections.
    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(backend = "sqlite", table = "notes", plural = "Notes")]
    pub struct Note {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
    }
}

use host_fixture::*;

mod host_schema {
    use super::*;

    graphql_orm::schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        entities: [
            Note,
            AiSessionSummary,
            AiRunSummary,
            AiMessageSummary,
            AiAttachmentSummary,
        ],
    }
}

// Fixed row identities.
const ALICE_SESSION: Uuid = Uuid::from_u128(0xa1);
const ALICE_SECOND_SESSION: Uuid = Uuid::from_u128(0xa2);
const ALICE_DELETED_SESSION: Uuid = Uuid::from_u128(0xa3);
const ALICE_DELETING_SESSION: Uuid = Uuid::from_u128(0xa4);
const BOB_SESSION: Uuid = Uuid::from_u128(0xb1);

const ALICE_RUN: Uuid = Uuid::from_u128(0x1a1);
const ALICE_DELETED_RUN: Uuid = Uuid::from_u128(0x1a3);
const BOB_RUN: Uuid = Uuid::from_u128(0x1b1);

const ALICE_MESSAGE: Uuid = Uuid::from_u128(0x2a1);
const ALICE_SECOND_MESSAGE: Uuid = Uuid::from_u128(0x2a2);
const BOB_MESSAGE: Uuid = Uuid::from_u128(0x2b1);

const ALICE_ATTACHMENT: Uuid = Uuid::from_u128(0x3a1);
const ALICE_DELETED_ATTACHMENT: Uuid = Uuid::from_u128(0x3a2);
const BOB_ATTACHMENT: Uuid = Uuid::from_u128(0x3b1);
/// Owned by bob but recorded against alice's session: neither may read it.
const FOREIGN_ATTACHMENT: Uuid = Uuid::from_u128(0x3c1);

/// Columns and values that must never appear in the host schema or results.
const CUSTODY_MARKERS: [&str; 18] = [
    "ownerSubject",
    "ownerPrincipalKind",
    "tenantId",
    "deletedAt",
    "principalReference",
    "leaseOwner",
    "leaseGeneration",
    "attemptId",
    "latestCheckpointId",
    "executionSelection",
    "protectedPreview",
    "contentHash",
    "authorSubject",
    "clientMessageId",
    "blobReference",
    "quarantineBlobReference",
    "uploadTokenHash",
    "sha256",
];

/// Host access policy with switchable denials.
#[derive(Default)]
struct SwitchableAccess {
    denied_sessions: Mutex<BTreeSet<Uuid>>,
    denied_scopes: Mutex<BTreeSet<String>>,
}

#[async_trait]
impl AiAccessPolicy for SwitchableAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiSessionAction,
    ) -> AiAccessDecision {
        if action == AiSessionAction::Read
            && !self.denied_scopes.lock().unwrap().contains(&scope.id)
        {
            AiAccessDecision::allow("test", "access-v1")
        } else {
            AiAccessDecision::deny("test", "access-v1")
        }
    }

    async fn can_access_session(
        &self,
        _principal: &AuthPrincipal,
        session_id: AiSessionId,
        action: AiSessionAction,
    ) -> AiAccessDecision {
        if action == AiSessionAction::Read
            && !self.denied_sessions.lock().unwrap().contains(&session_id.0)
        {
            AiAccessDecision::allow("test", "access-v1")
        } else {
            AiAccessDecision::deny("test", "access-v1")
        }
    }
}

/// The host's own entity policy: it admits its own entities.
#[derive(Clone)]
struct HostEntityPolicy;

impl EntityPolicy<SqliteBackend> for HostEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _kind: EntityAccessKind,
        _surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        // The host admits its own entities and the AI runtime's internal
        // records, as every AI host must, but knows nothing about the
        // projections and denies them: the wrapper must decide them first.
        Box::pin(async move { Ok(!entity_name.ends_with("Summary")) })
    }
}

/// The host's own row policy: unrestricted for everything it is asked about.
#[derive(Clone)]
struct HostRowPolicy;

impl RowPolicy<SqliteBackend> for HostRowPolicy {
    fn read_visibility<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<SqliteBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async { Ok(ReadVisibility::Unrestricted) })
    }

    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<SqliteBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<SqliteBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

fn principal(subject: &str) -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new(subject.to_owned(), Uuid::new_v4())
            .with_scopes(vec!["ai:chat".to_owned()])
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                ..AccessTokenMetadata::default()
            }),
    )
}

/// A request carrying both the ORM subject and the agql-auth principal.
fn as_caller(query: &str, subject: &str) -> Request {
    Request::new(query)
        .data(AuthSubject::new(subject))
        .data(principal(subject))
}

fn sql_text(value: &str) -> String {
    format!("'{}'", value.replace('\'', "''"))
}

/// Inserts one row into an AI table, filling unspecified non-null columns
/// with neutral values.
async fn insert(database: &Database<SqliteBackend>, table: &str, values: &[(&str, String)]) {
    let entity = AiSchemaModule
        .entities()
        .iter()
        .find(|entity| entity.table_name == table)
        .unwrap_or_else(|| panic!("unknown AI table {table}"));
    let mut names = Vec::new();
    let mut literals = Vec::new();
    for field in entity.fields.iter() {
        let literal = match values.iter().find(|(name, _)| *name == field.name) {
            Some((_, literal)) => literal.clone(),
            None if field.nullable => "NULL".to_owned(),
            None => {
                let sql_type = field.sql_type.to_ascii_uppercase();
                if ["INT", "BOOL", "REAL", "NUM"]
                    .iter()
                    .any(|marker| sql_type.contains(marker))
                {
                    "0".to_owned()
                } else {
                    "'{}'".to_owned()
                }
            }
        };
        names.push(field.name);
        literals.push(literal);
    }
    for (name, _) in values {
        assert!(names.contains(name), "{table} has no column {name}");
    }
    let sql = format!(
        "INSERT INTO {table} ({}) VALUES ({})",
        names.join(", "),
        literals.join(", ")
    );
    SqliteBackend::execute_with_binds(database.pool(), &sql, &[])
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

async fn session(
    database: &Database<SqliteBackend>,
    id: Uuid,
    owner: &str,
    scope_id: &str,
    state: &str,
    deleted_at: Option<i64>,
) {
    insert(
        database,
        "graphql_orm_ai_sessions",
        &[
            ("id", sql_text(&id.to_string())),
            ("owner_principal_kind", sql_text("user")),
            ("owner_subject", sql_text(owner)),
            ("tenant_id", sql_text("tenant-1")),
            ("scope_kind", sql_text("project")),
            ("scope_id", sql_text(scope_id)),
            ("title", sql_text(&format!("{owner} {scope_id}"))),
            ("state", sql_text(state)),
            ("last_activity_at", format!("{}", id.as_u128())),
            (
                "deleted_at",
                deleted_at.map_or_else(|| "NULL".to_owned(), |at| at.to_string()),
            ),
        ],
    )
    .await;
}

async fn run(database: &Database<SqliteBackend>, id: Uuid, session_id: Uuid, input: Uuid) {
    insert(
        database,
        "graphql_orm_ai_runs",
        &[
            ("id", sql_text(&id.to_string())),
            ("session_id", sql_text(&session_id.to_string())),
            ("input_message_id", sql_text(&input.to_string())),
            ("principal_reference", sql_text(r#"{"secret":"principal"}"#)),
            ("state", sql_text("completed")),
            ("lease_owner", sql_text("worker-secret")),
            ("created_at", "10".to_owned()),
        ],
    )
    .await;
}

async fn message(
    database: &Database<SqliteBackend>,
    id: Uuid,
    session_id: Uuid,
    run_id: Option<Uuid>,
    sequence: i64,
) {
    insert(
        database,
        "graphql_orm_ai_messages",
        &[
            ("id", sql_text(&id.to_string())),
            ("session_id", sql_text(&session_id.to_string())),
            ("sequence", sequence.to_string()),
            ("message_role", sql_text("user")),
            ("author_principal_kind", sql_text("user")),
            ("author_subject", sql_text("author-secret")),
            ("content_hash", sql_text("hash-secret")),
            (
                "run_id",
                run_id.map_or_else(|| "NULL".to_owned(), |id| sql_text(&id.to_string())),
            ),
            ("protected_preview", sql_text(r#"{"ciphertext":"secret"}"#)),
            ("block_count", "1".to_owned()),
            ("completion_state", sql_text("complete")),
            ("created_at", sequence.to_string()),
        ],
    )
    .await;
}

async fn attachment(
    database: &Database<SqliteBackend>,
    id: Uuid,
    owner: &str,
    session_id: Uuid,
    message_id: Option<Uuid>,
    deleted_at: Option<i64>,
) {
    insert(
        database,
        "graphql_orm_ai_attachments",
        &[
            ("id", sql_text(&id.to_string())),
            ("owner_principal_kind", sql_text("user")),
            ("owner_subject", sql_text(owner)),
            ("session_id", sql_text(&session_id.to_string())),
            (
                "message_id",
                message_id.map_or_else(|| "NULL".to_owned(), |id| sql_text(&id.to_string())),
            ),
            ("blob_reference", sql_text("blob-secret")),
            ("upload_token_hash", sql_text("token-secret")),
            ("sha256", sql_text("digest-secret")),
            ("safe_filename", sql_text("notes.txt")),
            ("quarantine_state", sql_text("released")),
            ("scan_state", sql_text("clean")),
            ("processing_state", sql_text("ready")),
            ("created_at", "20".to_owned()),
            (
                "deleted_at",
                deleted_at.map_or_else(|| "NULL".to_owned(), |at| at.to_string()),
            ),
        ],
    )
    .await;
}

async fn migrated_database() -> Database<SqliteBackend> {
    let database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-projection-test-v1",
            "AI projection test",
            &AiSchemaModule
                .entities()
                .iter()
                .copied()
                .chain([<Note as graphql_orm::graphql::orm::Entity>::metadata()])
                .collect::<Vec<_>>(),
        )
        .await
        .expect("AI schema migration should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI schema migration should apply");

    session(&database, ALICE_SESSION, "alice", "p1", "active", None).await;
    session(
        &database,
        ALICE_SECOND_SESSION,
        "alice",
        "p2",
        "archived",
        None,
    )
    .await;
    session(
        &database,
        ALICE_DELETED_SESSION,
        "alice",
        "p1",
        "active",
        Some(5),
    )
    .await;
    session(
        &database,
        ALICE_DELETING_SESSION,
        "alice",
        "p1",
        "deleting",
        None,
    )
    .await;
    session(&database, BOB_SESSION, "bob", "p1", "active", None).await;

    run(&database, ALICE_RUN, ALICE_SESSION, ALICE_MESSAGE).await;
    run(
        &database,
        ALICE_DELETED_RUN,
        ALICE_DELETED_SESSION,
        ALICE_MESSAGE,
    )
    .await;
    run(&database, BOB_RUN, BOB_SESSION, BOB_MESSAGE).await;

    message(&database, ALICE_MESSAGE, ALICE_SESSION, Some(ALICE_RUN), 1).await;
    message(
        &database,
        ALICE_SECOND_MESSAGE,
        ALICE_SECOND_SESSION,
        None,
        2,
    )
    .await;
    message(&database, BOB_MESSAGE, BOB_SESSION, Some(BOB_RUN), 3).await;

    attachment(
        &database,
        ALICE_ATTACHMENT,
        "alice",
        ALICE_SESSION,
        Some(ALICE_MESSAGE),
        None,
    )
    .await;
    attachment(
        &database,
        ALICE_DELETED_ATTACHMENT,
        "alice",
        ALICE_SESSION,
        Some(ALICE_MESSAGE),
        Some(7),
    )
    .await;
    attachment(&database, BOB_ATTACHMENT, "bob", BOB_SESSION, None, None).await;
    attachment(
        &database,
        FOREIGN_ATTACHMENT,
        "bob",
        ALICE_SESSION,
        Some(ALICE_MESSAGE),
        None,
    )
    .await;
    database
}

struct Fixture {
    schema: host_schema::AppSchema,
    access: Arc<SwitchableAccess>,
}

async fn fixture() -> Fixture {
    let mut database = migrated_database().await;
    let access = Arc::new(SwitchableAccess::default());
    database.set_entity_policy(AiProjectionPolicy::new(access.clone(), HostEntityPolicy));
    database.set_row_policy(AiProjectionPolicy::new(access.clone(), HostRowPolicy));
    let database =
        database.with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 16, 256));
    Fixture {
        schema: host_schema::schema_builder(database).finish(),
        access,
    }
}

async fn data(schema: &host_schema::AppSchema, request: Request) -> Value {
    let response = schema.execute(request).await;
    assert!(
        response.errors.is_empty(),
        "unexpected errors: {:?}",
        response.errors
    );
    response.data.into_json().unwrap()
}

/// Error codes of a response that must release no data.
async fn refused(schema: &host_schema::AppSchema, request: Request) -> Vec<String> {
    let response = schema.execute(request).await;
    let data = response.data.into_json().unwrap();
    assert!(
        data.is_null()
            || data
                .as_object()
                .is_some_and(|fields| fields.values().all(Value::is_null)),
        "a refused request released data: {data}"
    );
    assert!(!response.errors.is_empty(), "the request was not refused");
    response
        .errors
        .iter()
        .map(|error| {
            error
                .extensions
                .as_ref()
                .and_then(|extensions| extensions.get("code"))
                .map(|code| code.to_string())
                .unwrap_or_default()
        })
        .collect()
}

fn ids(connection: &Value) -> BTreeSet<Uuid> {
    connection["edges"]
        .as_array()
        .unwrap_or_else(|| panic!("not a connection: {connection}"))
        .iter()
        .map(|edge| Uuid::parse_str(edge["node"]["id"].as_str().unwrap()).unwrap())
        .collect()
}

fn set(ids: &[Uuid]) -> BTreeSet<Uuid> {
    ids.iter().copied().collect()
}

const PAGE: &str = "page: { limit: 50 }";

#[tokio::test]
async fn host_sdl_exposes_only_the_safe_allowlist_and_no_writes() {
    let fixture = fixture().await;
    let sdl = fixture.schema.sdl();
    for object in [
        "type AiSessionSummary {",
        "type AiRunSummary {",
        "type AiMessageSummary {",
        "type AiAttachmentSummary {",
        "type Note {",
    ] {
        assert!(sdl.contains(object), "{object} missing from SDL");
    }
    for root in [
        "\taiSessionSummaries(",
        "\taiSessionSummary(",
        "\taiRunSummaries(",
        "\taiMessageSummaries(",
        "\taiAttachmentSummaries(",
    ] {
        assert!(sdl.contains(root), "{root} missing from SDL");
    }
    for marker in CUSTODY_MARKERS {
        assert!(
            !sdl.contains(marker),
            "custody column {marker} reached the SDL"
        );
    }
    for write in [
        "AiSessionSummary(input",
        "createAiSessionSummary",
        "updateAiSessionSummary",
        "deleteAiSessionSummary",
        "createAiRunSummary",
        "createAiMessageSummary",
        "createAiAttachmentSummary",
        "deleteAiAttachmentSummary",
        "aiSessionSummaryChanged",
        "aiMessageSummaryChanged",
        "CreateAiSessionSummaryInput",
    ] {
        assert!(
            !sdl.contains(write),
            "generated write or subscription {write} reached the SDL"
        );
    }
}

#[tokio::test]
async fn each_caller_lists_and_reads_only_its_own_live_sessions() {
    let fixture = fixture().await;
    let list =
        format!("{{ aiSessionSummaries({PAGE}) {{ edges {{ node {{ id title state }} }} }} }}");

    let alice = data(&fixture.schema, as_caller(&list, "alice")).await;
    assert_eq!(
        ids(&alice["aiSessionSummaries"]),
        set(&[ALICE_SESSION, ALICE_SECOND_SESSION])
    );
    let bob = data(&fixture.schema, as_caller(&list, "bob")).await;
    assert_eq!(ids(&bob["aiSessionSummaries"]), set(&[BOB_SESSION]));

    // A point read of another caller's, a deleted or a deleting session is
    // indistinguishable from a missing one.
    for (caller, id) in [
        ("bob", ALICE_SESSION),
        ("alice", BOB_SESSION),
        ("alice", ALICE_DELETED_SESSION),
        ("alice", ALICE_DELETING_SESSION),
        ("alice", Uuid::from_u128(0xdead)),
    ] {
        let read = format!("{{ aiSessionSummary(id: \"{id}\") {{ id title }} }}");
        let response = data(&fixture.schema, as_caller(&read, caller)).await;
        assert_eq!(
            response,
            json!({ "aiSessionSummary": null }),
            "{caller} {id}"
        );
    }
    let own =
        format!("{{ aiSessionSummary(id: \"{ALICE_SESSION}\") {{ id title scopeKind scopeId }} }}");
    assert_eq!(
        data(&fixture.schema, as_caller(&own, "alice")).await,
        json!({ "aiSessionSummary": {
            "id": ALICE_SESSION.to_string(),
            "title": "alice p1",
            "scopeKind": "project",
            "scopeId": "p1",
        }})
    );
}

#[tokio::test]
async fn child_projections_follow_parent_session_ownership() {
    let fixture = fixture().await;
    let query = format!(
        "{{ aiRunSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} \
           aiMessageSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} \
           aiAttachmentSummaries({PAGE}) {{ edges {{ node {{ id safeFilename }} }} }} }}"
    );
    let alice = data(&fixture.schema, as_caller(&query, "alice")).await;
    assert_eq!(ids(&alice["aiRunSummaries"]), set(&[ALICE_RUN]));
    assert_eq!(
        ids(&alice["aiMessageSummaries"]),
        set(&[ALICE_MESSAGE, ALICE_SECOND_MESSAGE])
    );
    assert_eq!(
        ids(&alice["aiAttachmentSummaries"]),
        set(&[ALICE_ATTACHMENT])
    );

    let bob = data(&fixture.schema, as_caller(&query, "bob")).await;
    assert_eq!(ids(&bob["aiRunSummaries"]), set(&[BOB_RUN]));
    assert_eq!(ids(&bob["aiMessageSummaries"]), set(&[BOB_MESSAGE]));
    // Bob owns the foreign attachment row, but it sits in alice's session.
    assert_eq!(ids(&bob["aiAttachmentSummaries"]), set(&[BOB_ATTACHMENT]));

    let text = serde_json::to_string(&alice).unwrap();
    for secret in ["secret", "principal", "worker"] {
        assert!(!text.contains(secret), "{secret} leaked: {text}");
    }
}

#[tokio::test]
async fn relation_traversal_applies_the_target_row_policy() {
    let fixture = fixture().await;
    let read = |selection: &str| {
        format!("{{ aiSessionSummary(id: \"{ALICE_SESSION}\") {{ id {selection} }} }}")
    };
    let runs = data(
        &fixture.schema,
        as_caller(
            &read(
                "runs { edges { node { id session { id } messages { edges { node { id } } } } } }",
            ),
            "alice",
        ),
    )
    .await;
    let messages = data(
        &fixture.schema,
        as_caller(
            &read("messages { edges { node { id run { id } attachments { edges { node { id message { id } } } } } } }"),
            "alice",
        ),
    )
    .await;
    let attachments = data(
        &fixture.schema,
        as_caller(
            &read("attachments { edges { node { id session { id } } } }"),
            "alice",
        ),
    )
    .await;
    let alice = json!({ "aiSessionSummary": {
        "runs": runs["aiSessionSummary"]["runs"],
        "messages": messages["aiSessionSummary"]["messages"],
        "attachments": attachments["aiSessionSummary"]["attachments"],
    }});
    let session = &alice["aiSessionSummary"];
    assert_eq!(ids(&session["runs"]), set(&[ALICE_RUN]));
    assert_eq!(
        session["runs"]["edges"][0]["node"]["session"]["id"],
        json!(ALICE_SESSION.to_string())
    );
    assert_eq!(
        ids(&session["runs"]["edges"][0]["node"]["messages"]),
        set(&[ALICE_MESSAGE])
    );
    assert_eq!(ids(&session["messages"]), set(&[ALICE_MESSAGE]));
    let message = &session["messages"]["edges"][0]["node"];
    assert_eq!(message["run"]["id"], json!(ALICE_RUN.to_string()));
    // The deleted attachment and bob's attachment in alice's session are
    // hidden on the relation exactly as on the root.
    assert_eq!(ids(&message["attachments"]), set(&[ALICE_ATTACHMENT]));
    assert_eq!(ids(&session["attachments"]), set(&[ALICE_ATTACHMENT]));

    // A child reached from a readable root never reveals a parent the caller
    // cannot read: bob's message points at bob's run, which alice cannot see.
    let message = format!(
        "{{ aiMessageSummary(id: \"{BOB_MESSAGE}\") {{ id run {{ id }} session {{ id }} }} }}"
    );
    assert_eq!(
        data(&fixture.schema, as_caller(&message, "alice")).await,
        json!({ "aiMessageSummary": null })
    );
    let bob = data(&fixture.schema, as_caller(&message, "bob")).await;
    assert_eq!(
        bob["aiMessageSummary"]["run"]["id"],
        json!(BOB_RUN.to_string())
    );
    assert_eq!(
        bob["aiMessageSummary"]["session"]["id"],
        json!(BOB_SESSION.to_string())
    );
}

#[tokio::test]
async fn host_access_policy_is_applied_to_sessions_and_their_children() {
    let fixture = fixture().await;
    let query = format!(
        "{{ aiSessionSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} \
           aiRunSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} \
           aiMessageSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} \
           aiAttachmentSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}"
    );

    fixture
        .access
        .denied_sessions
        .lock()
        .unwrap()
        .insert(ALICE_SECOND_SESSION);
    let alice = data(&fixture.schema, as_caller(&query, "alice")).await;
    assert_eq!(ids(&alice["aiSessionSummaries"]), set(&[ALICE_SESSION]));
    assert_eq!(ids(&alice["aiMessageSummaries"]), set(&[ALICE_MESSAGE]));

    // Revoking the scope hides the session and every child at once.
    fixture
        .access
        .denied_scopes
        .lock()
        .unwrap()
        .insert("p1".to_owned());
    let alice = data(&fixture.schema, as_caller(&query, "alice")).await;
    for root in [
        "aiSessionSummaries",
        "aiRunSummaries",
        "aiMessageSummaries",
        "aiAttachmentSummaries",
    ] {
        assert!(ids(&alice[root]).is_empty(), "{root}: {alice}");
    }
    let read = format!("{{ aiSessionSummary(id: \"{ALICE_SESSION}\") {{ id }} }}");
    assert_eq!(
        data(&fixture.schema, as_caller(&read, "alice")).await,
        json!({ "aiSessionSummary": null })
    );
}

#[tokio::test]
async fn missing_authentication_fails_closed() {
    let fixture = fixture().await;
    let list = format!("{{ aiSessionSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}");

    let codes = refused(&fixture.schema, Request::new(list.clone())).await;
    assert!(
        codes.iter().all(|code| code.contains("UNAUTHENTICATED")),
        "{codes:?}"
    );

    // An ORM subject without an agql-auth principal is not a projection
    // reader.
    let codes = refused(
        &fixture.schema,
        Request::new(list.clone()).data(AuthSubject::new("alice")),
    )
    .await;
    assert!(
        codes.iter().all(|code| code.contains("FORBIDDEN")),
        "{codes:?}"
    );
}

#[tokio::test]
async fn missing_policy_or_scan_wiring_fails_closed() {
    let list = format!("{{ aiSessionSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}");
    let read = format!("{{ aiSessionSummary(id: \"{ALICE_SESSION}\") {{ id }} }}");

    // No entity or row provider: declared projection policy keys refuse.
    let unwired = host_schema::schema_builder(migrated_database().await).finish();
    for query in [&list, &read] {
        let codes = refused(&unwired, as_caller(query, "alice")).await;
        assert!(
            codes
                .iter()
                .all(|code| code.contains("AUTHORIZATION_MISCONFIGURED")),
            "{codes:?}"
        );
    }

    // Policies installed but no bounded scan configuration: per-row
    // decisions cannot page, so lists refuse instead of returning rows.
    let mut database = migrated_database().await;
    let access = Arc::new(SwitchableAccess::default());
    database.set_entity_policy(AiProjectionPolicy::new(access.clone(), HostEntityPolicy));
    database.set_row_policy(AiProjectionPolicy::new(access, HostRowPolicy));
    let unscanned = host_schema::schema_builder(database).finish();
    let codes = refused(&unscanned, as_caller(&list, "alice")).await;
    assert!(
        codes
            .iter()
            .all(|code| code.contains("AUTHORIZATION_MISCONFIGURED")),
        "{codes:?}"
    );
}

#[tokio::test]
async fn sql_prefilter_keeps_other_callers_rows_out_of_the_scan_budget() {
    let mut database = migrated_database().await;
    // Many sessions of another caller, ordered before alice's by activity.
    for index in 0..24_u128 {
        session(
            &database,
            Uuid::from_u128(0xf000 + index),
            "mallory",
            "p1",
            "active",
            None,
        )
        .await;
    }
    let access = Arc::new(SwitchableAccess::default());
    database.set_entity_policy(AiProjectionPolicy::new(access.clone(), HostEntityPolicy));
    database.set_row_policy(AiProjectionPolicy::new(access, HostRowPolicy));
    // Four candidate rows per page at most: only a SQL ownership predicate
    // keeps the foreign rows from exhausting it.
    let database = database.with_authorized_scan_config(AuthorizedScanConfig::new([9; 32], 2, 4));
    let schema = host_schema::schema_builder(database).finish();
    let list = format!("{{ aiSessionSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}");
    let alice = data(&schema, as_caller(&list, "alice")).await;
    assert_eq!(
        ids(&alice["aiSessionSummaries"]),
        set(&[ALICE_SESSION, ALICE_SECOND_SESSION])
    );
}

#[tokio::test]
async fn host_entities_keep_their_own_policy() {
    let fixture = fixture().await;
    let response = data(
        &fixture.schema,
        as_caller(
            &format!("{{ notes({PAGE}) {{ edges {{ node {{ id }} }} }} }}"),
            "alice",
        ),
    )
    .await;
    assert_eq!(response, json!({ "notes": { "edges": [] } }));
}

#[test]
fn projections_are_not_part_of_the_ai_schema_module() {
    assert_eq!(AI_SCHEMA_MODULE_VERSION, "0.95.0");
    let module_entities = AiSchemaModule
        .entities()
        .iter()
        .map(|entity| entity.entity_name)
        .collect::<BTreeSet<_>>();
    for projection in [
        "AiSessionSummary",
        "AiRunSummary",
        "AiMessageSummary",
        "AiAttachmentSummary",
    ] {
        assert!(!module_entities.contains(projection), "{projection}");
    }
}
