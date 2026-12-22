//! Shared projection rows, request builders and host policies for all three backends.

use super::*;
use agql_auth::{
    AccessTokenMetadata, ApiTokenPrincipal, ApiTokenPrincipalKind, AuthPrincipal, AuthUser,
    SessionContext,
};
use async_graphql::{Context, Request};
use async_trait::async_trait;
use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::auth::AuthSubject;
use graphql_orm::graphql::orm::{
    EntityAccessKind, EntityAccessSurface, EntityPolicy, OrmBackend, OrmSchemaModule,
    ReadVisibility, RowPolicy, SqlDialect, SqlValue, WriteBackend,
};
use graphql_orm::prelude::Database;
use serde_json::{Value, json};
use std::any::Any;
use std::collections::BTreeSet;
use std::sync::Mutex;
use uuid::Uuid;

/// GraphQL name of a camelCase field, argument or root in this build's case.
#[cfg(feature = "sqlite")]
pub(super) fn name(camel: &str) -> String {
    if cfg!(graphql_case_pascal) {
        let mut chars = camel.chars();
        chars.next().map_or_else(String::new, |first| {
            first.to_ascii_uppercase().to_string() + chars.as_str()
        })
    } else {
        camel.to_owned()
    }
}

/// A camelCase query in this build's case: every identifier outside a string
/// literal (except GraphQL syntax keywords) starts with an upper-case letter in
/// the `PascalCase` lane.
pub(super) fn gql(query: &str) -> String {
    if !cfg!(graphql_case_pascal) {
        return query.to_owned();
    }
    let mut converted = String::with_capacity(query.len());
    let mut in_string = false;
    let mut chars = query.char_indices().peekable();
    while let Some((start, ch)) = chars.next() {
        if ch == '"' {
            in_string = !in_string;
            converted.push(ch);
            continue;
        }
        if !in_string && (ch.is_ascii_alphabetic() || ch == '_') {
            let mut end = start + ch.len_utf8();
            while let Some(&(next_idx, next_ch)) = chars.peek() {
                if next_ch.is_ascii_alphanumeric() || next_ch == '_' {
                    end = next_idx + next_ch.len_utf8();
                    chars.next();
                } else {
                    break;
                }
            }
            let token = &query[start..end];
            if matches!(
                token,
                "query"
                    | "mutation"
                    | "subscription"
                    | "fragment"
                    | "on"
                    | "true"
                    | "false"
                    | "null"
            ) {
                converted.push_str(token);
            } else if ch.is_ascii_lowercase() {
                converted.push(ch.to_ascii_uppercase());
                converted.push_str(&token[ch.len_utf8()..]);
            } else {
                converted.push_str(token);
            }
        } else {
            converted.push(ch);
        }
    }
    converted
}

/// A response with camelCase keys, whatever this build's case.
pub(super) fn camel_keys(value: Value) -> Value {
    if !cfg!(graphql_case_pascal) {
        return value;
    }
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| {
                    let mut chars = key.chars();
                    let key = chars.next().map_or_else(String::new, |first| {
                        first.to_ascii_lowercase().to_string() + chars.as_str()
                    });
                    (key, camel_keys(value))
                })
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(camel_keys).collect()),
        other => other,
    }
}

// Fixed row identities.
pub(super) const ALICE_SESSION: Uuid = Uuid::from_u128(0xa1);
pub(super) const ALICE_SECOND_SESSION: Uuid = Uuid::from_u128(0xa2);
pub(super) const ALICE_DELETED_SESSION: Uuid = Uuid::from_u128(0xa3);
pub(super) const ALICE_DELETING_SESSION: Uuid = Uuid::from_u128(0xa4);
pub(super) const BOB_SESSION: Uuid = Uuid::from_u128(0xb1);

pub(super) const ALICE_RUN: Uuid = Uuid::from_u128(0x1a1);
pub(super) const ALICE_DELETED_RUN: Uuid = Uuid::from_u128(0x1a3);
pub(super) const BOB_RUN: Uuid = Uuid::from_u128(0x1b1);

