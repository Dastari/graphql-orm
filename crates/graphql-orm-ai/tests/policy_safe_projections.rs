//! Policy-safe read-only AI projections composed into a host schema (#184).
//!
//! A host lists the projection entities in `schema_roots!` beside its own
//! entities and wraps its entity and row policies in `AiProjectionPolicy`.
//! These tests seed AI rows for two principals directly and check, through
//! generated roots and relations only, that each caller sees exactly its own
//! readable rows, that custody columns never reach the SDL, and that missing
//! authentication or policy wiring fails closed. Queries are written in
//! camelCase and converted for the `PascalCase` naming lane, so the same
//! tests run under `GRAPHQL_ORM_AI_CASE=PascalCase`.

#![cfg(feature = "sqlite")]

use std::any::Any;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use agql_auth::{AccessTokenGrantKind, ActorIdentity, AuthPrincipal, ExactOperationBinding};
use async_graphql::{Context, Request};
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::{AuthSubject, AuthorizationMode, PolicyAuthority, SystemAccess};
use graphql_orm::graphql::orm::{
    ApplyOptions, AuthorizedScanConfig, EntityAccessKind, EntityAccessSurface, EntityPolicy,
    FieldPolicy, GraphqlOperationKind, OrmSchemaModule, ReadPredicate, ReadPredicateOp,
    ReadVisibility, RelationReadScope, RelationTransition, RowPolicy, SchemaPolicy, SqlValue,
    WriteBackend,
};
use graphql_orm::prelude::{Database, SqliteBackend};
use graphql_orm_ai::*;
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "support/projection_roots.rs"]
mod projection_roots;
use projection_roots::*;

/// Host entities with a static collection relation for `relation_read_predicate` forwarding (#248).
mod relation_predicate_fixture {
    use async_graphql::SimpleObject;
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity,
        GraphQLOperations,
        GraphQLRelations,
        SimpleObject,
        Clone,
        Debug,
        serde::Serialize,
        serde::Deserialize,
    )]
    #[graphql(complex)]
    #[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
    #[graphql_entity(
        backend = "sqlite",
        table = "project_folders",
        plural = "ProjectFolders"
    )]
    pub struct ProjectFolder {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        #[graphql(skip)]
        #[serde(default)]
        #[relation(
            target = "FolderItem",
            from = "id",
            to = "folder_id",
            multiple,
            emit_fk = false
        )]
        pub items: Vec<FolderItem>,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(backend = "sqlite", table = "folder_items", plural = "FolderItems")]
    pub struct FolderItem {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        #[filterable(type = "string")]
        #[sortable]
        pub folder_id: String,
        #[filterable(type = "number")]
        #[sortable]
        pub generation: i32,
    }
}

use relation_predicate_fixture::*;

/// Host entities whose updates can move a child between parents.
mod transition_fixture {
    use graphql_orm::prelude::*;

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(backend = "sqlite", table = "note_folders", plural = "NoteFolders")]
    pub struct NoteFolder {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
    }

    #[derive(
        GraphQLEntity, GraphQLOperations, Clone, Debug, serde::Serialize, serde::Deserialize,
    )]
    #[graphql_entity(backend = "sqlite", table = "filed_notes", plural = "FiledNotes")]
    pub struct FiledNote {
        #[primary_key]
        #[graphql_orm(auto_generated = false)]
        #[sortable]
        pub id: String,
        pub folder_id: String,
        #[graphql(skip)]
        #[relation(
            target = "NoteFolder",
            from = "folder_id",
            to = "id",
            propagate_change = "up",
            emit_fk = false
        )]
        pub folder: Option<NoteFolder>,
    }
}

use transition_fixture::*;

#[path = "support/admin_projections.rs"]
mod admin_projections;
#[path = "support/projection_changed.rs"]
mod projection_changed;
#[path = "support/projection_fixtures.rs"]
mod projection_fixtures;
#[path = "support/projection_surfaces.rs"]
mod projection_surfaces;
#[path = "support/usage_projections.rs"]
mod usage_projections;
use projection_fixtures::*;
#[path = "support/projection_tenants.rs"]
mod projection_tenants;

mod slice_one_schema {
    use super::*;

    graphql_orm::schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        entities: [Note, AiSessionSummary, AiRunSummary, AiMessageSummary, AiAttachmentSummary],
    }
}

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
            AiApprovalSummary,
        ],
    }
}

/// A host schema of entities with a propagated relation (graphql-orm #255).
mod transition_schema {
    use super::*;

    graphql_orm::schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        entities: [NoteFolder, FiledNote],
    }
}

/// Host entities with a static collection relation beside the AI projections (#248).
mod relation_predicate_schema {
    use super::*;

    graphql_orm::schema_roots! {
        backend: "sqlite",
        schema_policy: "managed",
        entities: [
            ProjectFolder,
            FolderItem,
            AiSessionSummary,
            AiRunSummary,
            AiMessageSummary,
            AiAttachmentSummary,
            AiApprovalSummary,
        ],
    }
}

mod slice_one_composed_schema {
    use super::*;

    composed_schema_roots!();
}

mod composed_schema {
    use super::*;

    composed_schema_roots!(AiApprovalSummary);
}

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

/// Entity names decided by a recording host policy, each with the system
/// access it was presented, if any.
type SeenDecisions = Arc<Mutex<Vec<(&'static str, Option<String>)>>>;

/// Host entity and row policies that record the authority each host-entity
/// decision is forwarded with.
#[derive(Clone, Default)]
struct RecordingHost {
    seen: SeenDecisions,
}

impl RecordingHost {
    fn record(&self, entity_name: &'static str, authority: PolicyAuthority<'_>) {
        self.seen.lock().unwrap().push((
            entity_name,
            authority.system().map(|system| format!("{system:?}")),
        ));
    }
}

impl EntityPolicy<SqliteBackend> for RecordingHost {
    fn can_access_entity<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        HostEntityPolicy.can_access_entity(ctx, db, entity_name, policy_key, kind, surface)
    }

    fn can_access_entity_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        kind: EntityAccessKind,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        self.record(entity_name, authority);
        self.can_access_entity(ctx, db, entity_name, policy_key, kind, surface)
    }
}

impl RowPolicy<SqliteBackend> for RecordingHost {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        HostRowPolicy.read_visibility(ctx, db, entity_name, policy_key, surface)
    }

    fn read_visibility_with_authority<'a>(
        &'a self,
        authority: PolicyAuthority<'a>,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        self.record(entity_name, authority);
        self.read_visibility(ctx, db, entity_name, policy_key, surface)
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        HostRowPolicy.can_read_row(ctx, db, entity_name, policy_key, surface, row)
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        HostRowPolicy.can_write_row(ctx, db, entity_name, policy_key, surface, row)
    }
}

/// A host field policy that denies the session title and its runs, by their
/// GraphQL names in this build's case.
struct DenySessionTitleAndRuns;

impl FieldPolicy<SqliteBackend> for DenySessionTitleAndRuns {
    fn can_read_field<'a>(
        &'a self,
        _ctx: &'a Context<'_>,
        _db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        field_name: &'static str,
        _policy_key: Option<&'static str>,
        _record: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        // Field policies receive the public GraphQL field name.
        let denied = entity_name == "AiSessionSummary"
            && (field_name == name("title") || field_name == name("runs"));
        Box::pin(async move { Ok(!denied) })
    }

    fn can_write_field<'a>(
        &'a self,
        _ctx: &'a Context<'_>,
        _db: &'a Database<SqliteBackend>,
        _entity_name: &'static str,
        _field_name: &'static str,
        _policy_key: Option<&'static str>,
        _record: Option<&'a (dyn Any + Send + Sync)>,
        _value: Option<&'a (dyn Any + Send + Sync)>,
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

/// Credentials derived from `subject`'s user session that must never read as
/// that user: a session-bound delegation with and without an actor and an
/// operation, a sessionless grant, and credentials with no grant kind that
/// carry only an actor or only an exact operation binding.
fn delegated_principals(subject: &str) -> Vec<(&'static str, AuthPrincipal)> {
    let AuthPrincipal::User(user) = principal(subject) else {
        unreachable!("the fixture principal is a user session")
    };
    let actor = || ActorIdentity {
        sub: "ai-coordinator".to_owned(),
        amr: vec!["service".to_owned()],
    };
    let operation = || ExactOperationBinding::new("RecordsCount", "sha256:reviewed-document");
    let mut delegated = user.clone();
    delegated.token_claims.grant_kind = Some(AccessTokenGrantKind::SessionBoundDelegation);
    delegated.token_claims.actor = Some(actor());
    delegated.token_claims.operation = Some(operation());
    let mut bare_delegated = user.clone();
    bare_delegated.token_claims.grant_kind = Some(AccessTokenGrantKind::SessionBoundDelegation);
    let mut sessionless = user.clone();
    sessionless.token_claims.grant_kind = Some(AccessTokenGrantKind::Sessionless);
    let mut actor_only = user.clone();
    actor_only.token_claims.grant_kind = None;
    actor_only.token_claims.actor = Some(actor());
    let mut operation_only = user;
    operation_only.token_claims.grant_kind = None;
    operation_only.token_claims.operation = Some(operation());
    vec![
        ("session-bound delegation", AuthPrincipal::User(delegated)),
        (
            "bare session-bound delegation",
            AuthPrincipal::User(bare_delegated),
        ),
        ("sessionless", AuthPrincipal::User(sessionless)),
        ("actor only", AuthPrincipal::User(actor_only)),
        ("exact operation only", AuthPrincipal::User(operation_only)),
    ]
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

    seed(&database).await;
    database
}

