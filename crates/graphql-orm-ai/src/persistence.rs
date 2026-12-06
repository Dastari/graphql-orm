//! Schema-only AI persistence metadata.
//!
//! These entities participate in migrations and backups through
//! [`AiSchemaModule`] without adding generated CRUD fields to the host schema.
//! Generated repository/input helpers are crate-internal even when the derive
//! layer emits them with public visibility.

#![allow(missing_docs)]

use std::sync::OnceLock;

use graphql_orm::graphql::orm::{
    Entity, EntityMetadata, OrmSchemaModule, SchemaModuleDescriptor, SchemaModuleRestoreHook,
    SchemaModuleRestorePhase,
};
use graphql_orm::prelude::*;

mod tool_media;
pub(crate) use tool_media::*;

/// Per-scope runtime and maturity policy.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_scope_policies",
    plural = "GraphqlOrmAiScopePolicies",
    default_sort = "updated_at DESC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_provider_profiles",
    plural = "GraphqlOrmAiProviderProfiles",
    default_sort = "display_name ASC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_model_routes",
    plural = "GraphqlOrmAiModelRoutes",
    default_sort = "priority ASC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_content_protection_policies",
    plural = "GraphqlOrmAiContentProtectionPolicies",
    default_sort = "effective_at DESC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_egress_policies",
    plural = "GraphqlOrmAiEgressPolicies",
    default_sort = "updated_at DESC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_egress_consents",
    plural = "GraphqlOrmAiEgressConsents",
    default_sort = "granted_at DESC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_tool_policies",
    plural = "GraphqlOrmAiToolPolicies",
    default_sort = "updated_at DESC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_retention_policies",
    plural = "GraphqlOrmAiRetentionPolicies",
    default_sort = "updated_at DESC",
    unique_index = "scope_key",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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

/// Scope/user budget counters and hard limits.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_budget_policies",
    plural = "GraphqlOrmAiBudgetPolicies",
    default_sort = "updated_at DESC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiBudgetPolicyRecord {
    /// Random for interactive policies; derived from the deployment actor and
    /// exact identity for provisioned ones.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Stable non-secret exact scope identity.
    #[filterable(type = "string")]
    pub scope_key: String,
    #[filterable(type = "string")]
    pub scope_kind: String,
    #[filterable(type = "string")]
    pub scope_id: String,
    pub tenant_id: Option<String>,
    pub principal_kind: Option<String>,
    pub principal_subject: Option<String>,
    pub interval_kind: String,
    pub maximum_input_tokens: Option<i64>,
    pub maximum_output_tokens: Option<i64>,
    pub maximum_tool_units: Option<i64>,
    pub maximum_image_units: Option<i64>,
    pub maximum_cost_microunits: Option<i64>,
    pub maximum_runs: Option<i64>,
    #[filterable(type = "boolean")]
    pub enabled: bool,
    /// Deployment actor that provisioned this policy; NULL for interactive.
    pub provisioned_by: Option<String>,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
    #[sortable]
    pub updated_at: i64,
}

/// Immutable provider/model token pricing version.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_pricing_policies",
    plural = "GraphqlOrmAiPricingPolicies",
    default_sort = "created_at DESC",
    append_only = true,
    keyset = "created_at desc, id desc",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiPricingPolicyRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Globally unique immutable pricing reference stored on reservations.
    #[unique]
    #[filterable(type = "string")]
    pub version_reference: String,
    #[filterable(type = "string")]
    pub scope_key: String,
    pub scope_kind: String,
    pub scope_id: String,
    pub tenant_id: Option<String>,
    #[filterable(type = "string")]
    pub provider_kind: String,
    #[filterable(type = "string")]
    pub provider_model: String,
    pub fixed_call_microunits: i64,
    pub input_microunits_per_million: i64,
    pub cached_input_microunits_per_million: i64,
    pub output_microunits_per_million: i64,
    #[graphql_orm(default = "0")]
    pub web_search_microunits_per_call: i64,
    #[graphql_orm(default = "0")]
    pub file_search_microunits_per_call: i64,
    pub created_by_principal_kind: String,
    pub created_by_subject: String,
    #[filterable(type = "number")]
    #[sortable]
    pub created_at: i64,
}

/// Atomically maintained budget usage for one policy/time window.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_budget_counters",
    plural = "GraphqlOrmAiBudgetCounters",
    default_sort = "period_started_at DESC",
    unique_composite = "budget_policy_id, period_key",
    upsert = "budget_policy_id, period_key",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiBudgetCounterRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub budget_policy_id: graphql_orm::uuid::Uuid,
    pub policy_version: i64,
    #[filterable(type = "string")]
    pub period_key: String,
    pub period_started_at: i64,
    pub period_ends_at: i64,
    pub reserved_input_tokens: i64,
    pub reserved_output_tokens: i64,
    pub reserved_tool_units: i64,
    pub reserved_image_units: i64,
    pub reserved_cost_microunits: i64,
    pub reserved_runs: i64,
    pub committed_input_tokens: i64,
    pub committed_output_tokens: i64,
    pub committed_tool_units: i64,
    pub committed_image_units: i64,
    pub committed_cost_microunits: i64,
    pub committed_runs: i64,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
    #[sortable]
    pub updated_at: i64,
}

