//! Message, block, attachment, artifact, and context-checkpoint persistence records.

use graphql_orm::prelude::*;

/// Bounded message metadata; large content lives in block rows.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_messages",
        changed_companions = [crate::projections::AiMessageSummary],
        plural = "GraphqlOrmAiMessages",
        default_sort = "sequence ASC",
        keyset = "sequence asc, id asc",
        unique_index = "session_id, client_message_id"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_messages",
        changed_companions = [crate::projections::AiMessageSummary],
        plural = "GraphqlOrmAiMessages",
        default_sort = "sequence ASC",
        keyset = "sequence asc, id asc",
        unique_index = "session_id, client_message_id"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_messages",
        changed_companions = [crate::projections::AiMessageSummary],
        plural = "GraphqlOrmAiMessages",
        default_sort = "sequence ASC",
        keyset = "sequence asc, id asc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
#[cfg_attr(feature = "_mssql", graphql_orm(conditional_index(
    name = "idx_graphql_orm_ai_messages_session_id_client_message_id",
    columns = ["session_id", "client_message_id"],
    unique = true,
    predicate_field = "client_message_id",
    predicate_not_null = true
)))]
pub(crate) struct AiMessageRecord {
    /// Message ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Session ID.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Stable per-session message order.
    #[filterable(type = "number")]
    #[sortable]
    pub sequence: i64,
    /// User/assistant/tool/system role.
    #[filterable(type = "string")]
    pub message_role: String,
    /// Safe author principal class.
    pub author_principal_kind: Option<String>,
    /// Safe author subject.
    pub author_subject: Option<String>,
    /// Client idempotency reference for user messages.
    #[filterable(type = "uuid")]
    pub client_message_id: Option<graphql_orm::uuid::Uuid>,
    /// Hash binding the idempotency reference to text and attachment IDs.
    pub content_hash: Option<String>,
    /// Producing run.
    #[filterable(type = "uuid")]
    pub run_id: Option<graphql_orm::uuid::Uuid>,
    /// Provider kind/model metadata.
    pub provider_kind: Option<String>,
    /// Provider model metadata.
    pub provider_model: Option<String>,
    /// Protected bounded preview envelope.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_preview: Option<serde_json::Value>,
    /// Number of separately windowed content blocks.
    pub block_count: i64,
    /// Completion state.
    pub completion_state: String,
    /// Created timestamp.
    pub created_at: i64,
    /// Finalized timestamp.
    pub finalized_at: Option<i64>,
    /// Timestamp at which protected preview and block content were removed by
    /// the trusted retention worker.
    #[filterable(type = "number")]
    pub content_purged_at: Option<i64>,
    /// CAS version used to serialize retention with any future message
    /// metadata maintenance.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Windowable content block capped by runtime policy.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_message_blocks",
        plural = "GraphqlOrmAiMessageBlocks",
        default_sort = "block_index ASC",
        keyset = "block_index asc, id asc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_message_blocks",
        plural = "GraphqlOrmAiMessageBlocks",
        default_sort = "block_index ASC",
        keyset = "block_index asc, id asc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_message_blocks",
        plural = "GraphqlOrmAiMessageBlocks",
        default_sort = "block_index ASC",
        keyset = "block_index asc, id asc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiMessageBlockRecord {
    /// Block ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Parent message.
    #[filterable(type = "uuid")]
    pub message_id: graphql_orm::uuid::Uuid,
    /// Stable block order.
    #[filterable(type = "number")]
    #[sortable]
    pub block_index: i64,
    /// Text/json/tool/citation block kind.
    pub block_kind: String,
    /// Protected/ciphertext content envelope.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_content: serde_json::Value,
    /// Original uncompressed byte count.
    pub byte_count: i64,
    /// Original line count.
    pub line_count: i64,
    /// Created timestamp.
    pub created_at: i64,
}

