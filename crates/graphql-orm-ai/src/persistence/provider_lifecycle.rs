//! Provider background-submission, webhook-receipt, and stored-response persistence records.

use graphql_orm::prelude::*;

/// Content-free binding for one fenced provider background submission.
///
/// The claim and expiry indexes give the reconciliation queue its rows in
/// order, without reading finished submissions. On SQLite and PostgreSQL they
/// start with the state. On SQL Server `state` is `NVARCHAR(MAX)`, which cannot
/// be an index key, so they start with `reconciled_at` instead: an open
/// submission has none. The other finished ones have no next-attempt time.
///
/// Each index holds every column its scans compare, so that only the rows of the
/// result are looked up. On SQL Server that includes the expiry index's own
/// condition: without its column the optimizer expects to look up many rows
/// that the condition would reject, and reads the whole table instead.
#[derive(GraphQLEntity, GraphQLOperations)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_provider_background_submissions",
        plural = "GraphqlOrmAiProviderBackgroundSubmissions",
        default_sort = "created_at ASC",
        index(
        name = "idx_graphql_orm_ai_provider_background_submissions_claim",
        columns = ["state", "reconciliation_examine_after", "reconciliation_next_attempt_at", "created_at", "id", "reconciliation_deadline"],
        directions = ["asc", "asc", "asc", "asc", "asc", "asc"]
    ),
        index(
        name = "idx_graphql_orm_ai_provider_background_submissions_expiry",
        columns = ["state", "reconciliation_examine_after", "reconciliation_deadline", "created_at", "id"],
        directions = ["asc", "asc", "asc", "asc", "asc"]
    )
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_provider_background_submissions",
        plural = "GraphqlOrmAiProviderBackgroundSubmissions",
        default_sort = "created_at ASC",
        index(
        name = "idx_graphql_orm_ai_provider_background_submissions_claim",
        columns = ["state", "reconciliation_examine_after", "reconciliation_next_attempt_at", "created_at", "id", "reconciliation_deadline"],
        directions = ["asc", "asc", "asc", "asc", "asc", "asc"]
    ),
        index(
        name = "idx_graphql_orm_ai_provider_background_submissions_expiry",
        columns = ["state", "reconciliation_examine_after", "reconciliation_deadline", "created_at", "id"],
        directions = ["asc", "asc", "asc", "asc", "asc"]
    )
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_provider_background_submissions",
        plural = "GraphqlOrmAiProviderBackgroundSubmissions",
        default_sort = "created_at ASC",
        index(
        name = "idx_graphql_orm_ai_provider_background_submissions_claim",
        columns = ["reconciled_at", "reconciliation_examine_after", "reconciliation_next_attempt_at", "created_at", "id", "reconciliation_deadline"],
        directions = ["asc", "asc", "asc", "asc", "asc", "asc"]
    ),
        schema_policy = "external_writable",
        exact_string_filters = true
    )
)]
#[cfg_attr(feature = "_mssql", graphql_orm(conditional_index(
    name = "idx_graphql_orm_ai_provider_background_submissions_expiry",
    columns = ["reconciled_at", "reconciliation_examine_after", "reconciliation_deadline", "created_at", "id", "reconciliation_next_attempt_at"],
    predicate_field = "reconciliation_next_attempt_at",
    predicate_not_null = true
)))]
#[cfg_attr(feature = "_mssql", graphql_orm(conditional_index(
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
    #[cfg_attr(not(feature = "_mssql"), unique)]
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
    #[filterable(type = "int64")]
    pub reconciliation_lease_expires_at: Option<i64>,
    /// Earliest time at which this row may be claimed or reclaimed.
    #[filterable(type = "int64")]
    #[sortable]
    pub reconciliation_next_attempt_at: Option<i64>,
    /// Bounded read-only retrieval retry count.
    #[graphql_orm(default = "0")]
    pub reconciliation_retry_count: i64,
    /// Fixed provider-retention deadline captured when acknowledgement is bound.
    #[filterable(type = "int64")]
    #[sortable]
    pub reconciliation_deadline: Option<i64>,
    /// Zero, or the time before which the reconciliation queue leaves this
    /// submission alone because its last check found a stored defect. A check
    /// that was refused for another reason stores its own time instead, which
    /// moves the submission behind the others without a delay. It is not a
    /// lease and grants nothing: the submission is checked in full again
    /// afterwards. Claiming or finishing the submission resets it to zero.
    #[filterable(type = "int64")]
    #[sortable]
    #[graphql_orm(default = "0")]
    pub reconciliation_examine_after: i64,
    /// Bit set of the defect kinds already audited since the submission was
    /// last claimed. It holds no defect detail.
    #[graphql_orm(default = "0")]
    pub reconciliation_failure_kinds: i64,
    /// Local time when the complete terminal graph committed, or when the run was
    /// cancelled.
    #[cfg_attr(feature = "_mssql", filterable(type = "int64"))]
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_provider_webhook_receipts",
        plural = "GraphqlOrmAiProviderWebhookReceipts",
        default_sort = "received_at DESC",
        index = "provider_kind,provider_profile_id,provider_response_id,state",
        repository_mutations = true
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_provider_webhook_receipts",
        plural = "GraphqlOrmAiProviderWebhookReceipts",
        default_sort = "received_at DESC",
        index = "provider_kind,provider_profile_id,provider_response_id,state",
        repository_mutations = true
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_provider_webhook_receipts",
        plural = "GraphqlOrmAiProviderWebhookReceipts",
        default_sort = "received_at DESC",
        index = "provider_kind,provider_profile_id,provider_response_id,state",
        repository_mutations = true,
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_stored_provider_responses",
        plural = "GraphqlOrmAiStoredProviderResponses",
        default_sort = "created_at ASC",
        keyset = "created_at asc, id asc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_stored_provider_responses",
        plural = "GraphqlOrmAiStoredProviderResponses",
        default_sort = "created_at ASC",
        keyset = "created_at asc, id asc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_stored_provider_responses",
        plural = "GraphqlOrmAiStoredProviderResponses",
        default_sort = "created_at ASC",
        keyset = "created_at asc, id asc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