struct Fixture {
    schema: host_schema::AppSchema,
    access: Arc<SwitchableAccess>,
}

/// The fully wired host database: `AiProjectionPolicy::install` around the
/// host's own policies, and a bounded scan configuration.
async fn wired_database(access: Arc<SwitchableAccess>) -> Database<SqliteBackend> {
    let mut database = migrated_database().await;
    AiProjectionPolicy::install(&mut database, access, HostEntityPolicy, HostRowPolicy)
        .expect("the default authorization mode admits the projections");
    database.with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 16, 256))
}

async fn fixture() -> Fixture {
    let access = Arc::new(SwitchableAccess::default());
    let database = wired_database(access.clone()).await;
    Fixture {
        schema: host_schema::schema_builder(database).finish(),
        access,
    }
}

async fn data(schema: &host_schema::AppSchema, request: Request) -> Value {
    ok_json(schema.execute(request).await)
}

/// Error codes of a response that must release no data.
async fn refused(schema: &host_schema::AppSchema, request: Request) -> Vec<String> {
    refused_response(schema.execute(request).await)
}

fn refused_response(response: async_graphql::Response) -> Vec<String> {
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

#[tokio::test]
async fn host_sdl_exposes_only_the_safe_allowlist_and_no_writes() {
    let fixture = fixture().await;
    let sdl = fixture.schema.sdl();
    for object in [
        "type AiSessionSummary {",
        "type AiRunSummary {",
        "type AiMessageSummary {",
        "type AiAttachmentSummary {",
        "type AiApprovalSummary {",
        "type Note {",
    ] {
        assert!(sdl.contains(object), "{object} missing from SDL");
    }
    for root in [
        "aiSessionSummaries",
        "aiSessionSummary",
        "aiRunSummaries",
        "aiMessageSummaries",
        "aiAttachmentSummaries",
        "aiApprovalSummary",
        "aiApprovalSummaries",
    ] {
        let root = format!("\t{}(", name(root));
        assert!(sdl.contains(&root), "{root} missing from SDL");
    }
    for marker in CUSTODY_MARKERS {
        for marker in [marker.to_owned(), name(marker)] {
            assert!(
                !sdl.contains(&marker),
                "custody column {marker} reached the SDL"
            );
        }
    }
    for kind in ["Session", "Run", "Message", "Attachment", "Approval"] {
        let view = format!("ai{kind}Summary");
        assert!(sdl.contains(&format!("\t{}Changed(", name(&view))));
        let marker = format!("type Ai{kind}SummaryChangedEvent {{");
        let fields = sdl
            .split_once(&marker)
            .unwrap()
            .1
            .split_once('}')
            .unwrap()
            .0
            .lines()
            .filter_map(|line| line.trim().split_once(':').map(|(key, _)| key.to_owned()))
            .collect::<BTreeSet<_>>();
        assert_eq!(
            fields,
            [
                "id",
                "action",
                "changeKind",
                "path",
                "sourceEntity",
                "sourceId",
                &view
            ]
            .map(name)
            .into()
        );
        assert!(!sdl.contains(&format!("Ai{kind}SummaryChangedFrame")));
    }
    for write in [
        "AiSessionSummary(input",
        "createAiSessionSummary",
        "updateAiSessionSummary",
        "deleteAiSessionSummary",
        "createAiRunSummary",
        "createAiMessageSummary",
        "createAiAttachmentSummary",
        "createAiApprovalSummary",
        "updateAiApprovalSummary",
        "deleteAiApprovalSummary",
        "aiApprovalSummariesAggregate",
        "deleteAiAttachmentSummary",
        "CreateAiSessionSummaryInput",
    ] {
        let write = name(write);
        assert!(
            !sdl.contains(&write),
            "generated write {write} reached the SDL"
        );
    }
    // Descriptions are client-facing: no Rust paths or internal columns.
    for internal in [
        "crate::",
        "AiAttachmentView",
        "principal reference",
        "cleanup lease",
        "fencing",
        "not mapped",
    ] {
        assert!(
            !sdl.contains(internal),
            "internal detail {internal:?} reached the SDL"
        );
    }
}

#[tokio::test]
async fn approval_reads_follow_the_current_owner_and_both_host_policies() {
    let mut database = migrated_database().await;
    let access = Arc::new(SwitchableAccess::default());
    AiProjectionPolicy::install_with(
        &mut database,
        AiProjectionPolicyConfig::new(access.clone()).with_approvals(access.clone()),
        HostEntityPolicy,
        HostRowPolicy,
    )
    .unwrap();
    let database = database.with_authorized_scan_config(AuthorizedScanConfig::new([7; 32], 2, 4));
    let schema = host_schema::schema_builder(database.clone()).finish();
    check_approvals(&schema, &access).await;
    let filtered = format!(
        r#"{{ aiApprovalSummaries(where: {{ sessionId: {{ eq: "{ALICE_SESSION}" }}, state: {{ eq: "pending" }} }}, {PAGE}) {{ pageInfo {{ totalCount }} }} }}"#
    );
    for (caller, count) in [("alice", 1), ("bob", 0)] {
        let result = data(&schema, as_caller(&filtered, caller)).await;
        assert_eq!(
            result["aiApprovalSummaries"]["pageInfo"]["totalCount"],
            count
        );
    }
    for (label, delegated) in delegated_principals("alice") {
        let codes = refused(&schema, as_principal(&filtered, delegated)).await;
        assert!(
            codes.iter().all(|code| code.contains("FORBIDDEN")),
            "{label}: {codes:?}"
        );
    }
    seed_scan_pressure(&database).await;
    check_scan_budget(&schema).await;
}

#[tokio::test]
async fn install_without_approval_authority_refuses_roots_and_session_relation() {
    let fixture = fixture().await;
    for query in [
        format!("{{ aiApprovalSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}"),
        format!("{{ aiApprovalSummaries({PAGE}) {{ pageInfo {{ totalCount }} }} }}"),
        format!(r#"{{ aiApprovalSummary(id: "{ALICE_APPROVAL}") {{ id }} }}"#),
        format!(
            r#"{{ aiSessionSummary(id: "{ALICE_SESSION}") {{ approvals {{ edges {{ node {{ id }} }} }} }} }}"#
        ),
    ] {
        let codes = refused(&fixture.schema, as_caller(&query, "alice")).await;
        assert!(
            codes
                .iter()
                .all(|code| code.contains("AUTHORIZATION_MISCONFIGURED")),
            "{query}: {codes:?}"
        );
    }
}

#[tokio::test]
async fn every_summary_exposes_exactly_its_documented_columns() {
    projection_surfaces::check(
        &fixture().await.schema,
        &host_schema::graphql_orm_entity_metadata(),
        host_schema::graphql_orm_operation_catalog(),
        host_schema::graphql_orm_semantic_catalog(),
    )
    .await;
}

#[tokio::test]
async fn approval_schema_and_catalogue_map_only_lifecycle_columns() {
    use graphql_orm::graphql::orm::Entity;
    let allowed = [
        "id",
        "session_id",
        "tool_call_id",
        "state",
        "created_at",
        "expires_at",
        "decided_at",
        "consumed_at",
        "payload_purged_at",
    ];
    let metadata = AiApprovalSummary::metadata();
    assert_eq!(
        metadata
            .fields
            .iter()
            .map(|field| field.name)
            .collect::<Vec<_>>(),
        allowed
    );
    for field in metadata.fields.iter() {
        assert_eq!(
            field.is_filterable,
            matches!(field.name, "id" | "session_id" | "state"),
            "{}",
            field.name
        );
        assert_eq!(
            field.is_sortable,
            field.name == "created_at",
            "{}",
            field.name
        );
    }
    let fixture = fixture().await;
    let sdl = fixture.schema.sdl();
    let introspection = fixture
        .schema
        .execute(r#"{ __type(name: "AiApprovalSummary") { fields { name } } }"#)
        .await;
    assert!(
        introspection.errors.is_empty(),
        "{:?}",
        introspection.errors
    );
    let fields = introspection.data.into_json().unwrap();
    let output = fields["__type"]["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|field| field["name"].as_str().unwrap().to_owned())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        output,
        [
            "id",
            "sessionId",
            "toolCallId",
            "state",
            "createdAt",
            "expiresAt",
            "decidedAt",
            "consumedAt",
            "payloadPurgedAt",
            "session"
        ]
        .map(name)
        .into_iter()
        .collect()
    );
    let catalog = host_schema::graphql_orm_operation_catalog();
    let roots = catalog
        .operations()
        .iter()
        .filter(|operation| operation.entity_name() == "AiApprovalSummary")
        .map(|operation| operation.field_name())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        roots,
        BTreeSet::from([
            name("aiApprovalSummary").as_str(),
            name("aiApprovalSummaries").as_str(),
            name("aiApprovalSummaryChanged").as_str()
        ])
    );
    let catalog = format!("{:?}", catalog.operations());
    let record = AiSchemaModule
        .entities()
        .iter()
        .find(|entity| entity.table_name == metadata.table_name)
        .unwrap();
    // Include future custody columns automatically, in both SQL and GraphQL spellings.
    for field in record
        .fields
        .iter()
        .filter(|field| !allowed.contains(&field.name))
    {
        for spelling in [field.name, field.api_name] {
            assert!(!sdl.contains(spelling), "custody field {spelling} in SDL");
            assert!(
                !catalog.contains(spelling),
                "custody field {spelling} in catalog"
            );
        }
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

    let codes = refused(&fixture.schema, Request::new(gql(&list))).await;
    assert!(
        codes.iter().all(|code| code.contains("UNAUTHENTICATED")),
        "{codes:?}"
    );

    // An ORM subject without an agql-auth principal is not a projection
    // reader.
    let codes = refused(
        &fixture.schema,
        Request::new(gql(&list)).data(AuthSubject::new("alice")),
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

/// Every response of `schema` to bob's list and point reads is refused with
/// `AUTHORIZATION_MISCONFIGURED` and releases no row.
async fn assert_misconfigured(schema: &host_schema::AppSchema, label: &str) {
    let list = format!("{{ aiSessionSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}");
    let read = format!("{{ aiSessionSummary(id: \"{ALICE_SESSION}\") {{ id }} }}");
    let children = format!(
        "{{ aiRunSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} \
           aiMessageSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} \
           aiAttachmentSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}"
    );
    for query in [&list, &read, &children] {
        for caller in ["alice", "bob"] {
            let codes = refused(schema, as_caller(query, caller)).await;
            assert!(
                codes
                    .iter()
                    .all(|code| code.contains("AUTHORIZATION_MISCONFIGURED")),
                "{label}: {caller} {query}: {codes:?}"
            );
        }
    }
}

#[tokio::test]
async fn entity_half_without_the_row_half_fails_closed() {
    let scan = || AuthorizedScanConfig::new([5; 32], 16, 256);

    // Default mode: the host keeps its own row policy, which knows nothing
    // about the projections and leaves them unrestricted.
    let mut database = migrated_database().await;
    let access = Arc::new(SwitchableAccess::default());
    database.set_entity_policy(AiProjectionPolicy::new(access.clone(), HostEntityPolicy));
    database.set_row_policy(HostRowPolicy);
    let schema = host_schema::schema_builder(database.with_authorized_scan_config(scan())).finish();
    assert_misconfigured(&schema, "unwrapped host row policy").await;

    // Default mode: no row policy at all.
    let mut database = migrated_database().await;
    database.set_entity_policy(AiProjectionPolicy::new(access.clone(), HostEntityPolicy));
    let schema = host_schema::schema_builder(database.with_authorized_scan_config(scan())).finish();
    assert_misconfigured(&schema, "no row policy").await;

    // LegacyPermissive: the ORM requires no provider, so only the wrapper
    // stands between the caller and every row.
    let mut database = migrated_database()
        .await
        .with_authorization_mode(AuthorizationMode::LegacyPermissive);
    database.set_entity_policy(AiProjectionPolicy::new(access.clone(), HostEntityPolicy));
    let schema = host_schema::schema_builder(database.with_authorized_scan_config(scan())).finish();
    assert_misconfigured(&schema, "legacy permissive, entity half only").await;
}

#[tokio::test]
async fn legacy_permissive_mode_fails_closed_even_when_fully_wired() {
    let access = Arc::new(SwitchableAccess::default());

    let mut database = migrated_database()
        .await
        .with_authorization_mode(AuthorizationMode::LegacyPermissive);
    database.set_entity_policy(AiProjectionPolicy::new(access.clone(), HostEntityPolicy));
    database.set_row_policy(AiProjectionPolicy::new(access.clone(), HostRowPolicy));
    let database =
        database.with_authorized_scan_config(AuthorizedScanConfig::new([5; 32], 16, 256));
    let schema = host_schema::schema_builder(database).finish();
    assert_misconfigured(&schema, "legacy permissive, both halves").await;

    // The row half alone, without the entity half.
    let mut database = migrated_database()
        .await
        .with_authorization_mode(AuthorizationMode::LegacyPermissive);
    database.set_row_policy(AiProjectionPolicy::new(access, HostRowPolicy));
    let database =
        database.with_authorized_scan_config(AuthorizedScanConfig::new([5; 32], 16, 256));
    let schema = host_schema::schema_builder(database).finish();
    assert_misconfigured(&schema, "legacy permissive, row half only").await;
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
    AiProjectionPolicy::install(&mut database, access, HostEntityPolicy, HostRowPolicy).unwrap();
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
        "AiApprovalSummary",
        "AiAdminBudgetPolicyRow",
        "AiAdminProviderProfileRow",
        "AiBudgetPolicySummary",
        "AiProviderProfileSummary",
        "AiUsageSummary",
    ] {
        assert!(!module_entities.contains(projection), "{projection}");
    }
}

#[tokio::test]
async fn install_refuses_legacy_permissive_handles() {
    let access: Arc<dyn AiAccessPolicy> = Arc::new(SwitchableAccess::default());
    let mut database = migrated_database()
        .await
        .with_authorization_mode(AuthorizationMode::LegacyPermissive);
    assert_eq!(
        AiProjectionPolicy::install(&mut database, access, HostEntityPolicy, HostRowPolicy),
        Err(AiProjectionPolicyError::LegacyPermissive)
    );
    assert!(database.entity_policy().is_none());
    assert!(database.row_policy().is_none());
}

#[tokio::test]
async fn delegated_credentials_read_nothing() {
    let fixture = fixture().await;
    let list = format!("{{ aiSessionSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}");
    let read = format!("{{ aiSessionSummary(id: \"{ALICE_SESSION}\") {{ id }} }}");
    let children = format!("{{ aiMessageSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}");
    for (label, delegated) in delegated_principals("alice") {
        for query in [&list, &read, &children] {
            let response = fixture
                .schema
                .execute(as_principal(query, delegated.clone()))
                .await;
            let text = format!("{:?}", response.data);
            assert!(
                !text.contains(&ALICE_SESSION.to_string())
                    && !text.contains(&ALICE_MESSAGE.to_string()),
                "{label} read alice's rows: {text}"
            );
            if response.errors.is_empty() {
                // A point read may resolve to null, like a missing row.
                assert_eq!(
                    camel_keys(response.data.into_json().unwrap()),
                    json!({ "aiSessionSummary": null }),
                    "{label}: {query}"
                );
            } else {
                let codes = refused_response(response);
                assert!(
                    codes.iter().all(|code| code.contains("FORBIDDEN")),
                    "{label}: {codes:?}"
                );
            }
        }
    }
}

#[tokio::test]
async fn api_tokens_and_users_with_the_same_subject_are_different_owners() {
    const TOKEN_SESSION: Uuid = Uuid::from_u128(0xc1);
    let access = Arc::new(SwitchableAccess::default());
    let database = wired_database(access).await;
    owned_session(
        &database,
        TOKEN_SESSION,
        "api_token:integration",
        "alice",
        "tenant-1",
        "p1",
        "active",
        None,
    )
    .await;
    let schema = host_schema::schema_builder(database).finish();
    let list = format!("{{ aiSessionSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}");

    let token = data(&schema, as_principal(&list, api_token("alice"))).await;
    assert_eq!(ids(&token["aiSessionSummaries"]), set(&[TOKEN_SESSION]));
    let user = data(&schema, as_caller(&list, "alice")).await;
    assert_eq!(
        ids(&user["aiSessionSummaries"]),
        set(&[ALICE_SESSION, ALICE_SECOND_SESSION])
    );
    let read = format!("{{ aiSessionSummary(id: \"{ALICE_SESSION}\") {{ id }} }}");
    assert_eq!(
        data(&schema, as_principal(&read, api_token("alice"))).await,
        json!({ "aiSessionSummary": null })
    );
}

#[tokio::test]
async fn sessions_in_the_same_scope_are_isolated_by_tenant() {
    const OTHER_TENANT_SESSION: Uuid = Uuid::from_u128(0xd1);
    const OTHER_TENANT_MESSAGE: Uuid = Uuid::from_u128(0x2d1);
    let access = Arc::new(SwitchableAccess::default());
    let database = wired_database(access.clone()).await;
    // Same owner, scope kind and scope ID as ALICE_SESSION; another tenant.
    owned_session(
        &database,
        OTHER_TENANT_SESSION,
        "user",
        "alice",
        "tenant-2",
        "p1",
        "active",
        None,
    )
    .await;
    message(
        &database,
        OTHER_TENANT_MESSAGE,
        OTHER_TENANT_SESSION,
        None,
        9,
    )
    .await;
    let schema = host_schema::schema_builder(database).finish();
    let query = format!(
        "{{ aiSessionSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} \
           aiMessageSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}"
    );

    let before = data(&schema, as_caller(&query, "alice")).await;
    assert!(ids(&before["aiSessionSummaries"]).contains(&OTHER_TENANT_SESSION));
    assert!(ids(&before["aiMessageSummaries"]).contains(&OTHER_TENANT_MESSAGE));

    access
        .denied_tenants
        .lock()
        .unwrap()
        .insert("tenant-2".to_owned());
    let after = data(&schema, as_caller(&query, "alice")).await;
    assert_eq!(
        ids(&after["aiSessionSummaries"]),
        set(&[ALICE_SESSION, ALICE_SECOND_SESSION])
    );
    assert_eq!(
        ids(&after["aiMessageSummaries"]),
        set(&[ALICE_MESSAGE, ALICE_SECOND_MESSAGE])
    );
    let read = format!("{{ aiSessionSummary(id: \"{OTHER_TENANT_SESSION}\") {{ id }} }}");
    assert_eq!(
        data(&schema, as_caller(&read, "alice")).await,
        json!({ "aiSessionSummary": null })
    );
}

#[tokio::test]
async fn host_field_policy_applies_to_projection_fields() {
    let access = Arc::new(SwitchableAccess::default());
    let mut database = wired_database(access).await;
    database.set_field_policy(DenySessionTitleAndRuns);
    let schema = host_schema::schema_builder(database).finish();

    // An allowed field still resolves.
    let allowed = format!("{{ aiSessionSummary(id: \"{ALICE_SESSION}\") {{ id scopeId }} }}");
    assert_eq!(
        data(&schema, as_caller(&allowed, "alice")).await,
        json!({ "aiSessionSummary": { "id": ALICE_SESSION.to_string(), "scopeId": "p1" } })
    );
    for (selection, secret) in [
        ("title", "alice p1".to_owned()),
        ("runs { edges { node { id } } }", ALICE_RUN.to_string()),
    ] {
        let query = format!("{{ aiSessionSummary(id: \"{ALICE_SESSION}\") {{ id {selection} }} }}");
        let response = schema.execute(as_caller(&query, "alice")).await;
        assert!(!response.errors.is_empty(), "{selection} was not denied");
        let text = serde_json::to_string(&response.data.into_json().unwrap()).unwrap();
        assert!(!text.contains(&secret), "{selection} leaked: {text}");
    }
}

#[test]
fn operation_catalog_and_backup_descriptors_expose_no_writes_or_private_columns() {
    let catalog = host_schema::graphql_orm_operation_catalog();
    let projections = catalog
        .operations()
        .iter()
        .filter(|operation| operation.entity_name().ends_with("Summary"))
        .collect::<Vec<_>>();
    let subscriptions = projections
        .iter()
        .filter(|op| op.kind() == GraphqlOperationKind::Subscription)
        .map(|op| op.field_name().to_owned())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        subscriptions,
        ["Session", "Run", "Message", "Attachment", "Approval"]
            .map(|kind| name(&format!("ai{kind}SummaryChanged")))
            .into()
    );
    let private = [
        "owner_principal_kind",
        "owner_subject",
        "tenant_id",
        "deleted_at",
        "ownerPrincipalKind",
        "ownerSubject",
        "tenantId",
        "deletedAt",
    ];
    for operation in projections {
        assert_eq!(
            operation.kind(),
            if operation.field_name().ends_with("Changed") {
                GraphqlOperationKind::Subscription
            } else {
                GraphqlOperationKind::Query
            },
            "{}",
            operation.field_name()
        );
        // The client-facing parts of the descriptor. Its schema signature is
        // a fingerprint input that names every Rust field, private or not.
        let text = format!(
            "{} {} {:?} {}",
            operation.field_name(),
            operation.description(),
            operation.arguments(),
            operation.graphql_result_type()
        );
        for column in private.into_iter().chain(CUSTODY_MARKERS) {
            assert!(
                !text.contains(column),
                "{} describes {column}",
                operation.field_name()
            );
        }
    }
    let backups = host_schema::graphql_orm_backup_entities();
    assert!(
        backups
            .iter()
            .all(|entity| !entity.entity_name.ends_with("Summary")
                && !entity.table_name.starts_with("graphql_orm_ai_")),
        "{backups:?}"
    );
}

#[tokio::test]
async fn direct_repository_reads_are_refused_even_with_system_access() {
    let access = Arc::new(SwitchableAccess::default());
    let database = wired_database(access).await;
    assert!(
        AiSessionSummary::find_by_id(&database, &ALICE_SESSION)
            .await
            .is_err()
    );
    let system = database
        .clone()
        .with_system_access(SystemAccess::new("projection-test-worker"));
    assert!(
        AiSessionSummary::find_by_id(&system, &ALICE_SESSION)
            .await
            .is_err()
    );
    assert!(
        AiMessageSummary::find_by_id(&system, &ALICE_MESSAGE)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn host_decisions_are_forwarded_with_their_authority() {
    let host = RecordingHost::default();
    let access: Arc<dyn AiAccessPolicy> = Arc::new(SwitchableAccess::default());
    let mut database = migrated_database().await;
    AiProjectionPolicy::install(&mut database, access, host.clone(), host.clone()).unwrap();
    SqliteBackend::execute_with_binds(database.pool(), "INSERT INTO notes (id) VALUES ('n1')", &[])
        .await
        .unwrap();
    let system = database.with_system_access(SystemAccess::new("projection-test-worker"));
    let note = Note::find_by_id(&system, &"n1".to_owned())
        .await
        .expect("the host admits its own entity");
    assert!(note.is_some());
    let seen = host.seen.lock().unwrap().clone();
    let notes = seen
        .iter()
        .filter(|(entity, _)| *entity == "Note")
        .collect::<Vec<_>>();
    assert!(
        !notes.is_empty(),
        "no host decision was forwarded: {seen:?}"
    );
    assert!(
        notes.iter().all(|(_, system)| system
            .as_deref()
            .is_some_and(|system| system.contains("projection-test-worker"))),
        "a host decision lost its system authority: {seen:?}"
    );
    // The wrapper never forwards a projection decision to the host.
    assert!(
        seen.iter().all(|(entity, _)| !entity.ends_with("Summary")),
        "{seen:?}"
    );
}

#[tokio::test]
async fn slice_one_single_set_checks_approval_authority_without_an_approval_root() {
    let database = wired_database(Arc::new(SwitchableAccess::default())).await;
    let schema = slice_one_schema::schema_builder(database).finish();
    assert_approval_count_refused(&schema, "AUTHORIZATION_MISCONFIGURED").await;
}

async fn composed_handles(
    access: Arc<SwitchableAccess>,
) -> (Database<SqliteBackend>, Database<SqliteBackend>) {
    let database = migrated_database().await;
    SqliteBackend::execute_with_binds(database.pool(), "INSERT INTO notes (id) VALUES ('n1')", &[])
        .await
        .unwrap();
    // Two handles over one pool, one per root set; the wrapper is installed
    // on the projection set's handle only.
    let host = database.clone().with_source_label("host");
    let mut ai = database
        .with_schema_policy(SchemaPolicy::ExternalReadOnly)
        .with_source_label("ai")
        .with_authorized_scan_config(AuthorizedScanConfig::new([3; 32], 16, 256));
    AiProjectionPolicy::install(&mut ai, access, HostEntityPolicy, HostRowPolicy).unwrap();
    (host, ai)
}

#[tokio::test]
async fn slice_one_composed_schema_keeps_reads_but_refuses_unmounted_approvals() {
    use slice_one_composed_schema::{RootSetDatabases, try_schema_builder};

    let access = Arc::new(SwitchableAccess::default());
    let (host, ai) = composed_handles(access.clone()).await;
    let schema = try_schema_builder(RootSetDatabases { host, ai })
        .expect("the original four projections still compose")
        .finish();

    // On a shared backend the unmounted AiApprovalSummary has no EntityDatabase
    // binding. The resolver must refuse it before policy lookup on any handle.
    assert_approval_count_refused(&schema, "INTERNAL_ERROR").await;
    check_slice_one_reads(&schema, &access).await;
}

#[tokio::test]
async fn same_backend_composed_schema_serves_projections_beside_a_managed_set() {
    let access = Arc::new(SwitchableAccess::default());
    let (host, ai) = composed_handles(access.clone()).await;
    let schema =
        composed_schema::try_schema_builder(composed_schema::RootSetDatabases { host, ai })
            .expect("labelled handles admit")
            .finish();
    let sdl = schema.sdl();
    assert!(sdl.contains("type AiSessionSummary {") && sdl.contains("type Note {"));
    assert!(!sdl.contains(&name("createAiSessionSummary")));
    assert!(sdl.contains(&name("createNote")));

    assert_approval_count_refused(&schema, "AUTHORIZATION_MISCONFIGURED").await;
    check_slice_one_reads(&schema, &access).await;
}

async fn assert_approval_count_refused(schema: &impl async_graphql::Executor, expected: &str) {
    use async_graphql::PathSegment::Field;

    let query = format!(
        r#"{{ aiSessionSummary(id: "{ALICE_SESSION}") {{ approvals {{ pageInfo {{ totalCount }} }} }} }}"#
    );
    let response = schema.execute(as_caller(&query, "alice")).await;
    assert_eq!(response.errors.len(), 1, "{:?}", response.errors);
    assert_eq!(
        response.errors[0].path,
        [Field(name("aiSessionSummary")), Field(name("approvals"))]
    );
    let codes = refused_response(response);
    assert_eq!(codes, [async_graphql::Value::from(expected).to_string()]);
}

async fn check_slice_one_reads(schema: &impl async_graphql::Executor, access: &SwitchableAccess) {
    let query = format!(
        "{{ notes({PAGE}) {{ edges {{ node {{ id }} }} }} \
           aiSessionSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} \
           aiSessionSummary(id: \"{ALICE_SESSION}\") {{ id \
             messages {{ edges {{ node {{ id run {{ id session {{ id }} }} \
               attachments {{ edges {{ node {{ id message {{ id }} }} }} }} }} }} }} }} \
           aiMessageSummaries(where: {{ sessionId: {{ eq: \"{ALICE_SESSION}\" }} }}, {PAGE}) \
             {{ edges {{ node {{ id }} }} }} }}"
    );
    let alice = ok_json(schema.execute(as_caller(&query, "alice")).await);
    assert_eq!(alice["notes"]["edges"][0]["node"]["id"], json!("n1"));
    assert_eq!(
        ids(&alice["aiSessionSummaries"]),
        set(&[ALICE_SESSION, ALICE_SECOND_SESSION])
    );
    let session = &alice["aiSessionSummary"];
    assert_eq!(ids(&session["messages"]), set(&[ALICE_MESSAGE]));
    let message = &session["messages"]["edges"][0]["node"];
    assert_eq!(message["run"]["id"], json!(ALICE_RUN.to_string()));
    assert_eq!(
        message["run"]["session"]["id"],
        json!(ALICE_SESSION.to_string())
    );
    assert_eq!(ids(&message["attachments"]), set(&[ALICE_ATTACHMENT]));
    assert_eq!(ids(&alice["aiMessageSummaries"]), set(&[ALICE_MESSAGE]));

    let bob = ok_json(schema.execute(as_caller(&query, "bob")).await);
    assert_eq!(ids(&bob["aiSessionSummaries"]), set(&[BOB_SESSION]));
    assert_eq!(bob["aiSessionSummary"], Value::Null);
    assert!(ids(&bob["aiMessageSummaries"]).is_empty());

    // Revocation reaches the composed projection set too.
    access.denied_scopes.lock().unwrap().insert("p1".to_owned());
    let revoked = ok_json(schema.execute(as_caller(&query, "alice")).await);
    assert_eq!(
        ids(&revoked["aiSessionSummaries"]),
        set(&[ALICE_SECOND_SESSION])
    );
    assert_eq!(revoked["aiSessionSummary"], Value::Null);
    assert!(ids(&revoked["aiMessageSummaries"]).is_empty());
}

#[test]
fn private_columns_never_serialize() {
    let session = AiSessionSummary {
        id: ALICE_SESSION,
        owner_principal_kind: "user".to_owned(),
        owner_subject: "owner-secret".to_owned(),
        tenant_id: Some("tenant-secret".to_owned()),
        scope_kind: "project".to_owned(),
        scope_id: "p1".to_owned(),
        title: "title".to_owned(),
        state: "active".to_owned(),
        last_activity_at: 1,
        archived_at: None,
        deleted_at: Some(1),
        runs: Vec::new(),
        messages: Vec::new(),
        attachments: Vec::new(),
        approvals: Vec::new(),
    };
    let text = serde_json::to_string(&session).unwrap();
    for private in [
        "owner_principal_kind",
        "owner-secret",
        "tenant-secret",
        "deleted_at",
    ] {
        assert!(!text.contains(private), "{private} serialized: {text}");
    }
}

/// The host's row policy with an explicit historical-edge decision.
#[derive(Clone)]
struct TransitionHost {
    allow: bool,
    decisions: Arc<std::sync::atomic::AtomicUsize>,
}

impl RowPolicy<SqliteBackend> for TransitionHost {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        HostRowPolicy.read_visibility(ctx, db, entity_name, policy_key, surface)
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        HostRowPolicy.can_read_row(ctx, db, entity_name, policy_key, surface, row)
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        HostRowPolicy.can_write_row(ctx, db, entity_name, policy_key, surface, row)
    }

    fn can_read_relation_transition<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<SqliteBackend>,
        _surface: EntityAccessSurface,
        transition: &'a RelationTransition,
        _source_row: &'a (dyn Any + Send + Sync),
        _former_target_row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        self.decisions
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let allow = self.allow
            && transition.source_entity() == "FiledNote"
            && transition.target_entity() == "NoteFolder";
        Box::pin(async move { Ok(allow) })
    }
}

/// Move a filed note from folder `f1` to `f2` under `AiProjectionPolicy`
/// around `host`, and return the folders a subscriber was told about.
async fn folders_told_of_a_move(host: TransitionHost) -> BTreeSet<String> {
    use graphql_orm::futures::StreamExt;

    let mut database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-projection-transition-test-v1",
            "AI projection relation transition test",
            &[
                <NoteFolder as graphql_orm::graphql::orm::Entity>::metadata(),
                <FiledNote as graphql_orm::graphql::orm::Entity>::metadata(),
            ],
        )
        .await
        .expect("the host schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("the host schema should apply");
    for sql in [
        "INSERT INTO note_folders (id) VALUES ('f1')",
        "INSERT INTO note_folders (id) VALUES ('f2')",
        "INSERT INTO filed_notes (id, folder_id) VALUES ('n1', 'f1')",
    ] {
        SqliteBackend::execute_with_binds(database.pool(), sql, &[])
            .await
            .unwrap();
    }
    let access = Arc::new(SwitchableAccess::default());
    AiProjectionPolicy::install(&mut database, access, HostEntityPolicy, host).unwrap();
    let database =
        database.with_authorized_scan_config(AuthorizedScanConfig::new([5; 32], 16, 256));
    let schema = transition_schema::schema_builder(database.clone()).finish();
    let mut stream = Box::pin(schema.execute_stream(as_caller(
        "subscription { noteFolderChanged { id } }",
        "alice",
    )));
    // Register the subscription before the write.
    graphql_orm::futures::future::poll_fn(|cx| match stream.poll_next_unpin(cx) {
        std::task::Poll::Pending => std::task::Poll::Ready(()),
        other => panic!("unexpected initial event {other:?}"),
    })
    .await;
    FiledNote::update_by_id(
        &database,
        &"n1".to_owned(),
        UpdateFiledNoteInput {
            folder_id: Some("f2".into()),
        },
    )
    .await
    .unwrap()
    .expect("the filed note exists");
    let mut folders = BTreeSet::new();
    while let Ok(Some(response)) =
        tokio::time::timeout(std::time::Duration::from_millis(400), stream.next()).await
    {
        let event = camel_keys(ok_json(response));
        folders.insert(
            event["noteFolderChanged"]["id"]
                .as_str()
                .expect("a folder id")
                .to_owned(),
        );
    }
    folders
}

#[tokio::test]
async fn host_relation_transition_decisions_are_forwarded() {
    // The host opts in: the former folder is told of the committed move too.
    let decisions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let told = folders_told_of_a_move(TransitionHost {
        allow: true,
        decisions: decisions.clone(),
    })
    .await;
    assert_eq!(told, BTreeSet::from(["f1".to_owned(), "f2".to_owned()]));
    assert!(decisions.load(std::sync::atomic::Ordering::SeqCst) > 0);

    // The host denies: only the new folder hears of it, and the host was
    // still the one asked.
    let decisions = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let told = folders_told_of_a_move(TransitionHost {
        allow: false,
        decisions: decisions.clone(),
    })
    .await;
    assert_eq!(told, BTreeSet::from(["f2".to_owned()]));
    assert!(decisions.load(std::sync::atomic::Ordering::SeqCst) > 0);
}

/// Host row policy narrowing `ProjectFolder.items` via `relation_read_predicate`
/// while failing if ever invoked for an AI projection entity.
#[derive(Clone)]
struct RelationPredicateHost {
    active_generation: i32,
    host_calls: Arc<std::sync::atomic::AtomicUsize>,
    projection_calls: Arc<std::sync::atomic::AtomicUsize>,
}

impl RowPolicy<SqliteBackend> for RelationPredicateHost {
    fn read_visibility<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        HostRowPolicy.read_visibility(ctx, db, entity_name, policy_key, surface)
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        HostRowPolicy.can_read_row(ctx, db, entity_name, policy_key, surface, row)
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a Context<'_>>,
        db: &'a Database<SqliteBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        HostRowPolicy.can_write_row(ctx, db, entity_name, policy_key, surface, row)
    }

    fn relation_read_predicate<'a>(
        &'a self,
        _authority: PolicyAuthority<'a>,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<SqliteBackend>,
        scope: RelationReadScope,
    ) -> BoxFuture<'a, async_graphql::Result<Option<ReadPredicate>>> {
        if scope.parent_entity().starts_with("Ai") || scope.target_entity().starts_with("Ai") {
            self.projection_calls
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            return Box::pin(async {
                Err(async_graphql::Error::new(
                    "host relation_read_predicate must never be called for AI projections",
                ))
            });
        }
        self.host_calls
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let active_generation = self.active_generation;
        Box::pin(async move {
            if scope.parent_entity() == "ProjectFolder"
                && scope.relation_rust_name() == "items"
                && scope.target_entity() == "FolderItem"
            {
                let predicate = ReadPredicate::column::<SqliteBackend, FolderItem>(
                    "generation",
                    ReadPredicateOp::Eq,
                    SqlValue::Int(i64::from(active_generation)),
                )?;
                Ok(Some(predicate))
            } else {
                Ok(None)
            }
        })
    }
}

