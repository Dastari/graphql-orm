//! Read-only projection entities over the AI-owned session tables.
//!
//! Each entity names an existing AI table and maps an explicit allowlist of
//! safe columns. Owner, tenant and deletion columns are mapped only as
//! `private` fields: the row policy compares them in SQL, and they never
//! appear in GraphQL output, filters, ordering, aggregates or catalogues.
//! Every other custody column (protected content, credential and upload
//! hashes, storage references, principal snapshots, lease, fencing and
//! checkpoint state) is not mapped at all, so it is never selected.
//!
//! Per entity: sessions map identity, scope, title, lifecycle state and
//! activity times; runs map identity, session, input message, state and
//! times (no principal reference, lease, attempt, fencing, checkpoint,
//! recovery or execution-selection column); messages map identity, order,
//! role, run link, block count and completion state (no protected content or
//! preview, content hash, author principal snapshot, client idempotency key
//! or provider identity); attachments map the same safe metadata as
//! [`crate::AiAttachmentView`] (no storage or quarantine reference, content or
//! upload-token hash, cleanup lease or scanner internals). Approvals map only
//! identity, session, tool call and lifecycle metadata. The struct doc
//! comments become GraphQL descriptions, so they stay short and
//! client-facing.
//!
//! Private fields also skip `serde` serialization, so a serialized
//! projection never carries owner, tenant or deletion columns.
//!
//! The entities declare `schema_policy = "external_read_only"`, no backup,
//! no generated mutations and companion-backed `Changed` subscriptions. They are
//! not part of [`crate::AiSchemaModule`], which remains the only owner of the
//! tables, so the AI schema module version and fingerprint are unchanged.

// Generated input, connection and repository items carry no rustdoc.
#![allow(missing_docs)]

use async_graphql::SimpleObject;
use graphql_orm::prelude::*;

/// Entity-level read policy key every projection declares.
///
/// [`crate::AiProjectionPolicy`] answers this key. With no entity or row
/// provider installed, a declared key fails closed with
/// `AUTHORIZATION_MISCONFIGURED` under the default authorization mode.
pub const AI_PROJECTION_READ_POLICY: &str = "graphql_orm_ai.projection.read";

/// Read-only summary of an AI session owned by the caller: its scope, title,
/// lifecycle state and activity times.
#[graphql_orm::graphql_policy_object]
#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
#[graphql(complex)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_sessions",
        plural = "AiSessionSummaries",
        default_sort = "last_activity_at DESC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_sessions",
        plural = "AiSessionSummaries",
        default_sort = "last_activity_at DESC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_sessions",
        plural = "AiSessionSummaries",
        default_sort = "last_activity_at DESC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false,
        exact_string_filters = true
    )
)]
pub struct AiSessionSummary {
    /// Session ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Owning principal class; row-policy input only.
    #[graphql(skip)]
    #[graphql_orm(private)]
    #[serde(skip_serializing, default)]
    pub owner_principal_kind: String,
    /// Owning principal subject; row-policy input only.
    #[graphql(skip)]
    #[graphql_orm(private)]
    #[serde(skip_serializing, default)]
    pub owner_subject: String,
    /// Optional tenant of the session scope; row-policy input only.
    #[graphql(skip)]
    #[graphql_orm(private)]
    #[serde(skip_serializing, default)]
    pub tenant_id: Option<String>,
    /// Scope kind.
    #[filterable(type = "string")]
    pub scope_kind: String,
    /// Scope ID.
    #[filterable(type = "string")]
    pub scope_id: String,
    /// User-visible title.
    pub title: String,
    /// Lifecycle state (`active` or `archived`; other states are hidden).
    #[filterable(type = "string")]
    pub state: String,
    /// Last activity timestamp in Unix seconds.
    #[sortable]
    pub last_activity_at: i64,
    /// Archive timestamp in Unix seconds.
    pub archived_at: Option<i64>,
    /// Deletion timestamp; row-policy input only.
    #[graphql(skip)]
    #[graphql_orm(private)]
    #[serde(skip_serializing, default)]
    pub deleted_at: Option<i64>,
    /// Runs of this session the caller may read.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiRunSummary",
        from = "id",
        to = "session_id",
        multiple,
        emit_fk = false
    )]
    pub runs: Vec<AiRunSummary>,
    /// Messages of this session the caller may read.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiMessageSummary",
        from = "id",
        to = "session_id",
        multiple,
        emit_fk = false
    )]
    pub messages: Vec<AiMessageSummary>,
    /// Attachments of this session the caller may read.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiAttachmentSummary",
        from = "id",
        to = "session_id",
        multiple,
        emit_fk = false
    )]
    pub attachments: Vec<AiAttachmentSummary>,
    /// Approvals of this session the caller may read.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiApprovalSummary",
        from = "id",
        to = "session_id",
        multiple,
        emit_fk = false
    )]
    pub approvals: Vec<AiApprovalSummary>,
}

