//! Public and internal types for fenced application and consequential tool execution.

use agql_auth::ResolvedPrincipal;
use async_trait::async_trait;
use time::Duration;

use crate::{
    AiApprovalBinding, AiApprovalId, AiCanonicalActionPreview, AiDataSourceRef, AiDestinationTrust,
    AiEgressCapability, AiEgressManifest, AiError, AiRunLease, AiScope, AiSessionId, AiSourceTrust,
    AiToolCallId, AiToolDescriptor, DataClassification, ModelInputBlock, ToolGraphqlRequest,
    ToolMaturity,
};

use super::support::valid_audit_reference;

/// Deployment-owned hard limits for one durable application-tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiApplicationToolCallLimits {
    pub(super) maximum_argument_bytes: usize,
    pub(super) maximum_model_output_bytes: usize,
    pub(super) maximum_provider_turns: u32,
    pub(super) maximum_calls_per_turn: usize,
    pub(super) maximum_principal_age: Duration,
    pub(super) maximum_execution_time: Duration,
}

impl AiApplicationToolCallLimits {
    /// Creates validated tool-call bounds.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidConfiguration`] for zero/oversized content,
    /// turn limits outside `1..=1_024`, call limits outside `1..=1_024`, or a
    /// non-positive principal freshness/execution window.
    pub fn new(
        maximum_argument_bytes: usize,
        maximum_model_output_bytes: usize,
        maximum_provider_turns: u32,
        maximum_calls_per_turn: usize,
        maximum_principal_age: Duration,
        maximum_execution_time: Duration,
    ) -> Result<Self, AiError> {
        const MAXIMUM_BYTES: usize = 64 * 1024 * 1024;
        if maximum_argument_bytes == 0
            || maximum_argument_bytes > MAXIMUM_BYTES
            || maximum_model_output_bytes == 0
            || maximum_model_output_bytes > MAXIMUM_BYTES
            || !(1..=1_024).contains(&maximum_provider_turns)
            || !(1..=1_024).contains(&maximum_calls_per_turn)
            || !maximum_principal_age.is_positive()
            || !maximum_execution_time.is_positive()
        {
            return Err(AiError::InvalidConfiguration(
                "invalid application-tool call limits".to_owned(),
            ));
        }
        Ok(Self {
            maximum_argument_bytes,
            maximum_model_output_bytes,
            maximum_provider_turns,
            maximum_calls_per_turn,
            maximum_principal_age,
            maximum_execution_time,
        })
    }
}

/// Server-authored position and audit context for one provider tool call.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiApplicationToolCallContext {
    pub(crate) provider_turn_index: u32,
    pub(crate) tool_call_index: usize,
    pub(crate) scope: AiScope,
    pub(crate) correlation_id: String,
    pub(crate) causation_id: String,
    pub(crate) delegation_reference: Option<String>,
}

impl AiApplicationToolCallContext {
    /// Creates a validated call context.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an empty scope or malformed,
    /// empty, or oversized audit identifiers.
    pub fn new(
        provider_turn_index: u32,
        tool_call_index: usize,
        scope: AiScope,
        correlation_id: impl Into<String>,
        causation_id: impl Into<String>,
    ) -> Result<Self, AiError> {
        let correlation_id = correlation_id.into();
        let causation_id = causation_id.into();
        if !crate::domain::scope_within_persistence_bounds(&scope)
            || !valid_audit_reference(&correlation_id)
            || !valid_audit_reference(&causation_id)
        {
            return Err(AiError::InvalidInput(
                "invalid application-tool call context".to_owned(),
            ));
        }
        Ok(Self {
            provider_turn_index,
            tool_call_index,
            scope,
            correlation_id,
            causation_id,
            delegation_reference: None,
        })
    }

    /// Adds a safe delegation/grant reference; never a bearer credential.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for an empty, control-containing, or
    /// oversized reference.
    pub fn with_delegation_reference(
        mut self,
        delegation_reference: impl Into<String>,
    ) -> Result<Self, AiError> {
        let delegation_reference = delegation_reference.into();
        if !valid_audit_reference(&delegation_reference) {
            return Err(AiError::InvalidInput(
                "invalid delegation reference".to_owned(),
            ));
        }
        self.delegation_reference = Some(delegation_reference);
        Ok(self)
    }
}

/// Deployment/scope-selected destination metadata for tool-result egress.
///
/// Provider kind and model are derived from the completed provider turn and
/// cannot be supplied here. The service also derives exact source,
/// classification, byte count, session, run, and scope bindings.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiToolResultEgressRoute {
    pub(super) provider_profile_id: String,
    pub(super) destination: String,
    pub(super) destination_trust: AiDestinationTrust,
    pub(super) purpose: String,
    pub(super) retention: String,
    pub(super) policy_version: String,
    pub(super) residency: Option<String>,
    pub(super) consent_reference: Option<String>,
}