#[tokio::test]
async fn host_relation_read_predicates_are_forwarded_and_projections_isolated() {
    let mut database = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let plan = database
        .schema()
        .plan_migration_to_entities(
            "ai-projection-relation-predicate-test-v1",
            "AI projection relation_read_predicate test",
            &AiSchemaModule
                .entities()
                .iter()
                .copied()
                .chain([
                    <ProjectFolder as graphql_orm::graphql::orm::Entity>::metadata(),
                    <FolderItem as graphql_orm::graphql::orm::Entity>::metadata(),
                ])
                .collect::<Vec<_>>(),
        )
        .await
        .expect("the schema should plan");
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("the schema should apply");
    for sql in [
        "INSERT INTO project_folders (id) VALUES ('f1')",
        "INSERT INTO folder_items (id, folder_id, generation) VALUES ('i1', 'f1', 1)",
        "INSERT INTO folder_items (id, folder_id, generation) VALUES ('i2', 'f1', 2)",
    ] {
        SqliteBackend::execute_with_binds(database.pool(), sql, &[])
            .await
            .unwrap();
    }
    session(&database, ALICE_SESSION, "alice", "p1", "active", None).await;
    message(&database, ALICE_MESSAGE, ALICE_SESSION, None, 1).await;

    approval(&database, ALICE_APPROVAL, ALICE_SESSION, 10).await;
    let host_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let projection_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let host = RelationPredicateHost {
        active_generation: 2,
        host_calls: host_calls.clone(),
        projection_calls: projection_calls.clone(),
    };
    let access = Arc::new(SwitchableAccess::default());
    AiProjectionPolicy::install_with(
        &mut database,
        AiProjectionPolicyConfig::new(access.clone()).with_approvals(access.clone()),
        HostEntityPolicy,
        host.clone(),
    )
    .unwrap();
    let database =
        database.with_authorized_scan_config(AuthorizedScanConfig::new([6; 32], 16, 256));
    let schema = relation_predicate_schema::schema_builder(database.clone()).finish();

    let query = format!(
        "{{ projectFolder(id: \"f1\") {{ id items {{ edges {{ node {{ id generation }} }} }} }} \
           folderItems({PAGE}) {{ edges {{ node {{ id generation }} }} }} \
           aiSessionSummary(id: \"{ALICE_SESSION}\") {{ id approvals {{ edges {{ node {{ id }} }} }} messages {{ edges {{ node {{ id }} }} }} }} }}"
    );
    let data = camel_keys(ok_json(schema.execute(as_caller(&query, "alice")).await));

    let str_ids = |connection: &Value| -> BTreeSet<String> {
        connection["edges"]
            .as_array()
            .unwrap_or_else(|| panic!("not a connection: {connection}"))
            .iter()
            .map(|edge| edge["node"]["id"].as_str().unwrap().to_owned())
            .collect()
    };

    // Host relation_read_predicate was forwarded: ProjectFolder.items returns only generation 2,
    // while the FolderItem root query still sees both generations.
    assert_eq!(
        str_ids(&data["projectFolder"]["items"]),
        BTreeSet::from(["i2".to_owned()])
    );
    assert_eq!(
        str_ids(&data["folderItems"]),
        BTreeSet::from(["i1".to_owned(), "i2".to_owned()])
    );
    assert!(
        host_calls.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "host relation_read_predicate must be forwarded for host entities"
    );

    assert_eq!(
        ids(&data["aiSessionSummary"]["approvals"]),
        set(&[ALICE_APPROVAL])
    );
    // AI projection traversal succeeds via AiProjectionPolicy without invoking host relation_read_predicate.
    assert_eq!(
        ids(&data["aiSessionSummary"]["messages"]),
        set(&[ALICE_MESSAGE])
    );
    assert_eq!(
        projection_calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "host relation_read_predicate must never be invoked for AI projections"
    );

    // Direct policy check: any scope naming an AI projection as parent or target returns Ok(None)
    // when wired and fails closed with AUTHORIZATION_MISCONFIGURED when unwrapped.
    let wrapped = AiProjectionPolicy::new(access, host);
    let authority = database.policy_authority();
    let projection_parent_scope = RelationReadScope::new(
        "AiSessionSummary",
        Some(AI_PROJECTION_READ_POLICY),
        "messages",
        "messages",
        None,
        "FolderItem",
        None,
        true,
        EntityAccessSurface::GraphqlRelation,
    );
    let projection_target_scope = RelationReadScope::new(
        "ProjectFolder",
        None,
        "sessions",
        "sessions",
        None,
        "AiSessionSummary",
        Some(AI_PROJECTION_READ_POLICY),
        true,
        EntityAccessSurface::GraphqlRelation,
    );
    for scope in [projection_parent_scope, projection_target_scope] {
        assert!(
            wrapped
                .relation_read_predicate(authority, None, &database, scope)
                .await
                .expect("wired projection scope should return Ok(None)")
                .is_none()
        );
    }
    assert_eq!(
        projection_calls.load(std::sync::atomic::Ordering::SeqCst),
        0
    );

    let unwrapped_db = Database::<SqliteBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    let err = wrapped
        .relation_read_predicate(
            unwrapped_db.policy_authority(),
            None,
            &unwrapped_db,
            projection_target_scope,
        )
        .await
        .expect_err("unwrapped projection scope must fail closed");
    assert_eq!(
        err.extensions
            .as_ref()
            .and_then(|ext| ext.get("code"))
            .and_then(|v| match v {
                async_graphql::Value::String(code) => Some(code.as_str()),
                _ => None,
            }),
        Some("AUTHORIZATION_MISCONFIGURED")
    );
}

