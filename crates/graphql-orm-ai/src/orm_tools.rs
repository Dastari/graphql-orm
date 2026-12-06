//! Fenced, protected execution of explicitly registered application tools.

mod brokered;
mod media;
mod native_preflight;
mod task_context;
#[cfg(all(test, feature = "sqlite"))]
pub(crate) use brokered::{BROKERED_CALL_EVIDENCE_FORMAT, open_call_arguments};
pub(crate) use brokered::{
    BrokeredRuleFence, ResolvedApplicationCall, brokered_rules_admit, offered_broker_operation,
    protected_arguments_match, row_records_call, row_records_parts, valid_provider_identity,
};
pub(crate) use native_preflight::{
    NativePreflightRefusal, NativeToolClassification, native_preflight_failure_code,
};

use crate::orm_support::{heap_future, map_orm};
use crate::persisted_state::ToolCallState;
use crate::sha256::valid_sha256;
use std::sync::Arc;

use agql_auth::{Clock, PrincipalReferenceKind, ResolvedPrincipal};
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;
use sha2::{Digest, Sha256};
use time::Duration;
use uuid::Uuid;

use crate::orm_runs::{PreparedToolCallFinish, PreparedToolCallStart, PreparedToolLifecycleEvent};
use crate::persistence::*;
use crate::{
    AiApprovalBinding, AiApprovalId, AiApprovalRule, AiCanonicalActionPreview, AiDataSourceRef,
    AiDestinationTrust, AiEgressCapability, AiEgressDecisionAudit, AiEgressManifest, AiError,
    AiProviderCallResult, AiRunCompletion, AiRunLease, AiRunState, AiRuntime, AiScope,
    AiSessionAction, AiSessionId, AiSourceTrust, AiToolCallId, AiToolDescriptor, AiToolId,
    AiToolOperationDomain, AiToolOperationKind, AiToolRisk, ContentProtectionContext,
    DataClassification, GraphqlInvocationContext, ModelInputBlock, OrmAiApprovalService,
    OrmAiRunService, ToolGraphqlRequest, ToolMaturity,
};

/// Deployment-owned hard limits for one durable application-tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiApplicationToolCallLimits {
    maximum_argument_bytes: usize,
    maximum_model_output_bytes: usize,
    maximum_provider_turns: u32,
    maximum_calls_per_turn: usize,
    maximum_principal_age: Duration,
    maximum_execution_time: Duration,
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
        if scope.kind.trim().is_empty()
            || scope.kind.len() > 128
            || scope.id.trim().is_empty()
            || scope.id.len() > 1_024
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
    provider_profile_id: String,
    destination: String,
    destination_trust: AiDestinationTrust,
    purpose: String,
    retention: String,
    policy_version: String,
    residency: Option<String>,
    consent_reference: Option<String>,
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
    const fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::ExecutionFailed => "execution_failed",
            Self::EgressDenied => "egress_denied",
            Self::EgressAuditFailed => "egress_audit_failed",
        }
    }
}

struct ToolExecutionOutcome {
    state: AiApplicationToolCallState,
    model_output: serde_json::Value,
    classification: DataClassification,
    source_trust: AiSourceTrust,
    authorization_code: String,
    policy_version: Option<String>,
    authorization_state_digest: Option<String>,
    application_audit_ref: Option<String>,
    failure_code: Option<crate::AiApplicationToolFailureCode>,
}

struct ApprovedExecutionOutcome {
    model_output: serde_json::Value,
    classification: DataClassification,
    source_trust: AiSourceTrust,
    failure_code: Option<crate::AiApplicationToolFailureCode>,
    policy_version: Option<String>,
    authorization_digest: Option<String>,
    audit_ref: Option<String>,
}

struct BrokerToolOutcome {
    execution: ToolExecutionOutcome,
    disclosure_fingerprint: String,
}

/// Protected and fenced application-tool outcome.
#[derive(Clone, Debug)]
pub struct AiPersistedApplicationToolCall {
    id: AiToolCallId,
    provider_call_id: String,
    state: AiApplicationToolCallState,
    model_input: Option<ModelInputBlock>,
    egress_manifest: Option<AiEgressManifest>,
    failure_code: Option<crate::AiApplicationToolFailureCode>,
    lease: AiRunLease,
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
    tool_call_id: AiToolCallId,
    approval_id: AiApprovalId,
    lease: AiRunLease,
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

/// Executes exact registered application queries through current auth and the
/// ordinary GraphQL resolver path, then protects and fences their results.
#[derive(Clone)]
pub struct OrmAiApplicationToolCallService {
    run_service: OrmAiRunService,
    runtime: Arc<AiRuntime>,
    egress_audit: Arc<dyn AiEgressDecisionAudit>,
    clock: Arc<dyn Clock>,
    limits: AiApplicationToolCallLimits,
    #[cfg(test)]
    automatic_mutation_fault: Option<AutomaticMutationTestFault>,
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
enum UnapprovedToolMode {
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

impl OrmAiApplicationToolCallService {
    pub(crate) fn runtime(&self) -> &AiRuntime {
        &self.runtime
    }

    pub(crate) fn run_service(&self) -> &OrmAiRunService {
        &self.run_service
    }

    pub(crate) fn egress_audit(&self) -> &dyn AiEgressDecisionAudit {
        self.egress_audit.as_ref()
    }