impl AiToolResultEgressRoute {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn subscription_wait_manifest(
        &self,
        scope: AiScope,
        session_id: AiSessionId,
        run_id: crate::AiRunId,
        provider_kind: impl Into<String>,
        provider_model: impl Into<String>,
        source: AiDataSourceRef,
        estimated_bytes: u64,
    ) -> AiEgressManifest {
        AiEgressManifest {
            provider_profile_id: self.provider_profile_id.clone(),
            provider_kind: provider_kind.into(),
            model: provider_model.into(),
            destination: self.destination.clone(),
            destination_trust: self.destination_trust,
            capability: AiEgressCapability::ToolResult,
            scope,
            session_id: Some(session_id),
            run_id: Some(run_id),
            sources: vec![source],
            estimated_bytes,
            estimated_tokens: 0,
            attachment_count: 0,
            purpose: self.purpose.clone(),
            retention: self.retention.clone(),
            residency: self.residency.clone(),
            policy_version: self.policy_version.clone(),
            consent_reference: self.consent_reference.clone(),
        }
    }

    pub(crate) fn from_checkpoint_value(value: serde_json::Value) -> Result<Self, AiError> {
        let route: Self = serde_json::from_value(value).map_err(|_| AiError::PersistenceFailed)?;
        route.validate()?;
        Ok(route)
    }

    pub(crate) fn checkpoint_value(&self) -> serde_json::Value {
        serde_json::json!({
            "providerProfileId": self.provider_profile_id,
            "destination": self.destination,
            "destinationTrust": self.destination_trust,
            "purpose": self.purpose,
            "retention": self.retention,
            "policyVersion": self.policy_version,
            "residency": self.residency,
            "consentReference": self.consent_reference,
        })
    }

    pub(crate) fn matches_manifest(
        &self,
        manifest: &AiEgressManifest,
        lease: &AiRunLease,
        scope: &AiScope,
        provider_kind: &str,
        provider_model: &str,
    ) -> bool {
        manifest.provider_profile_id == self.provider_profile_id
            && manifest.provider_kind == provider_kind
            && manifest.model == provider_model
            && manifest.destination == self.destination
            && manifest.destination_trust == self.destination_trust
            && manifest.capability == AiEgressCapability::ToolResult
            && manifest.scope == *scope
            && manifest.session_id == Some(lease.session_id())
            && manifest.run_id == Some(lease.run_id())
            && manifest.purpose == self.purpose
            && manifest.retention == self.retention
            && manifest.residency == self.residency
            && manifest.policy_version == self.policy_version
            && manifest.consent_reference == self.consent_reference
    }

    /// Creates required server-owned destination metadata.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when a required bounded value is
    /// empty or contains control characters.
    pub fn new(
        provider_profile_id: impl Into<String>,
        destination: impl Into<String>,
        destination_trust: AiDestinationTrust,
        purpose: impl Into<String>,
        retention: impl Into<String>,
        policy_version: impl Into<String>,
    ) -> Result<Self, AiError> {
        let route = Self {
            provider_profile_id: provider_profile_id.into(),
            destination: destination.into(),
            destination_trust,
            purpose: purpose.into(),
            retention: retention.into(),
            policy_version: policy_version.into(),
            residency: None,
            consent_reference: None,
        };
        route.validate()?;
        Ok(route)
    }

    /// Adds a bounded processing residency/region class.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a malformed value.
    pub fn with_residency(mut self, residency: impl Into<String>) -> Result<Self, AiError> {
        self.residency = Some(residency.into());
        self.validate()?;
        Ok(self)
    }

    /// Adds a purpose-bound consent/grant reference.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a malformed value.
    pub fn with_consent_reference(
        mut self,
        consent_reference: impl Into<String>,
    ) -> Result<Self, AiError> {
        self.consent_reference = Some(consent_reference.into());
        self.validate()?;
        Ok(self)
    }

