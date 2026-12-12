//! Protected payloads of one durable wait: its request, provider result and outcome.

use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

use crate::persistence::AiSubscriptionWaiterRecord;
use crate::{
    AiDisclosureSchema, AiEgressManifest, AiError, AiGraphqlSubscriptionCondition, AiRuleRunUsage,
    AiScope, AiSessionId, AiSubscriptionWaiterId, AiToolDescriptor, ModelContinuation,
};

use super::support::valid_fingerprint;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProtectedWaitRequest {
    pub(super) format_version: u32,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_schema: AiDisclosureSchema,
    pub(super) variables: Value,
    pub(super) condition: Option<AiGraphqlSubscriptionCondition>,
    pub(super) scope: AiScope,
    pub(super) correlation_id: String,
    pub(super) result_egress_route: Value,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) provider_result: Value,
    pub(super) pending_continuation: ModelContinuation,
    pub(super) replay_tool_transfers: Vec<AiEgressManifest>,
    pub(super) source_id: String,
    pub(super) source_registration_fingerprint: String,
    pub(super) capability_fingerprint: String,
    pub(super) plan_fingerprint: String,
    /// The resolved subscription of a broker-routed wait (`formatVersion`
    /// 2). A direct wait (`formatVersion` 1) has none: its provider call is
    /// the subscription.
    #[serde(default)]
    pub(super) resolved_call: Option<ProtectedResolvedCall>,
}

/// The resolved identity and closed plan of one broker-routed wait. The
/// provider's own call, in the protected provider result, is the broker
/// execute call the wait answers.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProtectedResolvedCall {
    pub(super) tool_id: String,
    pub(super) tool_fingerprint: String,
    pub(super) provider_argument_hash: String,
    pub(super) rule_fingerprint: String,
    pub(super) plan: Value,
    pub(super) broker_run: ProtectedBrokerRun,
}

/// The broker run binding a broker-routed wait was admitted for. Every
/// claim, delivery and resumption re-runs broker admission for this exact
/// run, which must be the waiter's own registering run and attempt.
#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProtectedBrokerRun {
    pub(super) session_id: Uuid,
    pub(super) run_id: Uuid,
    pub(super) attempt_id: Uuid,
    pub(super) lease_generation: i64,
    pub(super) provider_kind: crate::ProviderKind,
    provider_session_fingerprint: String,
}

impl ProtectedBrokerRun {
    pub(super) fn from_binding(run: &crate::AiCapabilityRunBinding) -> Self {
        Self {
            session_id: run.session_id.0,
            run_id: run.run_id.0,
            attempt_id: run.attempt_id,
            lease_generation: run.lease_generation,
            provider_kind: run.provider_kind.clone(),
            provider_session_fingerprint: run.provider_session_fingerprint.clone(),
        }
    }

    /// The stored binding, proven to be the waiter's registering run.
    pub(super) fn binding(
        &self,
        waiter: &AiSubscriptionWaiterRecord,
    ) -> Result<crate::AiCapabilityRunBinding, AiError> {
        if self.session_id != waiter.session_id
            || self.run_id != waiter.run_id
            || self.attempt_id != waiter.source_attempt_id
            || self.lease_generation != waiter.source_lease_generation
            || !valid_fingerprint(&self.provider_session_fingerprint)
        {
            return Err(AiError::Conflict);
        }
        Ok(crate::AiCapabilityRunBinding {
            session_id: AiSessionId(self.session_id),
            run_id: crate::AiRunId(self.run_id),
            attempt_id: self.attempt_id,
            lease_generation: self.lease_generation,
            provider_kind: self.provider_kind.clone(),
            provider_session_fingerprint: self.provider_session_fingerprint.clone(),
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProtectedProviderResult {
    pub(super) format_version: u32,
    pub(super) session_id: Uuid,
    pub(super) run_id: Uuid,
    pub(super) attempt_id: Uuid,
    pub(super) lease_generation: i64,
    pub(super) provider_kind: crate::ProviderKind,
    pub(super) provider_model: String,
    #[serde(default)]
    pub(super) reasoning_effort: crate::ModelReasoningEffort,
    pub(super) events: Vec<crate::ProviderEvent>,
    pub(super) usage: crate::AiBudgetAmounts,
    pub(super) cached_input_tokens: u64,
    pub(super) builtin_usage: crate::AiProviderBuiltinUsage,
    pub(super) provider_response_id: Option<String>,
    pub(super) budget_reservation_id: Uuid,
    pub(super) previous_response_id: Option<String>,
    pub(super) tool_calls: Vec<ProtectedProviderToolCall>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ProtectedProviderToolCall {
    pub(super) call_id: String,
    pub(super) tool_id: String,
    pub(super) provider_name: String,
    pub(super) tool_fingerprint: String,
    pub(super) arguments: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProtectedWaitOutcome {
    pub(super) format_version: u32,
    pub(crate) waiter_id: AiSubscriptionWaiterId,
    pub(super) outcome_kind: String,
    pub(super) source_event_fingerprint: Option<String>,
    pub(super) source_event: Option<Value>,
    pub(crate) output: Value,
    pub(crate) egress_manifest: AiEgressManifest,
    pub(super) egress_decision_id: crate::AiEgressDecisionId,
    pub(super) pending_continuation: ModelContinuation,
    pub(super) replay_tool_transfers: Vec<AiEgressManifest>,
    pub(crate) provider_call_id: String,
    pub(crate) tool_id: String,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
}