pub(super) const ALICE_MESSAGE: Uuid = Uuid::from_u128(0x2a1);
pub(super) const ALICE_SECOND_MESSAGE: Uuid = Uuid::from_u128(0x2a2);
pub(super) const BOB_MESSAGE: Uuid = Uuid::from_u128(0x2b1);

pub(super) const ALICE_ATTACHMENT: Uuid = Uuid::from_u128(0x3a1);
pub(super) const ALICE_DELETED_ATTACHMENT: Uuid = Uuid::from_u128(0x3a2);
pub(super) const BOB_ATTACHMENT: Uuid = Uuid::from_u128(0x3b1);
/// Owned by bob but recorded against alice's session: neither may read it.
pub(super) const FOREIGN_ATTACHMENT: Uuid = Uuid::from_u128(0x3c1);

pub(super) const ALICE_APPROVAL: Uuid = Uuid::from_u128(0x4a1);
pub(super) const ARCHIVED_APPROVAL: Uuid = Uuid::from_u128(0x4a2);
pub(super) const BOB_APPROVAL: Uuid = Uuid::from_u128(0x4b1);

/// Host access policy with switchable denials.
#[derive(Default)]
pub(super) struct SwitchableAccess {
    pub(super) denied_approvals: Mutex<BTreeSet<Uuid>>,
    pub(super) denied_sessions: Mutex<BTreeSet<Uuid>>,
    pub(super) denied_scopes: Mutex<BTreeSet<String>>,
    pub(super) denied_tenants: Mutex<BTreeSet<String>>,
}