/// Exact provider-call capacity held across all applicable budget counters.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_budget_reservations",
    plural = "GraphqlOrmAiBudgetReservations",
    default_sort = "created_at DESC",
    unique_composite = "principal_kind, principal_subject, idempotency_key",
    index(
        name = "idx_graphql_orm_ai_budget_reservations_scope_state",
        columns = ["scope_kind", "scope_id", "tenant_id", "state", "expires_at"],
        directions = ["asc", "asc", "asc", "asc", "asc"]
    ),
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiBudgetReservationRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub budget_counter_ids: serde_json::Value,
    #[filterable(type = "string")]
    pub scope_kind: String,
    #[filterable(type = "string")]
    pub scope_id: String,
    #[filterable(type = "string")]
    pub tenant_id: Option<String>,
    #[filterable(type = "string")]
    pub principal_kind: String,
    #[filterable(type = "string")]
    pub principal_subject: String,
    pub session_id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    pub attempt_id: graphql_orm::uuid::Uuid,
    pub lease_generation: i64,
    pub provider_kind: String,
    pub provider_model: String,
    #[graphql_orm(default = "'unspecified'")]
    pub reasoning_effort: String,
    pub pricing_policy_version: String,
    pub reserved_input_tokens: i64,
    pub reserved_output_tokens: i64,
    pub reserved_tool_units: i64,
    pub reserved_image_units: i64,
    pub reserved_cost_microunits: i64,
    pub reserved_runs: i64,
    pub actual_input_tokens: Option<i64>,
    pub actual_cached_input_tokens: Option<i64>,
    pub actual_output_tokens: Option<i64>,
    pub actual_tool_units: Option<i64>,
    pub actual_image_units: Option<i64>,
    pub actual_cost_microunits: Option<i64>,
    pub actual_runs: Option<i64>,
    #[filterable(type = "string")]
    pub idempotency_key: String,
    #[filterable(type = "string")]
    pub state: String,
    #[filterable(type = "number")]
    pub expires_at: i64,
    #[sortable]
    pub created_at: i64,
    pub reconciled_at: Option<i64>,
    /// When the stranded-reservation sweeper last examined this reservation
    /// and left it unresolved (still owned by a live attempt or a background
    /// submission, or failed to settle). The sweeper scans in this order, so
    /// rows it cannot settle yet rotate behind the rest across passes and
    /// restarts. Zero for a reservation never examined.
    #[sortable]
    #[graphql_orm(default = "0")]
    pub settlement_examined_at: i64,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Per-user conversational session metadata.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_sessions",
    plural = "GraphqlOrmAiSessions",
    default_sort = "last_activity_at DESC",
    keyset = "last_activity_at desc, id desc",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiSessionRecord {
    /// Canonical versioned immutable execution selection; NULL is legacy unbound.
    pub execution_selection: Option<String>,
    /// Session ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Owning principal class (`user` or a host-defined API-token kind).
    #[filterable(type = "string")]
    pub owner_principal_kind: String,
    /// Owning principal subject.
    #[filterable(type = "string")]
    pub owner_subject: String,
    /// Optional tenant.
    pub tenant_id: Option<String>,
    /// Scope kind.
    pub scope_kind: String,
    /// Scope ID.
    pub scope_id: String,
    /// User-visible title.
    pub title: String,
    /// Monotonic title compare-and-set revision.
    #[graphql_orm(default = "0")]
    pub title_revision: i64,
    /// Closed source of the current title (`default`, `user`, or reviewed title
    /// worker). The database default conservatively treats pre-0.52 titles as
    /// user-authored so their original intent cannot be auto-overwritten.
    #[graphql_orm(default = "'user'")]
    pub title_source: String,
    /// Lifecycle state.
    #[filterable(type = "string")]
    pub state: String,
    /// Current durable stream head.
    pub stream_head: i64,
    /// Current durable message head.
    pub message_head: i64,
    /// Last activity timestamp.
    #[sortable]
    pub last_activity_at: i64,
    /// Archive timestamp.
    pub archived_at: Option<i64>,
    /// Deletion timestamp.
    pub deleted_at: Option<i64>,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Durable idempotency fact for one owner-authored session rename.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_session_title_mutations",
    plural = "GraphqlOrmAiSessionTitleMutations",
    default_sort = "created_at ASC, id ASC",
    index(
        name = "idx_graphql_orm_ai_session_title_mutations_session",
        columns = ["session_id", "created_at", "id"],
        directions = ["asc", "asc", "asc"]
    ),
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiSessionTitleMutationRecord {
    /// Client mutation UUID and globally unique idempotency identity.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    pub id: graphql_orm::uuid::Uuid,
    /// Exact owned session.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// SHA-256 of the normalized title and closed actor.
    pub title_hash: String,
    /// Revision committed by this mutation.
    pub title_revision: i64,
    /// Closed actor source.
    pub actor: String,
    /// Trusted commit timestamp.
    #[sortable]
    pub created_at: i64,
}

/// Durable provider-neutral first-message title work item.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_session_title_work",
    plural = "GraphqlOrmAiSessionTitleWork",
    default_sort = "created_at ASC, id ASC",
    index(
        name = "idx_graphql_orm_ai_session_title_work_ready",
        columns = ["state", "next_attempt_at", "created_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    ),
    index(
        name = "idx_graphql_orm_ai_session_title_work_expired_lease",
        columns = ["state", "lease_expires_at", "created_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    ),
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiSessionTitleWorkRecord {
    /// Work identity. The first-message producer uses the session UUID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    pub id: graphql_orm::uuid::Uuid,
    /// Exact owned session.
    #[unique]
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// First user message to open after current-principal authorization.
    pub input_message_id: graphql_orm::uuid::Uuid,
    /// Safe principal reference; never bearer credentials.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub principal_reference: serde_json::Value,
    /// Initial title revision the automatic commit may replace.
    pub expected_title_revision: i64,
    /// Durable work lifecycle state.
    #[filterable(type = "string")]
    pub state: String,
    /// Current lease owner.
    pub lease_owner: Option<String>,
    /// Monotonic fencing generation.
    pub lease_generation: i64,
    /// Lease expiry timestamp.
    #[filterable(type = "number")]
    pub lease_expires_at: Option<i64>,
    /// Number of scheduled retries.
    pub retry_count: i64,
    /// Earliest next eligible attempt.
    #[filterable(type = "number")]
    pub next_attempt_at: Option<i64>,
    /// Redacted stable error code.
    pub error_code: Option<String>,
    /// SHA-256 of the title accepted by a completed attempt.
    pub result_title_hash: Option<String>,
    /// Creation timestamp.
    #[sortable]
    pub created_at: i64,
    /// Terminal timestamp.
    pub completed_at: Option<i64>,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Session ownership/participation record.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_session_participants",
    plural = "GraphqlOrmAiSessionParticipants",
    default_sort = "created_at ASC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiSessionParticipantRecord {
    /// Participant record ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Session ID.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Principal class.
    #[filterable(type = "string")]
    pub principal_kind: String,
    /// Principal subject.
    #[filterable(type = "string")]
    pub principal_subject: String,
    /// Owner/editor/viewer role.
    pub participant_role: String,
    /// Created timestamp.
    #[sortable]
    pub created_at: i64,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Per-principal session triage state (settle/unsettle, pin, snooze).
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_session_triage",
    plural = "GraphqlOrmAiSessionTriage",
    default_sort = "last_updated_at DESC, id DESC",
    unique_index(
        name = "uq_graphql_orm_ai_session_triage_principal",
        columns = ["session_id", "principal_kind", "principal_subject"]
    ),
    index(
        name = "idx_graphql_orm_ai_session_triage_principal",
        columns = ["principal_kind", "principal_subject", "last_updated_at", "id"],
        directions = ["asc", "asc", "desc", "desc"]
    ),
    index(
        name = "idx_graphql_orm_ai_session_triage_snoozed",
        columns = ["snoozed_until", "id"],
        directions = ["asc", "asc"]
    ),
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiSessionTriageRecord {
    /// Deterministic per-(session, principal) triage identifier.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Target AI session.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Principal class owning this triage state.
    #[filterable(type = "string")]
    pub principal_kind: String,
    /// Principal subject owning this triage state.
    #[filterable(type = "string")]
    pub principal_subject: String,
    /// Unix timestamp when the session became settled; `None` when active/unsettled.
    #[filterable(type = "int64")]
    pub settled_at: Option<i64>,
    /// Closed settle override state (`settled`, `pending_turn_end`, `unsettled`).
    #[filterable(type = "string")]
    pub settled_override: Option<String>,
    /// Unix timestamp when the session was last unsettled (manually or automatically).
    pub unsettled_at: Option<i64>,
    /// Unix timestamp when the session was pinned; `None` when unpinned.
    #[filterable(type = "int64")]
    pub pinned_at: Option<i64>,
    /// Deterministic lexicographic pin sort key; present only while pinned.
    pub pin_order_key: Option<String>,
    /// Unix timestamp until which the session is snoozed; `None` when not snoozed.
    #[filterable(type = "int64")]
    #[sortable]
    pub snoozed_until: Option<i64>,
    /// Unix timestamp of the most recent snooze wakeup.
    pub last_snooze_wake_at: Option<i64>,
    /// Last triage update timestamp in Unix seconds.
    #[sortable]
    pub last_updated_at: i64,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Lightweight per-principal session visit and unread tracking state.
///
/// Stored independently from [`AiSessionRecord`] so marking a session read or
/// unread never mutates conversation timestamps, durable event streams, or
/// concurrent runs.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_session_visits",
    plural = "GraphqlOrmAiSessionVisits",
    default_sort = "last_updated_at DESC, id DESC",
    unique_index(
        name = "uq_graphql_orm_ai_session_visits_principal",
        columns = ["session_id", "principal_kind", "principal_subject"]
    ),
    index(
        name = "idx_graphql_orm_ai_session_visits_principal",
        columns = ["principal_kind", "principal_subject", "last_updated_at", "id"],
        directions = ["asc", "asc", "desc", "desc"]
    ),
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiSessionVisitRecord {
    /// Deterministic per-(session, principal) visit identifier.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Target AI session.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Visiting principal class.
    #[filterable(type = "string")]
    pub principal_kind: String,
    /// Visiting principal subject.
    #[filterable(type = "string")]
    pub principal_subject: String,
    /// Unix timestamp when this principal last visited/read the session.
    pub last_visited_at: Option<i64>,
    /// Durable session stream head observed at the last visit, without mutating
    /// `AiSessionRecord.stream_head`.
    pub last_visited_stream_head: Option<i64>,
    /// Explicit mark-unread timestamp; cleared on the next visit/read.
    pub marked_unread_at: Option<i64>,
    /// Last visit-row update timestamp in Unix seconds.
    #[sortable]
    pub last_updated_at: i64,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Durable per-session event row used as the subscription source of truth.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_session_events",
    plural = "GraphqlOrmAiSessionEvents",
    default_sort = "sequence ASC",
    keyset = "sequence asc, id asc",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiSessionEventRecord {
    /// Event ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Session ID.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Per-session monotonic sequence.
    #[filterable(type = "number")]
    #[sortable]
    pub sequence: i64,
    /// Stable event type.
    #[filterable(type = "string")]
    pub event_type: String,
    /// Optional run.
    #[filterable(type = "uuid")]
    pub run_id: Option<graphql_orm::uuid::Uuid>,
    /// Causation reference.
    pub causation_id: Option<String>,
    /// Correlation reference.
    #[filterable(type = "string")]
    pub correlation_id: String,
    /// Protected/ciphertext payload envelope.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_payload: serde_json::Value,
    /// Created timestamp.
    pub created_at: i64,
}

/// Durable per-principal cross-session notification stream head.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_inbox_streams",
    plural = "GraphqlOrmAiInboxStreams",
    default_sort = "last_event_at ASC",
    unique_composite = "principal_kind, principal_subject",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiInboxStreamRecord {
    /// Deterministic principal-stream identifier.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Principal class stream owner.
    #[filterable(type = "string")]
    pub principal_kind: String,
    /// Principal subject stream owner.
    #[filterable(type = "string")]
    pub principal_subject: String,
    /// Highest sequence ever allocated; pruning never rewinds this value.
    pub stream_head: i64,
    /// Lowest sequence that may still be replayed.
    pub minimum_retained_sequence: i64,
    /// Timestamp of the latest appended event.
    #[sortable]
    pub last_event_at: i64,
    /// CAS version serializing append and prune operations.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Durable per-principal cross-session notification event.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_inbox_events",
    plural = "GraphqlOrmAiInboxEvents",
    default_sort = "sequence ASC",
    keyset = "sequence asc, id asc",
    unique_composite = "principal_kind, principal_subject, sequence",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiInboxEventRecord {
    /// Event ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Principal class stream owner.
    #[filterable(type = "string")]
    pub principal_kind: String,
    /// Principal subject stream owner.
    #[filterable(type = "string")]
    pub principal_subject: String,
    /// Stable scope-policy lookup key captured with the event.
    #[filterable(type = "string")]
    pub scope_key: String,
    /// Scope kind captured with the event.
    pub scope_kind: String,
    /// Scope ID captured with the event.
    pub scope_id: String,
    /// Optional tenant boundary captured with the event.
    pub tenant_id: Option<String>,
    /// Per-principal monotonic sequence.
    #[filterable(type = "number")]
    #[sortable]
    pub sequence: i64,
    /// Optional session.
    #[filterable(type = "uuid")]
    pub session_id: Option<graphql_orm::uuid::Uuid>,
    /// Stable event type.
    pub event_type: String,
    /// Protected/ciphertext payload envelope until session deletion retention.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_payload: Option<serde_json::Value>,
    /// Trusted timestamp at which session deletion retention removed the
    /// protected payload while preserving stream sequence continuity.
    #[filterable(type = "number")]
    pub payload_purged_at: Option<i64>,
    /// Created timestamp.
    #[filterable(type = "number")]
    pub created_at: i64,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Bounded message metadata; large content lives in block rows.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_messages",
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
        plural = "GraphqlOrmAiMessages",
        default_sort = "sequence ASC",
        keyset = "sequence asc, id asc",
        unique_index = "session_id, client_message_id"
    )
)]
#[cfg_attr(
    feature = "mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_messages",
        plural = "GraphqlOrmAiMessages",
        default_sort = "sequence ASC",
        keyset = "sequence asc, id asc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
#[cfg_attr(feature = "mssql", graphql_orm(conditional_index(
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_message_blocks",
    plural = "GraphqlOrmAiMessageBlocks",
    default_sort = "block_index ASC",
    keyset = "block_index asc, id asc",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_attachments",
    plural = "GraphqlOrmAiAttachments",
    default_sort = "created_at DESC",
    keyset = "created_at desc, id desc",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_attachment_artifacts",
    plural = "GraphqlOrmAiAttachmentArtifacts",
    default_sort = "created_at ASC, id ASC",
    keyset = "created_at asc, id asc",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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

/// Durable agent run and current fenced lease state.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_runs",
    plural = "GraphqlOrmAiRuns",
    default_sort = "created_at ASC",
    keyset = "recovery_examined_at asc, created_at asc, id asc",
    mssql(
        schema_policy = "external_writable",
        exact_string_filters = true,
        index(
            name = "idx_graphql_orm_ai_runs_claim_candidates",
            columns = ["state", "next_attempt_at", "recovery_examined_at", "created_at", "id"]
        ),
        index(
            name = "idx_graphql_orm_ai_runs_recovery_candidates",
            columns = ["state", "lease_expires_at", "recovery_examined_at", "id"]
        )
    )
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiRunRecord {
    /// Canonical versioned immutable execution selection; NULL is legacy unbound.
    pub execution_selection: Option<String>,
    /// Run ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Session ID.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// User message that initiated this run.
    #[filterable(type = "uuid")]
    pub input_message_id: graphql_orm::uuid::Uuid,
    /// Safe principal reference; never bearer credentials.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub principal_reference: serde_json::Value,
    /// Durable run state.
    #[filterable(type = "string")]
    pub state: String,
    /// Current attempt ID.
    pub attempt_id: Option<graphql_orm::uuid::Uuid>,
    /// Current lease owner.
    pub lease_owner: Option<String>,
    /// Monotonic lease generation/fencing token.
    pub lease_generation: i64,
    /// Lease expiry timestamp.
    #[filterable(type = "int64")]
    pub lease_expires_at: Option<i64>,
    /// Last heartbeat timestamp.
    pub lease_heartbeat_at: Option<i64>,
    /// Retry count.
    pub retry_count: i64,
    /// Next eligible attempt timestamp.
    #[filterable(type = "int64")]
    pub next_attempt_at: Option<i64>,
    /// Safe error code.
    pub error_code: Option<String>,
    /// Latest exact coordinator checkpoint for recovery classification.
    pub latest_checkpoint_id: Option<graphql_orm::uuid::Uuid>,
    /// Recovery epoch the current lease was granted under. A lease is valid
    /// only while this equals the store's current live epoch.
    pub recovery_epoch_id: Option<graphql_orm::uuid::Uuid>,
    /// Idempotency key that won the owner cancellation fence.
    pub cancellation_request_id: Option<graphql_orm::uuid::Uuid>,
    /// Server timestamp at which cancellation became terminal.
    pub cancellation_requested_at: Option<i64>,
    /// Durable maintenance progress for recovery, queued claims and approval
    /// waits. Examined or operationally skipped rows rotate behind unexamined
    /// rows across passes and restarts without gaining execution authority.
    /// Zero for a run maintenance has never left behind.
    #[sortable]
    #[graphql_orm(default = "0")]
    pub recovery_examined_at: i64,
    /// Created timestamp.
    #[sortable]
    pub created_at: i64,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Immutable owner cancellation request used for idempotent replay.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_run_cancellation_requests",
    plural = "GraphqlOrmAiRunCancellationRequests",
    default_sort = "requested_at ASC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiRunCancellationRequestRecord {
    /// Client-generated idempotency key.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    pub id: graphql_orm::uuid::Uuid,
    /// Exact owning session.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Exact cancelled run. At most one request may win per run.
    #[unique]
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    /// Safe owner principal kind.
    pub principal_kind: String,
    /// Safe owner subject.
    pub principal_subject: String,
    /// Canonical terminal outcome.
    pub outcome_state: String,
    /// Server timestamp at which the request won.
    #[sortable]
    pub requested_at: i64,
}

/// Owner-authored terminal disposition of one failed or recovery-required run.
///
/// A failed run is either superseded by a newly authored run or explicitly
/// dismissed. Both are recorded here rather than by mutating or deleting the
/// original run: the source run row, its immutable attempt outcomes, and its
/// durable session/inbox events all remain intact for audit.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_run_failure_dispositions",
    plural = "GraphqlOrmAiRunFailureDispositions",
    default_sort = "decided_at ASC, id ASC",
    unique_index = "source_run_id",
    index(
        name = "idx_graphql_orm_ai_run_failure_dispositions_session",
        columns = ["session_id", "decided_at", "id"],
        directions = ["asc", "asc", "asc"]
    ),
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiRunFailureDispositionRecord {
    /// Client-generated idempotency key.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    pub id: graphql_orm::uuid::Uuid,
    /// Exact owning session.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Failed or recovery-required run being disposed of. At most one
    /// disposition may win per run.
    #[unique]
    #[filterable(type = "uuid")]
    pub source_run_id: graphql_orm::uuid::Uuid,
    /// Durable user message the source run consumed. A retry authors a new run
    /// over this same message rather than duplicating it.
    #[filterable(type = "uuid")]
    pub input_message_id: graphql_orm::uuid::Uuid,
    /// Closed disposition: `retried` or `acknowledged`.
    #[filterable(type = "string")]
    pub disposition: String,
    /// Newly authored run, present only for `retried`.
    #[filterable(type = "uuid")]
    pub retry_run_id: Option<graphql_orm::uuid::Uuid>,
    /// Terminal state the source run had reached when it was disposed of.
    pub source_state: String,
    /// Bounded safe outcome code observed on the source run.
    pub source_outcome_code: Option<String>,
    /// Safe owner principal kind.
    pub principal_kind: String,
    /// Safe owner subject.
    pub principal_subject: String,
    /// Server timestamp at which the disposition won.
    #[sortable]
    pub decided_at: i64,
}

/// Private, protected one-shot replay-then-live subscription waiter.
///
/// The row contains only safe drift/fencing metadata in ordinary columns.
/// Typed variables, projection, condition and the opaque replay cursor are
/// protected and unavailable through generated reads. Portable backups redact
/// the cursor, so only same-database restart may reclaim a live waiter.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_subscription_waiters",
    plural = "GraphqlOrmAiSubscriptionWaiters",
    default_sort = "updated_at ASC, id ASC",
    unique_index = "run_id",
    index(
        name = "idx_graphql_orm_ai_subscription_waiters_claim",
        columns = ["state", "claim_expires_at", "updated_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    ),
    index(
        name = "idx_graphql_orm_ai_subscription_waiters_expiry",
        columns = ["state", "expires_at", "id"],
        directions = ["asc", "asc", "asc"]
    ),
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiSubscriptionWaiterRecord {
    /// Waiter identity.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Exact suspended run; at most one waiter exists for a run.
    #[unique]
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    /// Owning AI session.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Tool call completed by this one-shot observation.
    #[unique]
    #[filterable(type = "uuid")]
    pub tool_call_id: graphql_orm::uuid::Uuid,
    /// Attempt that registered the wait.
    pub source_attempt_id: graphql_orm::uuid::Uuid,
    /// Fencing generation that registered the wait.
    pub source_lease_generation: i64,
    /// Exact provider-turn checkpoint from which the wait was parked.
    pub source_checkpoint_id: graphql_orm::uuid::Uuid,
    /// Verified hash of the exact provider-turn checkpoint.
    pub source_checkpoint_fingerprint: String,
    /// Exact coordinator checkpoint proving protected wait persistence and
    /// lease release were atomic.
    pub parked_checkpoint_id: graphql_orm::uuid::Uuid,
    /// Verified hash of the parked coordinator checkpoint.
    pub parked_checkpoint_fingerprint: String,
    /// Safe owner kind copied from the authoritative session.
    pub owner_principal_kind: String,
    /// Safe owner subject copied from the authoritative session.
    pub owner_subject: String,
    /// Exact safe principal reference used to rehydrate current authority at
    /// every source-open, event, adoption and resumed-continuation boundary.
    /// It never contains a bearer credential.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub principal_reference: serde_json::Value,
    /// Stable hash of the exact serialized principal reference.
    pub principal_reference_fingerprint: String,
    /// Deterministic scope identity.
    #[filterable(type = "string")]
    pub scope_key: String,
    /// Exact scope kind.
    pub scope_kind: String,
    /// Exact scope ID.
    pub scope_id: String,
    /// Exact tenant boundary.
    pub tenant_id: Option<String>,
    /// Deployment-owned logical GraphQL target ID.
    pub target_id: String,
    /// Exact registered replay source ID.
    pub source_id: String,
    /// Exact replay-source registration fingerprint.
    pub source_registration_fingerprint: String,
    /// Active semantic-catalogue fingerprint.
    pub semantic_catalog_fingerprint: String,
    /// Exact semantic subscription-operation fingerprint.
    pub operation_fingerprint: String,
    /// Active finished-schema fingerprint.
    pub target_schema_fingerprint: String,
    /// Exact compiled subscription capability fingerprint.
    pub capability_fingerprint: String,
    /// Exact compiled typed-plan fingerprint.
    pub plan_fingerprint: String,
    /// Exact server-compiled subscription descriptor fingerprint.
    pub compiled_descriptor_fingerprint: String,
    /// Server-authored GraphQL operation name.
    pub operation_name: String,
    /// Hash of the server-authored subscription document.
    pub operation_document_hash: String,
    /// Selected event-projection fingerprint.
    pub result_projection_fingerprint: String,
    /// Selected disclosure-schema fingerprint.
    pub disclosure_schema_fingerprint: String,
    /// Canonical typed-variable fingerprint.
    pub variables_fingerprint: String,
    /// Canonical closed-condition fingerprint.
    pub condition_fingerprint: String,
    /// Complete immutable waiter binding fingerprint.
    #[unique]
    pub waiter_fingerprint: String,
    /// Protected compiled variables, projection, condition, continuation and
    /// result-egress route. It contains no principal credential.
    #[backup(redact)]
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_request: Option<serde_json::Value>,
    /// Fingerprint of the current opaque replay cursor/watermark.
    pub cursor_fingerprint: String,
    /// Protected opaque replay cursor. Portable backup deliberately redacts
    /// it so restored deployments cannot claim durable replay continuity.
    #[backup(redact)]
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_cursor: Option<serde_json::Value>,
    /// Number of authorized projected events already examined.
    pub events_examined: i64,
    /// Positive immutable event ceiling.
    pub maximum_events: i64,
    /// Exclusive waiter expiry.
    #[filterable(type = "number")]
    pub expires_at: i64,
    /// Waiting/claimed/adopted/cancelled/expired/recovery-required lifecycle.
    #[filterable(type = "string")]
    pub state: String,
    /// Current bounded waiter worker, never a coordinator/provider lease.
    pub claim_owner: Option<String>,
    /// Monotonic waiter-worker fencing generation.
    pub claim_generation: i64,
    /// Exclusive waiter-worker lease expiry.
    #[filterable(type = "number")]
    pub claim_expires_at: Option<i64>,
    /// Creation timestamp.
    #[sortable]
    pub created_at: i64,
    /// Last durable cursor/lifecycle update timestamp.
    #[sortable]
    pub updated_at: i64,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Exact one-shot event/limit adoption queued back onto the ordinary run.
///
/// A unique waiter link makes event adoption and continuation queueing
/// idempotent. The protected result is opened only after fresh authority is
/// established by the resumed run; it is not browser-visible.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_subscription_wait_adoptions",
    plural = "GraphqlOrmAiSubscriptionWaitAdoptions",
    default_sort = "queued_at ASC, id ASC",
    unique_index = "waiter_id",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiSubscriptionWaitAdoptionRecord {
    /// Adoption identity.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Exact waiter; at most one outcome can be adopted.
    #[unique]
    #[filterable(type = "uuid")]
    pub waiter_id: graphql_orm::uuid::Uuid,
    /// Exact run re-entering the ordinary queue.
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    /// Exact subscription tool call receiving the result.
    #[filterable(type = "uuid")]
    pub tool_call_id: graphql_orm::uuid::Uuid,
    /// Matched/timeout/event-limit safe outcome kind.
    pub outcome_kind: String,
    /// Stable source event identity/fingerprint, absent for limit outcomes.
    pub source_event_fingerprint: Option<String>,
    /// Cursor committed atomically with this adoption.
    pub cursor_fingerprint: String,
    /// Complete protected-outcome hash.
    pub outcome_fingerprint: String,
    /// Exact queued-continuation checkpoint fingerprint. The checkpoint ID is
    /// the adoption ID so the link cannot be swapped.
    pub checkpoint_fingerprint: String,
    /// Protected selected event or typed bounded limit result.
    #[backup(redact)]
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_outcome: Option<serde_json::Value>,
    /// Queued/claimed/consumed/cancelled/failed/recovery-required lifecycle.
    #[filterable(type = "string")]
    pub state: String,
    /// Timestamp when the existing run queue became authoritative.
    #[sortable]
    pub queued_at: i64,
    /// Fresh run attempt that claimed this adoption, when any.
    pub claimed_attempt_id: Option<graphql_orm::uuid::Uuid>,
    /// Fresh run generation that claimed this adoption, when any.
    pub claimed_lease_generation: Option<i64>,
    /// Timestamp after a protected continuation consumed the adoption.
    pub consumed_at: Option<i64>,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Immutable run-attempt/fence history.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_run_attempts",
    plural = "GraphqlOrmAiRunAttempts",
    default_sort = "claimed_at ASC",
    append_only = true,
    // One attempt per fencing generation of a run.
    unique_index = "run_id, lease_generation",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiRunAttemptRecord {
    /// Attempt ID.
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Run ID.
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    /// Fencing generation.
    pub lease_generation: i64,
    /// Worker owner.
    pub worker_id: String,
    /// Claim time.
    #[sortable]
    pub claimed_at: i64,
    /// Finish time.
    pub finished_at: Option<i64>,
    /// Provider response reference.
    pub provider_response_id: Option<String>,
    /// Safe recovery classification/outcome.
    pub outcome_code: Option<String>,
}

/// Immutable lease-release fact for one run attempt.
///
/// Attempt claims and their outcomes are separate append-only rows so worker
/// history never depends on mutating an already-recorded fence claim. Most
/// outcomes are terminal, retry or recovery facts; bounded subscription and
/// retained-provider approval waits record their nonterminal waiting state
/// because those transitions deliberately end the run-worker lease while
/// leaving a separately fenced waiter or one-shot approval live.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_run_attempt_outcomes",
    plural = "GraphqlOrmAiRunAttemptOutcomes",
    default_sort = "finished_at ASC",
    append_only = true,
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiRunAttemptOutcomeRecord {
    /// Outcome fact ID.
    #[primary_key]
    pub id: graphql_orm::uuid::Uuid,
    /// Exact claim/attempt receiving this outcome. At most one outcome exists.
    #[unique]
    #[filterable(type = "uuid")]
    pub attempt_id: graphql_orm::uuid::Uuid,
    /// Owning run.
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    /// Exact fencing generation of the claim.
    pub lease_generation: i64,
    /// Worker that owned the claim.
    pub worker_id: String,
    /// Durable run state reached by this attempt.
    #[filterable(type = "string")]
    pub final_state: String,
    /// Safe machine-readable outcome classification.
    pub outcome_code: String,
    /// Optional provider response reference; never response content.
    pub provider_response_id: Option<String>,
    /// Completion/recovery timestamp.
    #[sortable]
    pub finished_at: i64,
}

/// Ordered run step.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_run_steps",
    plural = "GraphqlOrmAiRunSteps",
    default_sort = "step_index ASC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiRunStepRecord {
    /// Step ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Run ID.
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    /// Stable step order.
    #[filterable(type = "number")]
    #[sortable]
    pub step_index: i64,
    /// Provider/tool/approval/context step kind.
    pub step_kind: String,
    /// Durable state.
    pub state: String,
    /// Attempt/fencing generation that owns the result.
    pub lease_generation: i64,
    /// Start timestamp.
    pub started_at: Option<i64>,
    /// Finish timestamp.
    pub finished_at: Option<i64>,
    /// Safe error code.
    pub error_code: Option<String>,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Immutable fenced coordinator checkpoint containing redacted recovery
/// metadata and, when present, a protected exact resumable payload.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[graphql_orm(projection(
        name = "AiRunCheckpointRetentionProjection",
        fields = [
            id,
            run_id,
            attempt_id,
            lease_generation,
            checkpoint_kind,
            provider_response_id,
            budget_reservation_id,
            assistant_message_id,
            checkpoint_hash,
            created_at
        ],
        private = true
))]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_run_checkpoints",
        plural = "GraphqlOrmAiRunCheckpoints",
        default_sort = "created_at ASC, id ASC",
        append_only = true,
        retention_purge = "graphql_orm_ai.run_checkpoint.retention_purge"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_run_checkpoints",
        plural = "GraphqlOrmAiRunCheckpoints",
        default_sort = "created_at ASC, id ASC",
        append_only = true,
        retention_purge = "graphql_orm_ai.run_checkpoint.retention_purge"
    )
)]
#[cfg_attr(
    feature = "mssql",
    graphql_entity(
        backend = "mssql",
        schema_policy = "external_writable",
        exact_string_filters = true,
        table = "graphql_orm_ai_run_checkpoints",
        plural = "GraphqlOrmAiRunCheckpoints",
        default_sort = "created_at ASC, id ASC",
        append_only = true
    )
)]
pub(crate) struct AiRunCheckpointRecord {
    /// Checkpoint ID, assigned by the owning fenced transaction.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    #[sortable]
    pub id: graphql_orm::uuid::Uuid,
    /// Owning run.
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    /// Exact attempt that committed the checkpoint.
    #[filterable(type = "uuid")]
    pub attempt_id: graphql_orm::uuid::Uuid,
    /// Exact fencing generation that committed the checkpoint.
    pub lease_generation: i64,
    /// Stable redacted phase value.
    #[filterable(type = "string")]
    pub checkpoint_kind: String,
    /// Safe provider response reference, never response content.
    pub provider_response_id: Option<String>,
    /// Atomic budget/usage correlation for the settled provider turn.
    pub budget_reservation_id: Option<graphql_orm::uuid::Uuid>,
    /// Durable assistant message proving final protected output persistence.
    pub assistant_message_id: Option<graphql_orm::uuid::Uuid>,
    /// Protected provider-turn or completed-tool-batch state. This field is
    /// never exposed through generated reads and is absent for final-output
    /// checkpoints whose message/block rows are the durable proof.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_state: Option<serde_json::Value>,
    /// Stable hash over every recovery-relevant redacted field.
    pub checkpoint_hash: String,
    /// Checkpoint commit time.
    #[sortable]
    pub created_at: i64,
}

/// Model-requested tool invocation and protected result.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_tool_calls",
    plural = "GraphqlOrmAiToolCalls",
    default_sort = "created_at ASC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiToolCallRecord {
    /// Tool-call ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Run ID.
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    /// Unique hash of run ID and opaque provider call ID.
    #[unique]
    pub provider_call_key: String,
    /// Opaque provider call ID required for exact continuation binding.
    pub provider_call_id: String,
    /// Exact provider family that emitted the call.
    pub provider_kind: Option<String>,
    /// Exact provider model that emitted the call.
    pub provider_model: Option<String>,
    /// Provider response containing the call, when emitted.
    pub provider_response_id: Option<String>,
    /// Settled provider-turn budget/usage correlation.
    pub budget_reservation_id: Option<graphql_orm::uuid::Uuid>,
    /// Zero-based provider turn within the bounded agent loop.
    pub provider_turn_index: i64,
    /// Zero-based call order within the provider turn.
    pub tool_call_index: i64,
    /// Stable ID of the tool or capability that runs. For a call routed
    /// through the fixed capability broker this is the resolved capability.
    pub tool_id: String,
    /// Exact descriptor or capability fingerprint of [`Self::tool_id`].
    pub tool_fingerprint: String,
    /// Provider-facing tool ID when it differs from [`Self::tool_id`]: the
    /// fixed broker execute definition of a broker-routed call. Null for a
    /// direct call, whose provider-facing identity is [`Self::tool_id`].
    pub provider_tool_id: Option<String>,
    /// Provider-facing definition fingerprint, set exactly when
    /// [`Self::provider_tool_id`] is set.
    pub provider_tool_fingerprint: Option<String>,
    /// Non-secret crate-authored execution provenance; never a grant by itself.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub execution_provenance: Option<serde_json::Value>,
    /// Protected arguments.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_arguments: Option<serde_json::Value>,
    /// Canonical argument hash used for approvals/idempotency.
    pub argument_hash: String,
    /// Protected result.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_result: Option<serde_json::Value>,
    /// Protected immutable origin/result/media correlation, retained before any source disclosure.
    /// Null legacy sources cannot supply current Restricted/media authority.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_result_source: Option<serde_json::Value>,
    /// Timestamp when retention removed protected content.
    pub payload_purged_at: Option<i64>,
    /// Risk class.
    pub risk: String,
    /// Authorization decision code.
    pub authorization_code: Option<String>,
    /// Current host tool-policy version used at execution.
    pub authorization_policy_version: Option<String>,
    /// Safe current authorization-state digest.
    pub authorization_state_digest: Option<String>,
    /// Exact static result-disclosure schema fingerprint.
    pub disclosure_schema_fingerprint: Option<String>,
    /// Highest static/runtime-tightened result classification.
    pub result_classification: Option<String>,
    /// Immutable egress decision authorizing the result's model disclosure.
    pub result_egress_decision_id: Option<graphql_orm::uuid::Uuid>,
    /// Exact redacted manifest hash bound to the egress decision.
    pub result_egress_manifest_hash: Option<String>,
    /// Safe ordinary application audit correlation, never provider-facing.
    pub application_audit_ref: Option<String>,
    /// Approval ID.
    pub approval_id: Option<graphql_orm::uuid::Uuid>,
    /// Stable idempotency key when supported.
    pub idempotency_key: Option<String>,
    /// Original server-owned correlation reference.
    pub correlation_id: Option<String>,
    /// Original server-owned causation reference.
    pub causation_id: Option<String>,
    /// Safe delegation/grant reference, never a credential.
    pub delegation_reference: Option<String>,
    /// Attempt/fencing generation that owns the result.
    pub lease_generation: i64,
    /// Durable state.
    #[filterable(type = "string")]
    pub state: String,
    /// Created timestamp.
    #[sortable]
    pub created_at: i64,
    /// Completed timestamp.
    pub completed_at: Option<i64>,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

impl AiToolCallRecord {
    /// Tool ID the provider called and every tool result answers.
    pub(crate) fn provider_facing_tool_id(&self) -> &str {
        self.provider_tool_id.as_deref().unwrap_or(&self.tool_id)
    }

    /// Definition fingerprint the provider called.
    pub(crate) fn provider_facing_tool_fingerprint(&self) -> &str {
        self.provider_tool_fingerprint
            .as_deref()
            .unwrap_or(&self.tool_fingerprint)
    }
}

/// Non-approvable preparation retained while a native provider turn settles.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_native_approval_candidates",
    plural = "GraphqlOrmAiNativeApprovalCandidates",
    default_sort = "created_at ASC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, PartialEq,
)]
pub(crate) struct AiNativeApprovalCandidateRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    pub attempt_id: graphql_orm::uuid::Uuid,
    pub lease_generation: i64,
    /// A native provider turn can prepare at most one consequential action.
    #[unique]
    pub budget_reservation_id: graphql_orm::uuid::Uuid,
    pub binding_hash: String,
    pub preview_hash: String,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_preparation: Option<serde_json::Value>,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_control_receipt: Option<serde_json::Value>,
    pub control_receipt_hash: Option<String>,
    pub control_egress_decision_id: Option<graphql_orm::uuid::Uuid>,
    pub control_egress_manifest_hash: Option<String>,
    #[filterable(type = "string")]
    pub state: String,
    pub final_approval_id: Option<graphql_orm::uuid::Uuid>,
    pub settled_checkpoint_id: Option<graphql_orm::uuid::Uuid>,
    pub payload_purged_at: Option<i64>,
    #[sortable]
    pub created_at: i64,
    pub finalized_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

impl std::fmt::Debug for AiNativeApprovalCandidateRecord {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiNativeApprovalCandidateRecord")
            .field("id", &self.id)
            .field("run_id", &self.run_id)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

/// Expiring, argument-bound tool approval.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_approvals",
    plural = "GraphqlOrmAiApprovals",
    default_sort = "created_at ASC",
    keyset = "created_at asc, id asc",
    // One approval per tool call.
    unique_index = "tool_call_id",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiApprovalRecord {
    /// Approval ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Tool call.
    #[filterable(type = "uuid")]
    pub tool_call_id: graphql_orm::uuid::Uuid,
    /// Session.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Principal subject requesting/approving.
    pub principal_subject: String,
    /// Fingerprint of the safe durable principal reference.
    pub principal_reference_fingerprint: String,
    /// Original/delegated actor subject.
    pub delegated_actor_subject: Option<String>,
    /// Safe delegation/grant reference, never a credential.
    pub delegation_reference: Option<String>,
    /// Bound canonical argument hash.
    pub argument_hash: String,
    /// Bound tool fingerprint.
    pub tool_fingerprint: String,
    /// Complete action-envelope hash.
    pub binding_hash: String,
    /// Logical local/remote execution target.
    pub execution_target_id: String,
    /// Exact target schema fingerprint.
    pub target_schema_fingerprint: String,
    /// Exact server-authored operation name.
    pub operation_name: String,
    /// Exact server-authored operation-document hash.
    pub operation_document_hash: String,
    /// Exact result-projection fingerprint.
    pub result_projection_fingerprint: String,
    /// Exact static disclosure-schema fingerprint.
    pub disclosure_schema_fingerprint: String,
    /// Current tool/scope/application policy version.
    pub policy_version: String,
    /// Safe authorization-state/precondition digest.
    pub authorization_state_digest: String,
    /// Protected exact resource/version bindings.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_resource_bindings: Option<serde_json::Value>,
    /// Protected server-generated canonical action preview.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_action_preview: Option<serde_json::Value>,
    /// Timestamp when retention removed protected content.
    pub payload_purged_at: Option<i64>,
    /// Canonical action-preview hash.
    pub action_preview_hash: String,
    /// Pending/approved/resume-claimed/denied/expired/revoked/consumed state.
    #[filterable(type = "string")]
    pub state: String,
    /// Recent-MFA requirement.
    pub recent_mfa_required: bool,
    /// Approver subject.
    pub approver_subject: Option<String>,
    /// Created timestamp.
    #[sortable]
    pub created_at: i64,
    /// Expiry timestamp.
    pub expires_at: i64,
    /// Decision timestamp.
    pub decided_at: Option<i64>,
    /// Maximum atomic consumption count; one for one-shot approvals.
    pub maximum_uses: i64,
    /// Current atomic consumption count.
    pub consumed_uses: i64,
    /// One-shot consumption timestamp.
    pub consumed_at: Option<i64>,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// AI-owned structured suggestion envelope.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_proposals",
    plural = "GraphqlOrmAiProposals",
    default_sort = "created_at DESC",
    keyset = "created_at desc, id desc",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_proposal_items",
    plural = "GraphqlOrmAiProposalItems",
    default_sort = "item_index ASC",
    keyset = "item_index asc, id asc",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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

/// Protected compacted context through a stable session sequence.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_context_checkpoints",
    plural = "GraphqlOrmAiContextCheckpoints",
    default_sort = "through_sequence DESC",
    keyset = "through_sequence desc, id desc",
    // One checkpoint per compacted session position.
    unique_index = "session_id, through_sequence",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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

/// Scoped skill identity. Skill instructions live in immutable versions.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_skills",
    plural = "GraphqlOrmAiSkills",
    default_sort = "name ASC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_skill_versions",
    plural = "GraphqlOrmAiSkillVersions",
    default_sort = "created_at DESC",
    append_only = true,
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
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

/// Append-oriented provider/model usage and cost fact.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_usage_entries",
    plural = "GraphqlOrmAiUsageEntries",
    default_sort = "created_at DESC",
    append_only = true,
    keyset = "created_at desc, id desc",
    index(
        name = "idx_graphql_orm_ai_usage_entries_created_id",
        columns = ["created_at", "id"],
        directions = ["desc", "desc"]
    ),
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiUsageEntryRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[unique]
    #[filterable(type = "uuid")]
    pub budget_reservation_id: graphql_orm::uuid::Uuid,
    #[filterable(type = "string")]
    pub scope_kind: String,
    #[filterable(type = "string")]
    pub scope_id: String,
    #[filterable(type = "string")]
    pub tenant_id: Option<String>,
    #[filterable(type = "string")]
    pub principal_kind: String,
    #[filterable(type = "string")]
    pub principal_subject: String,
    pub session_id: Option<graphql_orm::uuid::Uuid>,
    #[filterable(type = "uuid")]
    pub run_id: Option<graphql_orm::uuid::Uuid>,
    #[filterable(type = "string")]
    pub provider_kind: String,
    #[filterable(type = "string")]
    pub provider_model: String,
    pub input_tokens: i64,
    pub cached_input_tokens: i64,
    #[graphql_orm(default = "0")]
    pub cache_write_input_tokens: i64,
    pub output_tokens: i64,
    #[graphql_orm(default = "0")]
    pub reasoning_output_tokens: i64,
    #[filterable(type = "string")]
    pub harness_kind: Option<String>,
    #[filterable(type = "string")]
    pub provider_instance_id: Option<String>,
    pub tool_units: i64,
    pub image_units: i64,
    pub cost_microunits: Option<i64>,
    pub cache_savings_microunits: Option<i64>,
    #[filterable(type = "int64")]
    #[sortable]
    pub created_at: i64,
}

/// Append-oriented, consent-gated external harness usage fact ingested with
/// scope-isolated idempotent deduplication (`scope_key`, `dedupe_key`).
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_external_usage_entries",
    plural = "GraphqlOrmAiExternalUsageEntries",
    default_sort = "recorded_at DESC",
    append_only = true,
    keyset = "recorded_at desc, id desc",
    unique_composite = "scope_key, dedupe_key",
    index(
        name = "idx_graphql_orm_ai_external_usage_scope_recorded",
        columns = ["scope_key", "recorded_at", "id"],
        directions = ["asc", "desc", "desc"]
    ),
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiExternalUsageEntryRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "string")]
    pub scope_key: String,
    #[filterable(type = "string")]
    pub dedupe_key: String,
    #[filterable(type = "string")]
    pub scope_kind: String,
    #[filterable(type = "string")]
    pub scope_id: String,
    #[filterable(type = "string")]
    pub tenant_id: Option<String>,
    #[filterable(type = "string")]
    pub principal_kind: String,
    #[filterable(type = "string")]
    pub principal_subject: String,
    #[filterable(type = "string")]
    pub external_session_id: String,
    #[filterable(type = "string")]
    pub provider_kind: String,
    #[filterable(type = "string")]
    pub harness_kind: String,
    #[filterable(type = "string")]
    pub provider_instance_id: String,
    #[filterable(type = "string")]
    pub provider_model: String,
    pub uncached_input_tokens: i64,
    pub cached_input_tokens: i64,
    pub cache_write_input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_output_tokens: i64,
    pub cost_microunits: Option<i64>,
    pub cache_savings_microunits: Option<i64>,
    #[filterable(type = "int64")]
    #[sortable]
    pub recorded_at: i64,
    #[filterable(type = "int64")]
    #[sortable]
    pub created_at: i64,
}

