//! Private ORM entity record for protected provider-session bindings.

#![allow(missing_docs)]

use graphql_orm::prelude::*;

/// One protected, provider-neutral resume binding per AI session.
///
/// This private entity is intentionally not composed as GraphQL CRUD. The
/// cursor can be opened only through the fenced service below.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_provider_session_bindings",
        plural = "GraphqlOrmAiProviderSessionBindings",
        default_sort = "updated_at ASC, id ASC",
        unique_index = "session_id",
        index(
        name = "idx_graphql_orm_ai_provider_sessions_cleanup",
        columns = ["state", "cleanup_next_attempt_at", "updated_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    ),
        index(
        name = "idx_graphql_orm_ai_provider_sessions_expired_claim",
        columns = ["state", "claim_expires_at", "updated_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    ),
        index(
        name = "idx_graphql_orm_ai_provider_sessions_parked_wait",
        columns = ["state", "parked_expires_at", "updated_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    )
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_provider_session_bindings",
        plural = "GraphqlOrmAiProviderSessionBindings",
        default_sort = "updated_at ASC, id ASC",
        unique_index = "session_id",
        index(
        name = "idx_graphql_orm_ai_provider_sessions_cleanup",
        columns = ["state", "cleanup_next_attempt_at", "updated_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    ),
        index(
        name = "idx_graphql_orm_ai_provider_sessions_expired_claim",
        columns = ["state", "claim_expires_at", "updated_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    ),
        index(
        name = "idx_graphql_orm_ai_provider_sessions_parked_wait",
        columns = ["state", "parked_expires_at", "updated_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    )
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_provider_session_bindings",
        plural = "GraphqlOrmAiProviderSessionBindings",
        default_sort = "updated_at ASC, id ASC",
        unique_index = "session_id",
        index(
        name = "idx_graphql_orm_ai_provider_sessions_cleanup",
        columns = ["state", "cleanup_next_attempt_at", "updated_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    ),
        index(
        name = "idx_graphql_orm_ai_provider_sessions_expired_claim",
        columns = ["state", "claim_expires_at", "updated_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    ),
        index(
        name = "idx_graphql_orm_ai_provider_sessions_parked_wait",
        columns = ["state", "parked_expires_at", "updated_at", "id"],
        directions = ["asc", "asc", "asc", "asc"]
    ),
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
pub(crate) struct AiProviderSessionBindingRecord {
    #[primary_key]
    #[graphql_orm(auto_generated = false)]
    #[filterable(type = "uuid")]
    pub id: graphql_orm::uuid::Uuid,
    #[filterable(type = "uuid")]
    pub session_id: graphql_orm::uuid::Uuid,
    pub owner_principal_kind: String,
    pub owner_subject: String,
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub principal_reference: serde_json::Value,
    #[filterable(type = "string")]
    pub scope_key: String,
    pub scope_kind: String,
    pub scope_id: String,
    pub tenant_id: Option<String>,
    pub provider_kind: String,
    pub provider_profile_id: String,
    pub provider_model: String,
    pub registration_fingerprint: String,
    pub protocol_version: String,
    pub policy_fingerprint: String,
    /// SDK-owned fingerprint of the exact definitions installed at thread creation. Historical
    /// unknown values require verified cleanup before a changed static offering is admitted.
    pub installed_offering_fingerprint: Option<String>,
    pub cursor_kind: String,
    pub cursor_fingerprint: String,
    /// The cursor is never exposed through generated reads and is redacted
    /// from portable backups. Raw restore must quarantine the binding rather
    /// than resume it.
    #[backup(redact)]
    #[graphql_orm(json, read = false, filter = false, order = false, subscribe = false)]
    pub protected_cursor: Option<serde_json::Value>,
    pub through_message_sequence: i64,
    pub transcript_fingerprint: String,
    pub last_run_id: Option<graphql_orm::uuid::Uuid>,
    pub last_assistant_message_id: Option<graphql_orm::uuid::Uuid>,
    #[filterable(type = "string")]
    pub state: String,
    pub claimed_run_id: Option<graphql_orm::uuid::Uuid>,
    pub claimed_attempt_id: Option<graphql_orm::uuid::Uuid>,
    pub claimed_run_lease_generation: Option<i64>,
    pub claim_owner: Option<String>,
    pub claim_generation: i64,
    #[filterable(type = "int64")]
    pub claim_expires_at: Option<i64>,
    /// Closed approval/subscription wait kind while the retained cursor is
    /// parked. This is safe lifecycle metadata, never authority.
    pub parked_wait_kind: Option<String>,
    /// Exact durable approval or subscription-waiter identity.
    pub parked_wait_id: Option<graphql_orm::uuid::Uuid>,
    /// Monotonic parking generation, independent of run and claim fencing.
    pub park_generation: i64,
    /// Exact provider-turn checkpoint committed before parking.
    pub parked_source_checkpoint_id: Option<graphql_orm::uuid::Uuid>,
    /// Verified source checkpoint hash.
    pub parked_source_checkpoint_fingerprint: Option<String>,
    /// Latest durable wait checkpoint observed when parking was confirmed.
    pub parked_checkpoint_id: Option<graphql_orm::uuid::Uuid>,
    /// Verified hash of the confirmed durable wait checkpoint.
    pub parked_checkpoint_fingerprint: Option<String>,
    /// Fingerprint of the complete provider-retained continuation and source
    /// checkpoint; provider content is never stored here.
    pub parked_continuation_fingerprint: Option<String>,
    /// Time at which the exact run/wait/checkpoint graph was confirmed.
    pub parked_confirmed_at: Option<i64>,
    /// Bounded expiry inherited from the durable wait after confirmation.
    #[filterable(type = "int64")]
    pub parked_expires_at: Option<i64>,
    /// One-shot reclaim timestamp retained as audit evidence.
    pub parked_reclaimed_at: Option<i64>,
    #[filterable(type = "int64")]
    pub provider_expires_at: Option<i64>,
    #[filterable(type = "int64")]
    pub idle_expires_at: i64,
    #[filterable(type = "int64")]
    pub absolute_expires_at: i64,
    pub cleanup_owner: Option<String>,
    pub cleanup_generation: i64,
    #[filterable(type = "int64")]
    pub cleanup_lease_expires_at: Option<i64>,
    /// Cleanup attempts consumed, including expired worker leases. Reset on rebind.
    pub cleanup_retry_count: i64,
    #[filterable(type = "int64")]
    pub cleanup_next_attempt_at: Option<i64>,
    pub cleanup_reason_code: Option<String>,
    pub provider_absence_observed_at: Option<i64>,
    #[sortable]
    pub updated_at: i64,
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}