#[tokio::test]
async fn composed_changed_streams_follow_committed_service_writes() {
    let access = Arc::new(SwitchableAccess::default());
    let (host, mut ai) = composed_handles(access.clone()).await;
    let database = host.clone();
    let resolver = Arc::new(projection_changed::Resolver::default());
    projection_changed::enable(&mut ai, access.clone(), resolver.clone());
    let schema =
        composed_schema::try_schema_builder(composed_schema::RootSetDatabases { host, ai })
            .unwrap()
            .finish();
    projection_changed::service_changes(&schema, &database, &access, &resolver).await;
}

#[tokio::test]
async fn changed_requires_both_halves_strict_mode_and_an_opted_in_resolver() {
    use futures::StreamExt;
    let mut database = migrated_database().await;
    let request = "subscription { aiSessionSummaryChanged { id } }";
    let access = Arc::new(SwitchableAccess::default());
    let mut disabled = database.clone();
    AiProjectionPolicy::install(
        &mut disabled,
        access.clone(),
        HostEntityPolicy,
        HostRowPolicy,
    )
    .unwrap();
    let mut partial = database.clone();
    partial.set_entity_policy(AiProjectionPolicy::new(access.clone(), HostEntityPolicy));
    partial.set_row_policy(HostRowPolicy);
    let mut unconfigured = database.clone();
    AiProjectionPolicy::install_with(
        &mut unconfigured,
        AiProjectionPolicyConfig::new(access.clone()).with_approvals(access.clone()),
        HostEntityPolicy,
        HostRowPolicy,
    )
    .unwrap();
    let missing = database.clone();
    let resolver = Arc::new(projection_changed::Resolver::default());
    let alice = principal("alice");
    resolver.callers.lock().unwrap().push(alice.clone());
    let mut without_approvals = database.clone();
    AiProjectionPolicy::install_with(
        &mut without_approvals,
        AiProjectionPolicyConfig::new(access.clone()).with_changed_subscriptions(resolver.clone()),
        HostEntityPolicy,
        HostRowPolicy,
    )
    .unwrap();
    let schema = host_schema::schema_builder(without_approvals).finish();
    let frame = schema
        .execute_stream(as_principal(
            "subscription { aiApprovalSummaryChanged { id } }",
            alice.clone(),
        ))
        .next()
        .await
        .unwrap();
    assert_eq!(refused_response(frame), ["\"AUTHORIZATION_MISCONFIGURED\""]);
    projection_changed::enable(&mut database, access, resolver);
    let legacy = database
        .clone()
        .with_authorization_mode(AuthorizationMode::LegacyPermissive);
    for db in [disabled, partial, missing, unconfigured, legacy] {
        let schema = host_schema::schema_builder(db).finish();
        let frame = schema
            .execute_stream(as_principal(request, alice.clone()))
            .next()
            .await
            .unwrap();
        assert_eq!(refused_response(frame), ["\"AUTHORIZATION_MISCONFIGURED\""]);
    }
    let schema = host_schema::schema_builder(database).finish();
    for (_, caller) in delegated_principals("alice") {
        let frame = schema
            .execute_stream(as_principal(request, caller))
            .next()
            .await
            .unwrap();
        assert_eq!(refused_response(frame), ["\"FORBIDDEN\""]);
    }
    let traversal = "subscription { aiRunSummaryChanged { aiRunSummary { session { id } } } }";
    let frame = schema
        .execute_stream(as_principal(traversal, alice))
        .next()
        .await
        .unwrap();
    refused_response(frame);
}