/// Read-only summary of an AI run in a session owned by the caller: its input
/// message, lifecycle state and times.
#[graphql_orm::graphql_policy_object]
#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
#[graphql(complex)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_runs",
        plural = "AiRunSummaries",
        default_sort = "created_at ASC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_runs",
        plural = "AiRunSummaries",
        default_sort = "created_at ASC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_runs",
        plural = "AiRunSummaries",
        default_sort = "created_at ASC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false,
        exact_string_filters = true
    )
)]
pub struct AiRunSummary {
    /// Run ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Owning session.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// User message that started the run.
    pub input_message_id: graphql_orm::uuid::Uuid,
    /// Run lifecycle state.
    #[filterable(type = "string")]
    pub state: String,
    /// Cancellation request time in Unix seconds, when requested.
    pub cancellation_requested_at: Option<i64>,
    /// Creation time in Unix seconds.
    #[sortable]
    pub created_at: i64,
    /// The session this run belongs to, when the caller may read it.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiSessionSummary",
        from = "session_id",
        to = "id",
        propagate_change = "up",
        propagate_change_action = "updated",
        emit_fk = false
    )]
    pub session: Option<AiSessionSummary>,
    /// Messages produced by this run that the caller may read.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiMessageSummary",
        from = "id",
        to = "run_id",
        multiple,
        emit_fk = false
    )]
    pub messages: Vec<AiMessageSummary>,
}

/// Read-only summary of an AI message in a session owned by the caller: its
/// order, role, run, block count and completion state, without its content.
#[graphql_orm::graphql_policy_object]
#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
#[graphql(complex)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_messages",
        plural = "AiMessageSummaries",
        default_sort = "sequence ASC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_messages",
        plural = "AiMessageSummaries",
        default_sort = "sequence ASC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_messages",
        plural = "AiMessageSummaries",
        default_sort = "sequence ASC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false,
        exact_string_filters = true
    )
)]
pub struct AiMessageSummary {
    /// Message ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Owning session.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Durable message order within the session.
    #[sortable]
    pub sequence: i64,
    /// Message role.
    #[filterable(type = "string")]
    pub message_role: String,
    /// Run that produced or consumed the message, when linked.
    #[filterable(type = "uuid")]
    pub run_id: Option<graphql_orm::uuid::Uuid>,
    /// Number of content blocks.
    pub block_count: i64,
    /// Completion state.
    pub completion_state: String,
    /// Creation time in Unix seconds.
    #[sortable]
    pub created_at: i64,
    /// Finalization time in Unix seconds.
    pub finalized_at: Option<i64>,
    /// Time retention purged the protected content, when purged.
    pub content_purged_at: Option<i64>,
    /// The session this message belongs to, when the caller may read it.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiSessionSummary",
        from = "session_id",
        to = "id",
        propagate_change = "up",
        propagate_change_action = "updated",
        emit_fk = false
    )]
    pub session: Option<AiSessionSummary>,
    /// The linked run, when present and readable by the caller.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiRunSummary",
        from = "run_id",
        to = "id",
        propagate_change = "up",
        propagate_change_action = "updated",
        emit_fk = false
    )]
    pub run: Option<AiRunSummary>,
    /// Attachments linked to this message that the caller may read.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiAttachmentSummary",
        from = "id",
        to = "message_id",
        multiple,
        emit_fk = false
    )]
    pub attachments: Vec<AiAttachmentSummary>,
}

