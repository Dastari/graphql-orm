//! Audit, egress-event, secret-cleanup, and runtime-recovery persistence records.

use graphql_orm::prelude::*;

/// Immutable redacted action/audit fact containing no prompts or arguments.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_audit_events",
        plural = "GraphqlOrmAiAuditEvents",
        default_sort = "created_at DESC",
        append_only = true,
        keyset = "created_at desc, id desc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_audit_events",
        plural = "GraphqlOrmAiAuditEvents",
        default_sort = "created_at DESC",
        append_only = true,
        keyset = "created_at desc, id desc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_audit_events",
        plural = "GraphqlOrmAiAuditEvents",
        default_sort = "created_at DESC",
        append_only = true,
        keyset = "created_at desc, id desc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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

/// Durable cleanup command for an obsolete or compensating secret reference.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_secret_cleanup",
        plural = "GraphqlOrmAiSecretCleanup",
        default_sort = "created_at ASC",
        keyset = "created_at asc, id asc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_secret_cleanup",
        plural = "GraphqlOrmAiSecretCleanup",
        default_sort = "created_at ASC",
        keyset = "created_at asc, id asc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_secret_cleanup",
        plural = "GraphqlOrmAiSecretCleanup",
        default_sort = "created_at ASC",
        keyset = "created_at asc, id asc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_egress_events",
        plural = "GraphqlOrmAiEgressEvents",
        default_sort = "created_at ASC",
        append_only = true
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_egress_events",
        plural = "GraphqlOrmAiEgressEvents",
        default_sort = "created_at ASC",
        append_only = true
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_egress_events",
        plural = "GraphqlOrmAiEgressEvents",
        default_sort = "created_at ASC",
        append_only = true,
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_runtime_recovery",
        plural = "GraphqlOrmAiRuntimeRecovery",
        default_sort = "created_at DESC",
        unique_index(
        name = "graphql_orm_ai_runtime_recovery_epoch_sequence",
        columns = ["epoch_sequence"]
    )
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_runtime_recovery",
        plural = "GraphqlOrmAiRuntimeRecovery",
        default_sort = "created_at DESC",
        unique_index(
        name = "graphql_orm_ai_runtime_recovery_epoch_sequence",
        columns = ["epoch_sequence"]
    )
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_runtime_recovery",
        plural = "GraphqlOrmAiRuntimeRecovery",
        default_sort = "created_at DESC",
        unique_index(
        name = "graphql_orm_ai_runtime_recovery_epoch_sequence",
        columns = ["epoch_sequence"]
    ),
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