#[tokio::test]
async fn global_and_keyed_streams_isolate_owners_classes_and_tenants_and_ignore_raw_events() {
    use graphql_orm::graphql::orm::{ChangeAction, ChangeKind};
    use projection_changed::*;
    let mut db = migrated_database().await;
    let sessions = writer(&db);
    let alice = principal("alice");
    let bob = principal("bob");
    let token = api_token("alice");
    let resolver = Arc::new(Resolver::default());
    resolver
        .callers
        .lock()
        .unwrap()
        .extend([alice.clone(), bob.clone(), token.clone()]);
    let access = Arc::new(SwitchableAccess::default());
    enable(&mut db, access.clone(), resolver);
    let schema = host_schema::schema_builder(db.clone()).finish();
    let id = create(&sessions, &alice).await;
    let mut owner = subscribe(&schema, alice, "aiSessionSummary", None).await;
    let mut by_key = subscribe(&schema, bob.clone(), "aiSessionSummary", Some(id)).await;
    let mut by_class = subscribe(&schema, token, "aiSessionSummary", None).await;
    db.emit_event(AiSessionSummaryChangedEvent {
        action: ChangeAction::Updated,
        change_kind: ChangeKind::Direct,
        id,
        source_entity: None,
        source_id: None,
        path: vec![],
        entity: None,
    });
    create(&sessions, &bob).await;
    quiet(&mut owner).await;
    access
        .denied_tenants
        .lock()
        .unwrap()
        .insert("tenant-1".into());
    let alice = principal("alice");
    sessions
        .send_message(&alice, message_input(id))
        .await
        .unwrap();
    quiet(&mut owner).await;
    access.denied_tenants.lock().unwrap().clear();
    let visible = create(&sessions, &alice).await;
    assert_eq!(next(&mut owner).await["id"], visible.to_string());
    quiet(&mut by_key).await;
    quiet(&mut by_class).await;
}

