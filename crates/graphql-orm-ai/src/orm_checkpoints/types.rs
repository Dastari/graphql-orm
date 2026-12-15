use time::Duration;
use uuid::Uuid;

use super::native;
use super::payloads::ProviderResultSnapshot;
use crate::{
    AiAgentContinuation, AiError, AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
};

/// Deployment bounds for one protected coordinator checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiCoordinatorCheckpointLimits {
    pub(super) maximum_state_bytes: usize,
    pub(super) maximum_principal_age: Duration,
}

/// Current-authority proof for the one provider turn that staged an approved
/// supervised mutation.
///
/// The fields are private because the proof binds the durable provider
/// checkpoint, approval, tool call, rule fingerprint, cumulative usage, and
/// exact result-egress route. It is not approval consumption or resolver
/// authority; those checks still run freshly in the supervised resume service.
#[derive(Clone, Debug)]
pub struct AiAdoptedSupervisedProviderTurn {
    pub(super) checkpoint_id: Uuid,
    pub(super) approval_id: crate::AiApprovalId,
    pub(super) tool_call_id: crate::AiToolCallId,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) scope: AiScope,
    pub(super) correlation_id: String,
    pub(super) result_egress_route: AiToolResultEgressRoute,
    pub(super) provider_result: ProviderResultSnapshot,
    pub(super) provider_result_value: serde_json::Value,
    pub(super) pending_continuation: crate::ModelContinuation,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) native: Option<Box<native::NativeApprovalSource>>,
    pub(super) native_source_checkpoint_id: Option<Uuid>,
}

impl AiAdoptedSupervisedProviderTurn {
    pub(crate) fn native_continuation_parts(
        &self,
    ) -> Option<(crate::ModelContinuation, crate::ModelReasoningEffort)> {
        self.native.as_ref().map(|_| {
            (
                self.pending_continuation.clone(),
                self.provider_result.reasoning_effort,
            )
        })
    }
    pub(crate) fn result_egress_route(&self) -> &AiToolResultEgressRoute {
        &self.result_egress_route
    }

    pub(crate) fn provider_response_id(&self) -> Option<&str> {
        self.provider_result.provider_response_id.as_deref()
    }

    /// Current protected checkpoint selected for this handoff. Native approval
    /// resumes retain the parked-wait checkpoint and bind its original provider
    /// source separately inside this proof.
    pub const fn checkpoint_id(&self) -> Uuid {
        self.checkpoint_id
    }

    /// Human approval bound to the staged tool call.
    pub const fn approval_id(&self) -> crate::AiApprovalId {
        self.approval_id
    }

    /// Durable staged consequential tool call.
    pub const fn tool_call_id(&self) -> crate::AiToolCallId {
        self.tool_call_id
    }

    /// Accepted provider-turn count including the turn that requested the
    /// mutation.
    pub const fn provider_turns(&self) -> u32 {
        self.provider_turns
    }

    /// Requested application-tool count including the staged mutation.
    pub const fn total_tool_calls(&self) -> u32 {
        self.total_tool_calls
    }

    /// Application-defined scope freshly reauthorized during adoption.
    pub fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Exact current hierarchical-rule fingerprint.
    pub fn rule_fingerprint(&self) -> &str {
        &self.rule_fingerprint
    }

    /// Cumulative rule usage including the accepted provider turn and staged
    /// application-tool step.
    pub const fn rule_usage(&self) -> AiRuleRunUsage {
        self.rule_usage
    }
}

/// Durable post-mutation continuation checkpoint.
///
/// This proof means the exact approved resolver result and model-visible
/// continuation were protected under the current fence. It grants no provider
/// egress, budget, rule, or replay authority; a later coordinator-adoption
/// operation must reopen and consume the checkpoint before transport.
#[derive(Clone, Debug)]
pub struct AiProtectedSupervisedToolBatch {
    pub(super) checkpoint_id: Uuid,
    pub(super) tool_call_id: crate::AiToolCallId,
    pub(super) lease: AiRunLease,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) scope: AiScope,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
}

