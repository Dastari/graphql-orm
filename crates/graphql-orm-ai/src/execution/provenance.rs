use serde::{Deserialize, Serialize};

use crate::{
    AiError, AiRunId, AiToolAuthorizationDecision, AiToolCallId, AiToolDescriptor,
    ToolExecutionError,
};

use super::ToolGraphqlRequest;

/// Crate-authored non-secret provenance of a durable application tool invocation.
///
/// The tool lifecycle derives this value from its trusted run, provider result,
/// and registered request. It contains no prompt, command source, credential or
/// role snapshot and grants no authority. Hosts can inspect it when issuing
/// exact delegation without reading private runtime tables. Deserialized values
/// alone are not proof; only the registered execution binding can attach them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiToolExecutionProvenance {
    session_id: crate::AiSessionId,
    run_id: AiRunId,
    tool_call_id: AiToolCallId,
    attempt_id: uuid::Uuid,
    lease_generation: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effect_attempt_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effect_lease_generation: Option<i64>,
    provider_kind: crate::ProviderKind,
    provider_model: String,
    provider_profile_id: String,
    provider_call_id: String,
    provider_response_id: Option<String>,
    budget_reservation_id: crate::AiBudgetReservationId,
    execution_selection: Option<crate::AiSessionExecutionSelection>,
    provider_registration_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_session_binding_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_cursor_fingerprint: Option<String>,
    tool_fingerprint: String,
    argument_hash: String,
    approval_id: Option<crate::AiApprovalId>,
    approval_binding_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authorization_state_digest: Option<String>,
}

impl AiToolExecutionProvenance {
    /// AI session owning the invocation.
    pub fn session_id(&self) -> crate::AiSessionId {
        self.session_id
    }

    /// Run owning the invocation.
    pub fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Exact durable application tool call.
    pub fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// Provider execution attempt that produced the call.
    pub fn attempt_id(&self) -> uuid::Uuid {
        self.attempt_id
    }

    /// Provider execution fencing generation.
    pub fn lease_generation(&self) -> i64 {
        self.lease_generation
    }

    /// Actual effect attempt minted by the owning SDK immediately before invocation. It may
    /// differ from the originating provider attempt after human approval; absence proves no
    /// current effect fence. Deserialization alone grants no authority.
    pub const fn effect_attempt_id(&self) -> Option<uuid::Uuid> {
        self.effect_attempt_id
    }

    /// Actual effect generation minted alongside its attempt, never renewed by disclosure.
    pub const fn effect_lease_generation(&self) -> Option<i64> {
        self.effect_lease_generation
    }

    pub(crate) fn with_effect_execution(
        mut self,
        lease: &crate::AiRunLease,
    ) -> Result<Self, AiError> {
        if self.run_id != lease.run_id()
            || self.session_id != lease.session_id()
            || lease.state() != crate::AiRunState::Running
            || self.effect_attempt_id.is_some()
            || self.effect_lease_generation.is_some()
        {
            return Err(AiError::Conflict);
        }
        self.effect_attempt_id = Some(lease.attempt_id());
        self.effect_lease_generation = Some(lease.lease_generation());
        Ok(self)
    }

    /// Actual provider family.
    pub fn provider_kind(&self) -> &crate::ProviderKind {
        &self.provider_kind
    }

    /// Actual provider model.
    pub fn provider_model(&self) -> &str {
        &self.provider_model
    }

    /// Exact provider profile from the authorized inference manifest.
    pub fn provider_profile_id(&self) -> &str {
        &self.provider_profile_id
    }

    /// Opaque provider-native call identifier.
    pub fn provider_call_id(&self) -> &str {
        &self.provider_call_id
    }

    /// Opaque provider response identifier, when available.
    pub fn provider_response_id(&self) -> Option<&str> {
        self.provider_response_id.as_deref()
    }

    /// Provider accounting correlation.
    pub fn budget_reservation_id(&self) -> crate::AiBudgetReservationId {
        self.budget_reservation_id
    }

    /// Immutable admitted session routing selection, when present.
    pub fn execution_selection(&self) -> Option<&crate::AiSessionExecutionSelection> {
        self.execution_selection.as_ref()
    }

    /// Exact retained-provider registration fingerprint, when present.
    pub fn provider_registration_fingerprint(&self) -> Option<&str> {
        self.provider_registration_fingerprint.as_deref()
    }

    /// Original exact retained provider-session identity, when invocation came from an admitted
    /// native thread. This is correlation only, never authority to resume/read a provider cursor.
    pub const fn provider_session_binding_id(&self) -> Option<uuid::Uuid> {
        self.provider_session_binding_id
    }

    /// Original admitted provider cursor digest, derived from the owning binding before effect
    /// admission. It contains no cursor and permits no provider thread access.
    pub fn provider_cursor_fingerprint(&self) -> Option<&str> {
        self.provider_cursor_fingerprint.as_deref()
    }