#[tokio::test]
async fn changed_rechecks_current_identity_during_delivery_and_while_idle() {
    use futures::StreamExt;
    use projection_changed::*;
    use tokio::time::{Duration, timeout};
    let mut db = migrated_database()
        .await
        .with_subscription_authority_recheck_interval(Duration::from_secs(1));
    let sessions = writer(&db);
    let alice = principal("alice");
    let resolver = Arc::new(Resolver::default());
    enable(
        &mut db,
        Arc::new(SwitchableAccess::default()),
        resolver.clone(),
    );
    let schema = host_schema::schema_builder(db).finish();
    for failure in [
        Some(agql_auth::AuthError::Forbidden),
        Some(agql_auth::AuthError::AuthServiceUnavailable),
        None,
    ] {
        *resolver.callers.lock().unwrap() = vec![alice.clone()];
        *resolver.failure.lock().unwrap() = None;
        let mut stream = subscribe(&schema, alice.clone(), "aiSessionSummary", None).await;
        if failure.is_none() {
            *resolver.callers.lock().unwrap() = vec![principal("bob")];
        } else {
            *resolver.failure.lock().unwrap() = failure;
            create(&sessions, &alice).await;
        }
        if let Some(frame) = timeout(Duration::from_secs(4), stream.next())
            .await
            .expect("authority watcher must close the stream")
        {
            refused_response(frame);
        }
    }
}

