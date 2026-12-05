//! Protected fenced checkpoints for replay-safe coordinator phases.

use crate::orm_support::map_orm;
use crate::persisted_state::ToolCallState;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use agql_auth::{Clock, CurrentPrincipalResolver, PrincipalReferenceKind, ResolvedPrincipal};
use async_trait::async_trait;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use serde::Deserialize;
use serde_json::json;
use time::Duration;
use uuid::Uuid;

use crate::orm_runs::{
    PreparedCoordinatorCheckpoint, PreparedCoordinatorCheckpointTool, coordinator_checkpoint_hash,
};
use crate::persistence::*;
use crate::provider_calls::{
    ReplayToolSource, replay_tool_source, valid_withheld_replay_output, withheld_replay_manifest,
};
use crate::{
    AiAccessPolicy, AiAdoptedAutomaticMutationBatch, AiAdoptedClassifiedMutationBatch,
    AiAdoptedReadOnlyToolBatch, AiAgentCheckpointAdopter, AiAgentCheckpointWriter,
    AiAgentContinuation, AiAgentRuleResolver, AiApprovalRule, AiContentProtectionPolicy,
    AiContentProtectionPolicyResolver, AiContentProtector, AiEgressManifest, AiError,
    AiPersistedApplicationToolCall, AiProviderCallResult, AiResolvedRuleSet, AiRuleRunUsage,
    AiRunLease, AiScope, AiSessionAction, AiToolResultEgressRoute, ContentProtectionContext,
    ModelInputBlock, OrmAiRunService, ProtectedContentEnvelope, ProviderKind, ToolMaturity,
};

mod native;
mod tool_media;

#[derive(Clone, Copy)]
enum CompletedToolCheckpointClass {
    ReadOnly,
    AutomaticMutation,
}