    pub(crate) async fn prepare_native_blocked_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        brokered: Option<ResolvedApplicationCall>,
    ) -> Result<(PreparedToolCallStart, crate::AiContentProtectionPolicy), AiError> {
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        // A brokered call was classified from its resolved mutation by the
        // coordinator; a direct one is classified here.
        let resolved = match brokered {
            Some(resolved) => {
                let resolved = resolved.bind_provider_call(provider_call)?;
                if resolved
                    .mutation_binding(self.runtime.tool_catalog())
                    .is_none()
                {
                    return Err(AiError::Forbidden);
                }
                resolved
            }
            None => {
                if self
                    .classify_tool_call(lease, provider_result, &context)
                    .await?
                    == AiApplicationToolDisposition::ReadOnly
                {
                    return Err(AiError::Forbidden);
                }
                ResolvedApplicationCall::direct(provider_call)
            }
        };
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let principal = self.current_access(lease, &context.scope).await?;
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), &context.scope)
            .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }
        let id = AiToolCallId::new();
        let (descriptor, request, is_static) = if let Some(descriptor) = self
            .runtime
            .tool_catalog()
            .descriptor(&resolved.tool_id)
            .cloned()
            .filter(|_| !resolved.is_brokered())
        {
            let request = build_tool_request(
                lease,
                id,
                &descriptor,
                resolved.arguments.clone(),
                &context,
                None,
            )?;
            (descriptor, request, true)
        } else {
            let prepared = self.runtime.prepare_mutation_capability(
                &resolved.tool_id,
                &resolved.tool_fingerprint,
                resolved.arguments.clone(),
                GraphqlInvocationContext {
                    run_id: lease.run_id(),
                    tool_call_id: id,
                    scope: context.scope.clone(),
                    correlation_id: context.correlation_id.clone(),
                    causation_id: context.causation_id.clone(),
                    delegation_reference: context.delegation_reference.clone(),
                    idempotency_key: None,
                },
            )?;
            (
                prepared.descriptor().clone(),
                prepared.request().clone(),
                false,
            )
        };
        let execution_provenance = if is_static {
            Some(
                crate::AiToolExecutionProvenance::from_provider_call(
                    lease,
                    provider_result,
                    provider_call.call_id(),
                    &descriptor,
                    &request,
                    session
                        .execution_selection
                        .as_deref()
                        .map(crate::AiSessionExecutionSelection::decode)
                        .transpose()?,
                )
                .map_err(|_| AiError::Conflict)?,
            )
        } else {
            None
        };
        let protected_arguments = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                resolved.protected_arguments()?,
            )
            .await?;
        Ok((
            PreparedToolCallStart {
                id: id.0,
                provider_call_key: provider_call_key(lease, provider_call.call_id()),
                provider_call_id: provider_call.call_id().to_owned(),
                provider_kind: provider_result.provider_kind().as_str().to_owned(),
                provider_model: provider_result.provider_model().to_owned(),
                provider_response_id: provider_result.provider_response_id().map(str::to_owned),
                budget_reservation_id: provider_result.budget_reservation_id().0,
                provider_turn_index: i64::from(context.provider_turn_index),
                tool_call_index: i64::try_from(context.tool_call_index)
                    .map_err(|_| AiError::Conflict)?,
                tool_id: descriptor.id.as_str().to_owned(),
                tool_fingerprint: resolved.tool_fingerprint.clone(),
                provider_tool_id: resolved.provider_columns().0,
                provider_tool_fingerprint: resolved.provider_columns().1,
                execution_provenance,
                native_preflight_refusal: None,
                protected_arguments,
                argument_hash: canonical_json_hash(&resolved.arguments)?,
                risk: risk_value(descriptor.risk).to_owned(),
                idempotency_key: None,
                correlation_id: context.correlation_id,
                causation_id: context.causation_id,
                delegation_reference: context.delegation_reference,
                started_event: None,
                expected_owner_principal_kind: session.owner_principal_kind,
                expected_owner_subject: session.owner_subject,
                expected_scope_kind: context.scope.kind,
                expected_scope_id: context.scope.id,
                expected_tenant_id: context.scope.tenant_id,
            },
            policy,
        ))
    }

    /// Classifies one validated registered application call under current policy.
    ///
    /// # Errors
    ///
    /// Fails closed for stale provider/session bindings, invalid arguments,
    /// unsupported descriptors, or current access/policy denial. Generated
    /// capabilities are compiled through their existing closed typed paths.
    pub async fn classify_tool_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: &AiApplicationToolCallContext,
    ) -> Result<AiApplicationToolDisposition, AiError> {
        validate_provider_binding(self, lease, provider_result, context)?;
        let call = &provider_result.tool_calls()[context.tool_call_index];
        if serde_json::to_vec(call.arguments())
            .map_err(|_| AiError::Forbidden)?
            .len()
            > self.limits.maximum_argument_bytes
        {
            return Err(AiError::Forbidden);
        }
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        self.current_access(lease, &context.scope).await?;
        let Some(descriptor) = self.runtime.tool_catalog().descriptor(call.tool_id()) else {
            let invocation = GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id: AiToolCallId::new(),
                scope: context.scope.clone(),
                correlation_id: context.correlation_id.clone(),
                causation_id: context.causation_id.clone(),
                delegation_reference: context.delegation_reference.clone(),
                idempotency_key: None,
            };
            if self
                .runtime
                .tool_catalog()
                .mutation_capability(call.tool_id())
                .is_some()
            {
                let prepared = self.runtime.prepare_mutation_capability(
                    call.tool_id(),
                    call.tool_fingerprint(),
                    call.arguments().clone(),
                    invocation,
                )?;
                let authorization = self
                    .runtime
                    .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
                    .await?;
                return match (
                    prepared.execution_policy(),
                    authorization.approval_requirement(),
                ) {
                    (
                        graphql_orm::graphql::orm::AiMutationExecutionPolicy::Automatic,
                        AiApprovalRule::None,
                    ) => Ok(AiApplicationToolDisposition::AutomaticMutation),
                    (
                        graphql_orm::graphql::orm::AiMutationExecutionPolicy::ApprovalRequired,
                        AiApprovalRule::OneShot,
                    ) => Ok(AiApplicationToolDisposition::ApprovalRequired),
                    _ => Err(AiError::Forbidden),
                };
            }
            self.runtime
                .preauthorize_query_capability(
                    lease.principal_reference(),
                    call.tool_id(),
                    call.tool_fingerprint(),
                    call.arguments().clone(),
                    invocation,
                )
                .await?;
            return Ok(AiApplicationToolDisposition::ReadOnly);
        };
        if descriptor.fingerprint != call.tool_fingerprint() {
            return Err(AiError::Forbidden);
        }
        let request = build_tool_request(
            lease,
            AiToolCallId::new(),
            descriptor,
            call.arguments().clone(),
            context,
            None,
        )?;
        let authorization = self
            .runtime
            .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
            .await?;
        if descriptor.operation_kind == AiToolOperationKind::Query
            && descriptor.operation_domain == AiToolOperationDomain::Application
            && descriptor.maturity == ToolMaturity::ReadOnly
            && descriptor.risk == AiToolRisk::ReadOnly
            && descriptor.idempotent
            && authorization.approval_requirement() == AiApprovalRule::None
        {
            return Ok(AiApplicationToolDisposition::ReadOnly);
        }
        if crate::runtime::is_automatic_application_mutation(descriptor) {
            return match authorization.approval_requirement() {
                AiApprovalRule::None => Ok(AiApplicationToolDisposition::AutomaticMutation),
                AiApprovalRule::OneShot => Ok(AiApplicationToolDisposition::ApprovalRequired),
                _ => Err(AiError::Forbidden),
            };
        }
        validate_supervised_descriptor(descriptor, call.tool_fingerprint())?;
        if authorization.approval_requirement() == AiApprovalRule::OneShot {
            Ok(AiApplicationToolDisposition::ApprovalRequired)
        } else {
            Err(AiError::Forbidden)
        }
    }

    /// Creates a protected ORM-backed application-tool service.
    pub fn new(
        run_service: OrmAiRunService,
        runtime: Arc<AiRuntime>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        clock: Arc<dyn Clock>,
        limits: AiApplicationToolCallLimits,
    ) -> Self {
        Self {
            run_service,
            runtime,
            egress_audit,
            clock,
            limits,
            #[cfg(test)]
            automatic_mutation_fault: None,
        }
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn with_automatic_mutation_fault(
        mut self,
        fault: AutomaticMutationTestFault,
    ) -> Self {
        self.automatic_mutation_fault = Some(fault);
        self
    }

    #[cfg(test)]
    fn inject_automatic_mutation_fault(
        &self,
        mode: UnapprovedToolMode,
        fault: AutomaticMutationTestFault,
    ) -> Result<(), AiError> {
        if matches!(mode, UnapprovedToolMode::AutomaticMutation)
            && self.automatic_mutation_fault == Some(fault)
        {
            return Err(AiError::PersistenceFailed);
        }
        Ok(())
    }

    /// Executes one exact provider-requested, explicitly enabled read query.
    ///
    /// The provider call must originate from a successful exactly bound turn.
    /// Arguments are protected and persisted before execution. The service
    /// rehydrates and checks access, invokes [`AiRuntime::execute_tool`] (which
    /// rehydrates again and uses ordinary resolver authorization), rechecks
    /// access, obtains and audits an exact tool-result egress decision, and
    /// atomically protects/fences the final row, step, event, and renewed run.
    /// Consequential, proposal, mutation, subscription, approval-required, and
    /// non-idempotent descriptors fail closed.
    ///
    /// # Errors
    ///
    /// Returns an error for stale result/lease/context binding, current access
    /// denial, a changed descriptor, malformed/oversized arguments or result,
    /// unavailable protection, a stale fence, or persistence failure. Resolver
    /// and egress/audit denials are returned as durable non-panicking outcomes.
    pub async fn execute_read_only(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let fallback_context = context.clone();
        let fallback_route = route.clone();
        match Box::pin(self.boxed_unapproved(
            lease,
            provider_result,
            context,
            route,
            UnapprovedToolMode::ReadOnly,
            None,
        ))
        .await
        {
            Ok(AiConsequentialToolCallOutcome::Persisted(call)) => Ok(*call),
            Ok(AiConsequentialToolCallOutcome::RecoveryRequired { .. }) => Err(AiError::Conflict),
            Err(error) => {
                let Some(code) = crate::classify_safe_application_tool_error(&error) else {
                    return Err(error);
                };
                self.persist_safe_read_failure(
                    lease,
                    provider_result,
                    fallback_context,
                    fallback_route,
                    code,
                )
                .await
            }
        }
    }

    /// Persists one deterministic read rejection through the same fenced row,
    /// protected event, egress, and continuation path used by successful tool
    /// calls. This is also used when current policy rejects before resolver
    /// dispatch; no synthetic in-memory failure is authoritative.
    ///
    /// # Errors
    ///
    /// Returns an error for stale fences/bindings, unavailable protection,
    /// denied egress auditing, or irreconcilable persistence state.
    pub async fn persist_safe_read_failure(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.persist_unexecuted_failure(
            lease,
            provider_result,
            context,
            route,
            code,
            "read_only",
            false,
        )
        .await
    }

    // Called only by the read rejection path or the crate-owned native
    // classification boundary, before that boundary dispatches any executor.
    // This receipt does not attest absence of earlier domain/idempotency work.
    #[allow(clippy::too_many_arguments)]
    async fn persist_unexecuted_failure(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        mut code: crate::AiApplicationToolFailureCode,
        risk: &str,
        native_preflight: bool,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.validate_outer_binding(lease, provider_result, &context, &route)?;
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let encoded_arguments = serde_json::to_vec(provider_call.arguments())
            .map_err(|_| AiError::InvalidInput("invalid tool arguments".to_owned()))?;
        if encoded_arguments.len() > self.limits.maximum_argument_bytes {
            if native_preflight {
                return Err(AiError::InvalidInput(
                    "tool arguments exceed the configured limit".to_owned(),
                ));
            }
            code = crate::AiApplicationToolFailureCode::InvalidArguments;
        }
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let principal = self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await?;
        let scope_allowed = self
            .runtime
            .access_policy()
            .can_access_scope(
                principal.principal(),
                &context.scope,
                AiSessionAction::Write,
            )
            .await
            .is_allowed();
        let session_allowed = self
            .runtime
            .access_policy()
            .can_access_session(
                principal.principal(),
                lease.session_id(),
                AiSessionAction::Write,
            )
            .await
            .is_allowed();
        if !scope_allowed || !session_allowed {
            if native_preflight {
                return Err(AiError::Forbidden);
            }
            code = crate::AiApplicationToolFailureCode::AuthorizationDenied;
        }
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), &context.scope)
            .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }
        let id = AiToolCallId::new();
        let provider_call_key = provider_call_key(lease, provider_call.call_id());
        let argument_hash = canonical_json_hash(provider_call.arguments())?;
        let protected_arguments = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                provider_call.arguments().clone(),
            )
            .await?;
        let started_event_id = Uuid::new_v4();
        let started_inbox_event_id = Uuid::new_v4();
        let started_payload = json!({
            "toolCallId": id.0,
            "runId": lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
        });
        let protected_started_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    started_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload.clone(),
            )
            .await?;
        let protected_started_inbox_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    started_inbox_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload,
            )
            .await?;
        let active_lease = self
            .run_service
            .begin_tool_call(
                lease,
                PreparedToolCallStart {
                    execution_provenance: None,
                    native_preflight_refusal: native_preflight.then(|| {
                        std::sync::Arc::new(native_preflight::receipt(
                            code,
                            provider_call.tool_fingerprint(),
                            &argument_hash,
                        ))
                    }),
                    id: id.0,
                    provider_call_key: provider_call_key.clone(),
                    provider_call_id: provider_call.call_id().to_owned(),
                    provider_kind: provider_result.provider_kind().as_str().to_owned(),
                    provider_model: provider_result.provider_model().to_owned(),
                    provider_response_id: provider_result.provider_response_id().map(str::to_owned),
                    budget_reservation_id: provider_result.budget_reservation_id().0,
                    provider_turn_index: i64::from(context.provider_turn_index),
                    tool_call_index: i64::try_from(context.tool_call_index)
                        .map_err(|_| AiError::InvalidInput("invalid tool index".to_owned()))?,
                    tool_id: provider_call.tool_id().as_str().to_owned(),
                    tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    provider_tool_id: None,
                    provider_tool_fingerprint: None,
                    protected_arguments,
                    argument_hash,
                    risk: risk.to_owned(),
                    idempotency_key: Some(format!("ai-tool:{provider_call_key}")),
                    correlation_id: context.correlation_id.clone(),
                    causation_id: context.causation_id.clone(),
                    delegation_reference: context.delegation_reference.clone(),
                    started_event: Some(PreparedToolLifecycleEvent {
                        event_id: started_event_id,
                        inbox_event_id: started_inbox_event_id,
                        protected_event: protected_started_event,
                        protected_inbox_event: protected_started_inbox_event,
                    }),
                    expected_owner_principal_kind: session.owner_principal_kind.clone(),
                    expected_owner_subject: session.owner_subject.clone(),
                    expected_scope_kind: context.scope.kind.clone(),
                    expected_scope_id: context.scope.id.clone(),
                    expected_tenant_id: context.scope.tenant_id.clone(),
                },
            )
            .await?;
        let output = crate::AiApplicationToolFailureEnvelope::new(code).to_json();
        let output_bytes = serde_json::to_vec(&output).map_err(|_| AiError::PersistenceFailed)?;
        // Closed failure envelopes fit every valid broker session limit, so
        // pre-dispatch only needs the application cap. The reserved tool ID
        // identifies metadata even when the offered definition was rejected.
        let metadata = crate::AiCapabilityBrokerOperation::from_tool_id(provider_call.tool_id())
            .is_some_and(|operation| !operation.reaches_resolver());
        let send_output = !metadata || output_bytes.len() <= self.limits.maximum_model_output_bytes;
        let outbound_bytes = if send_output {
            output_bytes
                .len()
                .checked_add(provider_call.call_id().len())
                .and_then(|bytes| bytes.checked_add(provider_call.tool_id().as_str().len()))
                .ok_or_else(|| AiError::InvalidInput("tool failure is too large".to_owned()))?
        } else {
            0
        };
        let manifest = AiEgressManifest {
            provider_profile_id: route.provider_profile_id,
            provider_kind: provider_result.provider_kind().as_str().to_owned(),
            model: provider_result.provider_model().to_owned(),
            destination: route.destination,
            destination_trust: route.destination_trust,
            capability: AiEgressCapability::ToolResult,
            scope: context.scope.clone(),
            session_id: Some(active_lease.session_id()),
            run_id: Some(active_lease.run_id()),
            sources: vec![AiDataSourceRef {
                kind: "application_tool_result".to_owned(),
                reference: id.0.to_string(),
                classification: DataClassification::Public,
                trust: AiSourceTrust::TrustedRuntime,
            }],
            estimated_bytes: u64::try_from(outbound_bytes)
                .map_err(|_| AiError::InvalidInput("tool failure is too large".to_owned()))?,
            estimated_tokens: if send_output {
                output_bytes.len() as u64
            } else {
                0
            },
            attachment_count: 0,
            purpose: route.purpose,
            retention: route.retention,
            residency: route.residency,
            policy_version: route.policy_version,
            consent_reference: route.consent_reference,
        };
        let decision = self
            .runtime
            .authorize_egress(active_lease.principal_reference(), &manifest)
            .await?;
        let audit_result = self.egress_audit.record(&manifest, &decision).await;
        let (state, model_input, decision_id, manifest_hash) = if audit_result.is_err() {
            // Retain the renewed fence and a terminal row even when the
            // safe rejection cannot be audited for provider disclosure.
            // Returning here would strand the row in `executing` and
            // leave the caller holding the pre-start lease.
            (
                AiApplicationToolCallState::EgressAuditFailed,
                None,
                None,
                None,
            )
        } else if decision.authorize(&manifest).is_ok() {
            // A suppressed result has an audit event, but no tool-result
            // proof that a provider continuation can replay.
            (
                AiApplicationToolCallState::ExecutionFailed,
                send_output.then(|| ModelInputBlock::ToolResult {
                    call_id: provider_call.call_id().to_owned(),
                    tool_id: provider_call.tool_id().as_str().to_owned(),
                    output: output.clone(),
                }),
                send_output.then_some(decision.id.0),
                send_output.then(|| decision.manifest_hash.clone()),
            )
        } else {
            (
                AiApplicationToolCallState::EgressDenied,
                None,
                Some(decision.id.0),
                Some(decision.manifest_hash.clone()),
            )
        };
        let protected_result = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_result",
                    &context.scope,
                ),
                output,
            )
            .await?;
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let terminal_payload = json!({
            "toolCallId": id.0,
            "runId": active_lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
            "state": state.as_str(),
            "code": code.as_str(),
        });
        let protected_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &context.scope,
                ),
                terminal_payload.clone(),
            )
            .await?;
        let protected_inbox_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                terminal_payload,
            )
            .await?;
        let renewed = self
            .run_service
            .finish_tool_call(
                &active_lease,
                PreparedToolCallFinish {
                    id: id.0,
                    state: state.as_str().to_owned(),
                    protected_result,
                    authorization_code: if state == AiApplicationToolCallState::EgressAuditFailed {
                        "egress_audit_failed".to_owned()
                    } else {
                        code.as_str().to_owned()
                    },
                    authorization_policy_version: None,
                    authorization_state_digest: None,
                    disclosure_schema_fingerprint: safe_failure_disclosure_fingerprint(),
                    result_classification: "public".to_owned(),
                    result_egress_decision_id: decision_id,
                    result_egress_manifest_hash: manifest_hash,
                    application_audit_ref: None,
                    event_id,
                    inbox_event_id,
                    protected_event,
                    protected_inbox_event,
                    correlation_id: context.correlation_id,
                    expected_provider_call_key: provider_call_key,
                    expected_tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    expected_owner_principal_kind: session.owner_principal_kind,
                    expected_owner_subject: session.owner_subject,
                    expected_scope_kind: context.scope.kind,
                    expected_scope_id: context.scope.id,
                    expected_tenant_id: context.scope.tenant_id,
                },
            )
            .await?;
        Ok(AiPersistedApplicationToolCall {
            id,
            provider_call_id: provider_call.call_id().to_owned(),
            state,
            model_input,
            egress_manifest: decision_id.map(|_| manifest),
            failure_code: Some(code),
            lease: renewed,
        })
    }

    /// Executes one frozen capability-broker call as an ordinary durable
    /// application tool call.
    ///
    /// Discover, browse, describe and describe_type return metadata within
    /// the lower of the session and application-tool output limits.
    /// `graphql.capabilities.execute` reaches the resolver through the
    /// exact loaded binding and [`AiRuntime::execute_query_capability`]. The call follows
    /// the same order as every other read: validate, rehydrate, current
    /// policy, fenced row, exact capability, resolver authorization,
    /// disclosure/protection, durable outcome, one model result.
    ///
    /// The offered definition must be exactly the crate-minted broker
    /// definition for the current compact index, so a host cannot widen,
    /// rename, or re-fingerprint the broker surface, and a model cannot call a
    /// broker tool that was not offered for the current index.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale result/lease/context binding, a
    /// non-broker or unoffered tool, oversized arguments, unavailable
    /// protection, a stale fence, or persistence failure. The ordinary and
    /// dynamic coordinator loops classify pre-start unknown, stale, expired,
    /// unauthorized, and over-budget selections and persist one bounded safe
    /// failure through their shared failure boundary; this method never starts
    /// a second row for the same call.
    pub async fn execute_capability_broker_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.dispatch_capability_broker(lease, provider_result, context, route, delivery)
            .await
    }

    /// Projects the exact provider definitions for the capabilities currently
    /// loaded by one client-deferred broker run.
    ///
    /// The definitions are minted from the registered capability catalogue,
    /// never from model output, and are the only definitions the internal
    /// deferred-definition installer accepts.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when a loaded capability is no longer a
    /// registered generated read capability, and a safe error when its
    /// provider projection is invalid.
    pub async fn loaded_capability_definitions(
        &self,
        lease: &AiRunLease,
        provider_kind: &crate::ProviderKind,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<Vec<crate::ModelToolDefinition>, AiError> {
        let run = crate::AiCapabilityRunBinding::from_lease(
            lease,
            provider_kind.clone(),
            delivery.session_binding(),
        );
        let broker = self.runtime.bind_capability_broker(delivery.broker());
        let mut definitions = Vec::new();
        for binding in delivery.session().loaded_bindings() {
            broker
                .authorize_execution(lease.principal_reference(), &run, &binding)
                .await?;
            let definition = self
                .runtime
                .tool_catalog()
                .query_capability_model_definition(
                    binding.capability_id(),
                    crate::capability_provider_alias(binding.capability_id()),
                )?;
            if definition.fingerprint != binding.capability_fingerprint() {
                return Err(AiError::Forbidden);
            }
            definitions.push(definition);
        }
        Ok(definitions)
    }

    async fn dispatch_capability_broker(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.validate_outer_binding(lease, provider_result, &context, &route)?;
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or_else(|| AiError::InvalidInput("tool call index is out of bounds".to_owned()))?;
        let operation =
            brokered::offered_broker_operation(provider_result, provider_call, delivery)?;
        let argument_bytes = serde_json::to_vec(provider_call.arguments())
            .map_err(|_| AiError::InvalidInput("invalid tool arguments".to_owned()))?;
        if argument_bytes.len() > self.limits.maximum_argument_bytes {
            return Err(AiError::InvalidInput(
                "tool arguments exceed deployment limit".to_owned(),
            ));
        }

        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let principal = self.current_access(lease, &context.scope).await?;
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), &context.scope)
            .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }

        let id = AiToolCallId::new();
        let provider_call_key = provider_call_key(lease, provider_call.call_id());
        let argument_hash = canonical_json_hash(provider_call.arguments())?;
        let protected_arguments = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                provider_call.arguments().clone(),
            )
            .await?;
        let started_event_id = Uuid::new_v4();
        let started_inbox_event_id = Uuid::new_v4();
        let started_payload = json!({
            "toolCallId": id.0,
            "runId": lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
        });
        let protected_started_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    started_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload.clone(),
            )
            .await?;
        let protected_started_inbox_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    started_inbox_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload,
            )
            .await?;
        let active_lease = self
            .run_service
            .begin_tool_call(
                lease,
                PreparedToolCallStart {
                    execution_provenance: None,
                    native_preflight_refusal: None,
                    id: id.0,
                    provider_call_key: provider_call_key.clone(),
                    provider_call_id: provider_call.call_id().to_owned(),
                    provider_kind: provider_result.provider_kind().as_str().to_owned(),
                    provider_model: provider_result.provider_model().to_owned(),
                    provider_response_id: provider_result.provider_response_id().map(str::to_owned),
                    budget_reservation_id: provider_result.budget_reservation_id().0,
                    provider_turn_index: i64::from(context.provider_turn_index),
                    tool_call_index: i64::try_from(context.tool_call_index)
                        .map_err(|_| AiError::InvalidInput("invalid tool index".to_owned()))?,
                    tool_id: provider_call.tool_id().as_str().to_owned(),
                    tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    provider_tool_id: None,
                    provider_tool_fingerprint: None,
                    protected_arguments,
                    argument_hash,
                    risk: "read_only".to_owned(),
                    idempotency_key: Some(format!("ai-tool:{provider_call_key}")),
                    correlation_id: context.correlation_id.clone(),
                    causation_id: context.causation_id.clone(),
                    delegation_reference: context.delegation_reference.clone(),
                    started_event: Some(PreparedToolLifecycleEvent {
                        event_id: started_event_id,
                        inbox_event_id: started_inbox_event_id,
                        protected_event: protected_started_event,
                        protected_inbox_event: protected_started_inbox_event,
                    }),
                    expected_owner_principal_kind: session.owner_principal_kind.clone(),
                    expected_owner_subject: session.owner_subject.clone(),
                    expected_scope_kind: context.scope.kind.clone(),
                    expected_scope_id: context.scope.id.clone(),
                    expected_tenant_id: context.scope.tenant_id.clone(),
                },
            )
            .await?;
        let lease = &active_lease;
        let metadata = operation != crate::AiCapabilityBrokerOperation::Execute;
        let maximum_output_bytes = if metadata {
            broker_metadata_maximum_bytes(
                delivery.session(),
                self.limits.maximum_model_output_bytes,
            ) as usize
        } else {
            self.limits.maximum_model_output_bytes
        };
        let outcome = self
            .run_capability_broker(lease, &context, id, provider_result, delivery, operation)
            .await;
        let BrokerToolOutcome {
            execution:
                ToolExecutionOutcome {
                    mut state,
                    mut model_output,
                    mut classification,
                    mut source_trust,
                    mut authorization_code,
                    mut policy_version,
                    mut authorization_state_digest,
                    mut application_audit_ref,
                    mut failure_code,
                },
            mut disclosure_fingerprint,
        } = match outcome {
            Ok(success) => BrokerToolOutcome {
                execution: ToolExecutionOutcome {
                    state: AiApplicationToolCallState::Completed,
                    model_output: success.output,
                    classification: success.classification,
                    source_trust: success.source_trust,
                    authorization_code: "allowed".to_owned(),
                    policy_version: success.policy_version,
                    authorization_state_digest: success.authorization_state_digest,
                    application_audit_ref: success.application_audit_ref,
                    failure_code: None,
                },
                disclosure_fingerprint: success.disclosure_fingerprint,
            },
            Err(error) => {
                let (code, output, fingerprint) = error.provider_failure(maximum_output_bytes);
                BrokerToolOutcome {
                    execution: ToolExecutionOutcome {
                        state: AiApplicationToolCallState::ExecutionFailed,
                        model_output: output,
                        classification: DataClassification::Public,
                        source_trust: AiSourceTrust::TrustedRuntime,
                        authorization_code: code.as_str().to_owned(),
                        policy_version: None,
                        authorization_state_digest: None,
                        application_audit_ref: None,
                        failure_code: Some(code),
                    },
                    disclosure_fingerprint: fingerprint,
                }
            }
        };
        let mut output_bytes =
            serde_json::to_vec(&model_output).map_err(|_| AiError::ToolExecutionFailed)?;
        if output_bytes.len() > maximum_output_bytes {
            let code = crate::AiApplicationToolFailureCode::ResultBudgetExceeded;
            state = AiApplicationToolCallState::ExecutionFailed;
            model_output = crate::AiApplicationToolFailureEnvelope::new(code).to_json();
            classification = DataClassification::Public;
            source_trust = AiSourceTrust::TrustedRuntime;
            authorization_code = code.as_str().to_owned();
            policy_version = None;
            authorization_state_digest = None;
            application_audit_ref = None;
            failure_code = Some(code);
            disclosure_fingerprint = safe_failure_disclosure_fingerprint();
            output_bytes =
                serde_json::to_vec(&model_output).map_err(|_| AiError::ToolExecutionFailed)?;
        }
        // Persist a budget failure even if the configured cap cannot carry
        // the smallest provider failure envelope.
        let send_output = !metadata || output_bytes.len() <= maximum_output_bytes;
        let outbound_bytes = if send_output {
            output_bytes
                .len()
                .checked_add(provider_call.call_id().len())
                .and_then(|bytes| bytes.checked_add(provider_call.tool_id().as_str().len()))
                .ok_or_else(|| AiError::InvalidInput("tool result is too large".to_owned()))?
        } else {
            0
        };
        self.current_access(lease, &context.scope).await?;
        let manifest = AiEgressManifest {
            provider_profile_id: route.provider_profile_id,
            provider_kind: provider_result.provider_kind().as_str().to_owned(),
            model: provider_result.provider_model().to_owned(),
            destination: route.destination,
            destination_trust: route.destination_trust,
            capability: AiEgressCapability::ToolResult,
            scope: context.scope.clone(),
            session_id: Some(lease.session_id()),
            run_id: Some(lease.run_id()),
            sources: vec![AiDataSourceRef {
                kind: "application_tool_result".to_owned(),
                reference: id.0.to_string(),
                classification,
                trust: source_trust,
            }],
            estimated_bytes: u64::try_from(outbound_bytes)
                .map_err(|_| AiError::InvalidInput("tool result is too large".to_owned()))?,
            estimated_tokens: 0,
            attachment_count: 0,
            purpose: route.purpose,
            retention: route.retention,
            residency: route.residency,
            policy_version: route.policy_version,
            consent_reference: route.consent_reference,
        };
        let decision = self
            .runtime
            .authorize_egress(lease.principal_reference(), &manifest)
            .await?;
        let audit_result = self.egress_audit.record(&manifest, &decision).await;
        let (final_state, model_input, decision_id, manifest_hash, final_authorization_code) =
            if audit_result.is_err() {
                (
                    AiApplicationToolCallState::EgressAuditFailed,
                    None,
                    None,
                    None,
                    "egress_audit_failed".to_owned(),
                )
            } else if decision.authorize(&manifest).is_err() {
                (
                    AiApplicationToolCallState::EgressDenied,
                    None,
                    Some(decision.id.0),
                    Some(decision.manifest_hash.clone()),
                    "egress_denied".to_owned(),
                )
            } else {
                (
                    state,
                    send_output.then(|| ModelInputBlock::ToolResult {
                        call_id: provider_call.call_id().to_owned(),
                        tool_id: provider_call.tool_id().as_str().to_owned(),
                        output: model_output.clone(),
                    }),
                    send_output.then_some(decision.id.0),
                    send_output.then(|| decision.manifest_hash.clone()),
                    authorization_code,
                )
            };
        let protected_result = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_result",
                    &context.scope,
                ),
                model_output,
            )
            .await?;
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let terminal_payload = json!({
            "toolCallId": id.0,
            "runId": lease.run_id().0,
            "toolId": provider_call.tool_id().as_str(),
            "state": final_state.as_str(),
        });
        let protected_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &context.scope,
                ),
                terminal_payload.clone(),
            )
            .await?;
        let protected_inbox_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                terminal_payload,
            )
            .await?;
        let renewed = self
            .run_service
            .finish_tool_call(
                lease,
                PreparedToolCallFinish {
                    id: id.0,
                    state: final_state.as_str().to_owned(),
                    protected_result,
                    authorization_code: final_authorization_code,
                    authorization_policy_version: policy_version,
                    authorization_state_digest,
                    disclosure_schema_fingerprint: disclosure_fingerprint,
                    result_classification: classification_value(classification).to_owned(),
                    result_egress_decision_id: decision_id,
                    result_egress_manifest_hash: manifest_hash,
                    application_audit_ref,
                    event_id,
                    inbox_event_id,
                    protected_event,
                    protected_inbox_event,
                    correlation_id: context.correlation_id,
                    expected_provider_call_key: provider_call_key,
                    expected_tool_fingerprint: provider_call.tool_fingerprint().to_owned(),
                    expected_owner_principal_kind: session.owner_principal_kind,
                    expected_owner_subject: session.owner_subject,
                    expected_scope_kind: context.scope.kind,
                    expected_scope_id: context.scope.id,
                    expected_tenant_id: context.scope.tenant_id,
                },
            )
            .await?;
        Ok(AiPersistedApplicationToolCall {
            id,
            provider_call_id: provider_call.call_id().to_owned(),
            state: final_state,
            model_input,
            egress_manifest: decision_id.map(|_| manifest),
            failure_code,
            lease: renewed,
        })
    }

    async fn run_capability_broker(
        &self,
        lease: &AiRunLease,
        context: &AiApplicationToolCallContext,
        tool_call_id: AiToolCallId,
        provider_result: &AiProviderCallResult,
        delivery: &crate::AiCapabilityDeliveryTurn,
        operation: crate::AiCapabilityBrokerOperation,
    ) -> Result<BrokerCallOutput, BrokerCallFailure> {
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let arguments = provider_call.arguments();
        let run = crate::AiCapabilityRunBinding::from_lease(
            lease,
            provider_result.provider_kind().clone(),
            delivery.session_binding(),
        );
        let broker = self.runtime.bind_capability_broker(delivery.broker());
        if operation != crate::AiCapabilityBrokerOperation::Execute {
            return Box::pin(
                BrokerMetadataRequest {
                    broker: &broker,
                    principal: lease.principal_reference(),
                    run: &run,
                    session: delivery.session(),
                    catalog: self.runtime.tool_catalog(),
                    deployment_egress_ceiling: self
                        .runtime
                        .deployment_egress_maximum_classification(),
                    maximum_output_bytes: self.limits.maximum_model_output_bytes,
                }
                .dispatch(operation, delivery.mode(), arguments),
            )
            .await;
        }
        let session = delivery.session();
        let execution = Box::pin(broker.authorize_broker_execution(
            lease.principal_reference(),
            &run,
            session,
            arguments,
        ))
        .await?;
        // A mutation is only ever resolved here; the classified
        // coordinator routes it before this read path is reached.
        if execution.is_consequential() {
            return Err(AiError::InvalidInput(
                crate::AI_CAPABILITY_CONSEQUENTIAL_UNROUTED.to_owned(),
            )
            .into());
        }
        // A subscription only becomes a durable wait through the
        // wait service the host routes it to; it never runs here.
        if execution.is_subscription_wait() {
            return Err(AiError::InvalidInput(
                crate::AI_CAPABILITY_SUBSCRIPTION_UNROUTED.to_owned(),
            )
            .into());
        }
        if execution.capability_kind() == crate::AiCapabilityKind::ReviewedStatic {
            return self
                .run_brokered_static_tool(lease, context, tool_call_id, provider_result, execution)
                .await;
        }
        Box::pin(self.run_broker_generated_query(
            lease,
            context,
            tool_call_id,
            provider_result,
            delivery,
            execution,
        ))
        .await
    }

    /// Executes one authorized generated query root reached through the
    /// broker: a plain result, or a continuable keyset page with its
    /// server-held continuation.
    async fn run_broker_generated_query(
        &self,
        lease: &AiRunLease,
        context: &AiApplicationToolCallContext,
        tool_call_id: AiToolCallId,
        provider_result: &AiProviderCallResult,
        delivery: &crate::AiCapabilityDeliveryTurn,
        execution: crate::AiCapabilityExecution,
    ) -> Result<BrokerCallOutput, BrokerCallFailure> {
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let broker = self.runtime.bind_capability_broker(delivery.broker());
        let session = delivery.session();
        let definition = self
            .runtime
            .tool_catalog()
            .query_capability_model_definition(
                execution.capability_id(),
                crate::capability_provider_alias(execution.capability_id()),
            )?;
        if definition.fingerprint != execution.capability_fingerprint() {
            return Err(AiError::Forbidden.into());
        }
        let catalog = self.runtime.tool_catalog();
        let paged = catalog.query_capability_supports_continuation(execution.capability_id());
        if execution.continuation_cursor().is_some() && !paged {
            return Err(AiError::Forbidden.into());
        }
        let compiled = if paged {
            catalog.compile_query_capability_page(
                execution.capability_id(),
                execution.capability_fingerprint(),
                execution.plan().clone(),
                execution.continuation_cursor(),
            )
        } else {
            catalog.compile_query_capability(
                execution.capability_id(),
                execution.capability_fingerprint(),
                execution.plan().clone(),
            )
        }
        .map_err(|error| {
            BrokerCallFailure::query_plan(error, &definition.parameters, execution.plan())
        })?;
        let (_, disclosure, _) = compiled.into_parts();
        // A continuable result also carries the server-authored
        // continuation member, so it has its own contract.
        let disclosure_fingerprint = if paged {
            continuation_disclosure_fingerprint(disclosure.fingerprint())
        } else {
            disclosure.fingerprint().to_owned()
        };
        let invocation = GraphqlInvocationContext {
            run_id: lease.run_id(),
            tool_call_id,
            scope: context.scope.clone(),
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            idempotency_key: Some(format!(
                "ai-tool:{}",
                provider_call_key(lease, provider_call.call_id())
            )),
        };
        let capability_id = execution.capability_id().clone();
        let capability_fingerprint = execution.capability_fingerprint().to_owned();
        let (result, continuation) = if paged {
            let admission = broker.continuation_admission(session, &execution);
            let executed = tokio::time::timeout(
                self.limits.maximum_execution_time.unsigned_abs(),
                Box::pin(self.runtime.execute_query_capability_page(
                    lease.principal_reference(),
                    &capability_id,
                    &capability_fingerprint,
                    execution.plan().clone(),
                    execution.continuation_cursor(),
                    invocation,
                    Some(&admission),
                )),
            )
            .await
            .unwrap_or(Err(AiError::ToolExecutionFailed));
            // A continuation that expired or was evicted while the page was
            // being admitted never executed: it is a stale selection.
            if execution.continuation_refused() {
                return Err(
                    AiError::InvalidInput(crate::AI_CAPABILITY_SELECTION_STALE.to_owned()).into(),
                );
            }
            let (result, page_info) = executed?;
            let continuation = broker
                .record_continuation(session, &execution, &page_info)
                .map_or(serde_json::Value::Null, |continuation| {
                    continuation.to_model_value()
                });
            (result, Some(continuation))
        } else {
            let plan = execution.into_plan();
            let result =
                tokio::time::timeout(self.limits.maximum_execution_time.unsigned_abs(), async {
                    self.runtime
                        .execute_query_capability(
                            lease.principal_reference(),
                            &capability_id,
                            &capability_fingerprint,
                            plan,
                            invocation,
                        )
                        .await
                })
                .await
                .unwrap_or(Err(AiError::ToolExecutionFailed))?;
            (result, None)
        };
        let mut output = result.model_output();
        if let (Some(continuation), Some(object)) = (continuation, output.as_object_mut()) {
            object.insert("continuation".to_owned(), continuation);
        }
        Ok(BrokerCallOutput {
            output,
            classification: result.disclosure().maximum_classification,
            source_trust: AiSourceTrust::ResolverResult,
            disclosure_fingerprint,
            policy_version: Some(result.policy_version().to_owned()),
            authorization_state_digest: Some(result.authorization_state_digest().to_owned()),
            application_audit_ref: result.response().application_audit_ref.clone(),
        })
    }

    /// Executes one reviewed static read tool reached through the fixed
    /// broker, with the same registration, argument-schema, current tool
    /// policy, resolver and static disclosure checks as a direct call.
    async fn run_brokered_static_tool(
        &self,
        lease: &AiRunLease,
        context: &AiApplicationToolCallContext,
        tool_call_id: AiToolCallId,
        provider_result: &AiProviderCallResult,
        execution: crate::AiCapabilityExecution,
    ) -> Result<BrokerCallOutput, BrokerCallFailure> {
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let descriptor = brokered_static_descriptor(
            self.runtime.tool_catalog(),
            execution.capability_id(),
            execution.capability_fingerprint(),
        )?
        .clone();
        let disclosure_fingerprint = self
            .runtime
            .tool_catalog()
            .disclosure_schema(&descriptor.id)
            .map(|schema| schema.fingerprint().to_owned())
            .ok_or(AiError::Forbidden)?;
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables: execution.into_plan(),
            invocation: GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id,
                scope: context.scope.clone(),
                correlation_id: context.correlation_id.clone(),
                causation_id: context.causation_id.clone(),
                delegation_reference: context.delegation_reference.clone(),
                idempotency_key: Some(format!(
                    "ai-tool:{}",
                    provider_call_key(lease, provider_call.call_id())
                )),
            },
        };
        // Validates the arguments against the registered schema and applies
        // current host tool policy before the resolver is reached.
        let authorization = self
            .runtime
            .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
            .await?;
        if authorization.approval_requirement() != AiApprovalRule::None {
            return Err(AiError::Forbidden.into());
        }
        let result =
            tokio::time::timeout(self.limits.maximum_execution_time.unsigned_abs(), async {
                self.runtime
                    .execute_tool(lease.principal_reference(), &descriptor.id, request)
                    .await
            })
            .await
            .unwrap_or(Err(AiError::ToolExecutionFailed))?;
        if result.disclosure().maximum_classification >= DataClassification::Restricted {
            // Runtime classification can only tighten the static result. A
            // result this sensitive needs the retained-source path, which the
            // broker does not have.
            return Err(AiError::Forbidden.into());
        }
        Ok(BrokerCallOutput {
            output: result.model_output(),
            classification: result.disclosure().maximum_classification,
            source_trust: AiSourceTrust::ResolverResult,
            disclosure_fingerprint,
            policy_version: Some(result.policy_version().to_owned()),
            authorization_state_digest: Some(result.authorization_state_digest().to_owned()),
            application_audit_ref: result.response().application_audit_ref.clone(),
        })
    }

    /// Executes one exact generated mutation classified `Automatic`.
    ///
    /// The service compiles and freshly preauthorizes the closed plan, then
    /// atomically persists the exact capability/plan/fence before invoking the
    /// resolver. Any timeout or uncertain post-checkpoint execution closes the
    /// run as `RecoveryRequired`; automatic mutations are never replayed.
    ///
    /// # Errors
    ///
    /// Returns a safe error before the pre-effect checkpoint for invalid
    /// bindings or authority denial. After that boundary, execution ambiguity
    /// is returned as a durable recovery-required outcome.
    pub async fn execute_automatic_mutation(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        Box::pin(self.boxed_unapproved(
            lease,
            provider_result,
            context,
            route,
            UnapprovedToolMode::AutomaticMutation,
            None,
        ))
        .await
    }

    /// Executes one automatic generated mutation a fixed-broker execute call
    /// resolved to, exactly as [`Self::execute_automatic_mutation`] executes
    /// the direct definition. The durable row keeps both identities and the
    /// tool result answers the provider's broker call.
    ///
    /// `fence` re-proves the mutation's rule admission as the last step
    /// before dispatch, after the pre-effect checkpoint is durable: rules
    /// that changed or no longer admit the mutation by then refuse it as a
    /// durable not-started outcome, and nothing is dispatched.
    pub(crate) async fn execute_brokered_automatic_mutation(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        resolved: ResolvedApplicationCall,
        fence: BrokeredRuleFence,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        Box::pin(self.boxed_unapproved(
            lease,
            provider_result,
            context,
            route,
            UnapprovedToolMode::AutomaticMutation,
            Some((resolved, fence)),
        ))
        .await
    }

    // Construct the owning effect future in a short-lived frame that returns before polling.
    // Boxing inside an async poll keeps large construction temporaries on the nested stack.
    #[inline(never)]
    fn boxed_unapproved<'a>(
        &'a self,
        lease: &'a AiRunLease,
        provider_result: &'a AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        mode: UnapprovedToolMode,
        brokered: Option<(ResolvedApplicationCall, BrokeredRuleFence)>,
    ) -> futures::future::BoxFuture<'a, Result<AiConsequentialToolCallOutcome, AiError>> {
        Box::pin(self.execute_unapproved(lease, provider_result, context, route, mode, brokered))
    }

    async fn execute_unapproved(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        mode: UnapprovedToolMode,
        brokered: Option<(ResolvedApplicationCall, BrokeredRuleFence)>,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        self.validate_outer_binding(lease, provider_result, &context, &route)?;
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or_else(|| AiError::InvalidInput("tool call index is out of bounds".to_owned()))?;
        // Only an automatic mutation is ever reached through the broker here;
        // a brokered read keeps the broker's own read path.
        let (resolved, fence) = match brokered {
            Some((resolved, fence)) if matches!(mode, UnapprovedToolMode::AutomaticMutation) => {
                (resolved.bind_provider_call(provider_call)?, Some(fence))
            }
            Some(_) => return Err(AiError::Forbidden),
            None => (ResolvedApplicationCall::direct(provider_call), None),
        };
        let argument_bytes = serde_json::to_vec(&resolved.arguments)
            .map_err(|_| AiError::InvalidInput("invalid tool arguments".to_owned()))?;
        if argument_bytes.len() > self.limits.maximum_argument_bytes {
            return Err(AiError::InvalidInput(
                "tool arguments exceed deployment limit".to_owned(),
            ));
        }

        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let principal = self.current_access(lease, &context.scope).await?;
        let policy = self
            .runtime
            .content_protection_policy_resolver()
            .resolve(principal.principal(), &context.scope)
            .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }

        let id = AiToolCallId::new();
        let provider_call_key = provider_call_key(lease, provider_call.call_id());
        let argument_hash = canonical_json_hash(&resolved.arguments)?;
        let idempotency_key = matches!(mode, UnapprovedToolMode::ReadOnly)
            .then(|| format!("ai-tool:{provider_call_key}"));
        let invocation = GraphqlInvocationContext {
            run_id: lease.run_id(),
            tool_call_id: id,
            scope: context.scope.clone(),
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            idempotency_key: idempotency_key.clone(),
        };
        // Boxed: inline, this preparation enlarges the frame of the
        // callback that executes it in debug builds.
        let (descriptor, disclosure_fingerprint, request, generated_query, prepared_mutation) =
            Box::pin(
                self.prepare_unapproved_request(lease, &context, id, &resolved, mode, invocation),
            )
            .await?;
        let provenance = if !generated_query && prepared_mutation.is_none() {
            Some(
                crate::AiToolExecutionProvenance::from_provider_call(
                    lease,
                    provider_result,
                    provider_call.call_id(),
                    &descriptor,
                    &request,
                    session
                        .execution_selection
                        .as_deref()
                        .map(crate::AiSessionExecutionSelection::decode)
                        .transpose()?,
                )
                .map_err(|_| AiError::Conflict)?,
            )
        } else {
            None
        };
        let provenance = self
            .bind_original_provider_cursor(lease, provenance)
            .await?;
        self.runtime
            .preflight_tool_result_media(&descriptor, provider_result.provider_kind())?;
        let protected_arguments = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                resolved.protected_arguments()?,
            )
            .await?;
        let started_event_id = Uuid::new_v4();
        let started_inbox_event_id = Uuid::new_v4();
        let started_payload = json!({
            "toolCallId": id.0,
            "runId": lease.run_id().0,
            "toolId": resolved.tool_id.as_str(),
        });
        let protected_started_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    started_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload.clone(),
            )
            .await?;
        let protected_started_inbox_event = self
            .protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    started_inbox_event_id,
                    "protected_payload",
                    &context.scope,
                ),
                started_payload,
            )
            .await?;
        let active_lease = self
            .run_service
            .begin_tool_call(
                lease,
                PreparedToolCallStart {
                    execution_provenance: provenance.clone(),
                    native_preflight_refusal: None,
                    id: id.0,
                    provider_call_key: provider_call_key.clone(),
                    provider_call_id: provider_call.call_id().to_owned(),
                    provider_kind: provider_result.provider_kind().as_str().to_owned(),
                    provider_model: provider_result.provider_model().to_owned(),
                    provider_response_id: provider_result.provider_response_id().map(str::to_owned),
                    budget_reservation_id: provider_result.budget_reservation_id().0,
                    provider_turn_index: i64::from(context.provider_turn_index),
                    tool_call_index: i64::try_from(context.tool_call_index).map_err(|_| {
                        AiError::InvalidInput("tool call index is invalid".to_owned())
                    })?,
                    tool_id: resolved.tool_id.as_str().to_owned(),
                    tool_fingerprint: resolved.tool_fingerprint.clone(),
                    provider_tool_id: resolved.provider_columns().0,
                    provider_tool_fingerprint: resolved.provider_columns().1,
                    protected_arguments,
                    argument_hash,
                    risk: risk_value(descriptor.risk).to_owned(),
                    idempotency_key: idempotency_key.clone(),
                    correlation_id: context.correlation_id.clone(),
                    causation_id: context.causation_id.clone(),
                    delegation_reference: context.delegation_reference.clone(),
                    started_event: Some(PreparedToolLifecycleEvent {
                        event_id: started_event_id,
                        inbox_event_id: started_inbox_event_id,
                        protected_event: protected_started_event,
                        protected_inbox_event: protected_started_inbox_event,
                    }),
                    expected_owner_principal_kind: session.owner_principal_kind.clone(),
                    expected_owner_subject: session.owner_subject.clone(),
                    expected_scope_kind: context.scope.kind.clone(),
                    expected_scope_id: context.scope.id.clone(),
                    expected_tenant_id: context.scope.tenant_id.clone(),
                },
            )
            .await?;
        let lease = &active_lease;

        if matches!(mode, UnapprovedToolMode::AutomaticMutation) {
            match self.run_service.cancellation(lease).await {
                Ok(Some(_)) => {
                    return self
                        .mark_automatic_recovery(
                            lease,
                            id,
                            provider_result.provider_response_id().map(str::to_owned),
                        )
                        .await;
                }
                Ok(None) => {}
                Err(error) => {
                    return match self
                        .mark_automatic_recovery(
                            lease,
                            id,
                            provider_result.provider_response_id().map(str::to_owned),
                        )
                        .await
                    {
                        Ok(outcome) => Ok(outcome),
                        Err(_) => Err(error),
                    };
                }
            }
        }

        let provenance = provenance
            .map(|origin| origin.with_effect_execution(lease))
            .transpose()?;
        // The rule fence of a brokered mutation runs inside the bridge, as
        // the last step before the executor, after principal rehydration,
        // host tool policy and request-context construction.
        let admission = fence.as_ref().map(|fence| brokered::BrokeredRuleAdmission {
            rules: fence.rules.as_ref(),
            lease,
            scope: &fence.scope,
            resolved: &resolved,
            binding: (ToolMaturity::AutonomousWrite, AiApprovalRule::None),
        });
        let (execution, renewed_lease) = {
            Box::pin(self.run_service.run_with_lease_heartbeat(
                lease,
                tokio::time::timeout(self.limits.maximum_execution_time.unsigned_abs(), async {
                    if generated_query {
                        self.runtime
                            .execute_query_capability(
                                lease.principal_reference(),
                                &resolved.tool_id,
                                &resolved.tool_fingerprint,
                                resolved.arguments.clone(),
                                request.invocation.clone(),
                            )
                            .await
                    } else if let Some(prepared) = prepared_mutation {
                        self.runtime
                            .execute_prepared_automatic_mutation_admitted(
                                lease.principal_reference(),
                                prepared,
                                admission.as_ref().map(|admission| {
                                    admission as &dyn crate::execution::AiFinalAdmission
                                }),
                            )
                            .await
                    } else {
                        self.runtime
                            .execute_tool_with_provenance(
                                lease.principal_reference(),
                                &descriptor.id,
                                request,
                                provenance.clone(),
                            )
                            .await
                    }
                }),
            ))
            .await
        };
        let execution = execution.unwrap_or(Err(AiError::ToolExecutionFailed));
        let lease = &renewed_lease;
        let ToolExecutionOutcome {
            state,
            model_output,
            classification,
            source_trust,
            authorization_code,
            policy_version,
            authorization_state_digest,
            application_audit_ref,
            failure_code,
        } = match execution {
            Ok(result) => ToolExecutionOutcome {
                state: AiApplicationToolCallState::Completed,
                model_output: result.model_output(),
                classification: result.disclosure().maximum_classification,
                source_trust: AiSourceTrust::ResolverResult,
                authorization_code: "allowed".to_owned(),
                policy_version: Some(result.policy_version().to_owned()),
                authorization_state_digest: Some(result.authorization_state_digest().to_owned()),
                application_audit_ref: result.response().application_audit_ref.clone(),
                failure_code: None,
            },
            Err(ref error)
                if matches!(mode, UnapprovedToolMode::AutomaticMutation)
                    && !matches!(error, AiError::ToolRejectedBeforeExecution(_)) =>
            {
                return self
                    .mark_automatic_recovery(
                        lease,
                        id,
                        provider_result.provider_response_id().map(str::to_owned),
                    )
                    .await;
            }
            Err(error) => {
                let code = crate::classify_safe_application_tool_error(&error)
                    .unwrap_or(crate::AiApplicationToolFailureCode::ToolUnavailable);
                ToolExecutionOutcome {
                    state: AiApplicationToolCallState::ExecutionFailed,
                    model_output: crate::AiApplicationToolFailureEnvelope::new(code).to_json(),
                    classification: DataClassification::Public,
                    source_trust: AiSourceTrust::TrustedRuntime,
                    authorization_code: code.as_str().to_owned(),
                    policy_version: None,
                    authorization_state_digest: None,
                    application_audit_ref: None,
                    failure_code: Some(code),
                }
            }
        };
        let provenance = provenance.map(|origin| {
            match (
                policy_version.as_deref(),
                authorization_state_digest.as_deref(),
            ) {
                (Some(policy), Some(digest)) => origin.with_completed_authorization(policy, digest),
                _ => origin,
            }
        });
        #[cfg(test)]
        if let Err(error) =
            self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::AfterResolver)
        {
            return match self
                .mark_automatic_recovery(
                    lease,
                    id,
                    provider_result.provider_response_id().map(str::to_owned),
                )
                .await
            {
                Ok(outcome) => Ok(outcome),
                Err(_) => Err(error),
            };
        }
        let finalization: Result<AiConsequentialToolCallOutcome, AiError> = Box::pin(async {
            #[cfg(test)]
            self.inject_automatic_mutation_fault(
                mode,
                AutomaticMutationTestFault::SerializeResult,
            )?;
            let output_bytes =
                serde_json::to_vec(&model_output).map_err(|_| AiError::ToolExecutionFailed)?;
            #[cfg(test)]
            self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::BoundResult)?;
            if output_bytes.len() > self.limits.maximum_model_output_bytes {
                return Err(AiError::ToolExecutionFailed);
            }
            let retained = match (&provenance, failure_code) {
                (Some(origin), None)
                    if descriptor.result_media.is_some()
                        || classification >= DataClassification::Restricted =>
                {
                    Some(
                        Box::pin(self.retain_disclosure_source(
                            lease,
                            &descriptor,
                            origin,
                            &context,
                            &policy,
                            &model_output,
                            &disclosure_fingerprint,
                            classification,
                            source_trust,
                        ))
                        .await?,
                    )
                }
                _ => None,
            };
            let retained_context = if retained.is_some() {
                Some(
                    self.reopen_tool_result_source(
                        lease,
                        id,
                        crate::AiToolResultDisclosurePurpose::ToolResult,
                    )
                    .await?,
                )
            } else {
                None
            };
            let outbound_bytes = output_bytes
                .len()
                .checked_add(provider_call.call_id().len())
                .and_then(|bytes| bytes.checked_add(resolved.provider_tool_id.as_str().len()))
                .ok_or_else(|| AiError::InvalidInput("tool result is too large".to_owned()))?;

            #[cfg(test)]
            self.inject_automatic_mutation_fault(
                mode,
                AutomaticMutationTestFault::ReauthorizeResult,
            )?;
            self.current_access(lease, &context.scope).await?;
            let manifest = AiEgressManifest {
                provider_profile_id: route.provider_profile_id,
                provider_kind: provider_result.provider_kind().as_str().to_owned(),
                model: provider_result.provider_model().to_owned(),
                destination: route.destination,
                destination_trust: route.destination_trust,
                capability: AiEgressCapability::ToolResult,
                scope: context.scope.clone(),
                session_id: Some(lease.session_id()),
                run_id: Some(lease.run_id()),
                sources: vec![
                    retained_context
                        .as_ref()
                        .map(|source| source.data_source())
                        .unwrap_or_else(|| AiDataSourceRef {
                            kind: "application_tool_result".to_owned(),
                            reference: id.0.to_string(),
                            classification,
                            trust: source_trust,
                        }),
                ],
                estimated_bytes: u64::try_from(outbound_bytes)
                    .map_err(|_| AiError::InvalidInput("tool result is too large".to_owned()))?,
                estimated_tokens: 0,
                attachment_count: 0,
                purpose: route.purpose,
                retention: route.retention,
                residency: route.residency,
                policy_version: route.policy_version,
                consent_reference: route.consent_reference,
            };
            let decision = if let Some(source) = &retained_context {
                self.runtime
                    .authorize_tool_source_egress(
                        lease.principal_reference(),
                        &manifest,
                        std::slice::from_ref(source),
                    )
                    .await?
            } else {
                self.runtime
                    .authorize_egress(lease.principal_reference(), &manifest)
                    .await?
            };
            let audit_result = self.egress_audit.record(&manifest, &decision).await;
            let (final_state, model_input, decision_id, manifest_hash, final_authorization_code) =
                if audit_result.is_err() {
                    (
                        AiApplicationToolCallState::EgressAuditFailed,
                        None,
                        None,
                        None,
                        "egress_audit_failed".to_owned(),
                    )
                } else if decision.authorize(&manifest).is_err() {
                    (
                        AiApplicationToolCallState::EgressDenied,
                        None,
                        Some(decision.id.0),
                        Some(decision.manifest_hash.clone()),
                        "egress_denied".to_owned(),
                    )
                } else {
                    (
                        state,
                        Some(ModelInputBlock::ToolResult {
                            call_id: provider_call.call_id().to_owned(),
                            tool_id: resolved.provider_tool_id.as_str().to_owned(),
                            output: model_output.clone(),
                        }),
                        Some(decision.id.0),
                        Some(decision.manifest_hash.clone()),
                        authorization_code,
                    )
                };
            #[cfg(test)]
            self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::ProtectResult)?;
            let protected_result = if let Some(retained) = &retained {
                retained.protected_result.clone()
            } else {
                self.protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_tool_calls",
                        id.0,
                        "protected_result",
                        &context.scope,
                    ),
                    model_output,
                )
                .await?
            };
            let event_id = Uuid::new_v4();
            let inbox_event_id = Uuid::new_v4();
            let protected_event = self
                .protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_session_events",
                        event_id,
                        "protected_payload",
                        &context.scope,
                    ),
                    json!({
                        "toolCallId": id.0,
                        "runId": lease.run_id().0,
                        "toolId": resolved.tool_id.as_str(),
                        "state": final_state.as_str(),
                    }),
                )
                .await?;
            let protected_inbox_event = self
                .protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_inbox_events",
                        inbox_event_id,
                        "protected_payload",
                        &context.scope,
                    ),
                    json!({
                        "toolCallId": id.0,
                        "runId": lease.run_id().0,
                        "toolId": resolved.tool_id.as_str(),
                        "state": final_state.as_str(),
                    }),
                )
                .await?;
            #[cfg(test)]
            self.inject_automatic_mutation_fault(mode, AutomaticMutationTestFault::FinishResult)?;
            let renewed = self
                .run_service
                .finish_tool_call_with_source(
                    lease,
                    PreparedToolCallFinish {
                        id: id.0,
                        state: final_state.as_str().to_owned(),
                        protected_result,
                        authorization_code: final_authorization_code,
                        authorization_policy_version: policy_version,
                        authorization_state_digest,
                        disclosure_schema_fingerprint: if failure_code.is_some() {
                            safe_failure_disclosure_fingerprint()
                        } else {
                            disclosure_fingerprint
                        },
                        result_classification: classification_value(classification).to_owned(),
                        result_egress_decision_id: decision_id,
                        result_egress_manifest_hash: manifest_hash,
                        application_audit_ref,
                        event_id,
                        inbox_event_id,
                        protected_event,
                        protected_inbox_event,
                        correlation_id: context.correlation_id,
                        expected_provider_call_key: provider_call_key,
                        expected_tool_fingerprint: resolved.tool_fingerprint.clone(),
                        expected_owner_principal_kind: session.owner_principal_kind,
                        expected_owner_subject: session.owner_subject,
                        expected_scope_kind: context.scope.kind,
                        expected_scope_id: context.scope.id,
                        expected_tenant_id: context.scope.tenant_id,
                    },
                    retained.map(|source| source.protected_source),
                )
                .await?;
            Ok(AiConsequentialToolCallOutcome::Persisted(Box::new(
                AiPersistedApplicationToolCall {
                    id,
                    provider_call_id: provider_call.call_id().to_owned(),
                    state: final_state,
                    model_input,
                    egress_manifest: decision_id.map(|_| manifest),
                    failure_code,
                    lease: renewed,
                },
            )))
        })
        .await;
        match finalization {
            Ok(outcome) => Ok(outcome),
            Err(error) if matches!(mode, UnapprovedToolMode::AutomaticMutation) => {
                match self
                    .mark_automatic_recovery(
                        lease,
                        id,
                        provider_result.provider_response_id().map(str::to_owned),
                    )
                    .await
                {
                    Ok(outcome) => Ok(outcome),
                    Err(_) => Err(error),
                }
            }
            Err(error) => Err(error),
        }
    }

    /// Builds the exact request of one unapproved read or automatic
    /// mutation, after the same registration and authorization checks as the
    /// direct definition.
    #[allow(clippy::type_complexity)]
    async fn prepare_unapproved_request(
        &self,
        lease: &AiRunLease,
        context: &AiApplicationToolCallContext,
        id: AiToolCallId,
        resolved: &ResolvedApplicationCall,
        mode: UnapprovedToolMode,
        invocation: GraphqlInvocationContext,
    ) -> Result<
        (
            AiToolDescriptor,
            String,
            ToolGraphqlRequest,
            bool,
            Option<crate::AiPreparedGraphqlMutation>,
        ),
        AiError,
    > {
        Ok(match mode {
            UnapprovedToolMode::ReadOnly => {
                if let Some(descriptor) = self
                    .runtime
                    .tool_catalog()
                    .descriptor(&resolved.tool_id)
                    .cloned()
                {
                    let disclosure_fingerprint = self
                        .runtime
                        .tool_catalog()
                        .disclosure_schema(&resolved.tool_id)
                        .map(|schema| schema.fingerprint().to_owned())
                        .ok_or(AiError::Forbidden)?;
                    if descriptor.fingerprint != resolved.tool_fingerprint
                        || descriptor.operation_kind != AiToolOperationKind::Query
                        || descriptor.operation_domain != AiToolOperationDomain::Application
                        || descriptor.maturity != ToolMaturity::ReadOnly
                        || descriptor.risk != AiToolRisk::ReadOnly
                        || descriptor.approval != AiApprovalRule::None
                        || !descriptor.idempotent
                    {
                        return Err(AiError::Forbidden);
                    }
                    let contract = descriptor
                        .graphql_contract
                        .clone()
                        .ok_or(AiError::Forbidden)?;
                    let request = ToolGraphqlRequest {
                        document: descriptor.document.clone(),
                        operation_name: contract.operation_name.clone(),
                        contract,
                        variables: resolved.arguments.clone(),
                        invocation,
                    };
                    self.runtime
                        .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
                        .await?;
                    (descriptor, disclosure_fingerprint, request, false, None)
                } else {
                    let compiled = self.runtime.tool_catalog().compile_query_capability(
                        &resolved.tool_id,
                        &resolved.tool_fingerprint,
                        resolved.arguments.clone(),
                    )?;
                    let (descriptor, disclosure, variables) = compiled.into_parts();
                    let contract = descriptor
                        .graphql_contract
                        .clone()
                        .ok_or(AiError::Forbidden)?;
                    let request = ToolGraphqlRequest {
                        document: descriptor.document.clone(),
                        operation_name: contract.operation_name.clone(),
                        contract,
                        variables,
                        invocation,
                    };
                    (
                        descriptor,
                        disclosure.fingerprint().to_owned(),
                        request,
                        true,
                        None,
                    )
                }
            }
            UnapprovedToolMode::AutomaticMutation => {
                if let Some(descriptor) = self
                    .runtime
                    .tool_catalog()
                    .descriptor(&resolved.tool_id)
                    .cloned()
                {
                    if descriptor.fingerprint != resolved.tool_fingerprint
                        || !crate::runtime::is_automatic_application_mutation(&descriptor)
                    {
                        return Err(AiError::Forbidden);
                    }
                    let request = build_tool_request(
                        lease,
                        id,
                        &descriptor,
                        resolved.arguments.clone(),
                        context,
                        None,
                    )?;
                    let authorization = self
                        .runtime
                        .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
                        .await?;
                    if authorization.approval_requirement() != AiApprovalRule::None {
                        return Err(AiError::Forbidden);
                    }
                    let disclosure = self
                        .runtime
                        .tool_catalog()
                        .disclosure_schema(&descriptor.id)
                        .ok_or(AiError::Forbidden)?
                        .fingerprint()
                        .to_owned();
                    (descriptor, disclosure, request, false, None)
                } else {
                    let prepared = self.runtime.prepare_mutation_capability(
                        &resolved.tool_id,
                        &resolved.tool_fingerprint,
                        resolved.arguments.clone(),
                        invocation,
                    )?;
                    if prepared.execution_policy()
                        != graphql_orm::graphql::orm::AiMutationExecutionPolicy::Automatic
                    {
                        return Err(AiError::Forbidden);
                    }
                    self.runtime
                        .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
                        .await?;
                    let descriptor = prepared.descriptor().clone();
                    let disclosure_fingerprint = descriptor
                        .graphql_contract
                        .as_ref()
                        .ok_or(AiError::Forbidden)?
                        .disclosure_schema_fingerprint
                        .clone();
                    let request = prepared.request().clone();
                    (
                        descriptor,
                        disclosure_fingerprint,
                        request,
                        false,
                        Some(prepared),
                    )
                }
            }
        })
    }

    async fn mark_automatic_recovery(
        &self,
        lease: &AiRunLease,
        tool_call_id: AiToolCallId,
        provider_response_id: Option<String>,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        self.run_service
            .finish(
                lease,
                AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "automatic_mutation_uncertain",
                    Some("automatic_mutation_uncertain".to_owned()),
                    provider_response_id,
                )?,
            )
            .await?;
        Ok(AiConsequentialToolCallOutcome::RecoveryRequired { tool_call_id })
    }

    fn validate_outer_binding(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        context: &AiApplicationToolCallContext,
        route: &AiToolResultEgressRoute,
    ) -> Result<(), AiError> {
        route.validate()?;
        if !crate::orm_runtime_recovery::gate_admits_lease(self.runtime.start_gate(), lease)
            || result.session_id() != lease.session_id()
            || result.run_id() != lease.run_id()
            || result.attempt_id() != lease.attempt_id()
            || result.lease_generation() != lease.lease_generation()
            || (result.provider_response_id().is_none() && !result.uses_stateless_continuation())
            || context.provider_turn_index >= self.limits.maximum_provider_turns
            || context.tool_call_index >= self.limits.maximum_calls_per_turn
            || context.tool_call_index >= result.tool_calls().len()
        {
            return Err(AiError::Conflict);
        }
        Ok(())
    }

    pub(crate) async fn current_access(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        let principal = self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await?;
        let now = self.clock.now();
        if principal.resolved_at() > now
            || now - principal.resolved_at() > self.limits.maximum_principal_age
            || principal
                .reference()
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        if !self
            .runtime
            .access_policy()
            .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .runtime
                .access_policy()
                .can_access_session(
                    principal.principal(),
                    lease.session_id(),
                    AiSessionAction::Write,
                )
                .await
                .is_allowed()
        {
            return Err(AiError::Forbidden);
        }
        Ok(principal)
    }

    pub(crate) async fn protect(
        &self,
        policy: &crate::AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .runtime
            .content_protector()
            .protect(policy, &context, value)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }

    pub(crate) async fn open(
        &self,
        policy: &crate::AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope: crate::ProtectedContentEnvelope =
            serde_json::from_value(value.clone()).map_err(|_| AiError::PersistenceFailed)?;
        self.runtime
            .content_protector()
            .open(policy, &context, &envelope)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })
    }
}

