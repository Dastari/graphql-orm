//! Session, title, participant, triage, visit, event, and inbox persistence records.

use graphql_orm::prelude::*;

/// Per-user conversational session metadata.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_sessions",
        changed_companions = [crate::projections::AiSessionSummary],
        plural = "GraphqlOrmAiSessions",
        default_sort = "last_activity_at DESC",
        keyset = "last_activity_at desc, id desc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_sessions",
        changed_companions = [crate::projections::AiSessionSummary],
        plural = "GraphqlOrmAiSessions",
        default_sort = "last_activity_at DESC",
        keyset = "last_activity_at desc, id desc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_sessions",
        changed_companions = [crate::projections::AiSessionSummary],
        plural = "GraphqlOrmAiSessions",
        default_sort = "last_activity_at DESC",
        keyset = "last_activity_at desc, id desc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_session_title_mutations",
        plural = "GraphqlOrmAiSessionTitleMutations",
        default_sort = "created_at ASC, id ASC",
        index(
        name = "idx_graphql_orm_ai_session_title_mutations_session",
        columns = ["session_id", "created_at", "id"],
        directions = ["asc", "asc", "asc"]
    )
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_session_title_mutations",
        plural = "GraphqlOrmAiSessionTitleMutations",
        default_sort = "created_at ASC, id ASC",
        index(
        name = "idx_graphql_orm_ai_session_title_mutations_session",
        columns = ["session_id", "created_at", "id"],
        directions = ["asc", "asc", "asc"]
    )
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_session_title_mutations",
        plural = "GraphqlOrmAiSessionTitleMutations",
        default_sort = "created_at ASC, id ASC",
        index(
        name = "idx_graphql_orm_ai_session_title_mutations_session",
        columns = ["session_id", "created_at", "id"],
        directions = ["asc", "asc", "asc"]
    ),
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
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
    )
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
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
    )
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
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
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
    #[filterable(type = "int64")]
    pub lease_expires_at: Option<i64>,
    /// Number of scheduled retries.
    pub retry_count: i64,
    /// Earliest next eligible attempt.
    #[filterable(type = "int64")]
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_session_participants",
        plural = "GraphqlOrmAiSessionParticipants",
        default_sort = "created_at ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_session_participants",
        plural = "GraphqlOrmAiSessionParticipants",
        default_sort = "created_at ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_session_participants",
        plural = "GraphqlOrmAiSessionParticipants",
        default_sort = "created_at ASC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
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
    )
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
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
    )
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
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
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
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
    )
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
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
    )
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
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
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_session_events",
        plural = "GraphqlOrmAiSessionEvents",
        default_sort = "sequence ASC",
        keyset = "sequence asc, id asc"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_session_events",
        plural = "GraphqlOrmAiSessionEvents",
        default_sort = "sequence ASC",
        keyset = "sequence asc, id asc"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_session_events",
        plural = "GraphqlOrmAiSessionEvents",
        default_sort = "sequence ASC",
        keyset = "sequence asc, id asc",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_inbox_streams",
        plural = "GraphqlOrmAiInboxStreams",
        default_sort = "last_event_at ASC",
        unique_composite = "principal_kind, principal_subject"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_inbox_streams",
        plural = "GraphqlOrmAiInboxStreams",
        default_sort = "last_event_at ASC",
        unique_composite = "principal_kind, principal_subject"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_inbox_streams",
        plural = "GraphqlOrmAiInboxStreams",
        default_sort = "last_event_at ASC",
        unique_composite = "principal_kind, principal_subject",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_inbox_events",
        plural = "GraphqlOrmAiInboxEvents",
        default_sort = "sequence ASC",
        keyset = "sequence asc, id asc",
        unique_composite = "principal_kind, principal_subject, sequence"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_inbox_events",
        plural = "GraphqlOrmAiInboxEvents",
        default_sort = "sequence ASC",
        keyset = "sequence asc, id asc",
        unique_composite = "principal_kind, principal_subject, sequence"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_inbox_events",
        plural = "GraphqlOrmAiInboxEvents",
        default_sort = "sequence ASC",
        keyset = "sequence asc, id asc",
        unique_composite = "principal_kind, principal_subject, sequence",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