/// Quarantined/final attachment metadata; blob keys remain opaque.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_attachments",
        changed_companions = [crate::projections::AiAttachmentSummary],
        plural = "GraphqlOrmAiAttachments",
        default_sort = "created_at DESC",
        keyset = "created_at desc, id desc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_attachments",
        changed_companions = [crate::projections::AiAttachmentSummary],
        plural = "GraphqlOrmAiAttachments",
        default_sort = "created_at DESC",
        keyset = "created_at desc, id desc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_attachments",
        changed_companions = [crate::projections::AiAttachmentSummary],
        plural = "GraphqlOrmAiAttachments",
        default_sort = "created_at DESC",
        keyset = "created_at desc, id desc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiAttachmentRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "string")]
    pub owner_principal_kind: String,
    #[filterable(type = "string")]
    pub owner_subject: String,
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub message_id: Option<graphql_orm::uuid::Uuid>,
    /// Storage-provider opaque reference, never a user-controlled path.
    pub blob_reference: Option<String>,
    /// Pending quarantine object reference, never exposed to clients/models.
    #[backup(redact)]
    pub quarantine_blob_reference: Option<String>,
    pub safe_filename: String,
    pub declared_mime: Option<String>,
    pub detected_mime: Option<String>,
    pub expected_byte_count: Option<i64>,
    pub byte_count: Option<i64>,
    pub sha256: Option<String>,
    /// SHA-256 of the one-time upload capability; never the capability itself.
    #[backup(redact)]
    pub upload_token_hash: Option<String>,
    pub upload_expires_at: Option<i64>,
    #[filterable(type = "string")]
    pub quarantine_state: String,
    pub scan_state: String,
    #[filterable(type = "string")]
    pub processing_state: String,
    /// Deadline after which an interrupted upload/scanner may be reclaimed.
    pub processing_expires_at: Option<i64>,
    /// Monotonic maintenance claim generation.
    pub cleanup_generation: Option<i64>,
    /// Deadline after which another cleanup worker may reclaim the row.
    pub cleanup_lease_expires_at: Option<i64>,
    /// Failed cleanup attempts used for bounded retry backoff.
    pub cleanup_retry_count: Option<i64>,
    /// Earliest retry time after an ambiguous storage operation.
    pub cleanup_next_attempt_at: Option<i64>,
    pub scanner_version: Option<String>,
    pub acceptance_policy_version: Option<String>,
    pub rejection_code: Option<String>,
    #[sortable]
    pub created_at: i64,
    pub finalized_at: Option<i64>,
    #[filterable(type = "number")]
    pub deleted_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Derived OCR, thumbnail, transcript, extracted text, or provider-file data.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_attachment_artifacts",
        plural = "GraphqlOrmAiAttachmentArtifacts",
        default_sort = "created_at ASC, id ASC",
        keyset = "created_at asc, id asc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_attachment_artifacts",
        plural = "GraphqlOrmAiAttachmentArtifacts",
        default_sort = "created_at ASC, id ASC",
        keyset = "created_at asc, id asc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_attachment_artifacts",
        plural = "GraphqlOrmAiAttachmentArtifacts",
        default_sort = "created_at ASC, id ASC",
        keyset = "created_at asc, id asc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiAttachmentArtifactRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub attachment_id: graphql_orm::uuid::Uuid,
    pub artifact_kind: String,
    pub blob_reference: Option<String>,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_content: Option<serde_json::Value>,
    pub detected_mime: Option<String>,
    pub byte_count: i64,
    pub sha256: Option<String>,
    /// Exact provider family owning `provider_reference`, when present.
    pub provider_kind: Option<String>,
    /// Exact logical provider profile owning `provider_reference`.
    pub provider_profile_id: Option<String>,
    #[backup(redact)]
    pub provider_reference: Option<String>,
    pub provider_expires_at: Option<i64>,
    /// Persisted intent written before an exact provider deletion request.
    pub provider_delete_requested_at: Option<i64>,
    /// Number of durable provider deletion intents, including interrupted calls.
    pub provider_delete_attempts: Option<i64>,
    /// Private retention state; absent means the artifact remains active.
    #[filterable(type = "string")]
    pub cleanup_state: Option<String>,
    /// Monotonic maintenance claim generation.
    pub cleanup_generation: Option<i64>,
    /// Deadline after which another artifact worker may reclaim the row.
    pub cleanup_lease_expires_at: Option<i64>,
    /// Failed exact-reference cleanup attempts used for bounded backoff.
    pub cleanup_retry_count: Option<i64>,
    /// Earliest retry time after ambiguous local or provider deletion.
    pub cleanup_next_attempt_at: Option<i64>,
    #[sortable]
    pub created_at: i64,
    pub deleted_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Protected compacted context through a stable session sequence.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_context_checkpoints",
        plural = "GraphqlOrmAiContextCheckpoints",
        default_sort = "through_sequence DESC",
        keyset = "through_sequence desc, id desc",
        // One checkpoint per compacted session position.
    unique_index = "session_id, through_sequence"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_context_checkpoints",
        plural = "GraphqlOrmAiContextCheckpoints",
        default_sort = "through_sequence DESC",
        keyset = "through_sequence desc, id desc",
        // One checkpoint per compacted session position.
    unique_index = "session_id, through_sequence"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_context_checkpoints",
        plural = "GraphqlOrmAiContextCheckpoints",
        default_sort = "through_sequence DESC",
        keyset = "through_sequence desc, id desc",
        // One checkpoint per compacted session position.
    unique_index = "session_id, through_sequence",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiContextCheckpointRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    #[sortable]
    pub through_sequence: i64,
    pub source_hash: String,
    pub token_estimate: i64,
    pub provider_kind: String,
    pub provider_model: String,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_summary: serde_json::Value,
    pub invalidated_at: Option<i64>,
    pub created_at: i64,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}
