//! Run, cancellation, disposition, attempt, step, and checkpoint persistence records.

use graphql_orm::prelude::*;

/// Durable agent run and current fenced lease state.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_runs",
        changed_companions = [crate::projections::AiRunSummary],
        plural = "GraphqlOrmAiRuns",
        default_sort = "created_at ASC",
        keyset = "recovery_examined_at asc, created_at asc, id asc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_runs",
        changed_companions = [crate::projections::AiRunSummary],
        plural = "GraphqlOrmAiRuns",
        default_sort = "created_at ASC",
        keyset = "recovery_examined_at asc, created_at asc, id asc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_runs",
        changed_companions = [crate::projections::AiRunSummary],
        plural = "GraphqlOrmAiRuns",
        default_sort = "created_at ASC",
        keyset = "recovery_examined_at asc, created_at asc, id asc",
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
    /// Last lease generation up to which no consequential tool call was
    /// started in this run, carried forward by every claim. Zero once such a
    /// call was started, in the transaction that started it, and for good.
    /// Proves the absence of an effect only while it equals
    /// `lease_generation`. NULL, or any other value, is no evidence: the run
    /// was never claimed, or a version that does not keep this column held it.
    pub effect_free_generation: Option<i64>,
    /// Lease generation of the attempt that stored an assistant answer of this
    /// run, written in the transaction that stores the answer. Retry and
    /// cancellation decisions read it from this row, so a handle that hides
    /// the message or checkpoint rows still sees that the run answered. NULL
    /// is no evidence either way: the run stored no answer, or a version that
    /// does not keep this column stored it.
    pub assistant_output_generation: Option<i64>,
    /// Created timestamp.
    #[sortable]
    pub created_at: i64,
    /// CAS version.
    #[graphql_orm(version, default = "0")]
    pub row_version: i64,
}

/// Immutable owner cancellation request used for idempotent replay.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_run_cancellation_requests",
        plural = "GraphqlOrmAiRunCancellationRequests",
        default_sort = "requested_at ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_run_cancellation_requests",
        plural = "GraphqlOrmAiRunCancellationRequests",
        default_sort = "requested_at ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_run_cancellation_requests",
        plural = "GraphqlOrmAiRunCancellationRequests",
        default_sort = "requested_at ASC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_run_failure_dispositions",
        plural = "GraphqlOrmAiRunFailureDispositions",
        default_sort = "decided_at ASC, id ASC",
        unique_index = "source_run_id",
        index(
        name = "idx_graphql_orm_ai_run_failure_dispositions_session",
        columns = ["session_id", "decided_at", "id"],
        directions = ["asc", "asc", "asc"]
    )
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_run_failure_dispositions",
        plural = "GraphqlOrmAiRunFailureDispositions",
        default_sort = "decided_at ASC, id ASC",
        unique_index = "source_run_id",
        index(
        name = "idx_graphql_orm_ai_run_failure_dispositions_session",
        columns = ["session_id", "decided_at", "id"],
        directions = ["asc", "asc", "asc"]
    )
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_run_failure_dispositions",
        plural = "GraphqlOrmAiRunFailureDispositions",
        default_sort = "decided_at ASC, id ASC",
        unique_index = "source_run_id",
        index(
        name = "idx_graphql_orm_ai_run_failure_dispositions_session",
        columns = ["session_id", "decided_at", "id"],
        directions = ["asc", "asc", "asc"]
    ),
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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

/// Immutable run-attempt/fence history.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_run_attempts",
        plural = "GraphqlOrmAiRunAttempts",
        default_sort = "claimed_at ASC",
        append_only = true,
        // One attempt per fencing generation of a run.
    unique_index = "run_id, lease_generation"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_run_attempts",
        plural = "GraphqlOrmAiRunAttempts",
        default_sort = "claimed_at ASC",
        append_only = true,
        // One attempt per fencing generation of a run.
    unique_index = "run_id, lease_generation"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_run_attempts",
        plural = "GraphqlOrmAiRunAttempts",
        default_sort = "claimed_at ASC",
        append_only = true,
        // One attempt per fencing generation of a run.
    unique_index = "run_id, lease_generation",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_run_attempt_outcomes",
        plural = "GraphqlOrmAiRunAttemptOutcomes",
        default_sort = "finished_at ASC",
        append_only = true
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_run_attempt_outcomes",
        plural = "GraphqlOrmAiRunAttemptOutcomes",
        default_sort = "finished_at ASC",
        append_only = true
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_run_attempt_outcomes",
        plural = "GraphqlOrmAiRunAttemptOutcomes",
        default_sort = "finished_at ASC",
        append_only = true,
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_run_steps",
        plural = "GraphqlOrmAiRunSteps",
        default_sort = "step_index ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_run_steps",
        plural = "GraphqlOrmAiRunSteps",
        default_sort = "step_index ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_run_steps",
        plural = "GraphqlOrmAiRunSteps",
        default_sort = "step_index ASC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
    feature = "_mssql",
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
