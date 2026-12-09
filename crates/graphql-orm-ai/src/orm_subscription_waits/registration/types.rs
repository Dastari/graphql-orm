use serde_json::Value;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::persistence::AiSessionRecord;
use crate::subscription_waits::AiResolvedReplaySource;
use crate::{
    AiContentProtectionPolicy, AiDisclosureSchema, AiGraphqlSubscriptionCondition, AiScope,
    AiSubscriptionReplayPosition, AiSubscriptionWaiterId, AiToolCallId, AiToolDescriptor,
    AiToolPreauthorization, GraphqlOperationContract, GraphqlSemanticOperationBinding,
    ToolGraphqlRequest,
};

pub(super) struct PreauthorizedWaitRegistration {
    pub(super) waiter_id: AiSubscriptionWaiterId,
    pub(super) tool_call_id: AiToolCallId,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_schema: AiDisclosureSchema,
    pub(super) variables: Value,
    pub(super) condition: Option<AiGraphqlSubscriptionCondition>,
    pub(super) timeout_seconds: u32,
    pub(super) maximum_events: u32,
    pub(super) capability_fingerprint: String,
    pub(super) plan_fingerprint: String,
    pub(super) resolved_source: AiResolvedReplaySource,
    pub(super) contract: GraphqlOperationContract,
    pub(super) semantic: GraphqlSemanticOperationBinding,
    pub(super) request: ToolGraphqlRequest,
    pub(super) preauthorization: AiToolPreauthorization,
    pub(super) session: AiSessionRecord,
    pub(super) protection_policy: AiContentProtectionPolicy,
    pub(super) position: AiSubscriptionReplayPosition,
}

pub(super) struct PreparedWaitBundle {
    pub(super) prepared: PreparedWaitRegistration,
    pub(super) now: OffsetDateTime,
    pub(super) expires_at: OffsetDateTime,
}

#[derive(Clone)]
pub(super) struct PreparedWaitRegistration {
    pub(super) waiter_id: Uuid,
    pub(super) tool_call_id: Uuid,
    pub(super) source_id: String,
    pub(super) source_registration_fingerprint: String,
    pub(super) principal_reference: Value,
    pub(super) principal_reference_fingerprint: String,
    pub(super) source_checkpoint_id: Uuid,
    pub(super) source_checkpoint_fingerprint: String,
    pub(super) parked_checkpoint_id: Uuid,
    pub(super) parked_checkpoint_fingerprint: String,
    pub(super) protected_parked_checkpoint: Value,
    pub(super) scope: AiScope,
    pub(super) target_id: String,
    pub(super) semantic_catalog_fingerprint: String,
    pub(super) operation_fingerprint: String,
    pub(super) target_schema_fingerprint: String,
    pub(super) capability_fingerprint: String,
    pub(super) plan_fingerprint: String,
    pub(super) compiled_descriptor_fingerprint: String,
    pub(super) operation_name: String,
    pub(super) operation_document_hash: String,
    pub(super) result_projection_fingerprint: String,
    pub(super) disclosure_schema_fingerprint: String,
    pub(super) variables_fingerprint: String,
    pub(super) condition_fingerprint: String,
    pub(super) waiter_fingerprint: String,
    pub(super) protected_request: Value,
    pub(super) cursor_fingerprint: String,
    pub(super) protected_cursor: Value,
    pub(super) maximum_events: i64,
    pub(super) expires_at: i64,
    pub(super) provider_call_key: String,
    pub(super) provider_call_id: String,
    pub(super) provider_kind: String,
    pub(super) provider_model: String,
    pub(super) provider_response_id: Option<String>,
    pub(super) budget_reservation_id: Uuid,
    pub(super) tool_id: String,
    pub(super) tool_fingerprint: String,
    pub(super) protected_arguments: Value,
    pub(super) argument_hash: String,
    pub(super) correlation_id: String,
    pub(super) causation_id: String,
    pub(super) authorization_policy_version: String,
    pub(super) authorization_state_digest: String,
    pub(super) provider_turn_index: i64,
    pub(super) tool_step_index: i64,
    pub(super) expected_owner_principal_kind: String,
    pub(super) expected_owner_subject: String,
}