/// Content-free binding for one fenced provider background submission.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_provider_background_submissions",
    plural = "GraphqlOrmAiProviderBackgroundSubmissions",
    default_sort = "created_at ASC",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(GraphQLEntity, GraphQLOperations)]
#[cfg_attr(feature = "mssql", graphql_orm(conditional_index(
    name = "uidx_ai_background_provider_response",
    columns = ["provider_response_id"],
    unique = true,
    predicate_field = "provider_response_id",
    predicate_not_null = true
)))]
#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub(crate) struct AiProviderBackgroundSubmissionRecord {
    /// Opaque deterministic submission identity embedded in provider metadata.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    #[sortable]
    pub id: graphql_orm::uuid::Uuid,
    /// Full SHA-256 collision check for `id`.
    #[unique]
    pub submission_key: String,
    /// Exact owning session.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Exact owning run.
    #[filterable(type = "uuid")]
    pub run_id: graphql_orm::uuid::Uuid,
    /// Original fenced attempt. One attempt may submit at most one response.
    #[unique]
    #[filterable(type = "uuid")]
    pub attempt_id: graphql_orm::uuid::Uuid,
    /// Original lease generation.
    pub lease_generation: i64,
    /// Exact provider family.
    pub provider_kind: String,
    /// Exact logical provider profile.
    pub provider_profile_id: String,
    /// Exact requested model/routing key.
    pub provider_model: String,
    /// Exact provider-enforced output-token ceiling.
    pub maximum_output_tokens: i64,
    /// Whether an acknowledgement reports durable response storage.
    pub provider_store: Option<bool>,
    /// SHA-256 of the canonical provider-neutral model request; never content.
    pub request_hash: String,
    /// Atomic budget reservation left uncertain until terminal reconciliation.
    #[unique]
    pub budget_reservation_id: graphql_orm::uuid::Uuid,
    /// Durable allow decision for the exact model-inference manifest.
    pub egress_decision_id: graphql_orm::uuid::Uuid,
    /// Exact redacted model-inference manifest hash.
    pub egress_manifest_hash: String,
    /// Provider response reference returned by a successful create call.
    #[cfg_attr(not(feature = "mssql"), unique)]
    pub provider_response_id: Option<String>,
    /// Bounded provider status observed in the create acknowledgement.
    pub provider_status: Option<String>,
    /// Durable local lifecycle state.
    #[filterable(type = "string")]
    pub state: String,
    /// Safe redacted failure/recovery code, when classified later.
    pub safe_error_code: Option<String>,
    /// Preparation time before external I/O.
    #[sortable]
    pub created_at: i64,
    /// Provider response creation time from the acknowledgement.
    pub provider_created_at: Option<i64>,
    /// Local time when the acknowledgement was fenced into the wait state.
    pub submitted_at: Option<i64>,
    /// Current reconciliation owner. It grants no provider or run authority.
    pub reconciliation_owner: Option<String>,
    /// Monotonic reconciliation claim generation.
    #[graphql_orm(default = "0")]
    pub reconciliation_generation: i64,
    /// Deadline after which another reconciler may reclaim the submission.
    #[filterable(type = "number")]
    pub reconciliation_lease_expires_at: Option<i64>,
    /// Earliest time at which this row may be claimed or reclaimed.
    #[filterable(type = "number")]
    #[sortable]
    pub reconciliation_next_attempt_at: Option<i64>,
    /// Bounded read-only retrieval retry count.
    #[graphql_orm(default = "0")]
    pub reconciliation_retry_count: i64,
    /// Fixed provider-retention deadline captured when acknowledgement is bound.
    #[filterable(type = "number")]
    #[sortable]
    pub reconciliation_deadline: Option<i64>,
    /// Local time when the complete terminal graph committed.
    pub reconciled_at: Option<i64>,
    /// Current allow decision authorizing exact response retrieval.
    pub retrieval_egress_decision_id: Option<graphql_orm::uuid::Uuid>,
    /// Successful terminal assistant message and output checkpoint.
    pub terminal_message_id: Option<graphql_orm::uuid::Uuid>,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Idempotent receipt for a provider background/webhook event.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_provider_webhook_receipts",
    plural = "GraphqlOrmAiProviderWebhookReceipts",
    default_sort = "received_at DESC",
    index = "provider_kind,provider_profile_id,provider_response_id,state",
    repository_mutations = true,
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiProviderWebhookReceiptRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    #[sortable]
    pub id: graphql_orm::uuid::Uuid,
    pub receipt_key: String,
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "string")]
    pub provider_kind: String,
    #[filterable(type = "string")]
    pub provider_profile_id: String,
    #[filterable(type = "string")]
    #[sortable]
    pub provider_event_id: String,
    pub provider_event_kind: String,
    pub provider_created_at: i64,
    #[filterable(type = "string")]
    pub provider_response_id: Option<String>,
    #[filterable(type = "uuid")]
    pub run_id: Option<graphql_orm::uuid::Uuid>,
    #[filterable(type = "uuid")]
    pub attempt_id: Option<graphql_orm::uuid::Uuid>,
    pub signature_verified: bool,
    #[filterable(type = "string")]
    pub state: String,
    pub safe_error_code: Option<String>,
    #[sortable]
    pub received_at: i64,
    pub processed_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Immutable redacted action/audit fact containing no prompts or arguments.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_audit_events",
    plural = "GraphqlOrmAiAuditEvents",
    default_sort = "created_at DESC",
    append_only = true,
    keyset = "created_at desc, id desc",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiAuditEventRecord {
    #[primary_key]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    pub actor_principal_kind: String,
    pub actor_subject: String,
    #[filterable(type = "string")]
    pub action: String,
    pub resource_kind: String,
    pub resource_reference: String,
    pub outcome: String,
    pub reason_code: String,
    pub correlation_id: String,
    pub causation_id: Option<String>,
    pub policy_version: Option<String>,
    #[sortable]
    pub created_at: i64,
}

