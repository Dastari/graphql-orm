//! Budget, pricing, reservation, and usage persistence records.

use graphql_orm::prelude::*;

/// Scope/user budget counters and hard limits.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_budget_policies",
        plural = "GraphqlOrmAiBudgetPolicies",
        default_sort = "updated_at DESC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_budget_policies",
        plural = "GraphqlOrmAiBudgetPolicies",
        default_sort = "updated_at DESC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_budget_policies",
        plural = "GraphqlOrmAiBudgetPolicies",
        default_sort = "updated_at DESC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_pricing_policies",
        plural = "GraphqlOrmAiPricingPolicies",
        default_sort = "created_at DESC",
        append_only = true,
        keyset = "created_at desc, id desc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_pricing_policies",
        plural = "GraphqlOrmAiPricingPolicies",
        default_sort = "created_at DESC",
        append_only = true,
        keyset = "created_at desc, id desc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_pricing_policies",
        plural = "GraphqlOrmAiPricingPolicies",
        default_sort = "created_at DESC",
        append_only = true,
        keyset = "created_at desc, id desc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_budget_counters",
        plural = "GraphqlOrmAiBudgetCounters",
        default_sort = "period_started_at DESC",
        unique_composite = "budget_policy_id, period_key",
        upsert = "budget_policy_id, period_key"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_budget_counters",
        plural = "GraphqlOrmAiBudgetCounters",
        default_sort = "period_started_at DESC",
        unique_composite = "budget_policy_id, period_key",
        upsert = "budget_policy_id, period_key"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_budget_counters",
        plural = "GraphqlOrmAiBudgetCounters",
        default_sort = "period_started_at DESC",
        unique_composite = "budget_policy_id, period_key",
        upsert = "budget_policy_id, period_key",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_budget_reservations",
        plural = "GraphqlOrmAiBudgetReservations",
        default_sort = "created_at DESC",
        unique_composite = "principal_kind, principal_subject, idempotency_key",
        index(
        name = "idx_graphql_orm_ai_budget_reservations_scope_state",
        columns = ["scope_kind", "scope_id", "tenant_id", "state", "expires_at"],
        directions = ["asc", "asc", "asc", "asc", "asc"]
    )
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_budget_reservations",
        plural = "GraphqlOrmAiBudgetReservations",
        default_sort = "created_at DESC",
        unique_composite = "principal_kind, principal_subject, idempotency_key",
        index(
        name = "idx_graphql_orm_ai_budget_reservations_scope_state",
        columns = ["scope_kind", "scope_id", "tenant_id", "state", "expires_at"],
        directions = ["asc", "asc", "asc", "asc", "asc"]
    )
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_budget_reservations",
        plural = "GraphqlOrmAiBudgetReservations",
        default_sort = "created_at DESC",
        unique_composite = "principal_kind, principal_subject, idempotency_key",
        index(
        name = "idx_graphql_orm_ai_budget_reservations_scope_state",
        columns = ["scope_kind", "scope_id", "tenant_id", "state", "expires_at"],
        directions = ["asc", "asc", "asc", "asc", "asc"]
    ),
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
    #[filterable(type = "int64")]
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

/// Append-oriented provider/model usage and cost fact.
///
/// The scope index exists on SQLite and PostgreSQL only: on SQL Server the
/// scope columns are `NVARCHAR(MAX)`, which cannot be an index key. It leaves
/// out `tenant_id` on purpose. With the tenant in the key, PostgreSQL could not
/// use the index order for a null tenant once keyset reads can use it (#1517).
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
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
        index(
        name = "idx_graphql_orm_ai_usage_entries_scope_created",
        columns = ["scope_kind", "scope_id", "created_at", "id"],
        directions = ["asc", "asc", "desc", "desc"]
    )
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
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
        index(
        name = "idx_graphql_orm_ai_usage_entries_scope_created",
        columns = ["scope_kind", "scope_id", "created_at", "id"],
        directions = ["asc", "asc", "desc", "desc"]
    )
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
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
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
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
    )
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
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
    )
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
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
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