#[async_trait]
impl AiAccessPolicy for SwitchableAccess {
    async fn can_access_scope(
        &self,
        _principal: &AuthPrincipal,
        scope: &AiScope,
        action: AiSessionAction,
    ) -> AiAccessDecision {
        let denied_tenant = scope
            .tenant_id
            .as_ref()
            .is_some_and(|tenant| self.denied_tenants.lock().unwrap().contains(tenant));
        if action == AiSessionAction::Read
            && !denied_tenant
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
pub(super) struct HostEntityPolicy;

impl EntityPolicy<AiOrmBackend> for HostEntityPolicy {
    fn can_access_entity<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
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
pub(super) struct HostRowPolicy;

impl RowPolicy<AiOrmBackend> for HostRowPolicy {
    fn read_visibility<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        Box::pin(async { Ok(ReadVisibility::Unrestricted) })
    }

    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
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
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[async_trait]
impl AiApprovalAccessPolicy for SwitchableAccess {
    async fn can_access_approval(
        &self,
        principal: &AuthPrincipal,
        scope: &AiScope,
        session_id: AiSessionId,
        action: AiApprovalAction,
    ) -> bool {
        assert_eq!(action, AiApprovalAction::Read);
        assert_eq!(scope.kind, "project");
        if let Some(tenant) = principal.tenant_id() {
            assert_eq!(scope.tenant_id.as_deref(), Some(tenant));
        }
        !self
            .denied_approvals
            .lock()
            .unwrap()
            .contains(&session_id.0)
    }

    async fn can_access_bound_approval(
        &self,
        _: &AuthPrincipal,
        _: &AiScope,
        _: AiSessionId,
        _: AiApprovalAction,
        _: &AiApprovalAccessEvidence,
    ) -> bool {
        panic!("a lifecycle read must never open bound evidence")
    }
}

pub(super) fn tenant_principal(subject: &str, tenant: &str) -> AuthPrincipal {
    let AuthPrincipal::User(mut user) = principal(subject) else {
        unreachable!()
    };
    user.token_claims.tenant_id = Some(tenant.to_owned());
    AuthPrincipal::User(user)
}

pub(super) fn principal(subject: &str) -> AuthPrincipal {
    AuthPrincipal::from(
        AuthUser::new(subject.to_owned(), Uuid::new_v4())
            .with_scopes(vec!["ai.chat".to_owned()])
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                ..AccessTokenMetadata::default()
            }),
    )
}

/// An API token principal with the given subject.
pub(super) fn api_token(subject: &str) -> AuthPrincipal {
    AuthPrincipal::ApiToken(
        ApiTokenPrincipal::new(
            Uuid::new_v4(),
            subject.to_owned(),
            ApiTokenPrincipalKind::integration(),
            time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
        )
        .with_audience(None)
        .with_resource(None, None),
    )
}

/// A request carrying both the ORM subject and the given principal.
pub(super) fn as_principal(query: &str, principal: AuthPrincipal) -> Request {
    Request::new(gql(query))
        .data(AuthSubject::new(principal.subject()))
        .data(principal)
}

/// A request carrying both the ORM subject and the agql-auth principal.
pub(super) fn as_caller(query: &str, subject: &str) -> Request {
    as_principal(query, principal(subject))
}

fn text(value: &str) -> SqlValue {
    SqlValue::String(value.to_owned())
}

/// Omit unspecified nullable fields and bind all other values using the
/// destination type. Identifiers come only from the schema module.
pub(super) async fn insert(
    database: &Database<AiOrmBackend>,
    table: &str,
    values: &[(&str, SqlValue)],
) {
    // SQL Server metadata may include a schema and bracket-quoted names.
    let expected = AiOrmBackend::DIALECT.quote_identifier(table);
    let entity = AiSchemaModule
        .entities()
        .iter()
        .find(|entity| {
            let name = entity.table_name.rsplit('.').next().unwrap();
            AiOrmBackend::DIALECT.quote_identifier(name) == expected
        })
        .unwrap_or_else(|| panic!("unknown AI table {table}"));
    let mut names = Vec::new();
    let mut binds = Vec::new();
    for field in entity.fields.iter() {
        let value = match values.iter().find(|(name, _)| *name == field.name) {
            Some((_, value)) => value.clone(),
            None if field.nullable => continue,
            None => match field.sql_type.to_ascii_uppercase().as_str() {
                "BOOL" | "BOOLEAN" | "BIT" => SqlValue::Bool(false),
                "UUID" | "UNIQUEIDENTIFIER" => SqlValue::Uuid(Uuid::nil()),
                "JSON" | "JSONB" => SqlValue::Json(json!({})),
                "REAL" | "FLOAT" | "DOUBLE PRECISION" => SqlValue::Float(0.0),
                ty if ty.contains("INT") => SqlValue::Int(0),
                _ => text("{}"),
            },
        };
        names.push(AiOrmBackend::DIALECT.quote_identifier(field.name));
        binds.push(value);
    }
    for (name, _) in values {
        assert!(
            entity.fields.iter().any(|field| field.name == *name),
            "{table} has no column {name}"
        );
    }
    let placeholders = (1..=binds.len())
        .map(AiOrmBackend::placeholder)
        .collect::<Vec<_>>();
    let sql = format!(
        "INSERT INTO {} ({}) VALUES ({})",
        AiOrmBackend::DIALECT.quote_identifier_path(entity.table_name),
        names.join(", "),
        placeholders.join(", ")
    );
    AiOrmBackend::execute_with_binds(database.pool(), &sql, &binds)
        .await
        .unwrap_or_else(|error| panic!("{sql}: {error}"));
}

pub(super) async fn session(
    database: &Database<AiOrmBackend>,
    id: Uuid,
    owner: &str,
    scope_id: &str,
    state: &str,
    deleted_at: Option<i64>,
) {
    owned_session(
        database, id, "user", owner, "tenant-1", scope_id, state, deleted_at,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn owned_session(
    database: &Database<AiOrmBackend>,
    id: Uuid,
    owner_kind: &str,
    owner: &str,
    tenant: impl Into<Option<&str>>,
    scope_id: &str,
    state: &str,
    deleted_at: Option<i64>,
) {
    insert(
        database,
        "graphql_orm_ai_sessions",
        &[
            ("id", SqlValue::Uuid(id)),
            ("owner_principal_kind", text(owner_kind)),
            ("owner_subject", text(owner)),
            (
                "tenant_id",
                tenant.into().map_or(SqlValue::StringNull, text),
            ),
            ("scope_kind", text("project")),
            ("scope_id", text(scope_id)),
            ("title", text(&format!("{owner} {scope_id}"))),
            ("state", text(state)),
            (
                "last_activity_at",
                SqlValue::Int(i64::from(id.as_u128() as u16)),
            ),
            (
                "deleted_at",
                deleted_at.map_or(SqlValue::IntNull, SqlValue::Int),
            ),
        ],
    )
    .await;
}

async fn run(database: &Database<AiOrmBackend>, id: Uuid, session_id: Uuid, input: Uuid) {
    insert(
        database,
        "graphql_orm_ai_runs",
        &[
            ("id", SqlValue::Uuid(id)),
            ("session_id", SqlValue::Uuid(session_id)),
            ("input_message_id", SqlValue::Uuid(input)),
            (
                "principal_reference",
                SqlValue::Json(json!({"secret":"principal"})),
            ),
            ("state", text("completed")),
            ("lease_owner", text("worker-secret")),
            ("created_at", SqlValue::Int(10)),
        ],
    )
    .await;
}

pub(super) async fn message(
    database: &Database<AiOrmBackend>,
    id: Uuid,
    session_id: Uuid,
    run_id: Option<Uuid>,
    sequence: i64,
) {
    insert(
        database,
        "graphql_orm_ai_messages",
        &[
            ("id", SqlValue::Uuid(id)),
            ("session_id", SqlValue::Uuid(session_id)),
            ("sequence", SqlValue::Int(sequence)),
            ("message_role", text("user")),
            ("author_principal_kind", text("user")),
            ("author_subject", text("author-secret")),
            ("content_hash", text("hash-secret")),
            ("run_id", run_id.map_or(SqlValue::UuidNull, SqlValue::Uuid)),
            (
                "protected_preview",
                SqlValue::Json(json!({"ciphertext":"secret"})),
            ),
            ("block_count", SqlValue::Int(1)),
            ("completion_state", text("complete")),
            ("created_at", SqlValue::Int(sequence)),
        ],
    )
    .await;
}

async fn attachment(
    database: &Database<AiOrmBackend>,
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
            ("id", SqlValue::Uuid(id)),
            ("owner_principal_kind", text("user")),
            ("owner_subject", text(owner)),
            ("session_id", SqlValue::Uuid(session_id)),
            (
                "message_id",
                message_id.map_or(SqlValue::UuidNull, SqlValue::Uuid),
            ),
            ("blob_reference", text("blob-secret")),
            ("upload_token_hash", text("token-secret")),
            ("sha256", text("digest-secret")),
            ("safe_filename", text("notes.txt")),
            ("quarantine_state", text("released")),
            ("scan_state", text("clean")),
            ("processing_state", text("ready")),
            ("created_at", SqlValue::Int(20)),
            (
                "deleted_at",
                deleted_at.map_or(SqlValue::IntNull, SqlValue::Int),
            ),
        ],
    )
    .await;
}

pub(super) async fn approval(
    database: &Database<AiOrmBackend>,
    id: Uuid,
    session_id: Uuid,
    created_at: i64,
) {
    insert(
        database,
        "graphql_orm_ai_approvals",
        &[
            ("id", SqlValue::Uuid(id)),
            ("session_id", SqlValue::Uuid(session_id)),
            (
                "tool_call_id",
                SqlValue::Uuid(Uuid::from_u128(id.as_u128() + 0x10000)),
            ),
            ("state", text("pending")),
            ("created_at", SqlValue::Int(created_at)),
            ("expires_at", SqlValue::Int(100)),
            ("approver_subject", text("approver-secret")),
            (
                "protected_action_preview",
                SqlValue::Json(json!({"ciphertext":"secret"})),
            ),
            (
                "protected_resource_bindings",
                SqlValue::Json(json!({"ciphertext":"secret"})),
            ),
        ],
    )
    .await;
}

pub(super) async fn seed(database: &Database<AiOrmBackend>) {
    session(database, ALICE_SESSION, "alice", "p1", "active", None).await;
    session(
        database,
        ALICE_SECOND_SESSION,
        "alice",
        "p2",
        "archived",
        None,
    )
    .await;
    session(
        database,
        ALICE_DELETED_SESSION,
        "alice",
        "p1",
        "active",
        Some(5),
    )
    .await;
    session(
        database,
        ALICE_DELETING_SESSION,
        "alice",
        "p1",
        "deleting",
        None,
    )
    .await;
    session(database, BOB_SESSION, "bob", "p1", "active", None).await;

    run(database, ALICE_RUN, ALICE_SESSION, ALICE_MESSAGE).await;
    run(
        database,
        ALICE_DELETED_RUN,
        ALICE_DELETED_SESSION,
        ALICE_MESSAGE,
    )
    .await;
    run(database, BOB_RUN, BOB_SESSION, BOB_MESSAGE).await;

    message(database, ALICE_MESSAGE, ALICE_SESSION, Some(ALICE_RUN), 1).await;
    message(
        database,
        ALICE_SECOND_MESSAGE,
        ALICE_SECOND_SESSION,
        None,
        2,
    )
    .await;
    message(database, BOB_MESSAGE, BOB_SESSION, Some(BOB_RUN), 3).await;

    attachment(
        database,
        ALICE_ATTACHMENT,
        "alice",
        ALICE_SESSION,
        Some(ALICE_MESSAGE),
        None,
    )
    .await;
    attachment(
        database,
        ALICE_DELETED_ATTACHMENT,
        "alice",
        ALICE_SESSION,
        Some(ALICE_MESSAGE),
        Some(7),
    )
    .await;
    attachment(database, BOB_ATTACHMENT, "bob", BOB_SESSION, None, None).await;
    attachment(
        database,
        FOREIGN_ATTACHMENT,
        "bob",
        ALICE_SESSION,
        Some(ALICE_MESSAGE),
        None,
    )
    .await;

    approval(database, ALICE_APPROVAL, ALICE_SESSION, 10).await;
    approval(database, ARCHIVED_APPROVAL, ALICE_SECOND_SESSION, 20).await;
    approval(database, BOB_APPROVAL, BOB_SESSION, 30).await;
    approval(database, Uuid::from_u128(0x4a3), ALICE_DELETED_SESSION, 40).await;
    approval(database, Uuid::from_u128(0x4a4), ALICE_DELETING_SESSION, 50).await;
}

pub(super) fn ok_json(response: async_graphql::Response) -> Value {
    assert!(
        response.errors.is_empty(),
        "unexpected errors: {:?}",
        response.errors
    );
    camel_keys(response.data.into_json().unwrap())
}

pub(super) fn ids(connection: &Value) -> BTreeSet<Uuid> {
    connection["edges"]
        .as_array()
        .unwrap_or_else(|| panic!("not a connection: {connection}"))
        .iter()
        .map(|edge| Uuid::parse_str(edge["node"]["id"].as_str().unwrap()).unwrap())
        .collect()
}

pub(super) fn set(ids: &[Uuid]) -> BTreeSet<Uuid> {
    ids.iter().copied().collect()
}

pub(super) const PAGE: &str = "page: { limit: 50 }";

/// Rows ordered before the readable approvals must stay out of the scan
/// even with a budget of four candidates. Exercise both SQL restrictions.
pub(super) async fn seed_scan_pressure(database: &Database<AiOrmBackend>) {
    for index in 0..8 {
        let id = Uuid::from_u128(0xf000 + index);
        let (owner, tenant) = if index < 4 {
            ("mallory", "tenant-1")
        } else {
            ("alice", "tenant-2")
        };
        owned_session(database, id, "user", owner, tenant, "p1", "active", None).await;
        approval(database, Uuid::from_u128(0xe000 + index), id, 1).await;
    }
}

/// Exercise the same lifecycle and revocation decisions on single and composed schemas.
pub(super) async fn check_approvals(
    schema: &impl async_graphql::Executor,
    access: &SwitchableAccess,
) {
    let query = format!(
        r#"{{
        aiApprovalSummaries(page: {{ limit: 50 }}) {{
            edges {{ node {{ id }} }}
            pageInfo {{ totalCount }}
        }}
        aiApprovalSummary(id: "{ALICE_APPROVAL}") {{
            id sessionId toolCallId state createdAt expiresAt decidedAt consumedAt payloadPurgedAt
            session {{ id }}
        }}
        aiSessionSummary(id: "{ALICE_SESSION}") {{
            approvals {{ edges {{ node {{ id }} }} pageInfo {{ totalCount }} }}
        }}
    }}"#
    );
    let read = async |principal| ok_json(schema.execute(as_principal(&query, principal)).await);
    let alice = read(principal("alice")).await;
    assert_eq!(
        ids(&alice["aiApprovalSummaries"]),
        set(&[ALICE_APPROVAL, ARCHIVED_APPROVAL])
    );
    assert_eq!(alice["aiApprovalSummaries"]["pageInfo"]["totalCount"], 2);
    // The stored pending state survives the expiry timestamp.
    assert_eq!(
        alice["aiApprovalSummary"],
        json!({
            "id": ALICE_APPROVAL, "sessionId": ALICE_SESSION, "toolCallId": Uuid::from_u128(0x104a1),
            "state": "pending", "createdAt": 10, "expiresAt": 100, "decidedAt": null,
            "consumedAt": null, "payloadPurgedAt": null, "session": {"id": ALICE_SESSION}
        })
    );
    let nested = &alice["aiSessionSummary"]["approvals"];
    assert_eq!(ids(nested), set(&[ALICE_APPROVAL]));
    assert_eq!(nested["pageInfo"]["totalCount"], 1);

    let bob = read(principal("bob")).await;
    assert_eq!(ids(&bob["aiApprovalSummaries"]), set(&[BOB_APPROVAL]));
    assert!(bob["aiApprovalSummary"].is_null());
    assert!(bob["aiSessionSummary"].is_null());
    for other in [
        api_token("alice"),
        principal("ALICE"),
        tenant_principal("alice", "tenant-2"),
    ] {
        let denied = read(other).await;
        assert!(ids(&denied["aiApprovalSummaries"]).is_empty());
        assert_eq!(denied["aiApprovalSummaries"]["pageInfo"]["totalCount"], 0);
        assert!(denied["aiApprovalSummary"].is_null());
        // The session itself is absent too, including for its own subject
        // under another tenant claim.
        assert!(denied["aiSessionSummary"].is_null());
    }

    access
        .denied_approvals
        .lock()
        .unwrap()
        .insert(ALICE_SESSION);
    let revoked = read(principal("alice")).await;
    assert_eq!(
        ids(&revoked["aiApprovalSummaries"]),
        set(&[ARCHIVED_APPROVAL])
    );
    assert_eq!(revoked["aiApprovalSummaries"]["pageInfo"]["totalCount"], 1);
    assert!(revoked["aiApprovalSummary"].is_null());
    let nested = &revoked["aiSessionSummary"]["approvals"];
    assert!(ids(nested).is_empty());
    assert_eq!(nested["pageInfo"]["totalCount"], 0);
    access.denied_approvals.lock().unwrap().clear();

    access.denied_sessions.lock().unwrap().insert(ALICE_SESSION);
    let revoked = read(principal("alice")).await;
    assert_eq!(
        ids(&revoked["aiApprovalSummaries"]),
        set(&[ARCHIVED_APPROVAL])
    );
    assert!(revoked["aiApprovalSummary"].is_null());
    assert!(revoked["aiSessionSummary"].is_null());
    access.denied_sessions.lock().unwrap().clear();

    access.denied_scopes.lock().unwrap().insert("p1".to_owned());
    let revoked = read(principal("alice")).await;
    assert_eq!(
        ids(&revoked["aiApprovalSummaries"]),
        set(&[ARCHIVED_APPROVAL])
    );
    assert!(revoked["aiApprovalSummary"].is_null());
    access.denied_scopes.lock().unwrap().clear();
}

pub(super) async fn check_scan_budget(schema: &impl async_graphql::Executor) {
    let query = format!("{{ aiApprovalSummaries({PAGE}) {{ edges {{ node {{ id }} }} }} }}");
    let visible = ok_json(
        schema
            .execute(as_principal(&query, tenant_principal("alice", "tenant-1")))
            .await,
    );
    assert_eq!(
        ids(&visible["aiApprovalSummaries"]),
        set(&[ALICE_APPROVAL, ARCHIVED_APPROVAL])
    );
}