impl AiProtectedSupervisedToolBatch {
    #[cfg(test)]
    pub(crate) fn test_protected(
        lease: AiRunLease,
        adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Self {
        Self {
            checkpoint_id: adopted.checkpoint_id,
            tool_call_id: adopted.tool_call_id,
            lease,
            provider_turns: adopted.provider_turns,
            total_tool_calls: adopted.total_tool_calls,
            scope: adopted.scope.clone(),
            rule_fingerprint: adopted.rule_fingerprint.clone(),
            rule_usage: adopted.rule_usage,
        }
    }

    /// Newly appended supervised tool-batch checkpoint.
    pub const fn checkpoint_id(&self) -> Uuid {
        self.checkpoint_id
    }

    /// Exact approved consequential tool whose result is protected.
    pub const fn tool_call_id(&self) -> crate::AiToolCallId {
        self.tool_call_id
    }

    /// Current running lease whose latest checkpoint is this proof.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Accepted provider-turn count.
    pub const fn provider_turns(&self) -> u32 {
        self.provider_turns
    }

    /// Completed application-tool count.
    pub const fn total_tool_calls(&self) -> u32 {
        self.total_tool_calls
    }

    /// Reauthorized application scope.
    pub fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Exact current hierarchical-rule fingerprint.
    pub fn rule_fingerprint(&self) -> &str {
        &self.rule_fingerprint
    }

    /// Cumulative authoritative rule usage through this checkpoint.
    pub const fn rule_usage(&self) -> AiRuleRunUsage {
        self.rule_usage
    }
}

/// Current-authority adoption proof for one completed supervised tool batch.
///
/// The proof binds the old generation's exact protected provider result,
/// consumed one-shot approval, consequential tool result, egress decision,
/// provider-retained continuation, cumulative rule usage, and the current
/// run/scope/principal fence. It never authorizes replay of the mutation or a
/// subsequent provider request.
#[derive(Clone, Debug)]
pub struct AiAdoptedSupervisedToolBatch {
    pub(super) checkpoint_id: Uuid,
    pub(super) approval_id: crate::AiApprovalId,
    pub(super) tool_call_id: crate::AiToolCallId,
    pub(super) provider_turns: u32,
    pub(super) total_tool_calls: u32,
    pub(super) scope: AiScope,
    pub(super) continuation: AiAgentContinuation,
    pub(super) rule_fingerprint: String,
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) native: bool,
}

impl AiAdoptedSupervisedToolBatch {
    #[cfg(test)]
    pub(crate) fn test_adopted(
        checkpoint_id: Uuid,
        provider_turns: u32,
        total_tool_calls: u32,
        scope: AiScope,
        continuation: AiAgentContinuation,
        rule_fingerprint: String,
        rule_usage: AiRuleRunUsage,
    ) -> Self {
        Self {
            checkpoint_id,
            approval_id: crate::AiApprovalId::new(),
            tool_call_id: crate::AiToolCallId::new(),
            provider_turns,
            total_tool_calls,
            scope,
            continuation,
            rule_fingerprint,
            rule_usage,
            native: false,
        }
    }

    pub(crate) fn continuation(&self) -> &AiAgentContinuation {
        &self.continuation
    }

    /// Immutable checkpoint selected for one-shot adoption.
    pub const fn checkpoint_id(&self) -> Uuid {
        self.checkpoint_id
    }

    /// Exact consumed human approval proven by the checkpoint.
    pub const fn approval_id(&self) -> crate::AiApprovalId {
        self.approval_id
    }

    /// Exact consequential tool result proven by the checkpoint.
    pub const fn tool_call_id(&self) -> crate::AiToolCallId {
        self.tool_call_id
    }

    /// Number of accepted provider turns preceding the adopted result.
    pub const fn provider_turns(&self) -> u32 {
        self.provider_turns
    }

    /// Number of completed application-tool calls through this checkpoint.
    pub const fn total_tool_calls(&self) -> u32 {
        self.total_tool_calls
    }

    /// Number of exact model-visible results in the retained continuation.
    pub fn continuation_result_count(&self) -> usize {
        self.continuation.input().len()
    }

    /// Application-defined scope reauthorized during adoption.
    pub fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Exact current hierarchical-rule fingerprint revalidated at adoption.
    pub fn rule_fingerprint(&self) -> &str {
        &self.rule_fingerprint
    }

    /// Cumulative authoritative rule usage through this checkpoint.
    pub const fn rule_usage(&self) -> AiRuleRunUsage {
        self.rule_usage
    }
}

impl AiCoordinatorCheckpointLimits {
    /// Creates validated checkpoint bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] unless state capacity is in
    /// `1..=64 MiB` and principal freshness is positive and no more than one
    /// hour.
    pub fn new(
        maximum_state_bytes: usize,
        maximum_principal_age: Duration,
    ) -> Result<Self, AiError> {
        if !(1..=64 * 1024 * 1024).contains(&maximum_state_bytes)
            || !maximum_principal_age.is_positive()
            || maximum_principal_age > Duration::hours(1)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid coordinator-checkpoint limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_state_bytes,
            maximum_principal_age,
        })
    }

    /// Maximum serialized plaintext and protected-envelope size.
    pub const fn maximum_state_bytes(self) -> usize {
        self.maximum_state_bytes
    }

    /// Maximum accepted age of each freshly resolved principal.
    pub const fn maximum_principal_age(self) -> Duration {
        self.maximum_principal_age
    }
}