/// ORM-backed supervised mutation lifecycle around exact one-shot approvals.
///
/// The service deliberately separates model-visible discovery, preview and
/// approval staging, atomic consumption, fresh resolver authorization, and
/// result egress. It never executes model-authored GraphQL or treats approval
/// as a replacement for current application authorization.
pub struct OrmAiConsequentialToolCallService {
    application_tools: OrmAiApplicationToolCallService,
    approval_service: OrmAiApprovalService,
    preview_builder: Arc<dyn AiCanonicalActionPreviewBuilder>,
    provider_session_service: Option<Arc<dyn crate::AiProviderSessionService>>,
    rule_resolver: Option<Arc<dyn crate::AiAgentRuleResolver>>,
}

// Private phase data, not execution authority: consumption and fresh resolver
// authorization still occur in the execution phase under the current fence.
struct PreparedApprovedExecution {
    route: AiToolResultEgressRoute,
    call: Box<AiToolCallRecord>,
    scope: AiScope,
    provider_kind: String,
    provider_model: String,
    correlation_id: String,
    context: AiApplicationToolCallContext,
    policy: crate::AiContentProtectionPolicy,
    descriptor: AiToolDescriptor,
    request: ToolGraphqlRequest,
    binding: AiApprovalBinding,
    preview: AiCanonicalActionPreview,
    provenance: Option<crate::AiToolExecutionProvenance>,
    prepared: Option<crate::AiPreparedGraphqlMutation>,
    disclosure_schema_fingerprint: String,
    expected_owner_principal_kind: String,
    expected_owner_subject: String,
    /// Resolution of a broker-routed call, re-proved against current rules
    /// immediately before dispatch.
    brokered: Option<ResolvedApplicationCall>,
}