/// Provider-retained response the crate deletes once its session is deleted.
///
/// A row is written in the same transaction that first persists a retained
/// OpenAI response identifier for a run. It never holds response content.
/// Session retention moves it from `retained` to `delete_required` after the
/// deleting-session cutoff; the stored-response cleanup pass then deletes the
/// exact response through a host-installed deletion boundary. A confirmed
/// deletion removes the row. After the bounded attempts it ends in the
/// terminal `cleanup_unconfirmed` state, keeping the identifier for operator
/// follow-up; it is never reported as deleted.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_stored_provider_responses",
    plural = "GraphqlOrmAiStoredProviderResponses",
    default_sort = "created_at ASC",
    keyset = "created_at asc, id asc",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiStoredProviderResponseRecord {
    /// Deterministic identity of the provider kind, profile and response.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Session whose deletion makes the response due.
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    /// Exact provider family that retains the response.
    pub provider_kind: String,
    /// Exact logical provider profile whose credential stored the response.
    pub provider_profile_id: String,
    /// Exact provider response identifier; never response content.
    pub provider_response_id: String,
    /// `retained`, `delete_required`, `cleanup_in_progress`,
    /// `cleanup_backoff` or `cleanup_unconfirmed`.
    #[filterable(type = "string")]
    pub cleanup_state: String,
    /// Monotonic cleanup claim generation.
    pub cleanup_generation: i64,
    /// Deadline after which another worker may reclaim an in-progress row.
    #[filterable(type = "int64")]
    pub cleanup_lease_expires_at: Option<i64>,
    /// Earliest retry time after an unconfirmed deletion.
    #[filterable(type = "int64")]
    pub cleanup_next_attempt_at: Option<i64>,
    /// Persisted intent written before the latest provider deletion request.
    pub provider_delete_requested_at: Option<i64>,
    /// Number of provider deletion intents, including interrupted calls.
    pub provider_delete_attempts: i64,
    #[sortable]
    pub created_at: i64,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Durable cleanup command for an obsolete or compensating secret reference.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_secret_cleanup",
    plural = "GraphqlOrmAiSecretCleanup",
    default_sort = "created_at ASC",
    keyset = "created_at asc, id asc",
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiSecretCleanupRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Opaque reference only; redacted from backups and disclosed only to an
    /// authorized host cleanup caller, never to models or clients.
    #[backup(redact)]
    pub secret_reference: String,
    /// Exact configuration scope; legacy unscoped commands require operator review.
    #[filterable(type = "string")]
    pub scope_key: Option<String>,
    pub reason_code: String,
    #[filterable(type = "string")]
    pub state: String,
    pub retry_count: i64,
    pub next_attempt_at: Option<i64>,
    pub completed_at: Option<i64>,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
    #[sortable]
    pub created_at: i64,
}