#[tokio::test]
async fn row_policy_sees_rehydrated_scopes_even_when_identity_is_unchanged() {
    use projection_changed::*;
    struct Scoped;
    #[async_trait::async_trait]
    impl AiAccessPolicy for Scoped {
        async fn can_access_scope(
            &self,
            principal: &AuthPrincipal,
            _: &AiScope,
            _: AiSessionAction,
        ) -> AiAccessDecision {
            if principal.has_scope("ai.chat") {
                AiAccessDecision::allow("test", "v1")
            } else {
                AiAccessDecision::deny("test", "v1")
            }
        }
        async fn can_access_session(
            &self,
            _: &AuthPrincipal,
            _: AiSessionId,
            _: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("test", "v1")
        }
    }
    let mut db = migrated_database().await;
    let sessions = writer(&db);
    let owner = principal("alice");
    let AuthPrincipal::User(user) = owner.clone() else {
        unreachable!()
    };
    let resolver = Arc::new(Resolver::default());
    resolver.callers.lock().unwrap().push(owner.clone());
    AiProjectionPolicy::install_with(
        &mut db,
        AiProjectionPolicyConfig::new(Arc::new(Scoped))
            .with_changed_subscriptions(resolver.clone()),
        HostEntityPolicy,
        HostRowPolicy,
    )
    .unwrap();
    let schema = host_schema::schema_builder(db).finish();
    let mut stream = subscribe(&schema, owner.clone(), "aiSessionSummary", None).await;
    let narrowed = AuthPrincipal::from(user.with_scopes(Vec::<String>::new()));
    assert_eq!(narrowed.reference(), owner.reference());
    resolver.callers.lock().unwrap()[0] = narrowed;
    create(&sessions, &owner).await;
    quiet(&mut stream).await;
    resolver.callers.lock().unwrap()[0] = owner.clone();
    let visible = create(&sessions, &owner).await;
    assert_eq!(next(&mut stream).await["id"], visible.to_string());
}

#[tokio::test]
async fn admin_backing_entity_denial() {
    admin_projections::check_backing_access(migrated_database().await, true).await;
}

#[tokio::test]
async fn admin_backing_row_restriction() {
    admin_projections::check_backing_access(migrated_database().await, false).await;
}

#[tokio::test]
async fn admin_provider_policy_before_filtering() {
    admin_projections::check_provider_validation(migrated_database().await).await;
}

#[tokio::test]
async fn scoped_admin_lists() {
    admin_projections::check(migrated_database().await).await;
}

#[tokio::test]
async fn scoped_usage_summaries() {
    usage_projections::check(migrated_database().await).await;
}

struct PersonalUsage;
#[async_trait::async_trait]
impl AiUsageAccessPolicy for PersonalUsage {
    async fn read_access(&self, _: &AuthPrincipal, _: &AiScope) -> AiUsageReadAccess {
        AiUsageReadAccess::OwnPrincipal
    }
}

mod admin_composed {
    use super::*;
    graphql_orm::compose_schema_roots! {
        root_sets: {
            host: {
                backend: "sqlite", source_label: "host", schema_policy: "managed",
                generated_mutations: "none", generated_subscriptions: "none",
                entities: [Note],
            },
            ai: {
                backend: "sqlite", source_label: "ai", schema_policy: "external_read_only",
                generated_mutations: "none", generated_subscriptions: "none",
                entities: [AiSessionSummary, AiRunSummary, AiMessageSummary, AiAttachmentSummary],
                extra_query_types: [
                    AiBudgetPolicySummaryQueryRoot, AiProviderProfileSummaryQueryRoot,
                    AiUsageSummaryQueryRoot,
                ],
            },
        },
    }
}