struct PreparedConsequentialRequest {
    call: PreparedToolCallStart,
    binding: AiApprovalBinding,
    preview: AiCanonicalActionPreview,
    policy: crate::AiContentProtectionPolicy,
    context: AiApplicationToolCallContext,
    tool_maturity: ToolMaturity,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct NativeApprovalPreparation {
    pub(crate) context: AiApplicationToolCallContext,
    pub(crate) binding: AiApprovalBinding,
    pub(crate) preview: AiCanonicalActionPreview,
    pub(crate) tool_maturity: ToolMaturity,
}

impl OrmAiConsequentialToolCallService {
    pub(crate) fn application_tools(&self) -> &OrmAiApplicationToolCallService {
        &self.application_tools
    }

    /// Protects an exact native callback action without granting approval or
    /// releasing the running provider's lease. Requires an authenticated
    /// retained-provider claim and configured session lifecycle service.
    ///
    /// # Errors
    ///
    /// Fails closed for ephemeral providers, stale authority, changed tool
    /// contracts, unavailable protection, or a conflicting durable candidate.
    pub async fn prepare_native_approval(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
    ) -> Result<crate::AiPreparedNativeApproval, AiError> {
        self.prepare_native_approval_inner(lease, provider_result, context, None)
            .await
    }

    /// Prepares the native approval of one approval-required generated
    /// mutation a fixed-broker execute call resolved to, exactly as
    /// [`Self::prepare_native_approval`] prepares the direct definition.
    pub(crate) async fn prepare_brokered_native_approval(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        resolved: ResolvedApplicationCall,
    ) -> Result<crate::AiPreparedNativeApproval, AiError> {
        self.prepare_native_approval_inner(lease, provider_result, context, Some(resolved))
            .await
    }

