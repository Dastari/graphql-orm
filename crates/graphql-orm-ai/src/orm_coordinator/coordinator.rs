//! Top-level read-only coordinator struct, construction, and provider-session settlement.

use std::sync::Arc;

use super::boundaries::{
    AiAgentProviderOutputWriter, AiAgentProviderTurnExecutor, AiAgentReadOnlyToolExecutor,
    AiAgentRuleResolver, AiAgentRunControl,
};
use super::checkpoints::{AiAgentCheckpointAdopter, AiAgentCheckpointWriter};
use super::plan::AiReadOnlyAgentTurnPlanner;
use super::types::{
    AiReadOnlyAgentCoordinatorLimits, AiReadOnlyAgentRunOutcome,
    AiReadOnlyAgentRunOutcome::RecoveryRequired,
};
use crate::{AiAgentLoopGuard, AiError, AiProviderCallResult, AiRunLease};

/// Security-ordered coordinator for one claimed read-only agent attempt.
///
/// The coordinator starts and heartbeats the exact lease, asks a trusted host
/// planner for each turn, executes provider calls, resolves every custom query
/// through the protected ORM tool service, constructs exact continuations,
/// persists final output, and commits a terminal outcome. It can adopt only an
/// opaque, freshly validated complete read-only tool batch with a
/// provider-retained or bounded stateless continuation and consumes that
/// checkpoint before provider transport. It re-resolves the exact rule
/// fingerprint before provider egress and every application tool. Stateless
/// adoption revalidates every
/// historical durable result and never reruns a resolver. Any ambiguous
/// provider/tool/output handoff is similarly closed; the coordinator never
/// reconstructs or silently replays uncertain state.
pub struct AiReadOnlyAgentCoordinator {
    pub(super) run_control: Arc<dyn AiAgentRunControl>,
    pub(super) provider_executor: Arc<dyn AiAgentProviderTurnExecutor>,
    pub(super) tool_executor: Arc<dyn AiAgentReadOnlyToolExecutor>,
    pub(super) output_writer: Arc<dyn AiAgentProviderOutputWriter>,
    pub(super) checkpoint_writer: Arc<dyn AiAgentCheckpointWriter>,
    pub(super) checkpoint_adopter: Arc<dyn AiAgentCheckpointAdopter>,
    pub(super) rule_resolver: Arc<dyn AiAgentRuleResolver>,
    pub(super) planner: Arc<dyn AiReadOnlyAgentTurnPlanner>,
    pub(super) limits: AiReadOnlyAgentCoordinatorLimits,
    pub(super) provider_session_service: Option<Arc<dyn crate::AiProviderSessionService>>,
}

