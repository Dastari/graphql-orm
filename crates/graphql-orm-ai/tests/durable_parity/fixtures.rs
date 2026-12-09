//! Entity fixtures for seeding rows and reproducing historical schemas.

use graphql_orm::prelude::{GraphQLEntity, GraphQLOperations};

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        table = "graphql_orm_ai_sessions",
        plural = "PostgresRestoreAttachmentSeedSessions",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        table = "graphql_orm_ai_sessions",
        plural = "PostgresRestoreAttachmentSeedSessions",
        default_sort = "id ASC",
        schema_policy = "external_writable"
    )
)]
pub(super) struct PostgresRestoreAttachmentSessionSeed {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    #[sortable]
    id: graphql_orm::uuid::Uuid,
    owner_principal_kind: String,
    owner_subject: String,
    tenant_id: Option<String>,
    scope_kind: String,
    scope_id: String,
    title: String,
    state: String,
    stream_head: i64,
    message_head: i64,
    last_activity_at: i64,
    archived_at: Option<i64>,
    deleted_at: Option<i64>,
}

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        table = "graphql_orm_ai_attachments",
        plural = "PostgresRestoreAttachmentSeeds",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        table = "graphql_orm_ai_attachments",
        plural = "PostgresRestoreAttachmentSeeds",
        default_sort = "id ASC",
        schema_policy = "external_writable"
    )
)]
pub(super) struct PostgresRestoreAttachmentSeed {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    #[sortable]
    id: graphql_orm::uuid::Uuid,
    owner_principal_kind: String,
    owner_subject: String,
    session_id: graphql_orm::uuid::Uuid,
    blob_reference: Option<String>,
    safe_filename: String,
    declared_mime: Option<String>,
    detected_mime: Option<String>,
    expected_byte_count: Option<i64>,
    byte_count: Option<i64>,
    sha256: Option<String>,
    upload_expires_at: Option<i64>,
    quarantine_state: String,
    scan_state: String,
    processing_state: String,
    scanner_version: Option<String>,
    acceptance_policy_version: Option<String>,
    finalized_at: Option<i64>,
}

#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        table = "graphql_orm_ai_attachment_artifacts",
        plural = "PostgresRestoreAttachmentArtifactSeeds",
        default_sort = "id ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        table = "graphql_orm_ai_attachment_artifacts",
        plural = "PostgresRestoreAttachmentArtifactSeeds",
        default_sort = "id ASC",
        schema_policy = "external_writable"
    )
)]
pub(super) struct PostgresRestoreAttachmentArtifactSeed {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    #[sortable]
    id: graphql_orm::uuid::Uuid,
    attachment_id: graphql_orm::uuid::Uuid,
    artifact_kind: String,
    blob_reference: Option<String>,
    detected_mime: Option<String>,
    byte_count: i64,
    sha256: Option<String>,
}

#[cfg(feature = "postgres")]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        table = "graphql_orm_ai_provider_background_submissions",
        plural = "LegacyGraphqlOrmAiProviderBackgroundSubmissions",
        default_sort = "created_at ASC"
    )
)]
pub(super) struct LegacyProviderBackgroundSubmissionRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    id: graphql_orm::uuid::Uuid,
    #[unique]
    submission_key: String,
    #[filterable(type = "uuid")]
    session_id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    run_id: graphql_orm::uuid::Uuid,
    #[unique]
    #[filterable(type = "uuid")]
    attempt_id: graphql_orm::uuid::Uuid,
    lease_generation: i64,
    provider_kind: String,
    provider_profile_id: String,
    provider_model: String,
    maximum_output_tokens: i64,
    provider_store: Option<bool>,
    request_hash: String,
    #[unique]
    budget_reservation_id: graphql_orm::uuid::Uuid,
    egress_decision_id: graphql_orm::uuid::Uuid,
    egress_manifest_hash: String,
    #[unique]
    provider_response_id: Option<String>,
    provider_status: Option<String>,
    #[filterable(type = "string")]
    state: String,
    safe_error_code: Option<String>,
    #[sortable]
    created_at: i64,
    provider_created_at: Option<i64>,
    submitted_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    row_version: i64,
}

#[cfg(feature = "postgres")]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        table = "graphql_orm_ai_provider_webhook_receipts",
        plural = "LegacyGraphqlOrmAiProviderWebhookReceipts",
        default_sort = "received_at DESC",
        repository_mutations = true
    )
)]
pub(super) struct LegacyProviderWebhookReceiptRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    #[sortable]
    id: graphql_orm::uuid::Uuid,
    receipt_key: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    provider_kind: String,
    #[filterable(type = "string")]
    provider_profile_id: String,
    #[filterable(type = "string")]
    #[sortable]
    provider_event_id: String,
    provider_event_kind: String,
    provider_created_at: i64,
    #[filterable(type = "string")]
    provider_response_id: Option<String>,
    #[filterable(type = "uuid")]
    run_id: Option<graphql_orm::uuid::Uuid>,
    #[filterable(type = "uuid")]
    attempt_id: Option<graphql_orm::uuid::Uuid>,
    signature_verified: bool,
    #[filterable(type = "string")]
    state: String,
    safe_error_code: Option<String>,
    #[sortable]
    received_at: i64,
    processed_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    row_version: i64,
}

/// The 0.127.0 shape of the run table, before `recovery_epoch_id`.
#[cfg(feature = "postgres")]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "graphql_orm_ai_runs",
    plural = "LegacyGraphqlOrmAiRuns",
    default_sort = "created_at ASC"
)]
pub(super) struct LegacyAiRunRecord {
    pub execution_selection: Option<String>,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub input_message_id: graphql_orm::uuid::Uuid,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub principal_reference: serde_json::Value,
    #[filterable(type = "string")]
    pub state: String,
    pub attempt_id: Option<graphql_orm::uuid::Uuid>,
    pub lease_owner: Option<String>,
    pub lease_generation: i64,
    pub lease_expires_at: Option<i64>,
    pub lease_heartbeat_at: Option<i64>,
    pub retry_count: i64,
    pub next_attempt_at: Option<i64>,
    pub error_code: Option<String>,
    pub latest_checkpoint_id: Option<graphql_orm::uuid::Uuid>,
    pub cancellation_request_id: Option<graphql_orm::uuid::Uuid>,
    pub cancellation_requested_at: Option<i64>,
    #[sortable]
    pub created_at: i64,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// The 0.127.0 shape of the recovery table, which that release never wrote.
#[cfg(feature = "postgres")]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_entity(
    table = "graphql_orm_ai_runtime_recovery",
    plural = "LegacyGraphqlOrmAiRuntimeRecovery",
    default_sort = "created_at DESC"
)]
pub(super) struct LegacyAiRuntimeRecoveryRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    pub module_version: String,
    pub module_fingerprint: String,
    pub state: String,
    pub start_gate_open: bool,
    pub fatal_issue_count: i64,
    pub warning_count: i64,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub action_counts: serde_json::Value,
    pub operator_subject: Option<String>,
    #[sortable]
    pub created_at: i64,
    pub completed_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}