    async fn prepare_native_approval_inner(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        brokered: Option<ResolvedApplicationCall>,
    ) -> Result<crate::AiPreparedNativeApproval, AiError> {
        if self.provider_session_service.is_none()
            || provider_result.provider_session_claim().is_none()
        {
            return Err(AiError::RuntimeNotReady);
        }
        let id = AiToolCallId::new();
        let prepared = heap_future(|| {
            self.prepare_consequential_request(lease, provider_result, context, id, brokered)
        })
        .await?;
        let preparation = NativeApprovalPreparation {
            context: prepared.context.clone(),
            binding: prepared.binding,
            preview: prepared.preview,
            tool_maturity: prepared.tool_maturity,
        };
        let binding_hash = preparation.binding.stable_hash();
        let preview_hash = preparation.binding.preview_hash.clone();
        let preparation_value =
            serde_json::to_value(preparation).map_err(|_| AiError::PersistenceFailed)?;
        let protected_preparation = heap_future(|| {
            self.application_tools.protect(
                &prepared.policy,
                protection_context(
                    "graphql_orm_ai_native_approval_candidates",
                    id.0,
                    "protected_preparation",
                    &prepared.context.scope,
                ),
                preparation_value,
            )
        })
        .await?;
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let payload =
            json!({"toolCallId": id.0, "runId": lease.run_id().0, "state": "approval_prepared"});
        let protected_event = heap_future(|| {
            self.application_tools.protect(
                &prepared.policy,
                protection_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &prepared.context.scope,
                ),
                payload.clone(),
            )
        })
        .await?;
        let protected_inbox_event = heap_future(|| {
            self.application_tools.protect(
                &prepared.policy,
                protection_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &prepared.context.scope,
                ),
                payload,
            )
        })
        .await?;
        heap_future(|| {
            self.application_tools.run_service.prepare_native_approval(
                lease,
                prepared.call,
                crate::orm_native_approvals::PreparedNativeApprovalCandidate {
                    binding_hash,
                    preview_hash,
                    protected_preparation,
                    prepared_event: PreparedToolLifecycleEvent {
                        event_id,
                        inbox_event_id,
                        protected_event,
                        protected_inbox_event,
                    },
                },
            )
        })
        .await
    }

    /// Finalizes a native candidate only after its actual provider turn settled
    /// and the durable ordered checkpoint is available. Reauthorizes the exact
    /// arguments and preview before parking the retained provider for approval.
    ///
    /// # Errors
    ///
    /// Fails closed for uncommitted provider usage, missing control receipt,
    /// changed policy/preview/source, stale lease, or unavailable retained wait.
    pub async fn finalize_prepared_approval(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        candidate: &crate::AiPreparedNativeApproval,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        if self.provider_session_service.is_none()
            || provider_result.provider_session_claim().is_none()
            || candidate.lease().run_id() != lease.run_id()
            || candidate.lease().attempt_id() != lease.attempt_id()
            || candidate.lease().lease_generation() != lease.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        let retained = crate::orm_support::heap_future(|| {
            self.application_tools
                .run_service
                .load_prepared_native_approval(lease, candidate.tool_call_id())
        })
        .await?;
        let session = AiSessionRecord::find_by_id(
            self.application_tools.run_service.custody_database(),
            &lease.session_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        let scope = AiScope {
            kind: session.scope_kind.clone(),
            id: session.scope_id.clone(),
            tenant_id: session.tenant_id.clone(),
        };
        validate_session_binding(&session, lease, &scope)?;
        let principal = crate::orm_support::heap_future(|| {
            self.application_tools.current_access(lease, &scope)
        })
        .await?;
        let policy = crate::orm_support::heap_future(|| {
            self.application_tools
                .runtime
                .content_protection_policy_resolver()
                .resolve(principal.principal(), &scope)
        })
        .await?;
        if !policy.ready || policy.scope != scope {
            return Err(AiError::RuntimeNotReady);
        }
        let clear = self
            .application_tools
            .open(
                &policy,
                protection_context(
                    "graphql_orm_ai_native_approval_candidates",
                    candidate.tool_call_id().0,
                    "protected_preparation",
                    &scope,
                ),
                retained
                    .protected_preparation
                    .as_ref()
                    .ok_or(AiError::Conflict)?,
            )
            .await?;
        let original: NativeApprovalPreparation =
            serde_json::from_value(clear).map_err(|_| AiError::PersistenceFailed)?;
        if original.context.scope != scope
            || original.binding.stable_hash() != retained.binding_hash
            || original.binding.preview_hash != retained.preview_hash
            || provider_result
                .tool_calls()
                .get(original.context.tool_call_index)
                .is_none_or(|call| call.call_id() != candidate.provider_call_id())
        {
            return Err(AiError::Conflict);
        }
        // A broker-routed candidate is re-resolved from its stored resolved
        // identity and arguments only, never from the broker's process-local
        // loaded binding.
        let call = AiToolCallRecord::find_by_id(
            self.application_tools.run_service.custody_database(),
            &candidate.tool_call_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::Conflict)?;
        // The protected evidence, not the clear columns, decides whether the
        // row is broker-routed; the two must agree.
        let arguments = self
            .application_tools
            .open(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    call.id,
                    "protected_arguments",
                    &scope,
                ),
                call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
            )
            .await?;
        let resolved = ResolvedApplicationCall::from_record(&call, arguments)?;
        let brokered = if resolved.is_brokered() {
            crate::orm_support::heap_future(|| {
                self.brokered_approval_rules_admit(lease, &scope, &resolved)
            })
            .await?;
            Some(resolved)
        } else {
            None
        };
        let current = crate::orm_support::heap_future(|| {
            self.prepare_consequential_request(
                lease,
                provider_result,
                original.context,
                candidate.tool_call_id(),
                brokered,
            )
        })
        .await?;
        if current.binding != original.binding
            || current.preview != original.preview
            || current.tool_maturity != original.tool_maturity
        {
            return Err(AiError::Conflict);
        }
        crate::orm_support::heap_future(|| {
            self.request_prepared_approval_inner(
                lease,
                provider_result,
                candidate.tool_call_id(),
                current.binding,
                current.preview,
                expires_at,
                recent_mfa_required,
                true,
            )
        })
        .await
    }

    /// Creates a supervised consequential tool service.
    pub fn new(
        run_service: OrmAiRunService,
        runtime: Arc<AiRuntime>,
        approval_service: OrmAiApprovalService,
        preview_builder: Arc<dyn AiCanonicalActionPreviewBuilder>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        clock: Arc<dyn Clock>,
        limits: AiApplicationToolCallLimits,
    ) -> Self {
        Self {
            application_tools: OrmAiApplicationToolCallService::new(
                run_service,
                runtime,
                egress_audit,
                clock,
                limits,
            ),
            approval_service,
            preview_builder,
            provider_session_service: None,
            rule_resolver: None,
        }
    }

    /// Lets this service execute approvals of generated mutations reached
    /// through the fixed capability broker.
    ///
    /// For a broker-routed tool call, finalization and approved execution
    /// resolve current hierarchical rules with `rule_resolver` for the exact
    /// claimed lease and scope. They refuse unless those rules are the ones
    /// that admitted the mutation (bound in the call's protected evidence)
    /// and still admit its own fingerprint as a one-shot supervised write,
    /// once before the approval is consumed and again immediately before
    /// the resolver is dispatched. Without a resolver every broker-routed
    /// approval is refused. Direct calls are unaffected. Use the same
    /// resolver as the classified coordinator.
    #[must_use]
    pub fn with_rule_resolver(
        mut self,
        rule_resolver: Arc<dyn crate::AiAgentRuleResolver>,
    ) -> Self {
        self.rule_resolver = Some(rule_resolver);
        self
    }

    /// Re-proves the rule admission of one broker-routed approval.
    async fn brokered_approval_rules_admit(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        resolved: &ResolvedApplicationCall,
    ) -> Result<(), AiError> {
        let rules = self.rule_resolver.as_ref().ok_or(AiError::Forbidden)?;
        let rule_fingerprint = resolved
            .rule_fingerprint
            .as_deref()
            .ok_or(AiError::Conflict)?;
        brokered_rules_admit(
            rules.as_ref(),
            lease,
            scope,
            rule_fingerprint,
            &resolved.tool_fingerprint,
            (ToolMaturity::SupervisedWrite, AiApprovalRule::OneShot),
        )
        .await
    }

    /// Enables exact retained-session parking across approval waits.
    #[must_use]
    pub fn with_provider_session_service(
        mut self,
        service: Arc<dyn crate::AiProviderSessionService>,
    ) -> Self {
        self.provider_session_service = Some(service);
        self
    }

    /// Stages one exact provider-requested supervised application mutation and
    /// parks the run for human approval.
    ///
    /// The service rehydrates current access, validates exact provider/catalog
    /// binding, preauthorizes current host tool policy, asks trusted host code
    /// for a canonical version-bound preview, protects the arguments, creates
    /// the fenced tool row, and binds an expiring one-shot approval. No domain
    /// mutation executes in this method.
    ///
    /// # Errors
    ///
    /// Fails closed for stale provider/fence/session binding, a disabled or
    /// non-supervised descriptor, malformed/oversized arguments, current
    /// access or tool-policy denial, incomplete preview, unavailable content
    /// protection, invalid expiry, or persistence ambiguity. For a retained
    /// continuation the approval, protected `approval_wait_parked` checkpoint,
    /// nonterminal source-attempt outcome and ordinary lease release commit in
    /// one transaction. If staging fails before that transaction, no
    /// application side effect has occurred and the exact provider binding is
    /// sent through the existing cleanup boundary.
    pub async fn request_approval(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        let id = AiToolCallId::new();
        let prepared = self
            .prepare_consequential_request(lease, provider_result, context, id, None)
            .await?;
        let active_lease = self
            .application_tools
            .run_service
            .begin_tool_call(lease, prepared.call)
            .await?;
        self.request_prepared_approval_inner(
            &active_lease,
            provider_result,
            id,
            prepared.binding,
            prepared.preview,
            expires_at,
            recent_mfa_required,
            false,
        )
        .await
    }

    /// [`Self::request_approval`] for a generated mutation a broker execute
    /// call resolved to. Test-only: the classified native coordinator routes
    /// brokered approvals through [`Self::prepare_brokered_native_approval`],
    /// which shares the same preparation.
    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) async fn request_brokered_approval(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        expires_at: time::OffsetDateTime,
        resolved: ResolvedApplicationCall,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        let id = AiToolCallId::new();
        let prepared = self
            .prepare_consequential_request(lease, provider_result, context, id, Some(resolved))
            .await?;
        let active_lease = self
            .application_tools
            .run_service
            .begin_tool_call(lease, prepared.call)
            .await?;
        self.request_prepared_approval_inner(
            &active_lease,
            provider_result,
            id,
            prepared.binding,
            prepared.preview,
            expires_at,
            false,
            false,
        )
        .await
    }

    async fn prepare_consequential_request(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        id: AiToolCallId,
        brokered: Option<ResolvedApplicationCall>,
    ) -> Result<PreparedConsequentialRequest, AiError> {
        validate_provider_binding(&self.application_tools, lease, provider_result, &context)?;
        if provider_result.provider_session_claim().is_some()
            && self.provider_session_service.is_none()
        {
            return Err(AiError::RuntimeNotReady);
        }
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or_else(|| AiError::InvalidInput("tool call index is out of bounds".to_owned()))?;
        let resolved = match brokered {
            Some(resolved) => resolved.bind_provider_call(provider_call)?,
            None => ResolvedApplicationCall::direct(provider_call),
        };
        let argument_bytes = serde_json::to_vec(&resolved.arguments)
            .map_err(|_| AiError::InvalidInput("invalid tool arguments".to_owned()))?;
        if argument_bytes.len() > self.application_tools.limits.maximum_argument_bytes {
            return Err(AiError::InvalidInput(
                "tool arguments exceed deployment limit".to_owned(),
            ));
        }
        let session = AiSessionRecord::find_by_id(
            self.application_tools.run_service.custody_database(),
            &lease.session_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &context.scope)?;
        let current = crate::orm_support::heap_future(|| {
            self.application_tools.current_access(lease, &context.scope)
        })
        .await?;
        let policy = crate::orm_support::heap_future(|| {
            self.application_tools
                .runtime
                .content_protection_policy_resolver()
                .resolve(current.principal(), &context.scope)
        })
        .await?;
        if !policy.ready || policy.scope != context.scope {
            return Err(AiError::RuntimeNotReady);
        }

        let provider_call_key = provider_call_key(lease, provider_call.call_id());
        let argument_hash = canonical_json_hash(&resolved.arguments)?;
        let idempotency_key = None;
        let invocation = GraphqlInvocationContext {
            run_id: lease.run_id(),
            tool_call_id: id,
            scope: context.scope.clone(),
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            idempotency_key: None,
        };
        let (descriptor, request, preauthorization, binding_fingerprint) = if let Some(descriptor) =
            self.application_tools
                .runtime
                .tool_catalog()
                .descriptor(&resolved.tool_id)
                .cloned()
        {
            // A reviewed static mutation is only ever offered directly.
            if resolved.is_brokered() {
                return Err(AiError::Forbidden);
            }
            validate_approval_descriptor(&descriptor, &resolved.tool_fingerprint)?;
            let request = build_tool_request(
                lease,
                id,
                &descriptor,
                resolved.arguments.clone(),
                &context,
                None,
            )?;
            let preauthorization = crate::orm_support::heap_future(|| {
                self.application_tools.runtime.preauthorize_tool(
                    lease.principal_reference(),
                    &descriptor.id,
                    &request,
                )
            })
            .await?;
            let fingerprint = descriptor.fingerprint.clone();
            (descriptor, request, preauthorization, fingerprint)
        } else {
            let prepared = self.application_tools.runtime.prepare_mutation_capability(
                &resolved.tool_id,
                &resolved.tool_fingerprint,
                resolved.arguments.clone(),
                invocation,
            )?;
            if prepared.execution_policy()
                != graphql_orm::graphql::orm::AiMutationExecutionPolicy::ApprovalRequired
            {
                return Err(AiError::Forbidden);
            }
            let preauthorization = crate::orm_support::heap_future(|| {
                self.application_tools
                    .runtime
                    .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
            })
            .await?;
            let descriptor = prepared.descriptor().clone();
            let request = prepared.request().clone();
            (
                descriptor,
                request,
                preauthorization,
                resolved.tool_fingerprint.clone(),
            )
        };
        if preauthorization.approval_requirement() != AiApprovalRule::OneShot {
            return Err(AiError::Forbidden);
        }
        let preview = crate::orm_support::heap_future(|| {
            self.preview_builder
                .build_preview(preauthorization.principal(), &descriptor, &request)
        })
        .await?;
        let binding = build_approval_binding(
            lease,
            id,
            &descriptor,
            &binding_fingerprint,
            &argument_hash,
            &context.scope,
            context.delegation_reference.clone(),
            &preauthorization,
            &preview,
            resolved.approval_broker_origin(),
        )?;
        let protected_payload = resolved.protected_arguments()?;
        let protected_arguments = crate::orm_support::heap_future(|| {
            self.application_tools.protect(
                &policy,
                protection_context(
                    "graphql_orm_ai_tool_calls",
                    id.0,
                    "protected_arguments",
                    &context.scope,
                ),
                protected_payload,
            )
        })
        .await?;
        let provenance = if !resolved.is_brokered()
            && self
                .application_tools
                .runtime
                .tool_catalog()
                .descriptor(&resolved.tool_id)
                .is_some()
        {
            Some(
                crate::AiToolExecutionProvenance::from_provider_call(
                    lease,
                    provider_result,
                    provider_call.call_id(),
                    &descriptor,
                    &request,
                    session
                        .execution_selection
                        .as_deref()
                        .map(crate::AiSessionExecutionSelection::decode)
                        .transpose()?,
                )
                .map_err(|_| AiError::Conflict)?,
            )
        } else {
            None
        };
        let provenance = crate::orm_support::heap_future(|| {
            self.application_tools
                .bind_original_provider_cursor(lease, provenance)
        })
        .await?;
        self.application_tools
            .runtime
            .preflight_tool_result_media(&descriptor, provider_result.provider_kind())?;
        let call = PreparedToolCallStart {
            execution_provenance: provenance,
            native_preflight_refusal: None,
            id: id.0,
            provider_call_key,
            provider_call_id: provider_call.call_id().to_owned(),
            provider_kind: provider_result.provider_kind().as_str().to_owned(),
            provider_model: provider_result.provider_model().to_owned(),
            provider_response_id: provider_result.provider_response_id().map(str::to_owned),
            budget_reservation_id: provider_result.budget_reservation_id().0,
            provider_turn_index: i64::from(context.provider_turn_index),
            tool_call_index: i64::try_from(context.tool_call_index)
                .map_err(|_| AiError::InvalidInput("tool call index is invalid".to_owned()))?,
            tool_id: descriptor.id.as_str().to_owned(),
            tool_fingerprint: binding_fingerprint,
            provider_tool_id: resolved.provider_columns().0,
            provider_tool_fingerprint: resolved.provider_columns().1,
            protected_arguments,
            argument_hash,
            risk: risk_value(descriptor.risk).to_owned(),
            idempotency_key,
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            started_event: None,
            expected_owner_principal_kind: session.owner_principal_kind,
            expected_owner_subject: session.owner_subject,
            expected_scope_kind: context.scope.kind.clone(),
            expected_scope_id: context.scope.id.clone(),
            expected_tenant_id: context.scope.tenant_id.clone(),
        };
        Ok(PreparedConsequentialRequest {
            call,
            binding,
            preview,
            policy,
            context,
            tool_maturity: descriptor.maturity,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn request_prepared_approval_inner(
        &self,
        active_lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        id: AiToolCallId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
        native: bool,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        let approval_id = AiApprovalId::new();
        let park_request = if let (Some(_), Some(_)) = (
            &self.provider_session_service,
            provider_result.provider_session_claim(),
        ) {
            let request = async {
                let checkpoint_id = active_lease
                    .latest_checkpoint_id()
                    .ok_or(AiError::Conflict)?;
                let checkpoint = AiRunCheckpointRecord::find_by_id(
                    self.application_tools.run_service.custody_database(),
                    &checkpoint_id,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
                if native {
                    provider_result.native_provider_session_wait_park_request(
                        active_lease,
                        crate::AiProviderSessionWaitIdentity::approval(approval_id),
                        checkpoint.id,
                        checkpoint.checkpoint_hash,
                    )
                } else {
                    provider_result.provider_session_wait_park_request(
                        active_lease,
                        crate::AiProviderSessionWaitIdentity::approval(approval_id),
                        checkpoint.id,
                        checkpoint.checkpoint_hash,
                    )
                }
            }
            .await;
            match request {
                Ok(request) => Some(request),
                Err(error) => {
                    return crate::orm_support::heap_future(|| {
                        self.converge_approval_staging_failure(
                            active_lease,
                            id,
                            provider_result,
                            None,
                            None,
                            "provider_session_approval_request_invalid",
                            error,
                        )
                    })
                    .await;
                }
            }
        } else {
            None
        };
        let parked = if let (Some(service), Some(request)) =
            (&self.provider_session_service, park_request.as_ref())
        {
            match service.park_for_wait(active_lease, request.clone()).await {
                Ok(parked) => Some(parked),
                Err(error) => {
                    return crate::orm_support::heap_future(|| {
                        self.converge_approval_staging_failure(
                            active_lease,
                            id,
                            provider_result,
                            Some(request),
                            None,
                            "provider_session_approval_park_ambiguous",
                            error,
                        )
                    })
                    .await;
                }
            }
        } else {
            None
        };
        let cancelled = match crate::orm_support::heap_future(|| {
            self.application_tools
                .run_service
                .cancellation(active_lease)
        })
        .await
        {
            Ok(cancelled) => cancelled.is_some(),
            Err(error) => {
                return crate::orm_support::heap_future(|| {
                    self.converge_approval_staging_failure(
                        active_lease,
                        id,
                        provider_result,
                        park_request.as_ref(),
                        parked.as_ref(),
                        "provider_session_approval_cancellation_unknown",
                        error,
                    )
                })
                .await;
            }
        };
        if cancelled {
            // Owner cancellation has already atomically terminalized the run,
            // active tool call, session stream and inbox stream. No resolver
            // side effect has occurred; only the retained provider cursor
            // needs exact quarantine before returning the stale-fence result.
            crate::orm_support::heap_future(|| {
                self.cleanup_approval_handoff(
                    provider_result,
                    park_request.as_ref(),
                    parked.as_ref(),
                    "provider_session_approval_wait_cancelled",
                )
            })
            .await;
            return Err(AiError::Conflict);
        }
        let requested = if native {
            let parked = parked.as_ref().ok_or(AiError::Conflict)?;
            crate::orm_support::heap_future(|| {
                self.approval_service
                    .request_prepared_native_approval_with_id(
                        active_lease,
                        approval_id,
                        binding,
                        preview,
                        expires_at,
                        recent_mfa_required,
                        parked,
                        id,
                    )
            })
            .await
        } else if let Some(parked) = parked.as_ref() {
            crate::orm_support::heap_future(|| {
                self.approval_service.request_parked_approval_with_id(
                    active_lease,
                    approval_id,
                    binding,
                    preview,
                    expires_at,
                    recent_mfa_required,
                    parked,
                )
            })
            .await
        } else {
            crate::orm_support::heap_future(|| {
                self.approval_service.request_approval_with_id(
                    active_lease,
                    approval_id,
                    binding,
                    preview,
                    expires_at,
                    recent_mfa_required,
                )
            })
            .await
        };
        let requested = match requested {
            Ok(requested) => requested,
            Err(error) => {
                return crate::orm_support::heap_future(|| {
                    self.converge_approval_staging_failure(
                        active_lease,
                        id,
                        provider_result,
                        park_request.as_ref(),
                        parked.as_ref(),
                        "provider_session_approval_staging_failed",
                        error,
                    )
                })
                .await;
            }
        };
        if let (Some(service), Some(parked)) = (&self.provider_session_service, parked.as_ref()) {
            // This confirmation is repairable from the exact durable approval
            // graph if the process stops after the waiting transaction wins.
            // The unconfirmed parked row and exact WaitingApproval graph are
            // durable. Restore reconciliation can confirm this exact pair
            // without replaying the provider call if this best-effort call is
            // ambiguous.
            let _ = service.confirm_parked_wait(parked).await;
        }
        Ok(AiRequestedConsequentialToolCall {
            tool_call_id: id,
            approval_id: requested.approval_id(),
            lease: requested.into_lease(),
        })
    }

    async fn cleanup_approval_handoff(
        &self,
        provider_result: &AiProviderCallResult,
        request: Option<&crate::AiProviderSessionWaitParkRequest>,
        parked: Option<&crate::AiProviderSessionParkedWait>,
        reason_code: &str,
    ) {
        let Some(service) = &self.provider_session_service else {
            return;
        };
        if let Some(parked) = parked {
            let _ = service
                .require_parked_wait_cleanup(parked, reason_code)
                .await;
        } else if let Some(request) = request {
            let _ = service
                .require_wait_handoff_cleanup(request, reason_code)
                .await;
        } else if let Some(claim) = provider_result.provider_session_claim() {
            let _ = service.require_cleanup(claim, reason_code).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn converge_approval_staging_failure(
        &self,
        active_lease: &AiRunLease,
        tool_call_id: AiToolCallId,
        provider_result: &AiProviderCallResult,
        request: Option<&crate::AiProviderSessionWaitParkRequest>,
        parked: Option<&crate::AiProviderSessionParkedWait>,
        reason_code: &str,
        original: AiError,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        self.cleanup_approval_handoff(provider_result, request, parked, reason_code)
            .await;
        match self
            .mark_consequential_recovery(
                active_lease,
                tool_call_id,
                provider_result.provider_response_id().map(str::to_owned),
            )
            .await
        {
            Ok(_) => Err(AiError::Conflict),
            Err(_) => Err(original),
        }
    }

    /// Rebuilds and consumes one exact approval, then executes the ordinary
    /// registered resolver under freshly recomputed authorization.
    ///
    /// An execution/timeout/post-side-effect ambiguity terminally closes the
    /// run as `RecoveryRequired`; the consumed approval and mutation are never
    /// automatically replayed. A successful resolver result is bounded,
    /// statically classified, protected, separately egress-authorized and
    /// atomically fenced exactly like a read-only tool result.
    ///
    /// # Errors
    ///
    /// Fails closed for stale lease/approval/tool/resource/policy bindings,
    /// current access denial before consumption, malformed protected state,
    /// unavailable protection, or persistence failure. Resolver ambiguity is
    /// returned as a durable [`AiConsequentialToolCallOutcome::RecoveryRequired`]
    /// when the current fence can commit that terminal fact.
    pub async fn execute_approved(
        &self,
        lease: &AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: AiToolCallId,
        route: AiToolResultEgressRoute,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        let prepared = crate::orm_support::heap_future(|| {
            self.prepare_approved_execution(lease, approval_id, tool_call_id, route)
        })
        .await?;
        crate::orm_support::heap_future(|| {
            self.execute_prepared_approval(lease, approval_id, tool_call_id, prepared)
        })
        .await
    }

    // Construct each phase inside a factory returning a boxed future. Its
    // construction temporaries disappear before the phase is polled, rather
    // than inflating every caller's async polling frame.
    fn prepare_approved_execution<'a>(
        &'a self,
        lease: &'a AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: AiToolCallId,
        route: AiToolResultEgressRoute,
    ) -> std::pin::Pin<
        Box<impl std::future::Future<Output = Result<PreparedApprovedExecution, AiError>> + 'a>,
    > {
        Box::pin(async move {
            route.validate()?;
            let call = AiToolCallRecord::find_by_id(
                self.application_tools.run_service.custody_database(),
                &tool_call_id.0,
            )
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
            if call.run_id != lease.run_id().0
                || call.lease_generation != lease.lease_generation()
                || call.state != ToolCallState::WaitingApproval.as_str()
                || call.approval_id != Some(approval_id.0)
                || call.completed_at.is_some()
                || call.protected_result.is_some()
            {
                return Err(AiError::Conflict);
            }
            let session = AiSessionRecord::find_by_id(
                self.application_tools.run_service.custody_database(),
                &lease.session_id().0,
            )
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
            let scope = AiScope {
                kind: session.scope_kind.clone(),
                id: session.scope_id.clone(),
                tenant_id: session.tenant_id.clone(),
            };
            validate_session_binding(&session, lease, &scope)?;
            // A broker-routed row runs its stored resolved mutation; its
            // provider-facing identity must be the broker execute definition.
            if !brokered::valid_provider_identity(&call)
                || (call.provider_tool_id.is_some()
                    && self
                        .application_tools
                        .runtime
                        .tool_catalog()
                        .descriptor(&AiToolId::parse(call.tool_id.clone())?)
                        .is_some())
            {
                return Err(AiError::Conflict);
            }
            let tool_id = AiToolId::parse(call.tool_id.clone())?;
            let provider_kind = call
                .provider_kind
                .clone()
                .ok_or(AiError::PersistenceFailed)?;
            let provider_model = call
                .provider_model
                .clone()
                .ok_or(AiError::PersistenceFailed)?;
            let budget_reservation_id = call
                .budget_reservation_id
                .ok_or(AiError::PersistenceFailed)?;
            let correlation_id = call
                .correlation_id
                .clone()
                .ok_or(AiError::PersistenceFailed)?;
            let causation_id = call
                .causation_id
                .clone()
                .ok_or(AiError::PersistenceFailed)?;
            let reservation = AiBudgetReservationRecord::find_by_id(
                self.application_tools.run_service.custody_database(),
                &budget_reservation_id,
            )
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::PersistenceFailed)?;
            if reservation.attempt_id != lease.attempt_id()
                || reservation.lease_generation != lease.lease_generation()
            {
                crate::orm_support::heap_future(|| {
                    self.application_tools
                        .run_service
                        .validate_native_approved_budget(
                            lease,
                            approval_id,
                            tool_call_id,
                            budget_reservation_id,
                        )
                })
                .await?;
            }
            if reservation.session_id != lease.session_id().0
                || reservation.run_id != lease.run_id().0
                || reservation.provider_kind != provider_kind
                || reservation.provider_model != provider_model
                || reservation.state != "committed"
                || reservation.actual_runs != Some(1)
                || reservation.reconciled_at.is_none()
            {
                return Err(AiError::PersistenceFailed);
            }
            let current = self.application_tools.current_access(lease, &scope).await?;
            let policy = self
                .application_tools
                .runtime
                .content_protection_policy_resolver()
                .resolve(current.principal(), &scope)
                .await?;
            if !policy.ready || policy.scope != scope {
                return Err(AiError::RuntimeNotReady);
            }
            let arguments = self
                .application_tools
                .open(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_tool_calls",
                        tool_call_id.0,
                        "protected_arguments",
                        &scope,
                    ),
                    call.protected_arguments
                        .as_ref()
                        .ok_or(AiError::PersistenceFailed)?,
                )
                .await?;
            // A broker-routed row runs its resolved plan only while current
            // rules are still the ones that admitted it; its envelope and
            // clear columns must agree, so it cannot be run as a direct row.
            let resolved = ResolvedApplicationCall::from_record(&call, arguments)?;
            let brokered = if resolved.is_brokered() {
                crate::orm_support::heap_future(|| {
                    self.brokered_approval_rules_admit(lease, &scope, &resolved)
                })
                .await?;
                Some(resolved.clone())
            } else {
                None
            };
            let arguments = resolved.arguments;
            let context = AiApplicationToolCallContext {
                provider_turn_index: u32::try_from(call.provider_turn_index)
                    .map_err(|_| AiError::PersistenceFailed)?,
                tool_call_index: usize::try_from(call.tool_call_index)
                    .map_err(|_| AiError::PersistenceFailed)?,
                scope: scope.clone(),
                correlation_id: correlation_id.clone(),
                causation_id: causation_id.clone(),
                delegation_reference: call.delegation_reference.clone(),
            };
            let invocation = GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id,
                scope: scope.clone(),
                correlation_id: correlation_id.clone(),
                causation_id: causation_id.clone(),
                delegation_reference: call.delegation_reference.clone(),
                idempotency_key: call.idempotency_key.clone(),
            };
            let (descriptor, request, preauthorization, binding_fingerprint, prepared) =
                if let Some(descriptor) = self
                    .application_tools
                    .runtime
                    .tool_catalog()
                    .descriptor(&tool_id)
                    .cloned()
                {
                    validate_approval_descriptor(&descriptor, &call.tool_fingerprint)?;
                    let request = build_tool_request(
                        lease,
                        tool_call_id,
                        &descriptor,
                        arguments,
                        &context,
                        call.idempotency_key.clone(),
                    )?;
                    let preauthorization = self
                        .application_tools
                        .runtime
                        .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
                        .await?;
                    let fingerprint = descriptor.fingerprint.clone();
                    (descriptor, request, preauthorization, fingerprint, None)
                } else {
                    let prepared = self.application_tools.runtime.prepare_mutation_capability(
                        &tool_id,
                        &call.tool_fingerprint,
                        arguments,
                        invocation,
                    )?;
                    if prepared.execution_policy()
                        != graphql_orm::graphql::orm::AiMutationExecutionPolicy::ApprovalRequired
                    {
                        return Err(AiError::Forbidden);
                    }
                    let preauthorization = self
                        .application_tools
                        .runtime
                        .preauthorize_prepared_mutation(lease.principal_reference(), &prepared)
                        .await?;
                    let descriptor = prepared.descriptor().clone();
                    let request = prepared.request().clone();
                    (
                        descriptor,
                        request,
                        preauthorization,
                        call.tool_fingerprint.clone(),
                        Some(prepared),
                    )
                };
            let disclosure_schema_fingerprint = descriptor
                .graphql_contract
                .as_ref()
                .ok_or(AiError::Forbidden)?
                .disclosure_schema_fingerprint
                .clone();
            if preauthorization.approval_requirement() != AiApprovalRule::OneShot {
                return Err(AiError::Forbidden);
            }
            let preview = self
                .preview_builder
                .build_preview(preauthorization.principal(), &descriptor, &request)
                .await?;
            let binding = build_approval_binding(
                lease,
                tool_call_id,
                &descriptor,
                &binding_fingerprint,
                &call.argument_hash,
                &scope,
                call.delegation_reference.clone(),
                &preauthorization,
                &preview,
                // Recomputed from the durable call: an approval for a
                // broker-routed call matches only while the call still
                // records that origin and its admitting rules.
                brokered
                    .as_ref()
                    .and_then(ResolvedApplicationCall::approval_broker_origin),
            )?;
            let provenance: Option<crate::AiToolExecutionProvenance> = call
                .execution_provenance
                .as_ref()
                .map(|value| {
                    serde_json::from_value(value.clone()).map_err(|_| AiError::PersistenceFailed)
                })
                .transpose()?;
            if provenance.as_ref().is_some_and(|origin| {
                origin.session_id() != lease.session_id()
                    || origin.run_id() != lease.run_id()
                    || origin.tool_call_id() != tool_call_id
                    || origin.provider_call_id() != call.provider_call_id
                    || origin.provider_kind().as_str() != provider_kind
                    || origin.provider_model() != provider_model
                    || origin.budget_reservation_id().0 != budget_reservation_id
                    || origin.tool_fingerprint() != descriptor.fingerprint
                    || origin.argument_hash() != call.argument_hash
                    || origin.approval_id().is_some()
            }) {
                return Err(AiError::Conflict);
            }
            if let Some(origin) = &provenance {
                self.application_tools
                    .runtime
                    .preflight_tool_result_media(&descriptor, origin.provider_kind())?;
            }
            if descriptor.result_media.is_some() && provenance.is_none() {
                return Err(AiError::Forbidden);
            }
            Ok(PreparedApprovedExecution {
                route,
                call: Box::new(call),
                scope,
                provider_kind,
                provider_model,
                correlation_id,
                context,
                policy,
                descriptor,
                request,
                binding,
                preview,
                provenance,
                prepared,
                disclosure_schema_fingerprint,
                expected_owner_principal_kind: session.owner_principal_kind,
                expected_owner_subject: session.owner_subject,
                brokered,
            })
        })
    }

    fn execute_prepared_approval<'a>(
        &'a self,
        lease: &'a AiRunLease,
        approval_id: AiApprovalId,
        tool_call_id: AiToolCallId,
        execution: PreparedApprovedExecution,
    ) -> std::pin::Pin<
        Box<
            impl std::future::Future<Output = Result<AiConsequentialToolCallOutcome, AiError>> + 'a,
        >,
    > {
        Box::pin(async move {
            let PreparedApprovedExecution {
                route,
                call,
                scope,
                provider_kind,
                provider_model,
                correlation_id,
                context,
                policy,
                descriptor,
                request,
                binding,
                preview,
                provenance,
                prepared,
                disclosure_schema_fingerprint,
                expected_owner_principal_kind,
                expected_owner_subject,
                brokered,
            } = execution;
            let consumed = crate::orm_support::heap_future(|| {
                self.approval_service
                    .consume_approval(lease, approval_id, &binding, &preview)
            })
            .await?;
            let (approval, running_lease) = consumed.into_parts();
            // Cancellation can win between consumption and dispatch. Re-check it
            // so a cancelled run never starts the resolver it was approved for.
            if !matches!(
                crate::orm_support::heap_future(|| self
                    .application_tools
                    .run_service
                    .cancellation(&running_lease))
                .await,
                Ok(None)
            ) {
                return crate::orm_support::heap_future(|| {
                    self.mark_consequential_recovery(
                        &running_lease,
                        tool_call_id,
                        call.provider_response_id,
                    )
                })
                .await;
            }
            let provenance = provenance
                .map(|origin| origin.with_effect_execution(&running_lease))
                .transpose()?;
            let retained_origin = provenance
                .clone()
                .map(|origin| {
                    origin
                        .with_consumed_approval(&approval, &binding)
                        .map_err(|_| AiError::Conflict)
                })
                .transpose()?;
            // A broker-routed mutation's rules are re-proved inside the
            // bridge, after consumption and every admission await, as the last
            // step before the executor. A refusal is a durable not-started
            // outcome. The resolver was required before consumption.
            let admission = match &brokered {
                Some(resolved) => Some(brokered::BrokeredRuleAdmission {
                    rules: self.rule_resolver.as_deref().ok_or(AiError::Forbidden)?,
                    lease: &running_lease,
                    scope: &scope,
                    resolved,
                    binding: (ToolMaturity::SupervisedWrite, AiApprovalRule::OneShot),
                }),
                None => None,
            };
            let approved_execution = crate::orm_support::heap_future(|| async {
                if let Some(prepared) = prepared {
                    tokio::time::timeout(
                        self.application_tools
                            .limits
                            .maximum_execution_time
                            .unsigned_abs(),
                        crate::orm_support::heap_future(|| {
                            self.application_tools
                                .runtime
                                .execute_approved_prepared_mutation_admitted(
                                    running_lease.principal_reference(),
                                    prepared,
                                    &approval,
                                    &binding,
                                    admission.as_ref().map(|admission| {
                                        admission as &dyn crate::execution::AiFinalAdmission
                                    }),
                                )
                        }),
                    )
                    .await
                } else {
                    tokio::time::timeout(
                        self.application_tools
                            .limits
                            .maximum_execution_time
                            .unsigned_abs(),
                        crate::orm_support::heap_future(|| {
                            self.application_tools
                                .runtime
                                .execute_approved_tool_with_provenance(
                                    running_lease.principal_reference(),
                                    &descriptor.id,
                                    request,
                                    &approval,
                                    &binding,
                                    provenance.clone(),
                                )
                        }),
                    )
                    .await
                }
            });
            let (execution, running_lease) = crate::orm_support::heap_future(|| {
                self.application_tools
                    .run_service
                    .run_with_lease_heartbeat(&running_lease, approved_execution)
            })
            .await;
            let ApprovedExecutionOutcome {
                model_output,
                classification,
                source_trust,
                failure_code,
                policy_version,
                authorization_digest,
                audit_ref,
            } = match execution {
                Ok(Ok(result)) => ApprovedExecutionOutcome {
                    model_output: result.model_output(),
                    classification: result.disclosure().maximum_classification,
                    source_trust: AiSourceTrust::ResolverResult,
                    failure_code: None,
                    policy_version: Some(result.policy_version().to_owned()),
                    authorization_digest: Some(result.authorization_state_digest().to_owned()),
                    audit_ref: result.response().application_audit_ref.clone(),
                },
                Ok(Err(AiError::ToolRejectedBeforeExecution(proof))) => {
                    let code = crate::AiApplicationToolFailureCode::NotStarted(proof.reason());
                    ApprovedExecutionOutcome {
                        model_output: crate::AiApplicationToolFailureEnvelope::new(code).to_json(),
                        classification: DataClassification::Public,
                        source_trust: AiSourceTrust::TrustedRuntime,
                        failure_code: Some(code),
                        policy_version: Some(binding.policy_version.clone()),
                        authorization_digest: Some(binding.authorization_state_digest.clone()),
                        audit_ref: None,
                    }
                }
                Ok(Err(_)) | Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            call.provider_response_id,
                        )
                    })
                    .await;
                }
            };
            let provider_response_id = call.provider_response_id.clone();
            let output_bytes = match serde_json::to_vec(&model_output) {
                Ok(output) => output,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await;
                }
            };
            if output_bytes.len() > self.application_tools.limits.maximum_model_output_bytes {
                return crate::orm_support::heap_future(|| {
                    self.mark_consequential_recovery(
                        &running_lease,
                        tool_call_id,
                        provider_response_id.clone(),
                    )
                })
                .await;
            }
            let retained = if failure_code.is_none()
                && (descriptor.result_media.is_some()
                    || classification >= DataClassification::Restricted)
            {
                let Some(origin) = retained_origin.as_ref() else {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await;
                };
                let retained = crate::orm_support::heap_future(|| {
                    self.application_tools.retain_disclosure_source(
                        &running_lease,
                        &descriptor,
                        origin,
                        &context,
                        &policy,
                        &model_output,
                        &disclosure_schema_fingerprint,
                        classification,
                        source_trust,
                    )
                })
                .await;
                match retained {
                    Ok(retained) => Some(retained),
                    Err(_) => {
                        return crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                provider_response_id,
                            )
                        })
                        .await;
                    }
                }
            } else {
                None
            };
            if crate::orm_support::heap_future(|| {
                self.application_tools
                    .current_access(&running_lease, &scope)
            })
            .await
            .is_err()
            {
                return crate::orm_support::heap_future(|| {
                    self.mark_consequential_recovery(
                        &running_lease,
                        tool_call_id,
                        provider_response_id.clone(),
                    )
                })
                .await;
            }
            let retained_context = if retained.is_some() {
                let reopened = crate::orm_support::heap_future(|| {
                    self.application_tools.reopen_tool_result_source(
                        &running_lease,
                        tool_call_id,
                        crate::AiToolResultDisclosurePurpose::ToolResult,
                    )
                })
                .await;
                match reopened {
                    Ok(context) => Some(context),
                    Err(_) => {
                        return crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                provider_response_id,
                            )
                        })
                        .await;
                    }
                }
            } else {
                None
            };
            let Some(outbound_bytes) = output_bytes
                .len()
                .checked_add(call.provider_call_id.len())
                .and_then(|bytes| bytes.checked_add(call.provider_facing_tool_id().len()))
            else {
                return crate::orm_support::heap_future(|| {
                    self.mark_consequential_recovery(
                        &running_lease,
                        tool_call_id,
                        provider_response_id,
                    )
                })
                .await;
            };
            let estimated_bytes = match u64::try_from(outbound_bytes) {
                Ok(bytes) => bytes,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await;
                }
            };
            let manifest = AiEgressManifest {
                provider_profile_id: route.provider_profile_id,
                provider_kind,
                model: provider_model,
                destination: route.destination,
                destination_trust: route.destination_trust,
                capability: AiEgressCapability::ToolResult,
                scope: scope.clone(),
                session_id: Some(running_lease.session_id()),
                run_id: Some(running_lease.run_id()),
                sources: vec![
                    retained_context
                        .as_ref()
                        .map(|source| source.data_source())
                        .unwrap_or_else(|| AiDataSourceRef {
                            kind: "application_tool_result".to_owned(),
                            reference: tool_call_id.0.to_string(),
                            classification,
                            trust: source_trust,
                        }),
                ],
                estimated_bytes,
                estimated_tokens: 0,
                attachment_count: 0,
                purpose: route.purpose,
                retention: route.retention,
                residency: route.residency,
                policy_version: route.policy_version,
                consent_reference: route.consent_reference,
            };
            let decision_result = if let Some(source) = &retained_context {
                crate::orm_support::heap_future(|| {
                    self.application_tools.runtime.authorize_tool_source_egress(
                        running_lease.principal_reference(),
                        &manifest,
                        std::slice::from_ref(source),
                    )
                })
                .await
            } else {
                crate::orm_support::heap_future(|| {
                    self.application_tools
                        .runtime
                        .authorize_egress(running_lease.principal_reference(), &manifest)
                })
                .await
            };
            let decision = match decision_result {
                Ok(decision) => decision,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await;
                }
            };
            let audit_result = crate::orm_support::heap_future(|| {
                self.application_tools
                    .egress_audit
                    .record(&manifest, &decision)
            })
            .await;
            let (state, model_input, decision_id, manifest_hash, authorization_code) =
                if audit_result.is_err() {
                    (
                        AiApplicationToolCallState::EgressAuditFailed,
                        None,
                        None,
                        None,
                        "egress_audit_failed".to_owned(),
                    )
                } else if decision.authorize(&manifest).is_err() {
                    (
                        AiApplicationToolCallState::EgressDenied,
                        None,
                        Some(decision.id.0),
                        Some(decision.manifest_hash.clone()),
                        "egress_denied".to_owned(),
                    )
                } else {
                    (
                        if failure_code.is_some() {
                            AiApplicationToolCallState::ExecutionFailed
                        } else {
                            AiApplicationToolCallState::Completed
                        },
                        // The result answers the provider's own call: for a
                        // broker-routed mutation, the broker execute call.
                        Some(ModelInputBlock::ToolResult {
                            call_id: call.provider_call_id.clone(),
                            tool_id: call.provider_facing_tool_id().to_owned(),
                            output: model_output.clone(),
                        }),
                        Some(decision.id.0),
                        Some(decision.manifest_hash.clone()),
                        failure_code
                            .map_or_else(|| "allowed".to_owned(), |code| code.as_str().to_owned()),
                    )
                };
            let protected_result = if let Some(source) = &retained {
                source.protected_result.clone()
            } else {
                match crate::orm_support::heap_future(|| {
                    self.application_tools.protect(
                        &policy,
                        protection_context(
                            "graphql_orm_ai_tool_calls",
                            tool_call_id.0,
                            "protected_result",
                            &scope,
                        ),
                        model_output,
                    )
                })
                .await
                {
                    Ok(result) => result,
                    Err(_) => {
                        return crate::orm_support::heap_future(|| {
                            self.mark_consequential_recovery(
                                &running_lease,
                                tool_call_id,
                                provider_response_id.clone(),
                            )
                        })
                        .await;
                    }
                }
            };
            let event_id = Uuid::new_v4();
            let inbox_event_id = Uuid::new_v4();
            let protected_event = match crate::orm_support::heap_future(|| {
                self.application_tools.protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_session_events",
                        event_id,
                        "protected_payload",
                        &scope,
                    ),
                    json!({
                        "toolCallId": tool_call_id.0,
                        "runId": running_lease.run_id().0,
                        "toolId": descriptor.id.as_str(),
                        "state": state.as_str(),
                        "approvalId": approval_id.0,
                    }),
                )
            })
            .await
            {
                Ok(event) => event,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id.clone(),
                        )
                    })
                    .await;
                }
            };
            let protected_inbox_event = match crate::orm_support::heap_future(|| {
                self.application_tools.protect(
                    &policy,
                    protection_context(
                        "graphql_orm_ai_inbox_events",
                        inbox_event_id,
                        "protected_payload",
                        &scope,
                    ),
                    json!({
                        "toolCallId": tool_call_id.0,
                        "runId": running_lease.run_id().0,
                        "toolId": descriptor.id.as_str(),
                        "state": state.as_str(),
                        "approvalId": approval_id.0,
                    }),
                )
            })
            .await
            {
                Ok(event) => event,
                Err(_) => {
                    return crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id.clone(),
                        )
                    })
                    .await;
                }
            };
            let expected_provider_call_key = call.provider_call_key;
            let expected_tool_fingerprint = call.tool_fingerprint;
            let renewed = match crate::orm_support::heap_future(|| {
                self.application_tools
                    .run_service
                    .finish_tool_call_with_source(
                        &running_lease,
                        PreparedToolCallFinish {
                            id: tool_call_id.0,
                            state: state.as_str().to_owned(),
                            protected_result,
                            authorization_code,
                            authorization_policy_version: policy_version,
                            authorization_state_digest: authorization_digest,
                            disclosure_schema_fingerprint: if failure_code.is_some() {
                                safe_failure_disclosure_fingerprint()
                            } else {
                                disclosure_schema_fingerprint
                            },
                            result_classification: classification_value(classification).to_owned(),
                            result_egress_decision_id: decision_id,
                            result_egress_manifest_hash: manifest_hash,
                            application_audit_ref: audit_ref,
                            event_id,
                            inbox_event_id,
                            protected_event,
                            protected_inbox_event,
                            correlation_id,
                            expected_provider_call_key,
                            expected_tool_fingerprint,
                            expected_owner_principal_kind,
                            expected_owner_subject,
                            expected_scope_kind: scope.kind,
                            expected_scope_id: scope.id,
                            expected_tenant_id: scope.tenant_id,
                        },
                        retained.map(|source| source.protected_source),
                    )
            })
            .await
            {
                Ok(lease) => lease,
                Err(error) => {
                    return match crate::orm_support::heap_future(|| {
                        self.mark_consequential_recovery(
                            &running_lease,
                            tool_call_id,
                            provider_response_id,
                        )
                    })
                    .await
                    {
                        Ok(outcome) => Ok(outcome),
                        Err(_) => Err(error),
                    };
                }
            };
            Ok(AiConsequentialToolCallOutcome::Persisted(Box::new(
                AiPersistedApplicationToolCall {
                    id: tool_call_id,
                    provider_call_id: call.provider_call_id,
                    state,
                    model_input,
                    egress_manifest: decision_id.map(|_| manifest),
                    failure_code,
                    lease: renewed,
                },
            )))
        })
    }

    async fn mark_consequential_recovery(
        &self,
        lease: &AiRunLease,
        tool_call_id: AiToolCallId,
        provider_response_id: Option<String>,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        self.application_tools
            .run_service
            .finish(
                lease,
                AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "consequential_tool_uncertain",
                    Some("consequential_tool_uncertain".to_owned()),
                    provider_response_id,
                )?,
            )
            .await?;
        Ok(AiConsequentialToolCallOutcome::RecoveryRequired { tool_call_id })
    }
}

