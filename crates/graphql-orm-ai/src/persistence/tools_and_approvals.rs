//! Tool-call, native approval-candidate, and approval persistence records.

use graphql_orm::prelude::*;

/// Model-requested tool invocation and protected result.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_tool_calls",
        plural = "GraphqlOrmAiToolCalls",
        default_sort = "created_at ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_tool_calls",
        plural = "GraphqlOrmAiToolCalls",
        default_sort = "created_at ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_tool_calls",
        plural = "GraphqlOrmAiToolCalls",
        default_sort = "created_at ASC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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

/// Non-approvable preparation retained while a native provider turn settles.
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_native_approval_candidates",
        plural = "GraphqlOrmAiNativeApprovalCandidates",
        default_sort = "created_at ASC"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_native_approval_candidates",
        plural = "GraphqlOrmAiNativeApprovalCandidates",
        default_sort = "created_at ASC"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_native_approval_candidates",
        plural = "GraphqlOrmAiNativeApprovalCandidates",
        default_sort = "created_at ASC",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
#[derive(
    GraphQLEntity, GraphQLOperations, serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq,
)]
#[cfg_attr(
    feature = "sqlite",
    graphql_entity(
        backend = "sqlite",
        table = "graphql_orm_ai_approvals",
        changed_companions = [crate::projections::AiApprovalSummary],
        plural = "GraphqlOrmAiApprovals",
        default_sort = "created_at ASC",
        keyset = "created_at asc, id asc",
        // One approval per tool call.
    unique_index = "tool_call_id"
    )
)]
#[cfg_attr(
    feature = "postgres",
    graphql_entity(
        backend = "postgres",
        table = "graphql_orm_ai_approvals",
        changed_companions = [crate::projections::AiApprovalSummary],
        plural = "GraphqlOrmAiApprovals",
        default_sort = "created_at ASC",
        keyset = "created_at asc, id asc",
        // One approval per tool call.
    unique_index = "tool_call_id"
    )
)]
#[cfg_attr(
    feature = "_mssql",
    graphql_entity(
        backend = "mssql",
        table = "graphql_orm_ai_approvals",
        changed_companions = [crate::projections::AiApprovalSummary],
        plural = "GraphqlOrmAiApprovals",
        default_sort = "created_at ASC",
        keyset = "created_at asc, id asc",
        // One approval per tool call.
    unique_index = "tool_call_id",
        schema_policy = "external_writable",
        exact_string_filters = true
    )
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