/// Redacted immutable external-transfer decision.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_egress_events",
    plural = "GraphqlOrmAiEgressEvents",
    default_sort = "created_at ASC",
    append_only = true,
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiEgressEventRecord {
    /// Decision ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Optional run.
    #[filterable(type = "uuid")]
    pub run_id: Option<graphql_orm::uuid::Uuid>,
    /// Principal subject.
    pub principal_subject: String,
    /// Scope kind.
    pub scope_kind: String,
    /// Scope ID.
    pub scope_id: String,
    /// Exact redacted manifest hash.
    pub manifest_hash: String,
    /// Provider/destination class.
    pub destination: String,
    /// Capability.
    pub capability: String,
    /// Maximum classification.
    pub classification: String,
    /// Allow/deny outcome.
    pub outcome: String,
    /// Stable reason code.
    pub reason_code: String,
    /// Applied policy version.
    pub policy_version: String,
    /// Estimated bytes.
    pub estimated_bytes: i64,
    /// Estimated tokens.
    pub estimated_tokens: i64,
    /// Created timestamp.
    #[sortable]
    pub created_at: i64,
}

/// Crate-owned runtime recovery epoch ledger.
///
/// The latest row (by `epoch_sequence`) decides whether workers may claim
/// runs or consume approvals. `recorded_locally_at` is excluded from portable
/// backups, so a row restored from a portable backup is never live and the
/// restored store stays closed until [`crate::OrmAiRuntimeRecoveryService`]
/// records a new epoch.
#[backend_selected_graphql_entity(
    table = "graphql_orm_ai_runtime_recovery",
    plural = "GraphqlOrmAiRuntimeRecovery",
    default_sort = "created_at DESC",
    unique_index(
        name = "graphql_orm_ai_runtime_recovery_epoch_sequence",
        columns = ["epoch_sequence"]
    ),
    mssql(schema_policy = "external_writable", exact_string_filters = true)
)]
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
pub(crate) struct AiRuntimeRecoveryRecord {
    /// Recovery epoch ID.
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    /// Strictly increasing ledger position; the highest value is current.
    ///
    /// A constant default and a separate unique index keep the column
    /// addable to an existing table on every backend; SQLite refuses
    /// `ADD COLUMN ... UNIQUE`. Recorded epochs occupy `1..i64::MAX`. A
    /// current row outside that range is never live and never yields a
    /// readiness proof, and no epoch is recorded at such a position: a
    /// successor beyond `i64::MAX - 1` fails instead.
    #[sortable]
    #[graphql_orm(default = "0")]
    pub epoch_sequence: i64,
    /// Schema module version.
    pub module_version: String,
    /// Schema module fingerprint.
    pub module_fingerprint: String,
    /// `live` or `restore_closed`.
    pub state: String,
    /// Whether this epoch was recorded as able to open the runtime.
    pub start_gate_open: bool,
    /// Set when this deployment recorded the row. Portable backups exclude
    /// it, so a row restored from a portable backup is neither live nor an
    /// acknowledgeable restore closure.
    #[backup(exclude)]
    pub recorded_locally_at: Option<i64>,
    /// Fatal issue count.
    pub fatal_issue_count: i64,
    /// Warning count.
    pub warning_count: i64,
    /// Redacted action counts.
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub action_counts: serde_json::Value,
    /// Operator subject.
    pub operator_subject: Option<String>,
    /// Created timestamp.
    #[sortable]
    pub created_at: i64,
    /// Completed timestamp.
    pub completed_at: Option<i64>,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Stable schema module ID.
pub const AI_SCHEMA_MODULE_ID: &str = "com.dastari.graphql-orm-ai";
/// Current AI schema module version.
pub const AI_SCHEMA_MODULE_VERSION: &str = "0.91.0";
/// Reserved table namespace.
pub const AI_TABLE_NAMESPACE: &str = "graphql_orm_ai_";

static AI_SCHEMA_DESCRIPTOR: SchemaModuleDescriptor = SchemaModuleDescriptor::new(
    AI_SCHEMA_MODULE_ID,
    AI_SCHEMA_MODULE_VERSION,
    AI_TABLE_NAMESPACE,
);

static AI_RESTORE_HOOKS: [SchemaModuleRestoreHook; 4] = [
    SchemaModuleRestoreHook {
        hook_id: "ai-restore-preflight",
        phase: SchemaModuleRestorePhase::Preflight,
    },
    SchemaModuleRestoreHook {
        hook_id: "ai-runtime-reconcile",
        phase: SchemaModuleRestorePhase::Reconcile,
    },
    SchemaModuleRestoreHook {
        hook_id: "ai-runtime-validate",
        phase: SchemaModuleRestorePhase::Validate,
    },
    SchemaModuleRestoreHook {
        hook_id: "ai-runtime-readiness",
        phase: SchemaModuleRestorePhase::Readiness,
    },
];

/// AI-owned migration/backup/restore module.
#[derive(Clone, Copy, Debug, Default)]
pub struct AiSchemaModule;

impl OrmSchemaModule for AiSchemaModule {
    fn descriptor(&self) -> &SchemaModuleDescriptor {
        &AI_SCHEMA_DESCRIPTOR
    }