fn validate_provider_binding(
    service: &OrmAiApplicationToolCallService,
    lease: &AiRunLease,
    result: &AiProviderCallResult,
    context: &AiApplicationToolCallContext,
) -> Result<(), AiError> {
    if !crate::orm_runtime_recovery::gate_admits_lease(service.runtime.start_gate(), lease)
        || result.session_id() != lease.session_id()
        || result.run_id() != lease.run_id()
        || result.attempt_id() != lease.attempt_id()
        || result.lease_generation() != lease.lease_generation()
        || (result.provider_response_id().is_none() && !result.uses_stateless_continuation())
        || context.provider_turn_index >= service.limits.maximum_provider_turns
        || context.tool_call_index >= service.limits.maximum_calls_per_turn
        || context.tool_call_index >= result.tool_calls().len()
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}

fn validate_approval_descriptor(
    descriptor: &AiToolDescriptor,
    fingerprint: &str,
) -> Result<(), AiError> {
    if descriptor.fingerprint == fingerprint
        && crate::runtime::is_automatic_application_mutation(descriptor)
    {
        Ok(())
    } else {
        validate_supervised_descriptor(descriptor, fingerprint)
    }
}

fn validate_supervised_descriptor(
    descriptor: &AiToolDescriptor,
    expected_fingerprint: &str,
) -> Result<(), AiError> {
    if descriptor.fingerprint != expected_fingerprint
        || descriptor.operation_kind != AiToolOperationKind::Mutation
        || descriptor.operation_domain != AiToolOperationDomain::Application
        || descriptor.maturity != ToolMaturity::SupervisedWrite
        || descriptor.approval != AiApprovalRule::OneShot
        || !matches!(
            descriptor.risk,
            AiToolRisk::LowRiskWrite | AiToolRisk::NonIdempotentWrite | AiToolRisk::HighImpact
        )
    {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

fn build_tool_request(
    lease: &AiRunLease,
    tool_call_id: AiToolCallId,
    descriptor: &AiToolDescriptor,
    variables: serde_json::Value,
    context: &AiApplicationToolCallContext,
    idempotency_key: Option<String>,
) -> Result<ToolGraphqlRequest, AiError> {
    let contract = descriptor
        .graphql_contract
        .clone()
        .ok_or(AiError::Forbidden)?;
    Ok(ToolGraphqlRequest {
        document: descriptor.document.clone(),
        operation_name: contract.operation_name.clone(),
        contract,
        variables,
        invocation: GraphqlInvocationContext {
            run_id: lease.run_id(),
            tool_call_id,
            scope: context.scope.clone(),
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            idempotency_key,
        },
    })
}

#[allow(clippy::too_many_arguments)]
fn build_approval_binding(
    lease: &AiRunLease,
    tool_call_id: AiToolCallId,
    descriptor: &AiToolDescriptor,
    binding_fingerprint: &str,
    argument_hash: &str,
    scope: &AiScope,
    delegation_reference: Option<String>,
    preauthorization: &crate::AiToolPreauthorization,
    preview: &AiCanonicalActionPreview,
    broker_origin: Option<crate::AiApprovalBrokerOrigin>,
) -> Result<AiApprovalBinding, AiError> {
    if preauthorization.tool_fingerprint() != descriptor.fingerprint
        || !valid_sha256(binding_fingerprint)
    {
        return Err(AiError::Conflict);
    }
    let binding = AiApprovalBinding {
        tool_call_id,
        session_id: lease.session_id(),
        scope: scope.clone(),
        tool_fingerprint: binding_fingerprint.to_owned(),
        argument_hash: argument_hash.to_owned(),
        operation: descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?,
        principal_reference_fingerprint: AiApprovalBinding::principal_fingerprint(
            lease.principal_reference(),
        ),
        delegated_actor_subject: lease.principal_reference().actor_subject.clone(),
        delegation_reference,
        policy_version: preauthorization.policy_version().to_owned(),
        authorization_state_digest: preauthorization.authorization_state_digest().to_owned(),
        resources: preview.targets.clone(),
        preview_hash: preview.stable_hash(),
        broker_origin,
    };
    binding.validate(preview)?;
    Ok(binding)
}

fn validate_session_binding(
    session: &AiSessionRecord,
    lease: &AiRunLease,
    scope: &AiScope,
) -> Result<(), AiError> {
    let expected_kind = match &lease.principal_reference().kind {
        PrincipalReferenceKind::UserSession => "user".to_owned(),
        PrincipalReferenceKind::ApiToken { principal_kind } => {
            format!("api_token:{principal_kind}")
        }
    };
    if session.id != lease.session_id().0
        || session.state != "active"
        || session.deleted_at.is_some()
        || session.owner_principal_kind != expected_kind
        || session.owner_subject != lease.principal_reference().subject
        || session.scope_kind != scope.kind
        || session.scope_id != scope.id
        || session.tenant_id != scope.tenant_id
        || lease
            .principal_reference()
            .tenant_id
            .as_ref()
            .is_some_and(|tenant_id| scope.tenant_id.as_ref() != Some(tenant_id))
    {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

fn protection_context(
    entity: &str,
    row_id: Uuid,
    field: &str,
    scope: &AiScope,
) -> ContentProtectionContext {
    ContentProtectionContext {
        entity: entity.to_owned(),
        row_id: row_id.to_string(),
        field: field.to_owned(),
        scope: scope.clone(),
    }
}

pub(crate) fn provider_call_key(lease: &AiRunLease, provider_call_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(lease.run_id().0.as_bytes());
    hasher.update([0]);
    hasher.update(provider_call_id.as_bytes());
    hex::encode(hasher.finalize())
}

pub(crate) fn canonical_json_hash(value: &serde_json::Value) -> Result<String, AiError> {
    Ok(graphql_orm_ai_tool_profiles::canonical_json_hash(value))
}

fn valid_audit_reference(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 1_024
        && value.bytes().all(|byte| !byte.is_ascii_control())
}

/// A correction is selected only after loaded-capability authorization and a
/// failed local compile. It contains no model values, schema values or errors.
///
/// The two stale outcomes carry a fixed recovery instruction instead. Each is
/// a crate-authored constant selected by the exact safe error alone, so it
/// discloses nothing about the catalogue beyond the code it accompanies.
#[derive(Debug)]
pub(crate) struct BrokerCallFailure {
    error: AiError,
    correction: Option<BrokerCorrection>,
}

#[derive(Clone, Copy, Debug)]
struct BrokerCorrection {
    text: &'static str,
    disclosure_contract: &'static [u8],
}

const QUERY_PLAN_CORRECTION_CONTRACT: &[u8] = b"graphql-orm-ai/capability-query-plan-correction/v3";

const CAPABILITY_STALE_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing was executed. This capability changed after it was discovered or described, so its candidateReference, signatures, expanded types and loadedReference are no longer valid. Call discover again, describe the new candidate with its new candidateReference, then issue a new call using only the new signatures and loadedReference.",
    disclosure_contract: b"graphql-orm-ai/capability-stale-correction/v3",
};

const OPERATION_INVALID_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing was executed. Set operation to one operation name from the operations list of the describe result for this loadedReference, then issue a new call.",
    disclosure_contract: b"graphql-orm-ai/capability-operation-correction/v1",
};

const DISCOVERY_BYTES_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Use a smaller maximumResults or narrower query. For a wide entity, browse level operations with its namespace, entity and limit 1, then describe an operation using its capabilityId and candidateReference.",
    disclosure_contract: b"graphql-orm-ai/capability-discovery-bytes/v2",
};

const DEFERRED_DISCOVERY_BYTES_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Retry discover with a smaller maximumResults. Use a narrower query or entityOrClass to identify one generated operation.",
    disclosure_contract: b"graphql-orm-ai/capability-deferred-discovery-bytes/v1",
};

