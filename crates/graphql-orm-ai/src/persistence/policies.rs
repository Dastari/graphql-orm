//! Policy and configuration persistence records.

use graphql_orm::prelude::*;

/// Per-scope runtime and maturity policy.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_scope_policies",
        plural = "GraphqlOrmAiScopePolicies",
        default_sort = "updated_at DESC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_scope_policies",
        plural = "GraphqlOrmAiScopePolicies",
        default_sort = "updated_at DESC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_scope_policies",
        plural = "GraphqlOrmAiScopePolicies",
        default_sort = "updated_at DESC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiScopePolicyRecord {
    /// Policy ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Scope kind.
    pub scope_kind: String,
    /// Scope ID.
    pub scope_id: String,
    /// Optional tenant.
    pub tenant_id: Option<String>,
    /// AI enabled state.
    pub enabled: bool,
    /// Maximum tool maturity enum value.
    pub maximum_tool_maturity: String,
    /// Serialized bounded capability configuration.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub capabilities: serde_json::Value,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
    /// Update timestamp (Unix seconds).
    #[sortable]
    pub updated_at: i64,
}

/// Scoped provider endpoint and credential-reference configuration.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_provider_profiles",
        plural = "GraphqlOrmAiProviderProfiles",
        default_sort = "display_name ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_provider_profiles",
        plural = "GraphqlOrmAiProviderProfiles",
        default_sort = "display_name ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_provider_profiles",
        plural = "GraphqlOrmAiProviderProfiles",
        default_sort = "display_name ASC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiProviderProfileRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Canonical non-secret hash of kind, ID, and tenant boundary.
    #[filterable(type = "string")]
    pub scope_key: String,
    #[filterable(type = "string")]
    pub scope_kind: String,
    #[filterable(type = "string")]
    pub scope_id: String,
    pub tenant_id: Option<String>,
    #[filterable(type = "string")]
    pub provider_kind: String,
    pub display_name: String,
    /// Empty for providers with a deployment-fixed endpoint.
    pub base_url: Option<String>,
    /// Non-secret reference only; credential plaintext never enters this row.
    #[backup(redact)]
    #[filterable(type = "string")]
    pub credential_reference: Option<String>,
    pub enabled: bool,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub data_policy: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub limits: serde_json::Value,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
    #[sortable]
    pub updated_at: i64,
}

/// Task-to-model route and bounded fallbacks.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_model_routes",
        plural = "GraphqlOrmAiModelRoutes",
        default_sort = "priority ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_model_routes",
        plural = "GraphqlOrmAiModelRoutes",
        default_sort = "priority ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_model_routes",
        plural = "GraphqlOrmAiModelRoutes",
        default_sort = "priority ASC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiModelRouteRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    pub scope_kind: String,
    pub scope_id: String,
    pub tenant_id: Option<String>,
    #[filterable(type = "string")]
    pub task_kind: String,
    #[sortable]
    pub priority: i64,
    pub provider_profile_id: graphql_orm::uuid::Uuid,
    pub model: String,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub fallback_route_ids: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub model_parameters: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub required_capabilities: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub budget: serde_json::Value,
    pub enabled: bool,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
    pub updated_at: i64,
}