impl CompletedToolCheckpointClass {
    const fn checkpoint_kind(self) -> &'static str {
        match self {
            Self::ReadOnly => "tool_batch_persisted",
            Self::AutomaticMutation => "automatic_mutation_batch_persisted",
        }
    }

    const fn durable_risk(self) -> &'static str {
        match self {
            Self::ReadOnly => "read_only",
            Self::AutomaticMutation => "non_idempotent_write",
        }
    }

    const fn rule_binding(self) -> (ToolMaturity, AiApprovalRule) {
        match self {
            Self::ReadOnly => (ToolMaturity::ReadOnly, AiApprovalRule::None),
            Self::AutomaticMutation => (ToolMaturity::AutonomousWrite, AiApprovalRule::None),
        }
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CoordinatorCheckpointPayload {
    format_version: u32,
    checkpoint_kind: String,
    provider_turns: u32,
    total_tool_calls: u32,
    scope: AiScope,
    rule_fingerprint: String,
    rule_usage: AiRuleRunUsage,
    correlation_id: String,
    result_egress_route: serde_json::Value,
    provider_result: ProviderResultSnapshot,
    completed_tools: Vec<ToolResultSnapshot>,
    continuation: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SupervisedCoordinatorCheckpointPayload {
    format_version: u32,
    checkpoint_kind: String,
    provider_turns: u32,
    total_tool_calls: u32,
    scope: AiScope,
    rule_fingerprint: String,
    rule_usage: AiRuleRunUsage,
    correlation_id: String,
    result_egress_route: serde_json::Value,
    provider_result: ProviderResultSnapshot,
    completed_tools: Vec<ToolResultSnapshot>,
    continuation: serde_json::Value,
    approval_id: Uuid,
    approval_binding_hash: String,
    approval_action_preview_hash: String,
    approval_policy_version: String,
    approval_authorization_state_digest: String,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderResultSnapshot {
    format_version: u32,
    session_id: Uuid,
    run_id: Uuid,
    attempt_id: Uuid,
    lease_generation: i64,
    provider_kind: ProviderKind,
    provider_model: String,
    #[serde(default)]
    reasoning_effort: crate::ModelReasoningEffort,
    provider_response_id: Option<String>,
    budget_reservation_id: Uuid,
    previous_response_id: Option<String>,
    tool_calls: Vec<ProviderToolSnapshot>,
}

#[derive(Clone, Debug, Deserialize, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct ProviderToolSnapshot {
    call_id: String,
    tool_id: String,
    #[serde(default)]
    provider_name: Option<String>,
    tool_fingerprint: String,
    arguments: serde_json::Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ToolResultSnapshot {
    id: Uuid,
    provider_call_id: String,
    state: String,
    model_input: ModelInputBlock,
    egress_manifest: AiEgressManifest,
}

/// Deployment bounds for one protected coordinator checkpoint.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AiCoordinatorCheckpointLimits {
    maximum_state_bytes: usize,
    maximum_principal_age: Duration,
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
    checkpoint_id: Uuid,
    approval_id: crate::AiApprovalId,
    tool_call_id: crate::AiToolCallId,
    provider_turns: u32,
    total_tool_calls: u32,
    scope: AiScope,
    correlation_id: String,
    result_egress_route: AiToolResultEgressRoute,
    provider_result: ProviderResultSnapshot,
    provider_result_value: serde_json::Value,
    pending_continuation: crate::ModelContinuation,
    rule_fingerprint: String,
    rule_usage: AiRuleRunUsage,
    native: Option<Box<native::NativeApprovalSource>>,
    native_source_checkpoint_id: Option<Uuid>,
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
    checkpoint_id: Uuid,
    tool_call_id: crate::AiToolCallId,
    lease: AiRunLease,
    provider_turns: u32,
    total_tool_calls: u32,
    scope: AiScope,
    rule_fingerprint: String,
    rule_usage: AiRuleRunUsage,
}

impl AiProtectedSupervisedToolBatch {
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
    checkpoint_id: Uuid,
    approval_id: crate::AiApprovalId,
    tool_call_id: crate::AiToolCallId,
    provider_turns: u32,
    total_tool_calls: u32,
    scope: AiScope,
    continuation: AiAgentContinuation,
    rule_fingerprint: String,
    rule_usage: AiRuleRunUsage,
    native: bool,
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

/// ORM-backed protected checkpoint writer for completed provider turns and
/// exact model-visible read-only tool batches.
///
/// Checkpoints are append-only and update the run's latest checkpoint through
/// the same current row-version fence. Provider usage must already be
/// authoritatively committed. Tool-batch checkpoints additionally verify every
/// referenced protected tool row and its egress decision in that transaction.
/// Provider-retained and bounded stateless records make later adoption review
/// possible. This writer alone never authorizes a new generation to resume:
/// the adopter must reopen and validate every current and historical durable
/// proof under current authority first.
pub struct OrmAiCoordinatorCheckpointService {
    run_service: OrmAiRunService,
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    access_policy: Arc<dyn AiAccessPolicy>,
    protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
    content_protector: Arc<dyn AiContentProtector>,
    rule_resolver: Arc<dyn AiAgentRuleResolver>,
    clock: Arc<dyn Clock>,
    limits: AiCoordinatorCheckpointLimits,
}

impl OrmAiCoordinatorCheckpointService {
    /// Creates a protected fenced coordinator-checkpoint service.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        run_service: OrmAiRunService,
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        access_policy: Arc<dyn AiAccessPolicy>,
        protection_policy: Arc<dyn AiContentProtectionPolicyResolver>,
        content_protector: Arc<dyn AiContentProtector>,
        rule_resolver: Arc<dyn AiAgentRuleResolver>,
        clock: Arc<dyn Clock>,
        limits: AiCoordinatorCheckpointLimits,
    ) -> Self {
        Self {
            run_service,
            principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver::from(
                principal_resolver,
            )
            .with_clock(clock.clone()),
            access_policy,
            protection_policy,
            content_protector,
            rule_resolver,
            clock,
            limits,
        }
    }

    /// Reopens the exact provider turn behind one approved-wait claim.
    ///
    /// Ordinary turns require one provider-retained supervised mutation. An
    /// explicit native turn instead requires its distinct complete ordered
    /// callback proof and exact finalized candidate. The method rehydrates current authority,
    /// validates the protected checkpoint and committed provider budget,
    /// verifies the exact resume-claimed approval/tool linkage, and reapplies
    /// hierarchical rule limits. It does not consume the approval or execute
    /// the resolver.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale fencing, non-provider-retained or
    /// unproven multi-call turns, malformed/tampered protected state, changed current
    /// authority/rules, expired or mismatched approval evidence, denied tool
    /// maturity, or persistence ambiguity.
    pub async fn adopt_supervised_provider_turn(
        &self,
        claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiAdoptedSupervisedProviderTurn, AiError> {
        let lease = claim.lease();
        if lease.state() != crate::AiRunState::WaitingTool {
            return Err(AiError::Conflict);
        }
        let checkpoint_id = lease.latest_checkpoint_id().ok_or(AiError::Conflict)?;
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let scope = AiScope {
            kind: session.scope_kind.clone(),
            id: session.scope_id.clone(),
            tenant_id: session.tenant_id.clone(),
        };
        validate_session_binding(&session, lease, &scope)?;
        let (principal, policy) = self.current_policy(lease, &scope).await?;
        let checkpoint =
            AiRunCheckpointRecord::find_by_id(self.run_service.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if checkpoint.checkpoint_kind == native::SOURCE_KIND
            || (checkpoint.checkpoint_kind == "approval_wait_parked"
                && AiNativeApprovalCandidateRecord::find_by_id(
                    self.run_service.custody_database(),
                    &claim.tool_call_id().0,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .is_some())
        {
            return self.adopt_native_provider_turn(claim).await;
        }
        let provider_response_id = checkpoint
            .provider_response_id
            .as_deref()
            .filter(|value| valid_reference(value))
            .ok_or(AiError::Conflict)?;
        let budget_reservation_id = checkpoint.budget_reservation_id.ok_or(AiError::Conflict)?;
        let protected_state = checkpoint
            .protected_state
            .as_ref()
            .ok_or(AiError::Conflict)?;
        if checkpoint.run_id != lease.run_id().0
            || checkpoint.attempt_id != lease.attempt_id()
            || checkpoint.lease_generation != lease.lease_generation()
            || checkpoint.checkpoint_kind != "provider_turn_persisted"
            || checkpoint.assistant_message_id.is_some()
        {
            return Err(AiError::Conflict);
        }
        enforce_size(protected_state, self.limits.maximum_state_bytes)?;
        let reservation = AiBudgetReservationRecord::find_by_id(
            self.run_service.custody_database(),
            &budget_reservation_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        if !checkpoint_budget_matches(
            &reservation,
            lease,
            checkpoint.attempt_id,
            checkpoint.lease_generation,
            &scope,
            &principal_reference_kind(lease.principal_reference()),
            &reservation.provider_kind,
            &reservation.provider_model,
        ) {
            return Err(AiError::Conflict);
        }
        let expected_hash = coordinator_checkpoint_hash(
            crate::AiRunId(checkpoint.run_id),
            checkpoint.attempt_id,
            checkpoint.lease_generation,
            checkpoint.id,
            &checkpoint.checkpoint_kind,
            &reservation.provider_kind,
            &reservation.provider_model,
            Some(provider_response_id),
            budget_reservation_id,
            protected_state,
        )?;
        if checkpoint.checkpoint_hash != expected_hash {
            return Err(AiError::Conflict);
        }
        let opened = self
            .open(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_run_checkpoints".to_owned(),
                    row_id: checkpoint_id.to_string(),
                    field: "protected_state".to_owned(),
                    scope: scope.clone(),
                },
                protected_state,
            )
            .await?;
        enforce_size(&opened, self.limits.maximum_state_bytes)?;
        let provider_result_value = opened
            .get("providerResult")
            .cloned()
            .ok_or(AiError::Conflict)?;
        let payload: CoordinatorCheckpointPayload =
            serde_json::from_value(opened).map_err(|_| AiError::PersistenceFailed)?;
        if payload.format_version != 2
            || payload.checkpoint_kind != "provider_turn_persisted"
            || payload.scope != scope
            || payload.rule_fingerprint.len() != 64
            || payload.provider_turns == 0
            || payload.total_tool_calls == 0
            || !payload.completed_tools.is_empty()
            || payload.continuation.is_some()
            || !valid_reference(&payload.correlation_id)
            || payload.rule_usage.provider_calls() != u64::from(payload.provider_turns)
            || payload.rule_usage.steps()
                != u64::from(
                    payload
                        .total_tool_calls
                        .checked_sub(1)
                        .ok_or(AiError::Conflict)?,
                )
                .saturating_add(u64::from(payload.provider_turns))
        {
            return Err(AiError::Conflict);
        }
        let provider = payload.provider_result;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        if !(1..=2).contains(&provider.format_version)
            || provider.session_id != lease.session_id().0
            || provider.run_id != lease.run_id().0
            || provider.attempt_id != lease.attempt_id()
            || provider.lease_generation != lease.lease_generation()
            || provider.provider_kind.as_str() != reservation.provider_kind
            || provider.provider_model != reservation.provider_model
            || provider.reasoning_effort.as_str() != reservation.reasoning_effort
            || provider.provider_response_id.as_deref() != Some(provider_response_id)
            || provider.budget_reservation_id != budget_reservation_id
            || provider.tool_calls.len() != 1
            || provider
                .previous_response_id
                .as_deref()
                .is_some_and(|value| !valid_reference(value))
            || !valid_reference(&provider_tool.call_id)
            || provider_tool.tool_id.trim().is_empty()
            || provider_tool.tool_fingerprint.len() != 64
        {
            return Err(AiError::Conflict);
        }
        let route = AiToolResultEgressRoute::from_checkpoint_value(payload.result_egress_route)?;
        let call = AiToolCallRecord::find_by_id(
            self.run_service.custody_database(),
            &claim.tool_call_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        let approval = AiApprovalRecord::find_by_id(
            self.run_service.custody_database(),
            &claim.approval_id().0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        let expected_turn_index = i64::from(
            payload
                .provider_turns
                .checked_sub(1)
                .ok_or(AiError::Conflict)?,
        );
        let now = self.clock.now().unix_timestamp();
        if call.run_id != lease.run_id().0
            || call.lease_generation != lease.lease_generation()
            || call.provider_call_id != provider_tool.call_id
            || call.provider_kind.as_deref() != Some(reservation.provider_kind.as_str())
            || call.provider_model.as_deref() != Some(reservation.provider_model.as_str())
            || call.provider_response_id.as_deref() != Some(provider_response_id)
            || call.budget_reservation_id != Some(budget_reservation_id)
            || call.provider_turn_index != expected_turn_index
            || call.tool_call_index != 0
            || call.tool_id != provider_tool.tool_id
            || call.tool_fingerprint != provider_tool.tool_fingerprint
            || call.argument_hash != canonical_json_hash(&provider_tool.arguments)?
            || !matches!(
                call.risk.as_str(),
                "low_risk_write" | "non_idempotent_write" | "high_impact"
            )
            || call.state != ToolCallState::WaitingApproval.as_str()
            || call.approval_id != Some(approval.id)
            || call.completed_at.is_some()
            || call.protected_result.is_some()
            || approval.id != claim.approval_id().0
            || approval.tool_call_id != call.id
            || approval.session_id != lease.session_id().0
            || approval.argument_hash != call.argument_hash
            || approval.tool_fingerprint != call.tool_fingerprint
            || approval.state != "resume_claimed"
            || approval.maximum_uses != 1
            || approval.consumed_uses != 0
            || approval.consumed_at.is_some()
            || approval.decided_at.is_none()
            || approval
                .approver_subject
                .as_deref()
                .is_none_or(str::is_empty)
            || approval.expires_at <= now
            || approval.principal_reference_fingerprint
                != crate::AiApprovalBinding::principal_fingerprint(lease.principal_reference())
        {
            return Err(AiError::Conflict);
        }
        let rules = self.rule_resolver.resolve_rules(lease, &scope).await?;
        if rules.rules().fingerprint() != payload.rule_fingerprint
            || rules.rules().constrain_tool(
                &provider_tool.tool_fingerprint,
                crate::ToolMaturity::SupervisedWrite,
                crate::AiApprovalRule::OneShot,
            ) != Some(crate::AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let rule_usage = payload.rule_usage.accept_tool_calls(1, &rules)?;
        let (current, current_policy) = self.current_policy(lease, &scope).await?;
        let final_rules = self.rule_resolver.resolve_rules(lease, &scope).await?;
        if current_policy != policy
            || principal.reference() != lease.principal_reference()
            || current.reference() != lease.principal_reference()
            || final_rules.rules().fingerprint() != payload.rule_fingerprint
            || rule_usage.validate(&final_rules).is_err()
            || final_rules.rules().constrain_tool(
                &provider_tool.tool_fingerprint,
                crate::ToolMaturity::SupervisedWrite,
                crate::AiApprovalRule::OneShot,
            ) != Some(crate::AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(AiAdoptedSupervisedProviderTurn {
            checkpoint_id,
            approval_id: claim.approval_id(),
            tool_call_id: claim.tool_call_id(),
            provider_turns: payload.provider_turns,
            total_tool_calls: payload.total_tool_calls,
            scope,
            correlation_id: payload.correlation_id,
            result_egress_route: route,
            provider_result: provider,
            provider_result_value,
            pending_continuation: crate::ModelContinuation::ProviderResponse {
                response_id: provider_response_id.to_owned(),
            },
            rule_fingerprint: payload.rule_fingerprint,
            rule_usage,
            native: None,
            native_source_checkpoint_id: None,
        })
    }

    /// Protects the exact result of one adopted, approved supervised mutation.
    ///
    /// The resulting checkpoint remains linked to the current running fence
    /// and contains the exact provider-retained continuation, protected tool
    /// result, egress manifest, approval-bound tool identity, current rule
    /// fingerprint, and cumulative usage. This method does not authorize the
    /// next provider request and does not make cross-generation adoption
    /// replay-safe by itself.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale fencing/checkpoint linkage, swapped or
    /// non-model-visible tool results, changed current authority/rules,
    /// invalid egress evidence, protection failure, or persistence ambiguity.
    pub async fn persist_supervised_tool_batch(
        &self,
        adopted: AiAdoptedSupervisedProviderTurn,
        completed: &AiPersistedApplicationToolCall,
    ) -> Result<AiProtectedSupervisedToolBatch, AiError> {
        if adopted.native.is_some() {
            return Err(AiError::Conflict);
        }
        let lease = completed.lease();
        if lease.state() != crate::AiRunState::Running
            || lease.latest_checkpoint_id() != Some(adopted.checkpoint_id)
            || completed.id() != adopted.tool_call_id
        {
            return Err(AiError::Conflict);
        }
        let provider_tool = adopted
            .provider_result
            .tool_calls
            .first()
            .filter(|_| adopted.provider_result.tool_calls.len() == 1)
            .ok_or(AiError::Conflict)?;
        let manifest = completed
            .egress_manifest()
            .filter(|manifest| {
                adopted.result_egress_route.matches_manifest(
                    manifest,
                    lease,
                    &adopted.scope,
                    adopted.provider_result.provider_kind.as_str(),
                    &adopted.provider_result.provider_model,
                ) && manifest.sources.len() == 1
                    && manifest.sources[0].kind == "application_tool_result"
                    && crate::tool_media::source_call_hint(&manifest.sources[0].reference)
                        == Some(completed.id().0)
            })
            .ok_or(AiError::EgressDenied)?;
        if completed.provider_call_id() != provider_tool.call_id {
            return Err(AiError::Conflict);
        }
        let approval = AiApprovalRecord::find_by_id(
            self.run_service.custody_database(),
            &adopted.approval_id.0,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        if approval.tool_call_id != completed.id().0
            || approval.session_id != lease.session_id().0
            || approval.argument_hash != canonical_json_hash(&provider_tool.arguments)?
            || approval.tool_fingerprint != provider_tool.tool_fingerprint
            || approval.state != "consumed"
            || approval.maximum_uses != 1
            || approval.consumed_uses != 1
            || approval.consumed_at.is_none()
            || approval.binding_hash.len() != 64
            || approval.action_preview_hash.len() != 64
            || approval.policy_version.trim().is_empty()
            || approval.authorization_state_digest.trim().is_empty()
        {
            return Err(AiError::Conflict);
        }
        let continuation = crate::AiAgentContinuation::from_persisted_results(
            adopted.pending_continuation.clone(),
            adopted.provider_result.reasoning_effort,
            std::slice::from_ref(completed),
            Vec::new(),
        )?;
        let protected_tool = completed.checkpoint_value().ok_or(AiError::EgressDenied)?;
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, &adopted.scope)?;
        let (principal, policy) = self.current_policy(lease, &adopted.scope).await?;
        let rules = self
            .rule_resolver
            .resolve_rules(lease, &adopted.scope)
            .await?;
        if rules.rules().fingerprint() != adopted.rule_fingerprint
            || adopted.rule_usage.validate(&rules).is_err()
            || rules.rules().constrain_tool(
                &provider_tool.tool_fingerprint,
                crate::ToolMaturity::SupervisedWrite,
                crate::AiApprovalRule::OneShot,
            ) != Some(crate::AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let checkpoint_id = Uuid::new_v4();
        let payload = json!({
            "formatVersion": 2,
            "checkpointKind": "supervised_tool_batch_persisted",
            "providerTurns": adopted.provider_turns,
            "totalToolCalls": adopted.total_tool_calls,
            "scope": adopted.scope,
            "ruleFingerprint": adopted.rule_fingerprint,
            "ruleUsage": adopted.rule_usage,
            "correlationId": adopted.correlation_id,
            "resultEgressRoute": adopted.result_egress_route.checkpoint_value(),
            "providerResult": adopted.provider_result_value,
            "completedTools": [protected_tool],
            "continuation": continuation.checkpoint_value(),
            "approvalId": adopted.approval_id.0,
            "approvalBindingHash": approval.binding_hash,
            "approvalActionPreviewHash": approval.action_preview_hash,
            "approvalPolicyVersion": approval.policy_version,
            "approvalAuthorizationStateDigest": approval.authorization_state_digest,
        });
        enforce_size(&payload, self.limits.maximum_state_bytes)?;
        let protected_state = self
            .protect(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_run_checkpoints".to_owned(),
                    row_id: checkpoint_id.to_string(),
                    field: "protected_state".to_owned(),
                    scope: adopted.scope.clone(),
                },
                payload,
            )
            .await?;
        enforce_size(&protected_state, self.limits.maximum_state_bytes)?;
        let (current, current_policy) = self.current_policy(lease, &adopted.scope).await?;
        let final_rules = self
            .rule_resolver
            .resolve_rules(lease, &adopted.scope)
            .await?;
        if current_policy != policy
            || principal.reference() != lease.principal_reference()
            || current.reference() != lease.principal_reference()
            || final_rules.rules().fingerprint() != adopted.rule_fingerprint
            || adopted.rule_usage.validate(&final_rules).is_err()
            || final_rules.rules().constrain_tool(
                &provider_tool.tool_fingerprint,
                crate::ToolMaturity::SupervisedWrite,
                crate::AiApprovalRule::OneShot,
            ) != Some(crate::AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let provider_response_id = adopted
            .provider_result
            .provider_response_id
            .as_deref()
            .ok_or(AiError::Conflict)?;
        let checkpoint_hash = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            checkpoint_id,
            "supervised_tool_batch_persisted",
            adopted.provider_result.provider_kind.as_str(),
            &adopted.provider_result.provider_model,
            Some(provider_response_id),
            adopted.provider_result.budget_reservation_id,
            &protected_state,
        )?;
        let renewed = self
            .run_service
            .append_coordinator_checkpoint(
                lease,
                PreparedCoordinatorCheckpoint {
                    native_binding: None,
                    id: checkpoint_id,
                    checkpoint_kind: "supervised_tool_batch_persisted".to_owned(),
                    provider_kind: adopted.provider_result.provider_kind.as_str().to_owned(),
                    provider_model: adopted.provider_result.provider_model.clone(),
                    provider_response_id: Some(provider_response_id.to_owned()),
                    retained_response_profile: None,
                    budget_reservation_id: adopted.provider_result.budget_reservation_id,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: vec![PreparedCoordinatorCheckpointTool {
                        id: completed.id().0,
                        provider_call_id: provider_tool.call_id.clone(),
                        tool_id: provider_tool.tool_id.clone(),
                        result_egress_manifest_hash: manifest.stable_hash(),
                    }],
                },
            )
            .await?;
        Ok(AiProtectedSupervisedToolBatch {
            checkpoint_id,
            tool_call_id: completed.id(),
            lease: renewed,
            provider_turns: adopted.provider_turns,
            total_tool_calls: adopted.total_tool_calls,
            scope: adopted.scope,
            rule_fingerprint: adopted.rule_fingerprint,
            rule_usage: adopted.rule_usage,
        })
    }

    /// Reopens the linked completed supervised batch under the current fence.
    ///
    /// This operation never executes the consequential resolver. It validates
    /// the old generation's protected provider/tool/approval/egress evidence
    /// and returns an opaque provider-retained continuation proof only after
    /// fresh principal, scope, protection-policy, and hierarchical-rule
    /// checks. A later coordinator must consume the checkpoint atomically
    /// before any provider transport.
    ///
    /// # Errors
    ///
    /// Returns a safe error for a non-running or stale lease, a non-supervised
    /// linked checkpoint, malformed/tampered protected state, an unproven
    /// consumed approval or tool result, changed current authority/rules, or
    /// persistence ambiguity.
    pub async fn adopt_supervised_tool_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
        if lease.state() != crate::AiRunState::Running {
            return Err(AiError::Conflict);
        }
        match lease.latest_checkpoint_id() {
            Some(checkpoint_id) => self.adopt_supervised(lease, checkpoint_id).await.map(Some),
            None => Ok(None),
        }
    }

    /// Atomically consumes one adopted supervised checkpoint before provider
    /// transport.
    ///
    /// Consumption clears only the current run's exact latest-checkpoint link;
    /// it never deletes audit history and grants no provider, budget, egress,
    /// mutation, or resolver authority.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the proof remains linked to the exact
    /// current running lease and can be cleared through its row-version fence.
    pub async fn consume_supervised_before_provider(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.run_service
            .consume_adoption_checkpoint(
                lease,
                adopted.checkpoint_id,
                if adopted.native {
                    native::OUTCOME_KIND
                } else {
                    "supervised_tool_batch_persisted"
                },
            )
            .await
    }

    /// Reopens one exact completed automatic-mutation result under current
    /// authority without replaying its non-idempotent resolver.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the latest checkpoint is the exact
    /// automatic-mutation kind and every provider, tool, result, egress,
    /// principal, rule, and lease binding remains valid.
    pub async fn adopt_automatic_mutation_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedAutomaticMutationBatch>, AiError> {
        match lease.latest_checkpoint_id() {
            Some(checkpoint_id) => self
                .adopt(
                    lease,
                    checkpoint_id,
                    CompletedToolCheckpointClass::AutomaticMutation,
                )
                .await
                .map(AiAdoptedAutomaticMutationBatch::new)
                .map(Some),
            None => Ok(None),
        }
    }

    /// Selects the exact durable classified-mutation checkpoint kind and then
    /// applies that kind's closed validation contract.
    ///
    /// # Errors
    ///
    /// Returns a safe error for missing, unknown, mismatched, malformed, or
    /// unauthorized checkpoint state. A failed proof is never retried as a
    /// different checkpoint class.
    pub async fn adopt_classified_mutation_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedClassifiedMutationBatch>, AiError> {
        let Some(checkpoint_id) = lease.latest_checkpoint_id() else {
            return Ok(None);
        };
        let checkpoint =
            AiRunCheckpointRecord::find_by_id(self.run_service.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if checkpoint.run_id != lease.run_id().0 {
            return Err(AiError::Conflict);
        }
        match checkpoint.checkpoint_kind.as_str() {
            // Terminal native effects are evidence only, never executable continuation work.
            crate::orm_runs::native_checkpoints::COMPLETED_KIND => Err(AiError::Conflict),
            "supervised_tool_batch_persisted" | native::OUTCOME_KIND => self
                .adopt_supervised_tool_batch(lease)
                .await
                .map(|adopted| adopted.map(AiAdoptedClassifiedMutationBatch::Supervised)),
            "automatic_mutation_batch_persisted" => self
                .adopt_automatic_mutation_batch(lease)
                .await
                .map(|adopted| adopted.map(AiAdoptedClassifiedMutationBatch::Automatic)),
            _ => Err(AiError::Conflict),
        }
    }

    /// Atomically consumes an adopted automatic-mutation checkpoint before
    /// any provider continuation.
    ///
    /// # Errors
    ///
    /// Returns a safe error unless the exact checkpoint remains current under
    /// the running lease's row-version fence.
    pub async fn consume_automatic_mutation_before_provider(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiRunLease, AiError> {
        self.run_service
            .consume_adoption_checkpoint(
                lease,
                adopted.checkpoint_id(),
                CompletedToolCheckpointClass::AutomaticMutation.checkpoint_kind(),
            )
            .await
    }

    async fn adopt_supervised(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiAdoptedSupervisedToolBatch, AiError> {
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let scope = AiScope {
            kind: session.scope_kind.clone(),
            id: session.scope_id.clone(),
            tenant_id: session.tenant_id.clone(),
        };
        validate_session_binding(&session, lease, &scope)?;
        let (principal, policy) = self.current_policy(lease, &scope).await?;
        let principal_kind = principal_reference_kind(lease.principal_reference());
        let checkpoint =
            AiRunCheckpointRecord::find_by_id(self.run_service.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if checkpoint.checkpoint_kind == native::OUTCOME_KIND {
            return self.adopt_native_outcome(lease, checkpoint_id).await;
        }
        let provider_response_id = checkpoint
            .provider_response_id
            .as_deref()
            .filter(|value| valid_reference(value))
            .ok_or(AiError::Conflict)?;
        let budget_reservation_id = checkpoint.budget_reservation_id.ok_or(AiError::Conflict)?;
        let protected_state = checkpoint
            .protected_state
            .as_ref()
            .ok_or(AiError::Conflict)?;
        if checkpoint.run_id != lease.run_id().0
            || checkpoint.checkpoint_kind != "supervised_tool_batch_persisted"
            || checkpoint.assistant_message_id.is_some()
            || checkpoint.lease_generation <= 0
            || checkpoint.lease_generation > lease.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        enforce_size(protected_state, self.limits.maximum_state_bytes)?;
        let reservation = AiBudgetReservationRecord::find_by_id(
            self.run_service.custody_database(),
            &budget_reservation_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        if !checkpoint_budget_matches(
            &reservation,
            lease,
            checkpoint.attempt_id,
            checkpoint.lease_generation,
            &scope,
            &principal_kind,
            &reservation.provider_kind,
            &reservation.provider_model,
        ) {
            return Err(AiError::Conflict);
        }
        let expected_hash = coordinator_checkpoint_hash(
            crate::AiRunId(checkpoint.run_id),
            checkpoint.attempt_id,
            checkpoint.lease_generation,
            checkpoint.id,
            &checkpoint.checkpoint_kind,
            &reservation.provider_kind,
            &reservation.provider_model,
            Some(provider_response_id),
            budget_reservation_id,
            protected_state,
        )?;
        if checkpoint.checkpoint_hash != expected_hash {
            return Err(AiError::Conflict);
        }
        let opened = self
            .open(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_run_checkpoints".to_owned(),
                    row_id: checkpoint_id.to_string(),
                    field: "protected_state".to_owned(),
                    scope: scope.clone(),
                },
                protected_state,
            )
            .await?;
        enforce_size(&opened, self.limits.maximum_state_bytes)?;
        let payload: SupervisedCoordinatorCheckpointPayload =
            serde_json::from_value(opened).map_err(|_| AiError::PersistenceFailed)?;
        if payload.format_version != 2
            || payload.checkpoint_kind != "supervised_tool_batch_persisted"
            || payload.scope != scope
            || payload.rule_fingerprint.len() != 64
            || payload.provider_turns == 0
            || payload.total_tool_calls == 0
            || payload.completed_tools.len() != 1
            || !valid_reference(&payload.correlation_id)
            || payload.approval_binding_hash.len() != 64
            || payload.approval_action_preview_hash.len() != 64
            || payload.approval_policy_version.trim().is_empty()
            || payload
                .approval_authorization_state_digest
                .trim()
                .is_empty()
            || payload.rule_usage.provider_calls() != u64::from(payload.provider_turns)
            || payload.rule_usage.steps()
                != u64::from(payload.provider_turns)
                    .saturating_add(u64::from(payload.total_tool_calls))
        {
            return Err(AiError::Conflict);
        }
        let provider = &payload.provider_result;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        if !(1..=2).contains(&provider.format_version)
            || provider.session_id != lease.session_id().0
            || provider.run_id != lease.run_id().0
            || provider.attempt_id != checkpoint.attempt_id
            || provider.lease_generation != checkpoint.lease_generation
            || provider.provider_kind.as_str() != reservation.provider_kind
            || provider.provider_model != reservation.provider_model
            || provider.reasoning_effort.as_str() != reservation.reasoning_effort
            || provider.provider_response_id.as_deref() != Some(provider_response_id)
            || provider.budget_reservation_id != budget_reservation_id
            || provider.tool_calls.len() != 1
            || provider
                .previous_response_id
                .as_deref()
                .is_some_and(|value| !valid_reference(value))
            || !valid_reference(&provider_tool.call_id)
            || provider_tool.tool_id.trim().is_empty()
            || provider_tool.tool_fingerprint.len() != 64
        {
            return Err(AiError::Conflict);
        }
        let route = AiToolResultEgressRoute::from_checkpoint_value(payload.result_egress_route)?;
        let continuation = AiAgentContinuation::from_checkpoint_value(payload.continuation)?;
        let tool = payload.completed_tools.first().ok_or(AiError::Conflict)?;
        let input = continuation.input().first().ok_or(AiError::Conflict)?;
        let transfer = continuation.transfers().first().ok_or(AiError::Conflict)?;
        let ModelInputBlock::ToolResult {
            call_id,
            tool_id,
            output,
        } = input
        else {
            return Err(AiError::Conflict);
        };
        if continuation.provider_response_id() != Some(provider_response_id)
            || continuation.input().len() != 1
            || continuation.transfers().len() != 1
            || !continuation.replay_transfers().is_empty()
            || continuation.stateless_evidence()?.is_some()
            || tool.provider_call_id != provider_tool.call_id
            || tool.model_input != *input
            || tool.egress_manifest != *transfer
            || call_id != &provider_tool.call_id
            || tool_id != &provider_tool.tool_id
            || !route.matches_manifest(
                transfer,
                lease,
                &scope,
                &reservation.provider_kind,
                &reservation.provider_model,
            )
            || transfer.sources.len() != 1
            || transfer.sources[0].kind != "application_tool_result"
            || crate::tool_media::source_call_hint(&transfer.sources[0].reference) != Some(tool.id)
        {
            return Err(AiError::EgressDenied);
        }
        let call = AiToolCallRecord::find_by_id(self.run_service.custody_database(), &tool.id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if transfer.sources[0].reference
            != self
                .expected_application_source(lease, &scope, &call, output)
                .await?
        {
            return Err(AiError::EgressDenied);
        }
        let step = AiRunStepRecord::find_by_id(self.run_service.custody_database(), &tool.id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let approval =
            AiApprovalRecord::find_by_id(self.run_service.custody_database(), &payload.approval_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let manifest_hash = transfer.stable_hash();
        let classification = classification_value(transfer.maximum_classification());
        let expected_turn_index = i64::from(
            payload
                .provider_turns
                .checked_sub(1)
                .ok_or(AiError::Conflict)?,
        );
        if call.run_id != lease.run_id().0
            || call.lease_generation != checkpoint.lease_generation
            || call.provider_call_id != provider_tool.call_id
            || call.provider_kind.as_deref() != Some(reservation.provider_kind.as_str())
            || call.provider_model.as_deref() != Some(reservation.provider_model.as_str())
            || call.provider_response_id.as_deref() != Some(provider_response_id)
            || call.budget_reservation_id != Some(budget_reservation_id)
            || call.provider_turn_index != expected_turn_index
            || call.tool_call_index != 0
            || call.tool_id != provider_tool.tool_id
            || call.tool_fingerprint != provider_tool.tool_fingerprint
            || call.argument_hash != canonical_json_hash(&provider_tool.arguments)?
            || !matches!(
                call.risk.as_str(),
                "low_risk_write" | "non_idempotent_write" | "high_impact"
            )
            || call.approval_id != Some(payload.approval_id)
            || call.state != tool.state
            || !matches!(call.state.as_str(), "completed" | "execution_failed")
            || call.result_egress_manifest_hash.as_deref() != Some(manifest_hash.as_str())
            || call.result_egress_decision_id.is_none()
            || call.authorization_code.is_none()
            || call.disclosure_schema_fingerprint.is_none()
            || call.result_classification.as_deref() != Some(classification)
            || (call.state == "completed"
                && (call.authorization_policy_version.is_none()
                    || call.authorization_state_digest.is_none()))
            || call.completed_at.is_none()
            || call.correlation_id.as_deref() != Some(payload.correlation_id.as_str())
            || step.run_id != lease.run_id().0
            || step.lease_generation != checkpoint.lease_generation
            || step.state != call.state
            || step.finished_at.is_none()
            || approval.tool_call_id != call.id
            || approval.session_id != lease.session_id().0
            || approval.argument_hash != call.argument_hash
            || approval.tool_fingerprint != call.tool_fingerprint
            || approval.state != "consumed"
            || approval.maximum_uses != 1
            || approval.consumed_uses != 1
            || approval.consumed_at.is_none()
            || approval.decided_at.is_none()
            || approval
                .approver_subject
                .as_deref()
                .is_none_or(str::is_empty)
            || approval.binding_hash.len() != 64
            || approval.action_preview_hash.len() != 64
            || approval.policy_version.trim().is_empty()
            || approval.authorization_state_digest.trim().is_empty()
            || approval.binding_hash != payload.approval_binding_hash
            || approval.action_preview_hash != payload.approval_action_preview_hash
            || approval.policy_version != payload.approval_policy_version
            || approval.authorization_state_digest != payload.approval_authorization_state_digest
            || call.authorization_policy_version.as_deref()
                != Some(approval.policy_version.as_str())
            || call.authorization_state_digest.as_deref()
                != Some(approval.authorization_state_digest.as_str())
            || approval.principal_reference_fingerprint
                != crate::AiApprovalBinding::principal_fingerprint(lease.principal_reference())
        {
            return Err(AiError::Conflict);
        }
        let arguments = self
            .open(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_tool_calls".to_owned(),
                    row_id: tool.id.to_string(),
                    field: "protected_arguments".to_owned(),
                    scope: scope.clone(),
                },
                call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
            )
            .await?;
        let result = self
            .open(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_tool_calls".to_owned(),
                    row_id: tool.id.to_string(),
                    field: "protected_result".to_owned(),
                    scope: scope.clone(),
                },
                call.protected_result.as_ref().ok_or(AiError::Conflict)?,
            )
            .await?;
        let resources = self
            .open(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_approvals".to_owned(),
                    row_id: approval.id.to_string(),
                    field: "protected_resource_bindings".to_owned(),
                    scope: scope.clone(),
                },
                approval
                    .protected_resource_bindings
                    .as_ref()
                    .ok_or(AiError::Conflict)?,
            )
            .await?;
        let mut resources: Vec<crate::AiApprovalResourceBinding> =
            serde_json::from_value(resources).map_err(|_| AiError::PersistenceFailed)?;
        let preview_value = self
            .open(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_approvals".to_owned(),
                    row_id: approval.id.to_string(),
                    field: "protected_action_preview".to_owned(),
                    scope: scope.clone(),
                },
                approval
                    .protected_action_preview
                    .as_ref()
                    .ok_or(AiError::Conflict)?,
            )
            .await?;
        let preview: crate::AiCanonicalActionPreview =
            serde_json::from_value(preview_value).map_err(|_| AiError::PersistenceFailed)?;
        resources.sort();
        let mut preview_targets = preview.targets.clone();
        preview_targets.sort();
        if arguments != provider_tool.arguments
            || result != *output
            || preview.stable_hash() != approval.action_preview_hash
            || resources != preview_targets
        {
            return Err(AiError::Conflict);
        }
        let decision_id = call.result_egress_decision_id.ok_or(AiError::Conflict)?;
        let event =
            AiEgressEventRecord::find_by_id(self.run_service.custody_database(), &decision_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        if event.run_id != Some(lease.run_id().0)
            || event.principal_subject != lease.principal_reference().subject
            || event.scope_kind != scope.kind
            || event.scope_id != scope.id
            || event.manifest_hash != manifest_hash
            || event.destination != transfer.destination
            || event.capability != "tool_result"
            || event.classification != classification
            || event.outcome != "allow"
            || u64::try_from(event.estimated_bytes).ok() != Some(transfer.estimated_bytes)
            || u64::try_from(event.estimated_tokens).ok() != Some(transfer.estimated_tokens)
        {
            return Err(AiError::EgressDenied);
        }
        let rules = self.rule_resolver.resolve_rules(lease, &scope).await?;
        if rules.rules().fingerprint() != payload.rule_fingerprint
            || payload.rule_usage.validate(&rules).is_err()
            || rules.rules().constrain_tool(
                &provider_tool.tool_fingerprint,
                crate::ToolMaturity::SupervisedWrite,
                crate::AiApprovalRule::OneShot,
            ) != Some(crate::AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let (current, current_policy) = self.current_policy(lease, &scope).await?;
        let final_rules = self.rule_resolver.resolve_rules(lease, &scope).await?;
        if current_policy != policy
            || principal.reference() != lease.principal_reference()
            || current.reference() != lease.principal_reference()
            || final_rules.rules().fingerprint() != payload.rule_fingerprint
            || payload.rule_usage.validate(&final_rules).is_err()
            || final_rules.rules().constrain_tool(
                &provider_tool.tool_fingerprint,
                crate::ToolMaturity::SupervisedWrite,
                crate::AiApprovalRule::OneShot,
            ) != Some(crate::AiApprovalRule::OneShot)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        Ok(AiAdoptedSupervisedToolBatch {
            checkpoint_id,
            approval_id: crate::AiApprovalId(approval.id),
            tool_call_id: crate::AiToolCallId(call.id),
            provider_turns: payload.provider_turns,
            total_tool_calls: payload.total_tool_calls,
            scope,
            continuation,
            rule_fingerprint: payload.rule_fingerprint,
            rule_usage: payload.rule_usage,
            native: false,
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn persist(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
        checkpoint_kind: &str,
        completed_tools: &[AiPersistedApplicationToolCall],
        continuation: Option<&AiAgentContinuation>,
    ) -> Result<AiRunLease, AiError> {
        route.validate()?;
        if result.session_id() != lease.session_id()
            || result.run_id() != lease.run_id()
            || result.attempt_id() != lease.attempt_id()
            || result.lease_generation() != lease.lease_generation()
            || provider_turns == 0
            || total_tool_calls < u32::try_from(result.tool_calls().len()).unwrap_or(u32::MAX)
            || !valid_reference(correlation_id)
            || scope.kind.trim().is_empty()
            || scope.id.trim().is_empty()
            || rules.target_scope() != scope
            || rule_usage.provider_calls() != u64::from(provider_turns)
        {
            return Err(AiError::Conflict);
        }
        let completed_class = match checkpoint_kind {
            "tool_batch_persisted" => Some(CompletedToolCheckpointClass::ReadOnly),
            "automatic_mutation_batch_persisted" => {
                Some(CompletedToolCheckpointClass::AutomaticMutation)
            }
            _ => None,
        };
        let completed_native =
            if checkpoint_kind == crate::orm_runs::native_checkpoints::COMPLETED_KIND {
                Some(
                    self.validate_completed_native_turn(
                        lease,
                        result,
                        scope,
                        route,
                        rules,
                        provider_turns,
                    )
                    .await?,
                )
            } else {
                None
            };
        let completed_tool_count = match checkpoint_kind {
            crate::orm_runs::native_checkpoints::COMPLETED_KIND
                if !completed_tools.is_empty()
                    && continuation.is_none()
                    && completed_tools.len() == result.tool_calls().len() =>
            {
                total_tool_calls
            }
            "provider_turn_persisted" if completed_tools.is_empty() && continuation.is_none() => {
                total_tool_calls
                    .checked_sub(u32::try_from(result.tool_calls().len()).unwrap_or(u32::MAX))
                    .ok_or(AiError::Conflict)?
            }
            "tool_batch_persisted" | "automatic_mutation_batch_persisted"
                if !completed_tools.is_empty()
                    && continuation.is_some()
                    && completed_tools.len() == result.tool_calls().len() =>
            {
                total_tool_calls
            }
            _ => return Err(AiError::Conflict),
        };
        if rule_usage.steps()
            != u64::from(provider_turns).saturating_add(u64::from(completed_tool_count))
        {
            return Err(AiError::Conflict);
        }

        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        validate_session_binding(&session, lease, scope)?;
        let (principal, policy) = self.current_policy(lease, scope).await?;
        let current_rules = self.rule_resolver.resolve_rules(lease, scope).await?;
        if current_rules.rules().fingerprint() != rules.fingerprint()
            || rule_usage.validate(&current_rules).is_err()
            || completed_class.is_some_and(|class| {
                let (maturity, approval) = class.rule_binding();
                result.tool_calls().iter().any(|tool| {
                    current_rules.rules().constrain_tool(
                        tool.tool_fingerprint(),
                        maturity,
                        approval,
                    ) != Some(approval)
                })
            })
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let checkpoint_id = Uuid::new_v4();
        let mut protected_tool_values = Vec::with_capacity(completed_tools.len());
        let mut prepared_tools = Vec::with_capacity(completed_tools.len());
        let mut unique_ids = BTreeSet::new();
        let mut unique_provider_calls = BTreeSet::new();
        let mut unique_manifest_hashes = BTreeSet::new();
        for (expected, persisted) in result.tool_calls().iter().zip(completed_tools) {
            let manifest = persisted
                .egress_manifest()
                .filter(|manifest| {
                    route.matches_manifest(
                        manifest,
                        lease,
                        scope,
                        result.provider_kind().as_str(),
                        result.provider_model(),
                    ) && manifest.sources.len() == 1
                        && manifest.sources[0].kind == "application_tool_result"
                        && crate::tool_media::source_call_hint(&manifest.sources[0].reference)
                            == Some(persisted.id().0)
                })
                .ok_or(AiError::EgressDenied)?;
            if persisted.provider_call_id() != expected.call_id()
                || persisted.model_input().is_none_or(|input| {
                    !matches!(input, crate::ModelInputBlock::ToolResult {
                        call_id,
                        tool_id,
                        ..
                    } if call_id == expected.call_id() && tool_id == expected.tool_id().as_str())
                })
                || !unique_ids.insert(persisted.id())
                || !unique_provider_calls.insert(persisted.provider_call_id())
                || !unique_manifest_hashes.insert(manifest.stable_hash())
            {
                return Err(AiError::Conflict);
            }
            if let Some(class) = completed_class {
                let call = AiToolCallRecord::find_by_id(
                    self.run_service.custody_database(),
                    &persisted.id().0,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
                if call.run_id != lease.run_id().0
                    || call.lease_generation != lease.lease_generation()
                    || call.provider_call_id != expected.call_id()
                    || call.tool_id != expected.tool_id().as_str()
                    || call.tool_fingerprint != expected.tool_fingerprint()
                    || call.risk != class.durable_risk()
                    || call.approval_id.is_some()
                    || !matches!(call.state.as_str(), "completed" | "execution_failed")
                    || call.completed_at.is_none()
                {
                    return Err(AiError::Conflict);
                }
            }
            protected_tool_values.push(persisted.checkpoint_value().ok_or(AiError::EgressDenied)?);
            prepared_tools.push(PreparedCoordinatorCheckpointTool {
                id: persisted.id().0,
                provider_call_id: expected.call_id().to_owned(),
                tool_id: expected.tool_id().as_str().to_owned(),
                result_egress_manifest_hash: manifest.stable_hash(),
            });
        }
        if let Some(continuation) = continuation {
            for transfer in continuation.replay_transfers() {
                if !route.matches_manifest(
                    transfer,
                    lease,
                    scope,
                    result.provider_kind().as_str(),
                    result.provider_model(),
                ) || replay_tool_source(transfer).is_none()
                    || !unique_manifest_hashes.insert(transfer.stable_hash())
                {
                    return Err(AiError::EgressDenied);
                }
            }
        }
        let mut payload = json!({
            "formatVersion": 2,
            "checkpointKind": checkpoint_kind,
            "providerTurns": provider_turns,
            "totalToolCalls": total_tool_calls,
            "scope": scope,
            "ruleFingerprint": rules.fingerprint(),
            "ruleUsage": rule_usage,
            "correlationId": correlation_id,
            "resultEgressRoute": route.checkpoint_value(),
            "providerResult": result.checkpoint_value(),
            "completedTools": protected_tool_values,
            "continuation": continuation.map(AiAgentContinuation::checkpoint_value),
        });
        if let Some(proof) = &completed_native {
            // Separate kind and ordered evidence are never adopted as pending calls.
            payload["nativeCompletedOutcomes"] = json!(proof.outcomes);
        }
        enforce_size(&payload, self.limits.maximum_state_bytes)?;
        let protected_state = self
            .protect(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_run_checkpoints".to_owned(),
                    row_id: checkpoint_id.to_string(),
                    field: "protected_state".to_owned(),
                    scope: scope.clone(),
                },
                payload,
            )
            .await?;
        enforce_size(&protected_state, self.limits.maximum_state_bytes)?;

        let (current, current_policy) = self.current_policy(lease, scope).await?;
        let final_rules = self.rule_resolver.resolve_rules(lease, scope).await?;
        if current_policy != policy
            || principal.reference() != lease.principal_reference()
            || current.reference() != lease.principal_reference()
            || final_rules.rules().fingerprint() != rules.fingerprint()
            || rule_usage.validate(&final_rules).is_err()
            || completed_class.is_some_and(|class| {
                let (maturity, approval) = class.rule_binding();
                result.tool_calls().iter().any(|tool| {
                    final_rules
                        .rules()
                        .constrain_tool(tool.tool_fingerprint(), maturity, approval)
                        != Some(approval)
                })
            })
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let checkpoint_hash = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            checkpoint_id,
            checkpoint_kind,
            result.provider_kind().as_str(),
            result.provider_model(),
            result.provider_response_id(),
            result.budget_reservation_id().0,
            &protected_state,
        )?;
        self.run_service
            .append_coordinator_checkpoint(
                lease,
                PreparedCoordinatorCheckpoint {
                    native_binding: completed_native.map(|proof| {
                        crate::orm_runs::PreparedNativeCheckpointBinding::Completed {
                            tool_versions: proof.tool_versions,
                        }
                    }),
                    id: checkpoint_id,
                    checkpoint_kind: checkpoint_kind.to_owned(),
                    provider_kind: result.provider_kind().as_str().to_owned(),
                    provider_model: result.provider_model().to_owned(),
                    provider_response_id: result.provider_response_id().map(str::to_owned),
                    retained_response_profile: result.retained_response_profile(),
                    budget_reservation_id: result.budget_reservation_id().0,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: prepared_tools,
                },
            )
            .await
    }

    async fn verify_replay_attempt(
        &self,
        lease: &AiRunLease,
        attempt_id: Uuid,
        generation: i64,
    ) -> Result<(), AiError> {
        let claim =
            AiRunAttemptRecord::find_by_id(self.run_service.custody_database(), &attempt_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
        if claim.run_id != lease.run_id().0 || claim.lease_generation != generation {
            return Err(AiError::Conflict);
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn validate_subscription_replay(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        policy: &AiContentProtectionPolicy,
        waiter: &AiSubscriptionWaiterRecord,
        checkpoint_generation: i64,
        call_id: &str,
        tool_id: &str,
        output: &serde_json::Value,
        transfer: &AiEgressManifest,
        withheld_hash: Option<&str>,
    ) -> Result<i64, AiError> {
        let adoptions =
            AiSubscriptionWaitAdoptionRecord::query(self.run_service.custody_database().pool())
                .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                    waiter_id: Some(UuidFilter {
                        eq: Some(waiter.id),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .limit(2)
                .fetch_all()
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?;
        let [adoption] = adoptions.as_slice() else {
            return Err(AiError::Conflict);
        };
        let delivery_attempt = adoption.claimed_attempt_id.ok_or(AiError::Conflict)?;
        let delivery_generation = adoption.claimed_lease_generation.ok_or(AiError::Conflict)?;
        if adoption.run_id != waiter.run_id
            || adoption.tool_call_id != waiter.tool_call_id
            || adoption.state != "consumed"
            || adoption.consumed_at.is_none()
            || delivery_generation <= waiter.source_lease_generation
            || delivery_generation > checkpoint_generation
        {
            return Err(AiError::Conflict);
        }
        self.verify_replay_attempt(lease, delivery_attempt, delivery_generation)
            .await?;
        let value = self
            .open(
                policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_subscription_wait_adoptions".to_owned(),
                    row_id: adoption.id.to_string(),
                    field: "protected_outcome".to_owned(),
                    scope: scope.clone(),
                },
                adoption
                    .protected_outcome
                    .as_ref()
                    .ok_or(AiError::Conflict)?,
            )
            .await?;
        if canonical_json_hash(&value)? != adoption.outcome_fingerprint {
            return Err(AiError::Conflict);
        }
        let mut original: crate::orm_subscription_waits::ProtectedWaitOutcome =
            serde_json::from_value(value).map_err(|_| AiError::PersistenceFailed)?;
        if original.waiter_id.0 != waiter.id
            || original.provider_call_id != call_id
            || original.tool_id != tool_id
        {
            return Err(AiError::Conflict);
        }
        original.egress_manifest.estimated_bytes = original.egress_manifest.estimated_bytes.max(
            crate::provider::tool_result_egress_bytes(call_id, tool_id, &original.output),
        );
        let matches = if let Some(hash) = withheld_hash {
            let original_bytes = original.output.to_string().len();
            hash == original.egress_manifest.stable_hash()
                && output.to_string().len() <= original_bytes
                && withheld_replay_manifest(&original.egress_manifest, call_id, tool_id, output)
                    .as_ref()
                    == Some(transfer)
        } else {
            &original.output == output && &original.egress_manifest == transfer
        };
        if !matches {
            return Err(AiError::EgressDenied);
        }
        Ok(delivery_generation)
    }

    async fn current_policy(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<(ResolvedPrincipal, AiContentProtectionPolicy), AiError> {
        let principal = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            lease.principal_reference(),
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        let now = self.clock.now();
        if principal.resolved_at() > now
            || now - principal.resolved_at() >= self.limits.maximum_principal_age
            || principal
                .reference()
                .expires_at
                .is_some_and(|expires_at| expires_at <= now)
        {
            return Err(AiError::ReauthorizationFailed);
        }
        if !self
            .access_policy
            .can_access_scope(principal.principal(), scope, AiSessionAction::Write)
            .await
            .is_allowed()
            || !self
                .access_policy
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
        let policy = self
            .protection_policy
            .resolve(principal.principal(), scope)
            .await?;
        if !policy.ready || policy.scope != *scope {
            return Err(AiError::RuntimeNotReady);
        }
        Ok((principal, policy))
    }

    async fn protect(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope = self
            .content_protector
            .protect(policy, &context, value)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })?;
        serde_json::to_value(envelope).map_err(|_| AiError::PersistenceFailed)
    }

    async fn open(
        &self,
        policy: &AiContentProtectionPolicy,
        context: ContentProtectionContext,
        value: &serde_json::Value,
    ) -> Result<serde_json::Value, AiError> {
        let envelope: ProtectedContentEnvelope =
            serde_json::from_value(value.clone()).map_err(|_| AiError::PersistenceFailed)?;
        self.content_protector
            .open(policy, &context, &envelope)
            .await
            .map_err(|error| match error {
                crate::ContentProtectionError::PolicyNotReady => AiError::RuntimeNotReady,
                _ => AiError::PersistenceFailed,
            })
    }

    async fn adopt(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
        class: CompletedToolCheckpointClass,
    ) -> Result<AiAdoptedReadOnlyToolBatch, AiError> {
        if lease.state() != crate::AiRunState::Running {
            return Err(AiError::Conflict);
        }
        let session =
            AiSessionRecord::find_by_id(self.run_service.custody_database(), &lease.session_id().0)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let scope = AiScope {
            kind: session.scope_kind.clone(),
            id: session.scope_id.clone(),
            tenant_id: session.tenant_id.clone(),
        };
        validate_session_binding(&session, lease, &scope)?;
        let (principal, policy) = self.current_policy(lease, &scope).await?;
        let principal_kind = principal_reference_kind(lease.principal_reference());
        let checkpoint =
            AiRunCheckpointRecord::find_by_id(self.run_service.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let provider_response_id = checkpoint.provider_response_id.as_deref();
        if provider_response_id.is_some_and(|value| !valid_reference(value)) {
            return Err(AiError::Conflict);
        }
        let budget_reservation_id = checkpoint.budget_reservation_id.ok_or(AiError::Conflict)?;
        let protected_state = checkpoint
            .protected_state
            .as_ref()
            .ok_or(AiError::Conflict)?;
        if checkpoint.run_id != lease.run_id().0
            || checkpoint.checkpoint_kind != class.checkpoint_kind()
            || checkpoint.assistant_message_id.is_some()
            || checkpoint.lease_generation <= 0
            || checkpoint.lease_generation > lease.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        enforce_size(protected_state, self.limits.maximum_state_bytes)?;
        let reservation = AiBudgetReservationRecord::find_by_id(
            self.run_service.custody_database(),
            &budget_reservation_id,
        )
        .await
        .map_err(|error| map_orm(OrmPublicError::from(error)))?
        .ok_or(AiError::NotFound)?;
        if !checkpoint_budget_matches(
            &reservation,
            lease,
            checkpoint.attempt_id,
            checkpoint.lease_generation,
            &scope,
            &principal_kind,
            &reservation.provider_kind,
            &reservation.provider_model,
        ) {
            return Err(AiError::Conflict);
        }
        let expected_hash = coordinator_checkpoint_hash(
            crate::AiRunId(checkpoint.run_id),
            checkpoint.attempt_id,
            checkpoint.lease_generation,
            checkpoint.id,
            &checkpoint.checkpoint_kind,
            &reservation.provider_kind,
            &reservation.provider_model,
            provider_response_id,
            budget_reservation_id,
            protected_state,
        )?;
        if checkpoint.checkpoint_hash != expected_hash {
            return Err(AiError::Conflict);
        }
        let opened = self
            .open(
                &policy,
                ContentProtectionContext {
                    entity: "graphql_orm_ai_run_checkpoints".to_owned(),
                    row_id: checkpoint_id.to_string(),
                    field: "protected_state".to_owned(),
                    scope: scope.clone(),
                },
                protected_state,
            )
            .await?;
        enforce_size(&opened, self.limits.maximum_state_bytes)?;
        let payload: CoordinatorCheckpointPayload =
            serde_json::from_value(opened).map_err(|_| AiError::PersistenceFailed)?;
        if payload.format_version != 2
            || payload.checkpoint_kind != class.checkpoint_kind()
            || payload.scope != scope
            || payload.rule_fingerprint.len() != 64
            || payload.rule_usage.provider_calls() != u64::from(payload.provider_turns)
            || payload.rule_usage.steps()
                != u64::from(payload.provider_turns)
                    .saturating_add(u64::from(payload.total_tool_calls))
            || !valid_reference(&payload.correlation_id)
            || payload.provider_turns == 0
            || payload.total_tool_calls == 0
            || payload.completed_tools.is_empty()
            || payload.completed_tools.len() > 4_096
            || payload.completed_tools.len() != payload.provider_result.tool_calls.len()
        {
            return Err(AiError::Conflict);
        }
        let provider = &payload.provider_result;
        if !(1..=2).contains(&provider.format_version)
            || provider.session_id != lease.session_id().0
            || provider.run_id != lease.run_id().0
            || provider.attempt_id != checkpoint.attempt_id
            || provider.lease_generation != checkpoint.lease_generation
            || provider.provider_kind.as_str() != reservation.provider_kind
            || provider.provider_model != reservation.provider_model
            || provider.reasoning_effort.as_str() != reservation.reasoning_effort
            || provider.provider_response_id.as_deref() != provider_response_id
            || provider.budget_reservation_id != budget_reservation_id
            || provider.tool_calls.is_empty()
            || provider
                .previous_response_id
                .as_deref()
                .is_some_and(|value| !valid_reference(value))
        {
            return Err(AiError::Conflict);
        }
        let route = AiToolResultEgressRoute::from_checkpoint_value(payload.result_egress_route)?;
        let continuation = AiAgentContinuation::from_checkpoint_value(
            payload.continuation.ok_or(AiError::Conflict)?,
        )?;
        let stateless_evidence = continuation.stateless_evidence()?;
        if continuation.provider_response_id() != provider_response_id
            || continuation.input().len() != payload.completed_tools.len()
            || continuation.transfers().len() != payload.completed_tools.len()
        {
            return Err(AiError::Conflict);
        }
        match (&stateless_evidence, provider_response_id) {
            (None, Some(_)) => {}
            (Some(evidence), None)
                if matches!(class, CompletedToolCheckpointClass::ReadOnly)
                    && provider.previous_response_id.is_none()
                    && evidence.provider_turns == payload.provider_turns
                    && u32::try_from(evidence.tools.len()).ok()
                        == Some(payload.total_tool_calls)
                    && evidence.current_tool_count == payload.completed_tools.len()
                    && evidence.tools.len()
                        == continuation
                            .replay_transfers()
                            .len()
                            .saturating_add(continuation.transfers().len()) => {}
            _ => return Err(AiError::Conflict),
        }
        let expected_turn_index = i64::from(
            payload
                .provider_turns
                .checked_sub(1)
                .ok_or(AiError::Conflict)?,
        );
        let mut durable_ids = BTreeSet::new();
        let mut provider_call_ids = BTreeSet::new();
        let mut historical_turn_budgets = BTreeMap::new();
        let mut unique_historical_budgets = BTreeSet::new();
        let current_stateless_evidence = stateless_evidence
            .as_ref()
            .map(|evidence| &evidence.tools[evidence.tools.len() - evidence.current_tool_count..]);
        for (index, (((tool, provider_tool), input), transfer)) in payload
            .completed_tools
            .iter()
            .zip(&provider.tool_calls)
            .zip(continuation.input())
            .zip(continuation.transfers())
            .enumerate()
        {
            if !durable_ids.insert(tool.id)
                || !provider_call_ids.insert(tool.provider_call_id.as_str())
                || tool.provider_call_id != provider_tool.call_id
                || tool.model_input != *input
                || tool.egress_manifest != *transfer
            {
                return Err(AiError::Conflict);
            }
            let ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            } = input
            else {
                return Err(AiError::Conflict);
            };
            if current_stateless_evidence.is_some_and(|evidence| {
                evidence.get(index).is_none_or(|item| {
                    item.call_id != provider_tool.call_id
                        || item.tool_id != provider_tool.tool_id
                        || provider_tool.provider_name.as_deref()
                            != Some(item.provider_name.as_str())
                        || item.tool_fingerprint != provider_tool.tool_fingerprint
                        || item.arguments != provider_tool.arguments
                        || item.output != *output
                })
            }) || call_id != &provider_tool.call_id
                || tool_id != &provider_tool.tool_id
                || !route.matches_manifest(
                    transfer,
                    lease,
                    &scope,
                    &reservation.provider_kind,
                    &reservation.provider_model,
                )
                || transfer.sources.len() != 1
                || transfer.sources[0].kind != "application_tool_result"
                || crate::tool_media::source_call_hint(&transfer.sources[0].reference)
                    != Some(tool.id)
            {
                return Err(AiError::EgressDenied);
            }
            let call = AiToolCallRecord::find_by_id(self.run_service.custody_database(), &tool.id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
            if transfer.sources[0].reference
                != self
                    .expected_application_source(lease, &scope, &call, output)
                    .await?
            {
                return Err(AiError::EgressDenied);
            }
            let step = AiRunStepRecord::find_by_id(self.run_service.custody_database(), &tool.id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
            let manifest_hash = transfer.stable_hash();
            let classification = classification_value(transfer.maximum_classification());
            if call.run_id != lease.run_id().0
                || call.lease_generation != checkpoint.lease_generation
                || call.provider_call_id != provider_tool.call_id
                || call.provider_kind.as_deref() != Some(reservation.provider_kind.as_str())
                || call.provider_model.as_deref() != Some(reservation.provider_model.as_str())
                || call.provider_response_id.as_deref() != provider_response_id
                || call.budget_reservation_id != Some(budget_reservation_id)
                || call.provider_turn_index != expected_turn_index
                || usize::try_from(call.tool_call_index).ok() != Some(index)
                || call.tool_id != provider_tool.tool_id
                || call.tool_fingerprint != provider_tool.tool_fingerprint
                || call.argument_hash != canonical_json_hash(&provider_tool.arguments)?
                || call.risk != class.durable_risk()
                || call.approval_id.is_some()
                || call.state != tool.state
                || !matches!(call.state.as_str(), "completed" | "execution_failed")
                || call.result_egress_manifest_hash.as_deref() != Some(manifest_hash.as_str())
                || call.result_egress_decision_id.is_none()
                || call.authorization_code.is_none()
                || call.disclosure_schema_fingerprint.is_none()
                || call.result_classification.as_deref() != Some(classification)
                || (call.state == "completed"
                    && (call.authorization_policy_version.is_none()
                        || call.authorization_state_digest.is_none()))
                || call.completed_at.is_none()
                || call.correlation_id.as_deref() != Some(payload.correlation_id.as_str())
                || step.run_id != lease.run_id().0
                || step.lease_generation != checkpoint.lease_generation
                || step.state != call.state
                || step.finished_at.is_none()
            {
                return Err(AiError::Conflict);
            }
            let arguments = self
                .open(
                    &policy,
                    ContentProtectionContext {
                        entity: "graphql_orm_ai_tool_calls".to_owned(),
                        row_id: tool.id.to_string(),
                        field: "protected_arguments".to_owned(),
                        scope: scope.clone(),
                    },
                    call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
                )
                .await?;
            let result = self
                .open(
                    &policy,
                    ContentProtectionContext {
                        entity: "graphql_orm_ai_tool_calls".to_owned(),
                        row_id: tool.id.to_string(),
                        field: "protected_result".to_owned(),
                        scope: scope.clone(),
                    },
                    call.protected_result.as_ref().ok_or(AiError::Conflict)?,
                )
                .await?;
            if arguments != provider_tool.arguments || result != *output {
                return Err(AiError::Conflict);
            }
            let decision_id = call.result_egress_decision_id.ok_or(AiError::Conflict)?;
            let event =
                AiEgressEventRecord::find_by_id(self.run_service.custody_database(), &decision_id)
                    .await
                    .map_err(|error| map_orm(OrmPublicError::from(error)))?
                    .ok_or(AiError::NotFound)?;
            if event.run_id != Some(lease.run_id().0)
                || event.principal_subject != lease.principal_reference().subject
                || event.scope_kind != scope.kind
                || event.scope_id != scope.id
                || event.manifest_hash != manifest_hash
                || event.destination != transfer.destination
                || event.capability != "tool_result"
                || event.classification != classification
                || event.outcome != "allow"
                || u64::try_from(event.estimated_bytes).ok() != Some(transfer.estimated_bytes)
                || u64::try_from(event.estimated_tokens).ok() != Some(transfer.estimated_tokens)
            {
                return Err(AiError::EgressDenied);
            }
        }
        if let Some(evidence) = &stateless_evidence {
            let historical_count = evidence
                .tools
                .len()
                .checked_sub(evidence.current_tool_count)
                .ok_or(AiError::Conflict)?;
            let historical = evidence.tools[..historical_count]
                .iter()
                .zip(continuation.replay_transfers());
            let mut waits = continuation
                .replay_transfers()
                .iter()
                .filter_map(|transfer| match replay_tool_source(transfer) {
                    Some((ReplayToolSource::Subscription(waiter_id), _)) => Some(waiter_id),
                    _ => None,
                });
            let wait = if let Some(waiter_id) = waits.next() {
                if waits.next().is_some() {
                    return Err(AiError::Conflict);
                }
                let waiter = AiSubscriptionWaiterRecord::find_by_id(
                    self.run_service.custody_database(),
                    &waiter_id,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
                if waiter.run_id != lease.run_id().0
                    || waiter.session_id != lease.session_id().0
                    || waiter.scope_kind != scope.kind
                    || waiter.scope_id != scope.id
                    || waiter.tenant_id != scope.tenant_id
                    || waiter.owner_subject != lease.principal_reference().subject
                    || waiter.owner_principal_kind != principal_kind
                    || waiter.state != "adopted"
                    || waiter.source_lease_generation >= checkpoint.lease_generation
                {
                    return Err(AiError::Conflict);
                }
                Some(waiter)
            } else {
                None
            };
            let mut minimum_generation = 1;
            for (item, transfer) in historical {
                if !route.matches_manifest(
                    transfer,
                    lease,
                    &scope,
                    &reservation.provider_kind,
                    &reservation.provider_model,
                ) {
                    return Err(AiError::EgressDenied);
                }
                let (source, withheld_hash) =
                    replay_tool_source(transfer).ok_or(AiError::EgressDenied)?;
                if withheld_hash.is_some()
                    && !valid_withheld_replay_output(
                        transfer,
                        &item.call_id,
                        &item.tool_id,
                        &item.output,
                    )
                {
                    return Err(AiError::EgressDenied);
                }
                let database = self.run_service.custody_database();
                let (tool_id, waiter) = match source {
                    ReplayToolSource::Application(id) => (id, None),
                    ReplayToolSource::Subscription(id) => {
                        let waiter = wait
                            .as_ref()
                            .filter(|waiter| waiter.id == id)
                            .ok_or(AiError::Conflict)?;
                        (waiter.tool_call_id, Some(waiter))
                    }
                };
                if !durable_ids.insert(tool_id) || !provider_call_ids.insert(item.call_id.as_str())
                {
                    return Err(AiError::Conflict);
                }
                let call = AiToolCallRecord::find_by_id(database, &tool_id)
                    .await
                    .map_err(|error| map_orm(OrmPublicError::from(error)))?
                    .ok_or(AiError::NotFound)?;
                let step =
                    AiRunStepRecord::find_by_id(self.run_service.custody_database(), &tool_id)
                        .await
                        .map_err(|error| map_orm(OrmPublicError::from(error)))?
                        .ok_or(AiError::NotFound)?;
                let historical_budget_id = call.budget_reservation_id.ok_or(AiError::Conflict)?;
                let historical_budget = AiBudgetReservationRecord::find_by_id(
                    self.run_service.custody_database(),
                    &historical_budget_id,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
                // The committed budget identifies the originating attempt in
                // every supported checkpoint format. A recovered checkpoint
                // can carry turns produced by several earlier claims.
                let historical_attempt = historical_budget.attempt_id;
                let historical_generation = historical_budget.lease_generation;
                if historical_generation < minimum_generation
                    || historical_generation > checkpoint.lease_generation
                    || (historical_generation == checkpoint.lease_generation
                        && historical_attempt != checkpoint.attempt_id)
                    || waiter.is_some_and(|waiter| {
                        historical_attempt != waiter.source_attempt_id
                            || historical_generation != waiter.source_lease_generation
                    })
                {
                    return Err(AiError::Conflict);
                }
                minimum_generation = historical_generation;
                let turn_budget_matches =
                    match historical_turn_budgets.entry(item.provider_turn_index) {
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            if historical_budget_id == budget_reservation_id
                                || !unique_historical_budgets.insert(historical_budget_id)
                            {
                                false
                            } else {
                                self.verify_replay_attempt(
                                    lease,
                                    historical_attempt,
                                    historical_generation,
                                )
                                .await?;
                                entry.insert(historical_budget_id);
                                true
                            }
                        }
                        std::collections::btree_map::Entry::Occupied(entry) => {
                            *entry.get() == historical_budget_id
                        }
                    };
                if !turn_budget_matches
                    || !checkpoint_budget_matches(
                        &historical_budget,
                        lease,
                        historical_attempt,
                        historical_generation,
                        &scope,
                        &principal_kind,
                        &reservation.provider_kind,
                        &reservation.provider_model,
                    )
                    || call.run_id != lease.run_id().0
                    || call.lease_generation != historical_generation
                    || call.provider_call_id != item.call_id
                    || call.provider_kind.as_deref() != Some(reservation.provider_kind.as_str())
                    || call.provider_model.as_deref() != Some(reservation.provider_model.as_str())
                    || call.provider_response_id.is_some()
                    || call.provider_turn_index != item.provider_turn_index
                    || usize::try_from(call.tool_call_index).ok() != Some(item.tool_call_index)
                    || !crate::orm_tools::row_records_parts(
                        &call,
                        &item.call_id,
                        &item.tool_id,
                        &item.tool_fingerprint,
                        &item.arguments,
                    )?
                    || call.risk != "read_only"
                    || call.approval_id.is_some()
                    || !matches!(call.state.as_str(), "completed" | "execution_failed")
                    || call.authorization_code.is_none()
                    || call.disclosure_schema_fingerprint.is_none()
                    || (call.state == "completed"
                        && (call.authorization_policy_version.is_none()
                            || call.authorization_state_digest.is_none()))
                    || call.completed_at.is_none()
                    || call
                        .correlation_id
                        .as_deref()
                        .is_none_or(|value| !valid_reference(value))
                    || step.run_id != lease.run_id().0
                    || step.lease_generation != historical_generation
                    || step.state != call.state
                    || step.finished_at.is_none()
                {
                    return Err(AiError::Conflict);
                }
                let arguments = self
                    .open(
                        &policy,
                        ContentProtectionContext {
                            entity: "graphql_orm_ai_tool_calls".to_owned(),
                            row_id: tool_id.to_string(),
                            field: "protected_arguments".to_owned(),
                            scope: scope.clone(),
                        },
                        call.protected_arguments.as_ref().ok_or(AiError::Conflict)?,
                    )
                    .await?;
                if !crate::orm_tools::protected_arguments_match(
                    &call,
                    &item.tool_fingerprint,
                    &item.arguments,
                    &arguments,
                )? {
                    return Err(AiError::Conflict);
                }
                if let Some(waiter) = waiter {
                    if call.state != "completed"
                        || call.authorization_code.as_deref() != Some("subscription_wait_adopted")
                        || call.tool_fingerprint != waiter.capability_fingerprint
                    {
                        return Err(AiError::Conflict);
                    }
                    minimum_generation = self
                        .validate_subscription_replay(
                            lease,
                            &scope,
                            &policy,
                            waiter,
                            checkpoint.lease_generation,
                            &item.call_id,
                            &item.tool_id,
                            &item.output,
                            transfer,
                            withheld_hash,
                        )
                        .await?;
                    continue;
                }
                if call.provider_tool_id.is_some() {
                    return Err(AiError::Conflict);
                }
                let original_manifest_hash = transfer.stable_hash();
                let manifest_hash = withheld_hash.unwrap_or(&original_manifest_hash);
                let classification = call
                    .result_classification
                    .as_deref()
                    .ok_or(AiError::Conflict)?;
                if call.result_egress_manifest_hash.as_deref() != Some(manifest_hash) {
                    return Err(AiError::Conflict);
                }
                if withheld_hash.is_none() {
                    if classification != classification_value(transfer.maximum_classification())
                        || transfer.sources[0].reference
                            != self
                                .expected_application_source(lease, &scope, &call, &item.output)
                                .await?
                    {
                        return Err(AiError::EgressDenied);
                    }
                    let result = self
                        .open(
                            &policy,
                            ContentProtectionContext {
                                entity: "graphql_orm_ai_tool_calls".to_owned(),
                                row_id: tool_id.to_string(),
                                field: "protected_result".to_owned(),
                                scope: scope.clone(),
                            },
                            call.protected_result.as_ref().ok_or(AiError::Conflict)?,
                        )
                        .await?;
                    if result != item.output {
                        return Err(AiError::Conflict);
                    }
                }
                let decision_id = call.result_egress_decision_id.ok_or(AiError::Conflict)?;
                let event = AiEgressEventRecord::find_by_id(
                    self.run_service.custody_database(),
                    &decision_id,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
                if event.run_id != Some(lease.run_id().0)
                    || event.principal_subject != lease.principal_reference().subject
                    || event.scope_kind != scope.kind
                    || event.scope_id != scope.id
                    || event.manifest_hash != manifest_hash
                    || event.destination != transfer.destination
                    || event.capability != "tool_result"
                    || event.classification != classification
                    || event.outcome != "allow"
                    || (withheld_hash.is_none()
                        && (u64::try_from(event.estimated_bytes).ok()
                            != Some(transfer.estimated_bytes)
                            || u64::try_from(event.estimated_tokens).ok()
                                != Some(transfer.estimated_tokens)))
                {
                    return Err(AiError::EgressDenied);
                }
            }
            if historical_turn_budgets.len()
                != usize::try_from(payload.provider_turns.saturating_sub(1)).unwrap_or(usize::MAX)
            {
                return Err(AiError::Conflict);
            }
        }
        let (current, current_policy) = self.current_policy(lease, &scope).await?;
        let current_rules = self.rule_resolver.resolve_rules(lease, &scope).await?;
        if current_policy != policy
            || principal.reference() != lease.principal_reference()
            || current.reference() != lease.principal_reference()
            || current_rules.rules().fingerprint() != payload.rule_fingerprint
            || payload.rule_usage.validate(&current_rules).is_err()
            || provider.tool_calls.iter().any(|tool| {
                let (maturity, approval) = class.rule_binding();
                current_rules
                    .rules()
                    .constrain_tool(&tool.tool_fingerprint, maturity, approval)
                    != Some(approval)
            })
        {
            return Err(AiError::ReauthorizationFailed);
        }
        self.run_service
            .verify_adoption_fence(lease, checkpoint_id)
            .await?;
        Ok(AiAdoptedReadOnlyToolBatch::new(
            checkpoint_id,
            payload.provider_turns,
            payload.total_tool_calls,
            scope,
            continuation,
            payload.rule_fingerprint,
            payload.rule_usage,
        ))
    }
}

#[async_trait]
impl AiAgentCheckpointWriter for OrmAiCoordinatorCheckpointService {
    async fn persist_provider_turn(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        // Native callbacks have already executed. Never serialize them using the
        // ordinary provider-turn kind, whose tool calls are still pending work.
        let native = !result.interactive_tool_results().is_empty()
            || !result.native_control_receipts().is_empty();
        self.persist(
            lease,
            result,
            scope,
            correlation_id,
            route,
            rules,
            rule_usage,
            provider_turns,
            total_tool_calls,
            if native {
                crate::orm_runs::native_checkpoints::COMPLETED_KIND
            } else {
                "provider_turn_persisted"
            },
            if native {
                result.interactive_tool_results()
            } else {
                &[]
            },
            None,
        )
        .await
    }

    async fn persist_tool_batch(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        completed_tools: &[AiPersistedApplicationToolCall],
        continuation: &AiAgentContinuation,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        self.persist(
            lease,
            result,
            scope,
            correlation_id,
            route,
            rules,
            rule_usage,
            provider_turns,
            total_tool_calls,
            "tool_batch_persisted",
            completed_tools,
            Some(continuation),
        )
        .await
    }

    async fn persist_automatic_mutation_batch(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        completed_tool: &AiPersistedApplicationToolCall,
        continuation: &AiAgentContinuation,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        if result.tool_calls().len() != 1 {
            return Err(AiError::Conflict);
        }
        self.persist(
            lease,
            result,
            scope,
            correlation_id,
            route,
            rules,
            rule_usage,
            provider_turns,
            total_tool_calls,
            CompletedToolCheckpointClass::AutomaticMutation.checkpoint_kind(),
            std::slice::from_ref(completed_tool),
            Some(continuation),
        )
        .await
    }
}

#[async_trait]
impl AiAgentCheckpointAdopter for OrmAiCoordinatorCheckpointService {
    /// The canonical adapter resumes no durable waits, so it withholds no
    /// subscription result.
    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        Ok(Vec::new())
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        _lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        Ok(false)
    }

    async fn adopt_tool_batch(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedReadOnlyToolBatch>, AiError> {
        match lease.latest_checkpoint_id() {
            Some(checkpoint_id) => self
                .adopt(lease, checkpoint_id, CompletedToolCheckpointClass::ReadOnly)
                .await
                .map(Some),
            None => Ok(None),
        }
    }

    async fn consume_before_provider(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<AiRunLease, AiError> {
        self.run_service
            .consume_adoption_checkpoint(lease, checkpoint_id, "tool_batch_persisted")
            .await
    }
}

fn enforce_size(value: &serde_json::Value, maximum: usize) -> Result<(), AiError> {
    if serde_json::to_vec(value)
        .map_err(|_| AiError::PersistenceFailed)?
        .len()
        > maximum
    {
        return Err(AiError::InvalidInput(
            "coordinator checkpoint exceeds deployment limit".to_owned(),
        ));
    }
    Ok(())
}

fn canonical_json_hash(value: &serde_json::Value) -> Result<String, AiError> {
    Ok(graphql_orm_ai_tool_profiles::canonical_json_hash(value))
}

const fn classification_value(value: crate::DataClassification) -> &'static str {
    match value {
        crate::DataClassification::Public => "public",
        crate::DataClassification::Internal => "internal",
        crate::DataClassification::Confidential => "confidential",
        crate::DataClassification::Restricted => "restricted",
        crate::DataClassification::Secret => "secret",
    }
}

fn validate_session_binding(
    session: &AiSessionRecord,
    lease: &AiRunLease,
    scope: &AiScope,
) -> Result<(), AiError> {
    let expected_kind = principal_reference_kind(lease.principal_reference());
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

fn principal_reference_kind(reference: &agql_auth::PrincipalReference) -> String {
    match &reference.kind {
        PrincipalReferenceKind::UserSession => "user".to_owned(),
        PrincipalReferenceKind::ApiToken { principal_kind } => {
            format!("api_token:{principal_kind}")
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn checkpoint_budget_matches(
    budget: &AiBudgetReservationRecord,
    lease: &AiRunLease,
    attempt_id: Uuid,
    lease_generation: i64,
    scope: &AiScope,
    principal_kind: &str,
    provider_kind: &str,
    provider_model: &str,
) -> bool {
    budget.session_id == lease.session_id().0
        && budget.run_id == lease.run_id().0
        && budget.attempt_id == attempt_id
        && budget.lease_generation == lease_generation
        && budget.scope_kind == scope.kind
        && budget.scope_id == scope.id
        && budget.tenant_id == scope.tenant_id
        && budget.principal_kind == principal_kind
        && budget.principal_subject == lease.principal_reference().subject
        && budget.provider_kind == provider_kind
        && budget.provider_model == provider_model
        && !budget.pricing_policy_version.trim().is_empty()
        && budget.state == "committed"
        && budget.reserved_input_tokens >= 0
        && budget.reserved_output_tokens >= 0
        && budget.reserved_tool_units >= 0
        && budget.reserved_image_units >= 0
        && budget.reserved_cost_microunits >= 0
        && budget.reserved_runs == 1
        && matches!(
            (
                budget.actual_input_tokens,
                budget.actual_cached_input_tokens,
                budget.actual_output_tokens,
                budget.actual_tool_units,
                budget.actual_image_units,
                budget.actual_cost_microunits,
                budget.actual_runs,
            ),
            (
                Some(input),
                Some(cached),
                Some(output),
                Some(tools),
                Some(images),
                Some(cost),
                Some(1),
            ) if input >= 0
                && cached >= 0
                && cached <= input
                && output >= 0
                && tools >= 0
                && images >= 0
                && cost >= 0
        )
        && budget.reconciled_at.is_some()
}

fn valid_reference(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 1_024
        && value.bytes().all(|byte| !byte.is_ascii_control())
}

#[cfg(test)]
mod canonical_argument_tests {
    use super::*;

    #[test]
    fn checkpoint_argument_hash_matches_tool_hash_with_preserved_insertion_order() {
        let mut nested = serde_json::Map::new();
        nested.insert("z".to_owned(), json!(2));
        nested.insert("a".to_owned(), json!(1));
        let mut first = serde_json::Map::new();
        first.insert("z".to_owned(), json!([3, 4]));
        first.insert("a".to_owned(), serde_json::Value::Object(nested));
        let first = serde_json::Value::Object(first);
        let reordered = json!({"a": {"a": 1, "z": 2}, "z": [3, 4]});
        assert_eq!(
            canonical_json_hash(&first).unwrap(),
            canonical_json_hash(&reordered).unwrap()
        );
        assert_eq!(
            canonical_json_hash(&first).unwrap(),
            crate::orm_tools::canonical_json_hash(&first).unwrap()
        );
        assert_ne!(
            canonical_json_hash(&first).unwrap(),
            canonical_json_hash(&json!({"a": {"a": 1, "z": 2}, "z": [4, 3]})).unwrap(),
            "array order remains significant"
        );
    }
}