    fn entities(&self) -> &[&'static EntityMetadata] {
        static ENTITIES: OnceLock<Vec<&'static EntityMetadata>> = OnceLock::new();
        ENTITIES.get_or_init(|| {
            vec![
                AiScopePolicyRecord::metadata(),
                AiProviderProfileRecord::metadata(),
                AiModelRouteRecord::metadata(),
                AiContentProtectionPolicyRecord::metadata(),
                AiEgressPolicyRecord::metadata(),
                AiEgressConsentRecord::metadata(),
                AiToolPolicyRecord::metadata(),
                AiRetentionPolicyRecord::metadata(),
                AiBudgetPolicyRecord::metadata(),
                AiPricingPolicyRecord::metadata(),
                AiBudgetCounterRecord::metadata(),
                AiBudgetReservationRecord::metadata(),
                AiSessionRecord::metadata(),
                AiSessionTitleMutationRecord::metadata(),
                AiSessionTitleWorkRecord::metadata(),
                AiSessionParticipantRecord::metadata(),
                AiSessionTriageRecord::metadata(),
                AiSessionVisitRecord::metadata(),
                AiSessionEventRecord::metadata(),
                AiInboxStreamRecord::metadata(),
                AiInboxEventRecord::metadata(),
                AiMessageRecord::metadata(),
                AiMessageBlockRecord::metadata(),
                AiAttachmentRecord::metadata(),
                AiAttachmentArtifactRecord::metadata(),
                AiRunRecord::metadata(),
                AiRunCancellationRequestRecord::metadata(),
                AiRunFailureDispositionRecord::metadata(),
                AiSubscriptionWaiterRecord::metadata(),
                AiSubscriptionWaitAdoptionRecord::metadata(),
                AiRunAttemptRecord::metadata(),
                AiRunAttemptOutcomeRecord::metadata(),
                AiRunStepRecord::metadata(),
                AiRunCheckpointRecord::metadata(),
                AiToolCallRecord::metadata(),
                AiToolResultSourceRecord::metadata(),
                AiNativeApprovalCandidateRecord::metadata(),
                AiApprovalRecord::metadata(),
                AiProposalRecord::metadata(),
                AiProposalItemRecord::metadata(),
                AiContextCheckpointRecord::metadata(),
                AiSkillRecord::metadata(),
                AiSkillVersionRecord::metadata(),
                AiUsageEntryRecord::metadata(),
                AiExternalUsageEntryRecord::metadata(),
                AiProviderBackgroundSubmissionRecord::metadata(),
                crate::orm_provider_session::AiProviderSessionBindingRecord::metadata(),
                AiProviderWebhookReceiptRecord::metadata(),
                AiAuditEventRecord::metadata(),
                AiSecretCleanupRecord::metadata(),
                AiStoredProviderResponseRecord::metadata(),
                AiEgressEventRecord::metadata(),
                AiRuntimeRecoveryRecord::metadata(),
            ]
        })
    }

    fn restore_hooks(&self) -> &[SchemaModuleRestoreHook] {
        &AI_RESTORE_HOOKS
    }
}
