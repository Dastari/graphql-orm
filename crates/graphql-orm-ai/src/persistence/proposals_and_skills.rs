//! Proposal and skill persistence records.

use graphql_orm::prelude::*;

/// AI-owned structured suggestion envelope.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_proposals",
        plural = "GraphqlOrmAiProposals",
        default_sort = "created_at DESC",
        keyset = "created_at desc, id desc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_proposals",
        plural = "GraphqlOrmAiProposals",
        default_sort = "created_at DESC",
        keyset = "created_at desc, id desc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_proposals",
        plural = "GraphqlOrmAiProposals",
        default_sort = "created_at DESC",
        keyset = "created_at desc, id desc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiProposalRecord {
    /// Proposal ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Session ID.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Run ID.
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    /// Scope kind.
    pub scope_kind: String,
    /// Scope ID.
    pub scope_id: String,
    /// Registered proposal type.
    pub proposal_type: String,
    /// Registered schema version.
    pub schema_version: String,
    /// Validated logical review-item count.
    pub item_count: i64,
    /// Protected/ciphertext structured payload envelope.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_payload: Option<serde_json::Value>,
    /// Redacted source references.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub source_references: Option<serde_json::Value>,
    /// Timestamp when deleting-session retention removed protected content.
    pub payload_purged_at: Option<i64>,
    /// Lifecycle state.
    #[filterable(type = "string")]
    pub state: String,
    /// Model/user creator subject.
    pub created_by_subject: String,
    /// Human reviewer subject.
    pub reviewed_by_subject: Option<String>,
    /// Application resource reference after a normal mutation commits.
    pub applied_resource_ref: Option<String>,
    /// Authoritative application audit reference.
    pub application_audit_ref: Option<String>,
    /// Created timestamp.
    #[sortable]
    pub created_at: i64,
    /// Reviewed timestamp.
    pub reviewed_at: Option<i64>,
    /// Expiry timestamp.
    pub expires_at: Option<i64>,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Optional bounded proposal item for per-field human review.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_proposal_items",
        plural = "GraphqlOrmAiProposalItems",
        default_sort = "item_index ASC",
        keyset = "item_index asc, id asc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_proposal_items",
        plural = "GraphqlOrmAiProposalItems",
        default_sort = "item_index ASC",
        keyset = "item_index asc, id asc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_proposal_items",
        plural = "GraphqlOrmAiProposalItems",
        default_sort = "item_index ASC",
        keyset = "item_index asc, id asc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiProposalItemRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub proposal_id: graphql_orm::uuid::Uuid,
    #[filterable(type = "number")]
    #[sortable]
    pub item_index: i64,
    pub stable_path: String,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_suggested_value: Option<serde_json::Value>,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_rationale: Option<serde_json::Value>,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub source_references: Option<serde_json::Value>,
    pub review_decision: Option<String>,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_review_value: Option<serde_json::Value>,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Scoped skill identity. Skill instructions live in immutable versions.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_skills",
        plural = "GraphqlOrmAiSkills",
        default_sort = "name ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_skills",
        plural = "GraphqlOrmAiSkills",
        default_sort = "name ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_skills",
        plural = "GraphqlOrmAiSkills",
        default_sort = "name ASC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiSkillRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "string")]
    pub scope_kind: String,
    #[filterable(type = "string")]
    pub scope_id: String,
    #[filterable(type = "string")]
    pub tenant_id: Option<String>,
    #[filterable(type = "string")]
    #[sortable]
    pub name: String,
    pub description: String,
    pub enabled: bool,
    pub current_version_id: Option<graphql_orm::uuid::Uuid>,
    pub created_by_subject: String,
    pub created_at: i64,
    pub updated_at: i64,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Immutable skill instructions, tool fingerprints, policy, and provenance.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_skill_versions",
        plural = "GraphqlOrmAiSkillVersions",
        default_sort = "created_at DESC",
        append_only = true
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_skill_versions",
        plural = "GraphqlOrmAiSkillVersions",
        default_sort = "created_at DESC",
        append_only = true
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_skill_versions",
        plural = "GraphqlOrmAiSkillVersions",
        default_sort = "created_at DESC",
        append_only = true,
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiSkillVersionRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub skill_id: graphql_orm::uuid::Uuid,
    pub version: String,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_instructions: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub allowed_tools: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub data_policy: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub activation_rule: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub schemas: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub budgets: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub provenance: serde_json::Value,
    pub checksum: String,
    pub published: bool,
    pub author_subject: String,
    #[sortable]
    pub created_at: i64,
}