const BROWSE_BYTES_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Retry browse with the same offset and a smaller limit. For a wide entity use level operations with its namespace and entity.",
    disclosure_contract: b"graphql-orm-ai/capability-browse-bytes/v1",
};

const DESCRIBE_BYTES_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Browse level operations with the same namespace and entity and limit 1. Describe the chosen operation using its capabilityId and candidateReference.",
    disclosure_contract: b"graphql-orm-ai/capability-describe-bytes/v2",
};

const TYPE_PAGE_BYTES_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Retry describe_type with the same loadedReference, type and offset, and a smaller limit.",
    disclosure_contract: b"graphql-orm-ai/capability-type-bytes/v1",
};

const TYPE_UNKNOWN_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "That type is not defined for this operation. Use a name from the operation's inputTypes, select, or a select.<path> type listed by an expanded selection type, then issue a new call.",
    disclosure_contract: b"graphql-orm-ai/capability-type-correction/v1",
};

const CONSEQUENTIAL_UNROUTED_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing was executed. This run cannot request changes through the capability broker. Answer with the information you have, and tell the user the change needs a session that can request it.",
    disclosure_contract: b"graphql-orm-ai/capability-consequential-unrouted-correction/v1",
};

const SUBSCRIPTION_UNROUTED_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing waited or ran. This run cannot wait for events through the capability broker. Answer with the information you have, and tell the user that waiting for the event needs a session that can wait.",
    disclosure_contract: b"graphql-orm-ai/capability-subscription-unrouted-correction/v1",
};

const SELECTION_STALE_CORRECTION: BrokerCorrection = BrokerCorrection {
    text: "Nothing was executed. This run does not hold that candidate or loadedReference; it may have expired. Call discover to obtain a current candidate, describe it, then issue a new call with the returned loadedReference.",
    disclosure_contract: b"graphql-orm-ai/capability-selection-stale-correction/v1",
};