impl AiReadOnlyAgentCoordinator {
    /// Creates a coordinator from proof-preserving service boundaries.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        run_control: Arc<dyn AiAgentRunControl>,
        provider_executor: Arc<dyn AiAgentProviderTurnExecutor>,
        tool_executor: Arc<dyn AiAgentReadOnlyToolExecutor>,
        output_writer: Arc<dyn AiAgentProviderOutputWriter>,
        checkpoint_writer: Arc<dyn AiAgentCheckpointWriter>,
        checkpoint_adopter: Arc<dyn AiAgentCheckpointAdopter>,
        rule_resolver: Arc<dyn AiAgentRuleResolver>,
        planner: Arc<dyn AiReadOnlyAgentTurnPlanner>,
        limits: AiReadOnlyAgentCoordinatorLimits,
    ) -> Self {
        Self {
            run_control,
            provider_executor,
            tool_executor,
            output_writer,
            checkpoint_writer,
            checkpoint_adopter,
            rule_resolver,
            planner,
            limits,
            provider_session_service: None,
        }
    }

    /// Enables durable provider-session claim/create/resume for plans that
    /// explicitly carry [`crate::AiProviderSessionTurnPlan`].
    #[must_use]
    pub fn with_provider_session_service(
        mut self,
        service: Arc<dyn crate::AiProviderSessionService>,
    ) -> Self {
        self.provider_session_service = Some(service);
        self
    }

    pub(super) async fn invalidate_result_provider_session(
        &self,
        result: &AiProviderCallResult,
        reason: &str,
    ) {
        if let (Some(service), Some(claim)) = (
            &self.provider_session_service,
            result.provider_session_claim(),
        ) {
            let _ = service.require_cleanup(claim, reason).await;
        }
    }

    /// Applies an interrupt settlement to the retained provider session of a
    /// cancelled run.
    ///
    /// A settled interrupt keeps the binding: the provider proved it discarded
    /// the interrupted partial turn, and the durable evidence below proves the
    /// turn persisted nothing, so the retained thread holds exactly the
    /// interrupted prompt with no reply — which is what the durable transcript
    /// records too. Everything else invalidates the binding through the same
    /// disclosed cleanup funnel as any other reset, so the user learns the
    /// model's context was lost.
    ///
    /// The durable leg is deliberately conservative. Settlement needs a run
    /// that never observed a completed provider turn, never executed a tool,
    /// and holds no checkpoint; a later turn of the same run has already put
    /// tool traffic into the thread that the message transcript does not
    /// reproduce on its own.
    pub(super) async fn settle_interrupted_provider_session(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        settlement: crate::AiRunInterruptSettlement,
    ) {
        let Some(service) = &self.provider_session_service else {
            return;
        };
        let no_uncertain_persisted_output = guard.provider_turns() == 0
            && guard.total_tool_calls() == 0
            && lease.latest_checkpoint_id().is_none();
        let settlement = settlement.with_durable_turn_evidence(no_uncertain_persisted_output);
        if settlement.retains_thread()
            && service
                .settle_interrupted_turn(lease, settlement)
                .await
                .is_ok()
        {
            return;
        }
        let _ = service
            .require_cleanup_for_run(lease, "provider_session_interrupted_unsettled")
            .await;
    }

    /// Executes one freshly claimed lease through a bounded terminal outcome.
    ///
    /// A successful return means the corresponding terminal or
    /// `RecoveryRequired` state was durably committed. An error means that even
    /// that final write could not be proven; normal expired-lease/restore
    /// reconciliation must remain authoritative.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale/invalid claim, failed terminal write, lost
    /// heartbeat fence, or malformed service result. Provider/tool/output
    /// ambiguity is converted to a durable [`RecoveryRequired`] outcome when
    /// the current fence can still commit it.
    pub async fn execute_claimed(
        &self,
        claimed: &AiRunLease,
    ) -> Result<AiReadOnlyAgentRunOutcome, AiError> {
        let result = self.execute_claimed_inner(claimed).await;
        let reason = match &result {
            Ok(AiReadOnlyAgentRunOutcome::Completed { .. }) => {
                crate::AiProviderRunCloseReason::Completed
            }
            Ok(AiReadOnlyAgentRunOutcome::Cancelled { .. }) => {
                crate::AiProviderRunCloseReason::Cancelled
            }
            Ok(RecoveryRequired { .. }) => crate::AiProviderRunCloseReason::RecoveryRequired,
            Ok(AiReadOnlyAgentRunOutcome::Deferred { .. }) => {
                crate::AiProviderRunCloseReason::Cancelled
            }
            Ok(AiReadOnlyAgentRunOutcome::Failed { .. }) => crate::AiProviderRunCloseReason::Failed,
            Err(_) => crate::AiProviderRunCloseReason::LeaseLost,
        };
        // The durable outcome remains authoritative even if graceful provider
        // cleanup reports an error. Stateful adapters must remove the exact
        // resource from admission and retain a synchronous kill-on-drop
        // fallback before returning that error.
        let _ = self.provider_executor.close_run(claimed, reason).await;
        result
    }
}