#[tokio::test]
async fn admin_composition_requires_the_named_ai_handle_and_both_policies() {
    use admin_composed::*;
    let mut host = migrated_database().await.with_source_label("host");
    let mut ai = migrated_database()
        .await
        .with_source_label("ai")
        .with_schema_policy(SchemaPolicy::ExternalReadOnly);
    let config = || AiProjectionPolicyConfig::new(Arc::new(SwitchableAccess::default()));
    let host_admin =
        AiAdminProjection::install(&mut host, config(), HostEntityPolicy, HostRowPolicy).unwrap();
    let admin = AiAdminProjection::install(&mut ai, config(), HostEntityPolicy, HostRowPolicy)
        .unwrap()
        .with_budget_policies(Arc::new(admin_projections::Grants(1)));
    let user = tenant_principal("admin", "tenant-a");
    let scope = AiScope::new("project", "shared").with_tenant_id("tenant-a");
    let request = |source: &AiAdminProjection| {
        as_principal("{ aiBudgetPolicySummaries { id } }", user.clone())
            .data(source.bind(&user, scope.clone()).unwrap())
    };
    let make = |config| {
        try_schema_builder(RootSetDatabases {
            host: host.clone(),
            ai: ai.clone(),
        })
        .unwrap()
        .data(config)
        .finish()
    };
    let correct = make(admin.clone().for_root_set::<ai::RootSet>());
    ok_json(correct.execute(request(&admin)).await);
    let usage_request = |source: &AiAdminProjection| {
        as_principal("{ aiUsageSummaries { createdAt } }", user.clone())
            .data(source.bind(&user, scope.clone()).unwrap())
    };
    let usage = admin
        .clone()
        .for_root_set::<ai::RootSet>()
        .with_usage_summaries(Arc::new(PersonalUsage));
    // Request data cannot opt a schema into usage, even with the same installation.
    assert!(
        !correct
            .execute(usage_request(&admin).data(usage.clone()))
            .await
            .errors
            .is_empty()
    );
    let usage_schema = make(usage);
    ok_json(usage_schema.execute(usage_request(&admin)).await);
    assert!(
        !usage_schema
            .execute(usage_request(&host_admin))
            .await
            .errors
            .is_empty()
    );
    // Provider profiles are not opted in on this composed schema, so they fail closed.
    assert!(
        !correct
            .execute(
                as_principal("{ aiProviderProfileSummaries { id } }", user.clone())
                    .data(admin.bind(&user, scope.clone()).unwrap())
            )
            .await
            .errors
            .is_empty()
    );
    // A second same-backend composed schema with opposite opt-ins stays independent.
    let mut ai_profiles = migrated_database()
        .await
        .with_source_label("ai")
        .with_schema_policy(SchemaPolicy::ExternalReadOnly);
    let profiles_admin =
        AiAdminProjection::install(&mut ai_profiles, config(), HostEntityPolicy, HostRowPolicy)
            .unwrap()
            .with_provider_profiles(Arc::new(admin_projections::Grants(2)));
    let profiles_schema = try_schema_builder(RootSetDatabases {
        host: host.clone(),
        ai: ai_profiles,
    })
    .unwrap()
    .data(profiles_admin.clone().for_root_set::<ai::RootSet>())
    .finish();
    ok_json(
        profiles_schema
            .execute(
                as_principal("{ aiProviderProfileSummaries { id } }", user.clone())
                    .data(profiles_admin.bind(&user, scope.clone()).unwrap()),
            )
            .await,
    );
    assert!(
        !profiles_schema
            .execute(request(&profiles_admin))
            .await
            .errors
            .is_empty()
    );
    assert!(
        !profiles_schema
            .execute(
                as_principal("{ aiProviderProfileSummaries { id } }", user.clone())
                    .data(admin.bind(&user, scope.clone()).unwrap())
            )
            .await
            .errors
            .is_empty()
    );
    assert!(
        !correct
            .execute(request(&host_admin))
            .await
            .errors
            .is_empty()
    );
    for wrong in [admin.clone(), admin.clone().for_root_set::<host::RootSet>()] {
        assert!(!make(wrong).execute(request(&admin)).await.errors.is_empty());
    }
    let generated = graphql_orm_operation_catalog();
    for operation in generated.operations() {
        assert!(!operation.entity_name().contains("BudgetPolicy"));
        assert!(!operation.entity_name().contains("ProviderProfile"));
        assert!(!operation.entity_name().contains("Usage"));
    }
}

#[tokio::test]
async fn usage_limits_apply_after_session_checks_within_the_personal_window() {
    let mut db = migrated_database().await;
    let caller = tenant_principal("reader", "tenant-1");
    let scope = AiScope::new("project", "usage-window").with_tenant_id("tenant-1");
    let access = Arc::new(SwitchableAccess::default());
    let visible = Uuid::from_u128(1);
    let hidden = Uuid::from_u128(2);
    let oldest = Uuid::from_u128(3);
    for id in [visible, hidden, oldest] {
        session(&db, id, "reader", &scope.id, "active", None).await;
    }
    access.denied_sessions.lock().unwrap().insert(hidden);
    for created in 1..=102 {
        // The newest foreign fact must never displace a personal row.
        // Rows 3..=101 are inaccessible, row 2 is the last candidate.
        let (id, actor) = match created {
            1 => (oldest, "reader"),
            2 => (visible, "reader"),
            102 => (visible, "other"),
            _ => (hidden, "reader"),
        };
        insert(
            &db,
            "graphql_orm_ai_usage_entries",
            &[
                ("id", SqlValue::Uuid(Uuid::new_v4())),
                ("budget_reservation_id", SqlValue::Uuid(Uuid::new_v4())),
                ("principal_kind", SqlValue::String("user".into())),
                ("principal_subject", SqlValue::String(actor.into())),
                ("scope_kind", SqlValue::String(scope.kind.clone())),
                ("scope_id", SqlValue::String(scope.id.clone())),
                ("tenant_id", SqlValue::String("tenant-1".into())),
                ("session_id", SqlValue::Uuid(id)),
                ("created_at", SqlValue::Int(created)),
            ],
        )
        .await;
    }
    let admin = AiAdminProjection::install(
        &mut db,
        AiProjectionPolicyConfig::new(access.clone()),
        HostEntityPolicy,
        HostRowPolicy,
    )
    .unwrap()
    .with_usage_summaries(Arc::new(PersonalUsage));
    let schema = async_graphql::Schema::build(
        AiUsageSummaryQueryRoot,
        async_graphql::EmptyMutation,
        async_graphql::EmptySubscription,
    )
    .data(db)
    .data(admin.clone())
    .finish();
    let request = || {
        as_principal(
            "{ aiUsageSummaries(first: 1) { createdAt } }",
            caller.clone(),
        )
        .data(admin.bind(&caller, scope.clone()).unwrap())
    };
    assert_eq!(
        ok_json(schema.execute(request()).await),
        json!({"aiUsageSummaries": [{"createdAt": 2}]})
    );
    access.denied_sessions.lock().unwrap().insert(visible);
    // No search beyond 100 to fill a short page.
    assert_eq!(
        ok_json(schema.execute(request()).await),
        json!({"aiUsageSummaries": []})
    );
}

/// The crate alone separates tenants: the host policy here allows everything.
#[tokio::test]
async fn tenant_bound_callers_read_only_their_tenant_under_a_permissive_host() {
    let database = migrated_database().await;
    projection_tenants::seed_tenants(&database).await;
    let (wide, tight, access) = projection_tenants::permissive(database.clone());
    projection_tenants::check_reads(
        &host_schema::schema_builder(wide).finish(),
        &host_schema::schema_builder(tight).finish(),
        &database,
        &access,
    )
    .await;
}

#[tokio::test]
async fn composed_schemas_isolate_tenants_under_a_permissive_host() {
    let database = migrated_database().await;
    projection_tenants::seed_tenants(&database).await;
    let ai = database
        .clone()
        .with_schema_policy(SchemaPolicy::ExternalReadOnly)
        .with_source_label("ai");
    let (wide, tight, access) = projection_tenants::permissive(ai);
    let compose = |ai| {
        let host = database.clone().with_source_label("host");
        composed_schema::try_schema_builder(composed_schema::RootSetDatabases { host, ai })
            .unwrap()
            .finish()
    };
    projection_tenants::check_reads(&compose(wide), &compose(tight), &database, &access).await;
}

#[tokio::test]
async fn changed_streams_deliver_only_the_callers_tenant() {
    let mut database = migrated_database().await;
    let writer = database.clone();
    let resolver = projection_tenants::subscribable(&mut database);
    let schema = host_schema::schema_builder(database).finish();
    projection_tenants::check_changed(&schema, &writer, &resolver).await;
}

#[tokio::test]
async fn composed_changed_streams_deliver_only_the_callers_tenant() {
    let (host, mut ai) = composed_handles(Arc::new(SwitchableAccess::default())).await;
    let writer = host.clone();
    let resolver = projection_tenants::subscribable(&mut ai);
    let schema =
        composed_schema::try_schema_builder(composed_schema::RootSetDatabases { host, ai })
            .unwrap()
            .finish();
    projection_tenants::check_changed(&schema, &writer, &resolver).await;
}