    pub(crate) fn validate(&self) -> Result<(), AiError> {
        let required = [
            self.provider_profile_id.as_str(),
            self.destination.as_str(),
            self.purpose.as_str(),
            self.retention.as_str(),
            self.policy_version.as_str(),
        ];
        if required.iter().any(|value| !valid_audit_reference(value))
            || self
                .residency
                .as_deref()
                .is_some_and(|value| !valid_audit_reference(value))
            || self
                .consent_reference
                .as_deref()
                .is_some_and(|value| !valid_audit_reference(value))
        {
            return Err(AiError::InvalidInput(
                "invalid tool-result egress route".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Durable outcome of one model-requested application query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiApplicationToolCallState {
    /// Resolver output passed static disclosure and exact result egress.
    Completed,
    /// Resolver/policy execution failed and a safe error was authorized for the model.
    ExecutionFailed,
    /// Exact result disclosure was denied and no output may reach the model.
    EgressDenied,
    /// Egress audit persistence failed, closing transport despite an allow decision.
    EgressAuditFailed,
}

impl AiApplicationToolCallState {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::ExecutionFailed => "execution_failed",
            Self::EgressDenied => "egress_denied",
            Self::EgressAuditFailed => "egress_audit_failed",
        }
    }
}

pub(super) struct ToolExecutionOutcome {
    pub(super) state: AiApplicationToolCallState,
    pub(super) model_output: serde_json::Value,
    pub(super) classification: DataClassification,
    pub(super) source_trust: AiSourceTrust,
    pub(super) authorization_code: String,
    pub(super) policy_version: Option<String>,
    pub(super) authorization_state_digest: Option<String>,
    pub(super) application_audit_ref: Option<String>,
    pub(super) failure_code: Option<crate::AiApplicationToolFailureCode>,
}

pub(super) struct ApprovedExecutionOutcome {
    pub(super) model_output: serde_json::Value,
    pub(super) classification: DataClassification,
    pub(super) source_trust: AiSourceTrust,
    pub(super) failure_code: Option<crate::AiApplicationToolFailureCode>,
    pub(super) policy_version: Option<String>,
    pub(super) authorization_digest: Option<String>,
    pub(super) audit_ref: Option<String>,
}

pub(super) struct BrokerToolOutcome {
    pub(super) execution: ToolExecutionOutcome,
    pub(super) disclosure_fingerprint: String,
}

/// Protected and fenced application-tool outcome.
#[derive(Clone, Debug)]
pub struct AiPersistedApplicationToolCall {
    pub(super) id: AiToolCallId,
    pub(super) provider_call_id: String,
    pub(super) state: AiApplicationToolCallState,
    pub(super) model_input: Option<ModelInputBlock>,
    pub(super) egress_manifest: Option<AiEgressManifest>,
    pub(super) failure_code: Option<crate::AiApplicationToolFailureCode>,
    pub(super) lease: AiRunLease,
}

/// Canonical durable model-visible outcome shared by every provider loop.
#[derive(Clone, Debug)]
pub enum AiDurableApplicationToolOutcome {
    /// Protected successful model input and its exact egress metadata.
    Success {
        /// Separately authorized continuation block.
        model_input: ModelInputBlock,
        /// Exact authorized egress manifest.
        egress_manifest: Box<AiEgressManifest>,
    },
    /// Persisted bounded safe failure.
    Failure {
        /// Closed failure code.
        code: crate::AiApplicationToolFailureCode,
        /// Whether a corrected or later retry is safe.
        retryable: bool,
        /// Separately authorized continuation block when egress allowed it.
        model_input: Option<ModelInputBlock>,
    },
}

/// Server-owned canonical preview builder for one exact consequential
/// resolver request.
///
/// Implementations may use a host dry-run/projection service, but must never
/// accept model prose as the authoritative preview. Every returned target must
/// include a current optimistic-concurrency version. This contract does not
/// grant approval or resolver authority.
#[async_trait]
pub trait AiCanonicalActionPreviewBuilder: Send + Sync {
    /// Builds a bounded canonical preview from current application state.
    ///
    /// # Errors
    ///
    /// Returns a safe error when current resource state cannot be loaded,
    /// preview generation is denied, or a complete bounded preview cannot be
    /// produced.
    async fn build_preview(
        &self,
        principal: &ResolvedPrincipal,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<AiCanonicalActionPreview, AiError>;
}

/// Durable result of staging one exact supervised mutation for human review.
#[derive(Clone, Debug)]
pub struct AiRequestedConsequentialToolCall {
    pub(super) tool_call_id: AiToolCallId,
    pub(super) approval_id: AiApprovalId,
    pub(super) lease: AiRunLease,
}

impl AiRequestedConsequentialToolCall {
    /// Durable tool-call identifier.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// Pending one-shot approval identifier.
    pub const fn approval_id(&self) -> AiApprovalId {
        self.approval_id
    }

    /// Waiting-approval fence proof.
    ///
    /// A retained-provider wait has released its ordinary lease atomically;
    /// its proof is suitable only for the crate-owned confirmation graph.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the staged result and returns its waiting fence proof.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }
}

/// Consequential execution outcome after approval consumption.
#[derive(Clone, Debug)]
pub enum AiConsequentialToolCallOutcome {
    /// Resolver result was protected and durably closed; model disclosure may
    /// still be absent when exact egress was denied or its audit failed.
    Persisted(Box<AiPersistedApplicationToolCall>),
    /// Resolver execution or its post-side-effect handoff was ambiguous. The
    /// run is terminally closed for privileged reconciliation and must not be
    /// retried automatically.
    RecoveryRequired {
        /// Durable call left for privileged reconciliation.
        tool_call_id: AiToolCallId,
    },
}

impl AiConsequentialToolCallOutcome {
    /// Returns the durable tool-call identifier.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        match self {
            Self::Persisted(call) => call.id(),
            Self::RecoveryRequired { tool_call_id } => *tool_call_id,
        }
    }

    /// Returns the persisted result when the call closed unambiguously.
    pub fn persisted(&self) -> Option<&AiPersistedApplicationToolCall> {
        match self {
            Self::Persisted(call) => Some(call.as_ref()),
            Self::RecoveryRequired { .. } => None,
        }
    }
}

impl AiPersistedApplicationToolCall {
    pub(crate) fn checkpoint_value(&self) -> Option<serde_json::Value> {
        Some(serde_json::json!({
            "id": self.id.0,
            "providerCallId": self.provider_call_id,
            "state": self.state.as_str(),
            "modelInput": self.model_input.as_ref()?,
            "egressManifest": self.egress_manifest.as_ref()?,
        }))
    }

    /// Durable local tool-call identifier.
    pub const fn id(&self) -> AiToolCallId {
        self.id
    }

    /// Opaque provider call identifier matched by continuation input.
    pub fn provider_call_id(&self) -> &str {
        &self.provider_call_id
    }

    /// Durable safe lifecycle result.
    pub const fn state(&self) -> AiApplicationToolCallState {
        self.state
    }

    /// Separately egress-authorized provider continuation block, when allowed.
    pub fn model_input(&self) -> Option<&ModelInputBlock> {
        self.model_input.as_ref()
    }

    /// Returns the one canonical durable outcome consumed by all provider
    /// continuation modes.
    pub fn durable_outcome(&self) -> Option<AiDurableApplicationToolOutcome> {
        match self.state {
            AiApplicationToolCallState::Completed => {
                Some(AiDurableApplicationToolOutcome::Success {
                    model_input: self.model_input.clone()?,
                    egress_manifest: Box::new(self.egress_manifest.clone()?),
                })
            }
            AiApplicationToolCallState::ExecutionFailed => {
                let code = self.failure_code?;
                Some(AiDurableApplicationToolOutcome::Failure {
                    code,
                    retryable: code.retryable(),
                    model_input: self.model_input.clone(),
                })
            }
            AiApplicationToolCallState::EgressDenied
            | AiApplicationToolCallState::EgressAuditFailed => None,
        }
    }

    pub(crate) fn egress_manifest(&self) -> Option<&AiEgressManifest> {
        self.egress_manifest.as_ref()
    }

    /// Renewed lease proof required for the next call/turn/fenced write.
    pub fn lease(&self) -> &AiRunLease {
        &self.lease
    }

    /// Consumes the outcome and returns its renewed lease proof.
    pub fn into_lease(self) -> AiRunLease {
        self.lease
    }

    #[cfg(test)]
    pub(crate) fn test_completed(
        lease: AiRunLease,
        provider_call_id: &str,
        tool_id: &str,
        output: Option<serde_json::Value>,
        egress_manifest: Option<AiEgressManifest>,
    ) -> Self {
        Self {
            id: AiToolCallId::new(),
            provider_call_id: provider_call_id.to_owned(),
            state: AiApplicationToolCallState::Completed,
            model_input: output.map(|output| ModelInputBlock::ToolResult {
                call_id: provider_call_id.to_owned(),
                tool_id: tool_id.to_owned(),
                output,
            }),
            egress_manifest,
            failure_code: None,
            lease,
        }
    }
}

#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AutomaticMutationTestFault {
    AfterResolver,
    SerializeResult,
    BoundResult,
    ReauthorizeResult,
    ProtectResult,
    FinishResult,
}

#[derive(Clone, Copy)]
pub(super) enum UnapprovedToolMode {
    ReadOnly,
    AutomaticMutation,
}

/// Fresh routing decision for one exact provider-requested application call.
///
/// Classification grants no execution authority. Each effect path revalidates
/// the current principal, registered request, host policy, and durable fence.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiApplicationToolDisposition {
    /// Bounded read-only application query.
    ReadOnly,
    /// Explicitly enabled mutation currently permitted without a per-call grant.
    AutomaticMutation,
    /// Exact mutation requiring a fresh one-shot approval envelope.
    ApprovalRequired,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeApprovalPreparation {
    pub(crate) context: AiApplicationToolCallContext,
    pub(crate) binding: AiApprovalBinding,
    pub(crate) preview: AiCanonicalActionPreview,
    pub(crate) tool_maturity: ToolMaturity,
}