    pub(crate) fn with_provider_cursor_fingerprint(
        mut self,
        fingerprint: String,
    ) -> Result<Self, AiError> {
        if self.provider_session_binding_id.is_none()
            || fingerprint.len() != 64
            || !fingerprint
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(AiError::Conflict);
        }
        self.provider_cursor_fingerprint = Some(fingerprint);
        Ok(self)
    }

    /// Exact compiled registered tool fingerprint.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }

    /// Canonical hash of the exact GraphQL variables.
    pub fn argument_hash(&self) -> &str {
        &self.argument_hash
    }

    /// Consumed one-shot approval, only for approved execution.
    pub fn approval_id(&self) -> Option<crate::AiApprovalId> {
        self.approval_id
    }

    /// Exact consumed approval envelope hash, when present.
    pub fn approval_binding_hash(&self) -> Option<&str> {
        self.approval_binding_hash.as_deref()
    }

    /// Policy version recomputed by the bridge immediately before execution.
    /// Absent in the earlier durable origin record.
    pub fn policy_version(&self) -> Option<&str> {
        self.policy_version.as_deref()
    }

    /// Safe current authorization digest recomputed immediately before execution.
    pub fn authorization_state_digest(&self) -> Option<&str> {
        self.authorization_state_digest.as_deref()
    }

    pub(crate) fn from_provider_call(
        lease: &crate::AiRunLease,
        provider: &crate::AiProviderCallResult,
        provider_call_id: &str,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
        execution_selection: Option<crate::AiSessionExecutionSelection>,
    ) -> Result<Self, ToolExecutionError> {
        if provider.session_id() != lease.session_id()
            || provider.run_id() != lease.run_id()
            || provider.attempt_id() != lease.attempt_id()
            || provider.lease_generation() != lease.lease_generation()
            || request.invocation.run_id != lease.run_id()
            || execution_selection.as_ref().is_some_and(|selection| {
                selection.provider_kind() != *provider.provider_kind()
                    || selection.model() != provider.provider_model()
            })
        {
            return Err(ToolExecutionError::StaleContract);
        }
        let mut calls = provider
            .tool_calls()
            .iter()
            .filter(|call| call.call_id() == provider_call_id);
        let call = calls.next().ok_or(ToolExecutionError::StaleContract)?;
        if calls.next().is_some()
            || call.tool_id() != &descriptor.id
            || call.tool_fingerprint() != descriptor.fingerprint
            || call.arguments() != &request.variables
        {
            return Err(ToolExecutionError::StaleContract);
        }
        Ok(Self {
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            tool_call_id: request.invocation.tool_call_id,
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            effect_attempt_id: None,
            effect_lease_generation: None,
            provider_kind: provider.provider_kind().clone(),
            provider_model: provider.provider_model().to_owned(),
            provider_profile_id: provider
                .model_inference_manifest()
                .provider_profile_id
                .clone(),
            provider_call_id: call.call_id().to_owned(),
            provider_response_id: provider.provider_response_id().map(str::to_owned),
            budget_reservation_id: provider.budget_reservation_id(),
            execution_selection,
            provider_registration_fingerprint: provider
                .provider_session_claim()
                .map(|claim| claim.descriptor().registration_fingerprint().to_owned()),
            provider_session_binding_id: provider
                .provider_session_claim()
                .map(|claim| claim.binding_id()),
            provider_cursor_fingerprint: None,
            tool_fingerprint: descriptor.fingerprint.clone(),
            argument_hash: crate::tools::canonical_json_digest(&request.variables),
            approval_id: None,
            approval_binding_hash: None,
            policy_version: None,
            authorization_state_digest: None,
        })
    }

    pub(crate) fn with_consumed_approval(
        mut self,
        approval: &crate::ConsumedAiApproval,
        binding: &crate::AiApprovalBinding,
    ) -> Result<Self, ToolExecutionError> {
        if approval.binding_hash() != binding.stable_hash()
            || self.session_id != binding.session_id
            || self.tool_call_id != binding.tool_call_id
            || self.tool_fingerprint != binding.tool_fingerprint
            || self.argument_hash != binding.argument_hash
        {
            return Err(ToolExecutionError::StaleContract);
        }
        self.approval_id = Some(approval.approval_id());
        self.approval_binding_hash = Some(approval.binding_hash().to_owned());
        self.policy_version = Some(binding.policy_version.clone());
        self.authorization_state_digest = Some(binding.authorization_state_digest.clone());
        Ok(self)
    }

    // Derived only from the completed trusted runtime result. Keep the exact current policy
    // fields that the owning bridge placed on its actual executor binding, including for
    // unapproved effects; current disclosure policy remains an independent recheck.
    pub(crate) fn with_completed_authorization(
        mut self,
        policy_version: &str,
        state_digest: &str,
    ) -> Self {
        self.policy_version = Some(policy_version.to_owned());
        self.authorization_state_digest = Some(state_digest.to_owned());
        self
    }

    pub(super) fn set_current_authorization(&mut self, decision: &AiToolAuthorizationDecision) {
        self.policy_version = Some(decision.policy_version.clone());
        self.authorization_state_digest = Some(decision.authorization_state_digest.clone());
    }

    pub(crate) fn original_invocation(&self) -> Self {
        let mut original = self.clone();
        original.approval_id = None;
        original.approval_binding_hash = None;
        original.policy_version = None;
        original.authorization_state_digest = None;
        original.effect_attempt_id = None;
        original.effect_lease_generation = None;
        original
    }

    pub(super) fn matches_request(&self, fingerprint: &str, request: &ToolGraphqlRequest) -> bool {
        self.run_id == request.invocation.run_id
            && self.tool_call_id == request.invocation.tool_call_id
            && self.tool_fingerprint == fingerprint
            && self.argument_hash == crate::tools::canonical_json_digest(&request.variables)
            && self.approval_id.is_some() == self.approval_binding_hash.is_some()
    }
}