/// Read-only metadata of an AI attachment owned by the caller: its display
/// filename, media types, sizes and scan state.
#[graphql_orm::graphql_policy_object]
#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
#[graphql(complex)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_attachments",
        plural = "AiAttachmentSummaries",
        default_sort = "created_at DESC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_attachments",
        plural = "AiAttachmentSummaries",
        default_sort = "created_at DESC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_attachments",
        plural = "AiAttachmentSummaries",
        default_sort = "created_at DESC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false,
        exact_string_filters = true
    )
)]
pub struct AiAttachmentSummary {
    /// Attachment ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Owning principal class; row-policy input only.
    #[graphql(skip)]
    #[graphql_orm(private)]
    #[serde(skip_serializing, default)]
    pub owner_principal_kind: String,
    /// Owning principal subject; row-policy input only.
    #[graphql(skip)]
    #[graphql_orm(private)]
    #[serde(skip_serializing, default)]
    pub owner_subject: String,
    /// Owning session.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Message linked after ordinary message creation, when present.
    #[filterable(type = "uuid")]
    pub message_id: Option<graphql_orm::uuid::Uuid>,
    /// Sanitized display filename; never a storage path.
    pub safe_filename: String,
    /// Caller-declared MIME metadata, when supplied.
    pub declared_mime: Option<String>,
    /// Scanner-detected MIME, when scanning completed.
    pub detected_mime: Option<String>,
    /// Expected upload bytes bound into the upload ticket.
    pub expected_byte_count: Option<i64>,
    /// Verified stored bytes, when the upload completed.
    pub byte_count: Option<i64>,
    /// Quarantine state.
    #[filterable(type = "string")]
    pub quarantine_state: String,
    /// Scan state.
    pub scan_state: String,
    /// Stable redacted rejection code, when rejected.
    pub rejection_code: Option<String>,
    /// Creation time in Unix seconds.
    #[sortable]
    pub created_at: i64,
    /// Release time in Unix seconds.
    pub finalized_at: Option<i64>,
    /// Deletion timestamp; row-policy input only.
    #[graphql(skip)]
    #[graphql_orm(private)]
    #[serde(skip_serializing, default)]
    pub deleted_at: Option<i64>,
    /// The session this attachment belongs to, when the caller may read it.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiSessionSummary",
        from = "session_id",
        to = "id",
        propagate_change = "up",
        propagate_change_action = "updated",
        emit_fk = false
    )]
    pub session: Option<AiSessionSummary>,
    /// The linked message, when present and readable by the caller.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiMessageSummary",
        from = "message_id",
        to = "id",
        emit_fk = false
    )]
    pub message: Option<AiMessageSummary>,
}

/// Read-only lifecycle of a tool approval in a session owned by the caller.
#[graphql_orm::graphql_policy_object]
#[derive(
    GraphQLEntity,
    GraphQLOperations,
    GraphQLRelations,
    SimpleObject,
    serde::Serialize,
    serde::Deserialize,
    Clone,
    Debug,
    PartialEq,
)]
#[graphql(complex)]
#[cfg_attr(graphql_case_pascal, graphql(rename_fields = "PascalCase"))]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_approvals",
        plural = "AiApprovalSummaries",
        default_sort = "created_at ASC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_approvals",
        plural = "AiApprovalSummaries",
        default_sort = "created_at ASC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_approvals",
        plural = "AiApprovalSummaries",
        default_sort = "created_at ASC",
        schema_policy = "external_read_only",
        read_policy = "graphql_orm_ai.projection.read",
        mutations = false,
        subscriptions = true,
        changed_source = "companion",
        backup = false,
        exact_string_filters = true
    )
)]
pub struct AiApprovalSummary {
    /// Approval ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Parent session ID.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Tool call ID.
    pub tool_call_id: graphql_orm::uuid::Uuid,
    /// Stored state. Compare the expiry timestamp to the current time even for pending or approved rows.
    #[filterable(type = "string")]
    pub state: String,
    /// Creation timestamp in Unix seconds.
    #[sortable]
    pub created_at: i64,
    /// Expiry timestamp in Unix seconds.
    pub expires_at: i64,
    /// Decision timestamp in Unix seconds.
    pub decided_at: Option<i64>,
    /// Consumption timestamp in Unix seconds.
    pub consumed_at: Option<i64>,
    /// Payload purge timestamp in Unix seconds.
    pub payload_purged_at: Option<i64>,
    /// Session containing the approval.
    #[graphql(skip)]
    #[serde(default)]
    #[relation(
        target = "AiSessionSummary",
        from = "session_id",
        to = "id",
        propagate_change = "up",
        propagate_change_action = "updated",
        emit_fk = false
    )]
    pub session: Option<AiSessionSummary>,
}