/// Required per-scope content-protection choice and migration readiness.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_content_protection_policies",
        plural = "GraphqlOrmAiContentProtectionPolicies",
        default_sort = "effective_at DESC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_content_protection_policies",
        plural = "GraphqlOrmAiContentProtectionPolicies",
        default_sort = "effective_at DESC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_content_protection_policies",
        plural = "GraphqlOrmAiContentProtectionPolicies",
        default_sort = "effective_at DESC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiContentProtectionPolicyRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Canonical non-secret hash of kind, ID, and tenant boundary.
    #[unique]
    #[filterable(type = "string")]
    pub scope_key: String,
    #[filterable(type = "string")]
    pub scope_kind: String,
    #[filterable(type = "string")]
    pub scope_id: String,
    pub tenant_id: Option<String>,
    pub protection_mode: String,
    pub key_policy_reference: Option<String>,
    pub key_version: Option<String>,
    pub migration_state: String,
    pub ready: bool,
    #[sortable]
    pub effective_at: i64,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Scope-controlled egress restrictions intersected with deployment limits.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_egress_policies",
        plural = "GraphqlOrmAiEgressPolicies",
        default_sort = "updated_at DESC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_egress_policies",
        plural = "GraphqlOrmAiEgressPolicies",
        default_sort = "updated_at DESC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_egress_policies",
        plural = "GraphqlOrmAiEgressPolicies",
        default_sort = "updated_at DESC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiEgressPolicyRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    pub scope_kind: String,
    pub scope_id: String,
    pub tenant_id: Option<String>,
    pub enabled: bool,
    pub maximum_classification: String,
    pub consent_rule: String,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub allowed_destinations: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub allowed_capabilities: serde_json::Value,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub residency_retention_limits: serde_json::Value,
    pub policy_version: String,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
    #[sortable]
    pub updated_at: i64,
}

/// Revocable purpose-bound egress consent containing no transferred content.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_egress_consents",
        plural = "GraphqlOrmAiEgressConsents",
        default_sort = "granted_at DESC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_egress_consents",
        plural = "GraphqlOrmAiEgressConsents",
        default_sort = "granted_at DESC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_egress_consents",
        plural = "GraphqlOrmAiEgressConsents",
        default_sort = "granted_at DESC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiEgressConsentRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "string")]
    pub principal_subject: String,
    pub scope_kind: String,
    pub scope_id: String,
    pub tenant_id: Option<String>,
    pub destination: String,
    pub capability: String,
    pub purpose: String,
    pub purpose_grant_reference: String,
    pub manifest_constraints_hash: String,
    pub assurance: String,
    #[sortable]
    pub granted_at: i64,
    pub expires_at: i64,
    pub revoked_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Default-deny tool exposure policy bound to an exact descriptor fingerprint.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_tool_policies",
        plural = "GraphqlOrmAiToolPolicies",
        default_sort = "updated_at DESC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_tool_policies",
        plural = "GraphqlOrmAiToolPolicies",
        default_sort = "updated_at DESC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_tool_policies",
        plural = "GraphqlOrmAiToolPolicies",
        default_sort = "updated_at DESC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiToolPolicyRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    pub scope_kind: String,
    pub scope_id: String,
    pub tenant_id: Option<String>,
    #[filterable(type = "string")]
    pub tool_id: String,
    pub tool_fingerprint: String,
    pub enabled: bool,
    pub maximum_maturity: String,
    pub risk_override: Option<String>,
    pub approval_rule: String,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub constraints: serde_json::Value,
    pub maximum_calls: i64,
    pub maximum_output_bytes: i64,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
    #[sortable]
    pub updated_at: i64,
}

/// Retention and purge behavior for one scope.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_retention_policies",
        plural = "GraphqlOrmAiRetentionPolicies",
        default_sort = "updated_at DESC",
        unique_index = "scope_key"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_retention_policies",
        plural = "GraphqlOrmAiRetentionPolicies",
        default_sort = "updated_at DESC",
        unique_index = "scope_key"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_retention_policies",
        plural = "GraphqlOrmAiRetentionPolicies",
        default_sort = "updated_at DESC",
        unique_index = "scope_key",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiRetentionPolicyRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Stable scope identity. Legacy rows must be explicitly migrated before
    /// they become effective.
    #[filterable(type = "string")]
    pub scope_key: Option<String>,
    pub scope_kind: String,
    pub scope_id: String,
    pub tenant_id: Option<String>,
    pub message_retention_seconds: Option<i64>,
    pub delta_retention_seconds: i64,
    pub raw_payload_retention_seconds: i64,
    pub audit_retention_seconds: i64,
    pub deleted_content_purge_seconds: i64,
    pub provider_file_delete_required: bool,
    /// Cross-session inbox event age, absent on legacy/unconfigured rows.
    pub inbox_event_retention_seconds: Option<i64>,
    /// Recent inbox events retained regardless of age.
    pub inbox_minimum_events: Option<i64>,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
    #[sortable]
    pub updated_at: i64,
}