impl From<AiError> for BrokerCallFailure {
    fn from(error: AiError) -> Self {
        let correction = match &error {
            AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_STALE => {
                Some(CAPABILITY_STALE_CORRECTION)
            }
            AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_SELECTION_STALE => {
                Some(SELECTION_STALE_CORRECTION)
            }
            AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_OPERATION_INVALID => {
                Some(OPERATION_INVALID_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::capability_delivery::DISCOVERY_BYTES_EXCEEDED =>
            {
                Some(DISCOVERY_BYTES_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::capability_delivery::BROWSE_BYTES_EXCEEDED =>
            {
                Some(BROWSE_BYTES_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::capability_delivery::DESCRIBE_BYTES_EXCEEDED =>
            {
                Some(DESCRIBE_BYTES_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::capability_delivery::TYPE_PAGE_BYTES_EXCEEDED =>
            {
                Some(TYPE_PAGE_BYTES_CORRECTION)
            }
            AiError::InvalidInput(message) if message == crate::AI_CAPABILITY_TYPE_UNKNOWN => {
                Some(TYPE_UNKNOWN_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::AI_CAPABILITY_CONSEQUENTIAL_UNROUTED =>
            {
                Some(CONSEQUENTIAL_UNROUTED_CORRECTION)
            }
            AiError::InvalidInput(message)
                if message == crate::AI_CAPABILITY_SUBSCRIPTION_UNROUTED =>
            {
                Some(SUBSCRIPTION_UNROUTED_CORRECTION)
            }
            _ => None,
        };
        Self { error, correction }
    }
}

impl BrokerCallFailure {
    fn query_plan(error: AiError, schema: &serde_json::Value, plan: &serde_json::Value) -> Self {
        // Only compiler input failures are correctable. Never disclose details
        // for authorization, configuration, audit or execution failures.
        let correction = if matches!(&error, AiError::InvalidInput(_)) {
            let unsupported = |field: &str| {
                plan.get(field)
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(|values| {
                        values.keys().any(|key| {
                            schema
                                .get("properties")
                                .and_then(|p| p.get(field))
                                .and_then(|p| p.get("properties"))
                                .and_then(|p| p.get(key))
                                .is_none()
                        })
                    })
            };
            let text = if unsupported("relationshipMaximumItems") {
                "Remove relationshipMaximumItems entries for paths whose select type lists no maximumItems. If none lists one, send relationshipMaximumItems as an empty array. Use the listed relationship arguments for connection paging; do not add a collection bound. Issue a new corrected call."
            } else if unsupported("relationshipArguments") {
                "Remove relationshipArguments entries for paths whose select type lists no arguments. Use only the listed argument names and types, then issue a new corrected call."
            } else {
                "The query was not executed. Compare the plan with the operation's signature and expanded types: use only its exact selection paths, argument types and paging limits, omit unsupported bounds, then issue a new corrected call."
            };
            Some(BrokerCorrection {
                text,
                disclosure_contract: QUERY_PLAN_CORRECTION_CONTRACT,
            })
        } else {
            None
        };
        Self { error, correction }
    }

    pub(crate) fn provider_failure(
        &self,
        maximum_bytes: usize,
    ) -> (
        crate::AiApplicationToolFailureCode,
        serde_json::Value,
        String,
    ) {
        use crate::AiApplicationToolFailureCode;
        let code = crate::classify_safe_application_tool_error(&self.error)
            .unwrap_or(AiApplicationToolFailureCode::ToolUnavailable);
        let (output, fingerprint) = self.model_failure(code);
        if serde_json::to_vec(&output).is_ok_and(|bytes| bytes.len() <= maximum_bytes) {
            (code, output, fingerprint)
        } else {
            let code = AiApplicationToolFailureCode::ResultBudgetExceeded;
            (
                code,
                crate::AiApplicationToolFailureEnvelope::new(code).to_json(),
                safe_failure_disclosure_fingerprint(),
            )
        }
    }

    fn model_failure(
        &self,
        code: crate::AiApplicationToolFailureCode,
    ) -> (serde_json::Value, String) {
        let mut output = crate::AiApplicationToolFailureEnvelope::new(code).to_json();
        let fingerprint = if let Some(correction) = self.correction {
            output["version"] = json!(2);
            output["correction"] = json!(correction.text);
            hex::encode(Sha256::digest(correction.disclosure_contract))
        } else {
            safe_failure_disclosure_fingerprint()
        };
        (output, fingerprint)
    }
}

#[derive(Debug)]
pub(crate) struct BrokerCallOutput {
    pub(crate) output: serde_json::Value,
    classification: DataClassification,
    source_trust: AiSourceTrust,
    disclosure_fingerprint: String,
    policy_version: Option<String>,
    authorization_state_digest: Option<String>,
    application_audit_ref: Option<String>,
}

impl BrokerCallOutput {
    fn metadata(
        output: serde_json::Value,
        disclosure_fingerprint: String,
    ) -> Result<Self, AiError> {
        let authorization_state_digest = canonical_json_hash(&json!({
            "contract": "graphql-orm-ai/capability-broker-metadata-authorization/v1",
            "disclosureFingerprint": &disclosure_fingerprint,
            "output": &output,
        }))?;
        Ok(Self {
            output,
            classification: DataClassification::Public,
            source_trust: AiSourceTrust::TrustedRuntime,
            disclosure_fingerprint,
            policy_version: Some("capability-broker-metadata-v1".to_owned()),
            authorization_state_digest: Some(authorization_state_digest),
            application_audit_ref: None,
        })
    }
}

fn broker_metadata_maximum_bytes(
    session: &crate::AiCapabilityBrokerSession,
    maximum_output_bytes: usize,
) -> u32 {
    maximum_output_bytes.min(session.limits().maximum_describe_bytes as usize) as u32
}

pub(crate) struct BrokerMetadataRequest<'a> {
    pub(crate) broker: &'a crate::AiCapabilityDiscoveryBroker,
    pub(crate) principal: &'a agql_auth::PrincipalReference,
    pub(crate) run: &'a crate::AiCapabilityRunBinding,
    pub(crate) session: &'a crate::AiCapabilityBrokerSession,
    pub(crate) catalog: &'a crate::AiToolCatalog,
    pub(crate) deployment_egress_ceiling: DataClassification,
    pub(crate) maximum_output_bytes: usize,
}

impl BrokerMetadataRequest<'_> {
    pub(crate) async fn dispatch(
        &self,
        operation: crate::AiCapabilityBrokerOperation,
        mode: crate::AiCapabilityDeliveryMode,
        arguments: &serde_json::Value,
    ) -> Result<BrokerCallOutput, BrokerCallFailure> {
        use crate::AiCapabilityBrokerOperation::*;
        use crate::capability_delivery::{
            DESCRIBE_BYTES_EXCEEDED, DESCRIPTION_SIGNATURES_BYTES_EXCEEDED,
            DISCOVERY_BYTES_EXCEEDED, bound_metadata,
        };

        let maximum_bytes = broker_metadata_maximum_bytes(self.session, self.maximum_output_bytes);
        let limit = maximum_bytes as usize;
        let bound_broker;
        let broker =
            if self.broker.has_active_targets() && !self.broker.has_active_capability_targets() {
                bound_broker = self.broker.clone().with_active_tool_catalog(self.catalog);
                &bound_broker
            } else {
                self.broker
            };
        match operation {
            Discover => {
                let deferred = mode == crate::AiCapabilityDeliveryMode::ClientDeferred;
                let output = if deferred {
                    broker
                        .dispatch_client_deferred_discover(
                            self.principal, self.run, self.session, arguments, limit,
                        )
                        .await
                        .map_err(|error| {
                            if matches!(&error, AiError::InvalidInput(message) if message == DISCOVERY_BYTES_EXCEEDED) {
                                BrokerCallFailure {
                                    error,
                                    correction: Some(DEFERRED_DISCOVERY_BYTES_CORRECTION),
                                }
                            } else {
                                error.into()
                            }
                        })?
                } else {
                    Box::pin(broker.dispatch_discover_with_catalog(
                        self.principal,
                        self.run,
                        self.session,
                        arguments,
                        self.catalog,
                        limit,
                    ))
                    .await?
                };
                let fingerprint = if deferred {
                    client_deferred_discovery_disclosure_fingerprint()
                } else if output["candidates"][0]["inlineDescription"].is_object() {
                    hex::encode(Sha256::digest(
                        b"graphql-orm-ai/capability-broker-discover-inline/v1",
                    ))
                } else {
                    broker_disclosure_fingerprint(operation)
                };
                Ok(BrokerCallOutput::metadata(output, fingerprint)?)
            }
            Browse => {
                let output = Box::pin(broker.dispatch_bounded_browse(
                    self.principal,
                    self.run,
                    self.session,
                    arguments,
                    limit,
                ))
                .await?;
                Ok(BrokerCallOutput::metadata(
                    output,
                    broker_disclosure_fingerprint(operation),
                )?)
            }
            Describe => {
                let changed_where_ceiling = self
                    .session
                    .changed_where_ceiling()
                    .min(self.deployment_egress_ceiling)
                    .min(DataClassification::Restricted);
                Ok(broker
                    .dispatch_rendered_describe(
                        self.principal,
                        self.run,
                        self.session,
                        arguments,
                        |description| {
                            bound_metadata(description.contract(), limit, DESCRIBE_BYTES_EXCEEDED)?;
                            let mut summaries = Vec::with_capacity(description.operations().len());
                            for operation in description.operations() {
                                let (signature, inline_schema) = operation_signature(
                                    self.catalog,
                                    operation,
                                    self.session.uses_inline_describe_schema(),
                                    changed_where_ceiling,
                                )?;
                                let mut summary = signature.summary();
                                if let Some(object) = summary.as_object_mut() {
                                    if let Some(schema) = inline_schema {
                                        object.insert("planSchema".to_owned(), schema);
                                    }
                                    if operation.capability_kind()
                                        == crate::AiCapabilityKind::GeneratedSubscription
                                        && let Some(capability) = self
                                            .catalog
                                            .subscription_capability(operation.capability_id())
                                    {
                                        object.insert(
                                            "observation".to_owned(),
                                            capability.observation_summary(),
                                        );
                                    }
                                    if operation.capability_kind()
                                        == crate::AiCapabilityKind::GeneratedQuery
                                        && self.catalog.query_capability_supports_continuation(
                                            operation.capability_id(),
                                        )
                                    {
                                        object.insert("continuation".to_owned(), json!(true));
                                    }
                                }
                                summaries.push(summary);
                            }
                            let mut description = description
                                .with_operation_signatures(summaries, maximum_bytes)
                                .map_err(|error| match &error {
                                    AiError::InvalidConfiguration(message)
                                        if message == DESCRIPTION_SIGNATURES_BYTES_EXCEEDED =>
                                    {
                                        AiError::InvalidInput(DESCRIBE_BYTES_EXCEEDED.to_owned())
                                    }
                                    _ => error,
                                })?;
                            // An unsigned entity reply cannot guide operation
                            // selection. Offer the exact-root retry before the
                            // broker retains the entity's loaded reference.
                            if description.capability_kind()
                                == crate::AiCapabilityKind::GeneratedEntity
                                && description.contract()["signaturesAvailable"] == false
                            {
                                return Err(AiError::InvalidInput(
                                    DESCRIBE_BYTES_EXCEEDED.to_owned(),
                                ));
                            }
                            let fingerprint = if description.add_ungrouped_count_example(
                                self.catalog,
                                maximum_bytes,
                                limit,
                            ) {
                                hex::encode(Sha256::digest(
                                    b"graphql-orm-ai/capability-broker-describe-count/v1",
                                ))
                            } else {
                                broker_disclosure_fingerprint(operation)
                            };
                            let value = description.into_model_result();
                            bound_metadata(&value, limit, DESCRIBE_BYTES_EXCEEDED)?;
                            BrokerCallOutput::metadata(value, fingerprint)
                        },
                    )
                    .await?)
            }
            DescribeType => {
                let changed_where_ceiling = self
                    .session
                    .changed_where_ceiling()
                    .min(self.deployment_egress_ceiling)
                    .min(DataClassification::Restricted);
                Ok(broker
                    .dispatch_rendered_describe_type(
                        self.principal,
                        self.run,
                        self.session,
                        arguments,
                        maximum_bytes,
                        |request| {
                            let (signature, _) = operation_signature(
                                self.catalog,
                                request.operation(),
                                false,
                                changed_where_ceiling,
                            )?;
                            let page = request.render(&signature)?;
                            BrokerCallOutput::metadata(
                                page,
                                broker_disclosure_fingerprint(operation),
                            )
                        },
                    )
                    .await?)
            }
            Execute => Err(AiError::Forbidden.into()),
        }
    }
}

/// Compact signature of one described operation, from its exact
/// registered capability, and its inline plan schema when requested.
///
/// The registered capability must still carry the fingerprint the broker
/// loaded; anything else fails closed.
fn operation_signature(
    catalog: &crate::AiToolCatalog,
    operation: &crate::AiCapabilityDescribedOperation,
    inline_schema: bool,
    changed_where_ceiling: DataClassification,
) -> Result<(crate::AiCapabilitySignature, Option<serde_json::Value>), AiError> {
    if operation.capability_kind() == crate::AiCapabilityKind::ReviewedStatic {
        let descriptor = brokered_static_descriptor(
            catalog,
            operation.capability_id(),
            operation.capability_fingerprint(),
        )?;
        let schema = brokered_static_plan_schema(descriptor);
        let signature = crate::AiCapabilitySignature::compile(
            operation.operation_name(),
            crate::AiSharedTypePlanSchema::compile_named(
                &schema,
                &std::collections::BTreeMap::new(),
            )?,
        )?;
        return Ok((signature, inline_schema.then_some(schema)));
    }
    if operation.capability_kind() == crate::AiCapabilityKind::GeneratedSubscription {
        let capability = catalog
            .subscription_capability(operation.capability_id())
            .ok_or(AiError::Forbidden)?;
        if capability.fingerprint() != operation.capability_fingerprint() {
            return Err(AiError::Forbidden);
        }
        let (signature, schema) = capability.broker_projection(changed_where_ceiling)?;
        return Ok((signature, inline_schema.then_some(schema)));
    }
    let mutation = operation.capability_kind() == crate::AiCapabilityKind::GeneratedMutation;
    let definition = if mutation {
        catalog.mutation_capability_model_definition(
            operation.capability_id(),
            crate::capability_provider_alias(operation.capability_id()),
        )?
    } else {
        catalog.query_capability_model_definition(
            operation.capability_id(),
            crate::capability_provider_alias(operation.capability_id()),
        )?
    };
    if definition.fingerprint != operation.capability_fingerprint() {
        return Err(AiError::Forbidden);
    }
    let signature = if mutation {
        catalog.mutation_capability_signature(operation.capability_id())?
    } else {
        catalog.query_capability_signature(operation.capability_id())?
    };
    Ok((signature, inline_schema.then_some(definition.parameters)))
}

/// Resolves the registered descriptor of one brokered static tool.
///
/// The descriptor must still carry the exact fingerprint the broker
/// loaded, and must be an approval-free, read-only, idempotent
/// application query without result media and below `Restricted`. Those
/// are the tools whose ordinary read path needs neither a retained
/// disclosure source nor a media resolver, so the broker path applies the
/// same controls as offering the tool directly.
fn brokered_static_descriptor<'a>(
    catalog: &'a crate::AiToolCatalog,
    tool_id: &AiToolId,
    expected_fingerprint: &str,
) -> Result<&'a crate::AiToolDescriptor, AiError> {
    let descriptor = catalog.descriptor(tool_id).ok_or(AiError::Forbidden)?;
    if descriptor.fingerprint != expected_fingerprint
        || descriptor.operation_kind != AiToolOperationKind::Query
        || descriptor.operation_domain != AiToolOperationDomain::Application
        || descriptor.maturity != ToolMaturity::ReadOnly
        || descriptor.risk != AiToolRisk::ReadOnly
        || descriptor.approval != AiApprovalRule::None
        || !descriptor.idempotent
        || descriptor.result_media.is_some()
        || descriptor.maximum_classification >= DataClassification::Restricted
    {
        return Err(AiError::Forbidden);
    }
    Ok(descriptor)
}

/// Plan schema describe returns for one brokered static tool: its reviewed
/// argument schema under `arguments`, and an empty `selections` list because
/// its document and result are fixed.
fn brokered_static_plan_schema(descriptor: &crate::AiToolDescriptor) -> serde_json::Value {
    json!({
        "type": "object",
        "properties": {
            "arguments": descriptor.argument_schema,
            "selections": {
                "type": "array",
                "maxItems": 0,
                "description": "This capability returns a fixed result. Send an empty list.",
            },
        },
        "required": ["arguments", "selections"],
        "additionalProperties": false,
    })
}

fn broker_disclosure_fingerprint(operation: crate::AiCapabilityBrokerOperation) -> String {
    hex::encode(Sha256::digest(match operation {
        crate::AiCapabilityBrokerOperation::Discover => {
            b"graphql-orm-ai/capability-broker-discover/v4".as_slice()
        }
        crate::AiCapabilityBrokerOperation::Browse => {
            b"graphql-orm-ai/capability-broker-browse/v2".as_slice()
        }
        crate::AiCapabilityBrokerOperation::Describe => {
            b"graphql-orm-ai/capability-broker-describe/v4".as_slice()
        }
        crate::AiCapabilityBrokerOperation::DescribeType => {
            b"graphql-orm-ai/capability-broker-describe-type/v1".as_slice()
        }
        crate::AiCapabilityBrokerOperation::Execute => {
            b"graphql-orm-ai/capability-broker-execute/v1".as_slice()
        }
    }))
}

/// Contract of a continuable broker result: the query's own disclosure
/// schema plus the server-authored `continuation` member beside `data`.
fn continuation_disclosure_fingerprint(query_disclosure_fingerprint: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"graphql-orm-ai/capability-broker-continuation/v1\0");
    digest.update(query_disclosure_fingerprint.as_bytes());
    hex::encode(digest.finalize())
}

/// Unchanged version 2 contract of client-deferred discovery results.
fn client_deferred_discovery_disclosure_fingerprint() -> String {
    hex::encode(Sha256::digest(
        b"graphql-orm-ai/capability-broker-discover/v2",
    ))
}

fn safe_failure_disclosure_fingerprint() -> String {
    hex::encode(Sha256::digest(
        b"graphql-orm-ai/application-tool-safe-failure/v1",
    ))
}

const fn classification_value(value: DataClassification) -> &'static str {
    match value {
        DataClassification::Public => "public",
        DataClassification::Internal => "internal",
        DataClassification::Confidential => "confidential",
        DataClassification::Restricted => "restricted",
        DataClassification::Secret => "secret",
    }
}

const fn risk_value(value: AiToolRisk) -> &'static str {
    match value {
        AiToolRisk::ReadOnly => "read_only",
        AiToolRisk::Proposal => "proposal",
        AiToolRisk::LowRiskWrite => "low_risk_write",
        AiToolRisk::NonIdempotentWrite => "non_idempotent_write",
        AiToolRisk::HighImpact => "high_impact",
        AiToolRisk::Secret => "secret",
    }
}

#[cfg(test)]
mod broker_correction_tests {
    use super::*;

    #[test]
    fn plan_corrections_are_closed_and_do_not_echo_model_or_error_values() {
        let schema = json!({"properties": {
            "relationshipMaximumItems": {"properties": {}},
            "relationshipArguments": {"properties": {"items": {}}}
        }});
        for (plan, expected) in [
            (
                json!({"relationshipMaximumItems": {"private-value": 12}}),
                "send relationshipMaximumItems as an empty array",
            ),
            (
                json!({"relationshipArguments": {"private-value": {}}}),
                "Remove relationshipArguments entries",
            ),
            (json!({"selections": ["private-value"]}), "Compare the plan"),
        ] {
            let failure = BrokerCallFailure::query_plan(
                AiError::InvalidInput("private-error".to_owned()),
                &schema,
                &plan,
            );
            let (output, fingerprint) =
                failure.model_failure(crate::AiApplicationToolFailureCode::InvalidArguments);
            assert_eq!(output["version"], 2);
            assert!(output["correction"].as_str().unwrap().contains(expected));
            assert!(!output.to_string().contains("private-"));
            assert_ne!(fingerprint, safe_failure_disclosure_fingerprint());
            assert!(output.to_string().len() < 1024);
        }
    }

    #[test]
    fn broker_metadata_errors_carry_bounded_provider_recovery_instructions() {
        use crate::capability_delivery::{
            BROWSE_BYTES_EXCEEDED, DESCRIBE_BYTES_EXCEEDED, DISCOVERY_BYTES_EXCEEDED,
            TYPE_PAGE_BYTES_EXCEEDED,
        };
        for (message, expected) in [
            (DISCOVERY_BYTES_EXCEEDED, "smaller maximumResults"),
            (BROWSE_BYTES_EXCEEDED, "same offset and a smaller limit"),
            (
                DESCRIBE_BYTES_EXCEEDED,
                "its capabilityId and candidateReference",
            ),
            (
                TYPE_PAGE_BYTES_EXCEEDED,
                "same loadedReference, type and offset",
            ),
            (crate::AI_CAPABILITY_STALE, "Call discover again"),
        ] {
            let failure = BrokerCallFailure::from(AiError::InvalidInput(message.to_owned()));
            let code = crate::classify_safe_application_tool_error(&failure.error).unwrap();
            let (output, _) = failure.model_failure(code);
            assert!(output["correction"].as_str().unwrap().contains(expected));
            let bytes = serde_json::to_vec(&output).unwrap().len();
            assert!(bytes <= 1024);
            eprintln!("{message}: {bytes} provider error JSON bytes");
        }
    }

    #[test]
    fn stale_outcomes_carry_distinct_codes_and_fixed_recovery_instructions() {
        use crate::AiApplicationToolFailureCode as Code;
        let mut seen = std::collections::BTreeSet::new();
        for (message, expected_code, expected) in [
            (
                crate::AI_CAPABILITY_STALE,
                Code::CapabilityStale,
                "capability changed",
            ),
            (
                crate::AI_CAPABILITY_SELECTION_STALE,
                Code::SelectionStale,
                "does not hold",
            ),
        ] {
            let failure = BrokerCallFailure::from(AiError::InvalidInput(message.to_owned()));
            let code = crate::classify_safe_application_tool_error(&failure.error)
                .expect("stale outcomes are model-visible");
            assert_eq!(code, expected_code);
            let (output, fingerprint) = failure.model_failure(code);
            assert_eq!(output["code"], expected_code.as_str());
            assert_eq!(output["retryable"], true);
            assert_eq!(output["version"], 2);
            let correction = output["correction"].as_str().unwrap();
            assert!(correction.contains(expected), "{correction}");
            assert!(correction.contains("discover"));
            assert!(output.to_string().len() < 1024);
            assert_ne!(fingerprint, safe_failure_disclosure_fingerprint());
            assert!(seen.insert(fingerprint));
            assert!(seen.insert(output["code"].to_string()));
        }
        // Other safe input failures keep the plain envelope.
        let failure = BrokerCallFailure::from(AiError::InvalidInput("other".to_owned()));
        assert!(failure.correction.is_none());
    }

    #[test]
    fn non_input_failures_keep_the_existing_closed_envelope() {
        for error in [
            AiError::Forbidden,
            AiError::PersistenceFailed,
            AiError::ToolExecutionFailed,
        ] {
            let failure =
                BrokerCallFailure::query_plan(error, &json!({}), &json!({"private-value": 1}));
            let code = crate::classify_safe_application_tool_error(&failure.error)
                .unwrap_or(crate::AiApplicationToolFailureCode::ToolUnavailable);
            let (output, fingerprint) = failure.model_failure(code);
            assert_eq!(
                output,
                crate::AiApplicationToolFailureEnvelope::new(code).to_json()
            );
            assert_eq!(fingerprint, safe_failure_disclosure_fingerprint());
        }
    }
}
