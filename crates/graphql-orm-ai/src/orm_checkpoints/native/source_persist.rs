//! Native approval source checkpoint persistence.

use uuid::Uuid;

use super::support::native_context;
use super::types::{NativeApprovalSource, NativeOutcomeSnapshot, SOURCE_KIND};
use crate::orm_checkpoints::service::OrmAiCoordinatorCheckpointService;
use crate::orm_checkpoints::support::enforce_size;
use crate::orm_runs::{PreparedCoordinatorCheckpoint, coordinator_checkpoint_hash};
use crate::{
    AiError, AiPreparedNativeApproval, AiProviderCallResult, AiResolvedRuleSet, AiRuleRunUsage,
    AiRunLease, AiScope, AiToolResultEgressRoute,
};

impl OrmAiCoordinatorCheckpointService {
    /// Protects a completed native turn containing one prepared approval and
    /// every ordered application result or no-effect control receipt.
    ///
    /// Provider and callback usage must already be settled and counted once.
    /// This checkpoint grants no approval and never replays earlier effects.
    ///
    /// # Errors
    ///
    /// Rejects missing/duplicate/reordered outcomes, changed protected evidence,
    /// uncommitted usage, stale authorization, or an inexact pending candidate.
    #[allow(clippy::too_many_arguments)]
    pub async fn persist_native_approval_provider_turn(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        candidate: &AiPreparedNativeApproval,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiRunLease, AiError> {
        if lease.state() != crate::AiRunState::Running
            || result.run_id() != lease.run_id()
            || result.session_id() != lease.session_id()
            || result.attempt_id() != lease.attempt_id()
            || result.lease_generation() != lease.lease_generation()
            || candidate.lease().run_id() != lease.run_id()
            || candidate.lease().attempt_id() != lease.attempt_id()
            || candidate.lease().lease_generation() != lease.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        let outcomes = result
            .native_outcome_checkpoint_values()?
            .into_iter()
            .map(|value| serde_json::from_value(value).map_err(|_| AiError::Conflict))
            .collect::<Result<Vec<NativeOutcomeSnapshot>, _>>()?;
        let pending_call_index = outcomes
            .iter()
            .position(|outcome| outcome.tool_call_id == candidate.tool_call_id().0)
            .ok_or(AiError::Conflict)?;
        let source = NativeApprovalSource {
            format_version: 1,
            checkpoint_kind: SOURCE_KIND.to_owned(),
            provider_turns,
            total_tool_calls,
            scope: scope.clone(),
            rule_fingerprint: rules.fingerprint().to_owned(),
            rule_usage,
            correlation_id: correlation_id.to_owned(),
            result_egress_route: route.checkpoint_value(),
            provider_result: result.checkpoint_value(),
            outcomes,
            candidate_id: candidate.tool_call_id().0,
            pending_call_index,
        };
        let (principal, policy) = self.current_policy(lease, scope).await?;
        let validated = self
            .validate_native_source(lease, &source, &policy, "prepared", None, false)
            .await?;
        let checkpoint_id = Uuid::new_v4();
        let clear = serde_json::to_value(&source).map_err(|_| AiError::PersistenceFailed)?;
        enforce_size(&clear, self.limits.maximum_state_bytes)?;
        let protected_state = self
            .protect(&policy, native_context(checkpoint_id, scope), clear)
            .await?;
        enforce_size(&protected_state, self.limits.maximum_state_bytes)?;
        let (current, current_policy) = self.current_policy(lease, scope).await?;
        let current_rules = self.rule_resolver.resolve_rules(lease, scope).await?;
        if current.reference() != principal.reference()
            || current_policy != policy
            || current_rules.rules().fingerprint() != rules.fingerprint()
            || rule_usage.validate(&current_rules).is_err()
        {
            return Err(AiError::ReauthorizationFailed);
        }
        let provider = validated.provider;
        let checkpoint_hash = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            checkpoint_id,
            SOURCE_KIND,
            provider.provider_kind.as_str(),
            &provider.provider_model,
            provider.provider_response_id.as_deref(),
            provider.budget_reservation_id,
            &protected_state,
        )?;
        self.run_service
            .append_coordinator_checkpoint(
                lease,
                PreparedCoordinatorCheckpoint {
                    native_binding: Some(
                        crate::orm_runs::PreparedNativeCheckpointBinding::Source {
                            candidate_id: source.candidate_id,
                            pending_call_index: source.pending_call_index,
                            callback_count: source.outcomes.len(),
                        },
                    ),
                    id: checkpoint_id,
                    checkpoint_kind: SOURCE_KIND.to_owned(),
                    provider_kind: provider.provider_kind.as_str().to_owned(),
                    provider_model: provider.provider_model,
                    provider_response_id: provider.provider_response_id,
                    retained_response_profile: None,
                    budget_reservation_id: provider.budget_reservation_id,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: validated.ordinary_tools,
                },
            )
            .await
    }
}
