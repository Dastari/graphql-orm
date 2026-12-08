//! Entry points and classified-checkpoint continuation routing for the supervised coordinator.

use super::coordinator::AiSupervisedAgentCoordinator;
use super::types::{AiAdoptedClassifiedMutationBatch, AiSupervisedAgentRunOutcome};
use crate::run_state::planner_failure_code;
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedSupervisedToolBatch, AiAgentLoopGuard,
    AiAgentRecoveryPhase, AiError, AiRuleRunUsage, AiRunLease, AiSupervisedResumeOutcome,
};

impl AiSupervisedAgentCoordinator {
    /// Starts a fresh or checkpoint-requeued claim and advances one turn.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale claim, lost fence, or failure to durably
    /// classify an otherwise safe failure/recovery outcome.
    pub async fn execute_claimed(
        &self,
        claimed: &AiRunLease,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let result = crate::orm_support::heap_future(|| self.execute_claimed_inner(claimed)).await;
        self.close_provider_run(claimed, &result).await;
        result
    }

    async fn execute_claimed_inner(
        &self,
        claimed: &AiRunLease,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let lease = self.run_control.start(claimed).await?;
        if self.run_control.cancellation(&lease).await?.is_some() {
            return Ok(AiSupervisedAgentRunOutcome::Cancelled {
                provider_turns: 0,
                total_tool_calls: 0,
            });
        }
        if lease.latest_checkpoint_id().is_some() {
            match self.checkpoint_control.adopt_classified(&lease).await {
                Ok(Some(AiAdoptedClassifiedMutationBatch::Supervised(adopted))) => {
                    self.continue_from_adopted(lease, adopted).await
                }
                Ok(Some(AiAdoptedClassifiedMutationBatch::Automatic(adopted))) => {
                    self.continue_from_automatic(lease, adopted).await
                }
                Ok(Some(AiAdoptedClassifiedMutationBatch::Subscription(adopted))) => {
                    self.continue_from_subscription(lease, adopted).await
                }
                Ok(None) | Err(_) => {
                    let guard = AiAgentLoopGuard::new(&lease, self.limits.loop_limits);
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "classified_mutation_checkpoint_adoption_failed",
                        None,
                    )
                    .await
                }
            }
        } else {
            let guard = AiAgentLoopGuard::new(&lease, self.limits.loop_limits);
            let plan = match self.planner.initial_plan(&lease).await {
                Ok(plan) if !plan.is_continuation() => plan,
                Err(error) => {
                    let code =
                        planner_failure_code(&lease, "supervised_initial_plan_failed", &error);
                    return self.finish_failed(&lease, &guard, &code).await;
                }
                Ok(_) => {
                    let code = "supervised_initial_plan_phase_invalid";
                    tracing::warn!(
                        run_id = %lease.run_id().0,
                        code,
                        "AI run planner returned a continuation for an initial turn"
                    );
                    return self.finish_failed(&lease, &guard, code).await;
                }
            };
            self.execute_turn(
                lease,
                guard,
                plan,
                AiRuleRunUsage::default(),
                None,
                None,
                None,
            )
            .await
        }
    }

    /// Executes one exact approved claim and advances its next provider turn.
    ///
    /// The mutation is executed and checkpointed before any provider call. A
    /// recovery-required mutation outcome is returned without replay.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale/denied pre-execution evidence, lost
    /// fencing, or failure to persist a terminal classification.
    pub async fn execute_approved_claim(
        &self,
        claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let result =
            crate::orm_support::heap_future(|| self.execute_approved_claim_inner(claim)).await;
        self.close_provider_run(claim.lease(), &result).await;
        result
    }

    async fn execute_approved_claim_inner(
        &self,
        claim: &crate::AiApprovedRunClaim,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let resumed = self.resume_executor.resume(claim).await?;
        if let AiSupervisedResumeOutcome::RecoveryRequired {
            provider_turns,
            total_tool_calls,
            ..
        } = resumed
        {
            return Ok(AiSupervisedAgentRunOutcome::RecoveryRequired {
                phase: AiAgentRecoveryPhase::ApplicationTool,
                provider_turns,
                total_tool_calls,
            });
        }
        let checkpointed = resumed.checkpointed().ok_or(AiError::Conflict)?;
        let lease = checkpointed.lease().clone();
        let adopted = match self.checkpoint_control.adopt(&lease).await {
            Ok(Some(adopted)) => adopted,
            Ok(None) | Err(_) => {
                return self
                    .finish_recovery_counts(
                        &lease,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "supervised_checkpoint_adoption_failed",
                        None,
                        checkpointed.provider_turns(),
                        checkpointed.total_tool_calls(),
                    )
                    .await;
            }
        };
        self.continue_from_adopted(lease, adopted).await
    }

    pub(super) async fn continue_from_adopted(
        &self,
        lease: AiRunLease,
        adopted: AiAdoptedSupervisedToolBatch,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let reference = adopted.continuation().chain_reference()?;
        let guard = AiAgentLoopGuard::resume_after_tool_batch(
            &lease,
            self.limits.loop_limits,
            adopted.provider_turns(),
            adopted.total_tool_calls(),
            &reference,
        )?;
        let plan = match self
            .planner
            .continuation_plan(
                &lease,
                adopted.provider_turns(),
                adopted.continuation().clone(),
            )
            .await
        {
            Ok(plan)
                if plan.is_continuation()
                    && plan.provider_call.scope() == adopted.scope()
                    && plan.rules.fingerprint() == adopted.rule_fingerprint() =>
            {
                plan
            }
            Err(error) => {
                let code =
                    planner_failure_code(&lease, "supervised_continuation_plan_failed", &error);
                return self.finish_failed(&lease, &guard, &code).await;
            }
            Ok(_) => {
                return self
                    .finish_failed(&lease, &guard, "supervised_continuation_plan_invalid")
                    .await;
            }
        };
        let usage = adopted.rule_usage();
        self.execute_turn(lease, guard, plan, usage, Some(&adopted), None, None)
            .await
    }

    pub(super) async fn continue_from_automatic(
        &self,
        lease: AiRunLease,
        adopted: AiAdoptedAutomaticMutationBatch,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let reference = adopted.continuation().chain_reference()?;
        let guard = AiAgentLoopGuard::resume_after_tool_batch(
            &lease,
            self.limits.loop_limits,
            adopted.provider_turns(),
            adopted.total_tool_calls(),
            &reference,
        )?;
        let plan = match self
            .planner
            .continuation_plan(
                &lease,
                adopted.provider_turns(),
                adopted.continuation().clone(),
            )
            .await
        {
            Ok(plan)
                if plan.is_continuation()
                    && plan.provider_call.scope() == adopted.scope()
                    && plan.rules.fingerprint() == adopted.rule_fingerprint() =>
            {
                plan
            }
            Err(error) => {
                let code =
                    planner_failure_code(&lease, "automatic_continuation_plan_failed", &error);
                return self.finish_failed(&lease, &guard, &code).await;
            }
            Ok(_) => {
                return self
                    .finish_failed(&lease, &guard, "automatic_continuation_plan_invalid")
                    .await;
            }
        };
        let usage = adopted.rule_usage();
        self.execute_turn(lease, guard, plan, usage, None, Some(&adopted), None)
            .await
    }

    pub(super) async fn continue_from_subscription(
        &self,
        lease: AiRunLease,
        adopted: crate::AiAdoptedReadOnlyToolBatch,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let reference = adopted.continuation().chain_reference()?;
        let guard = AiAgentLoopGuard::resume_after_tool_batch(
            &lease,
            self.limits.loop_limits,
            adopted.provider_turns(),
            adopted.total_tool_calls(),
            &reference,
        )?;
        let plan = match self
            .planner
            .continuation_plan(
                &lease,
                adopted.provider_turns(),
                adopted.continuation().clone(),
            )
            .await
        {
            Ok(plan)
                if plan.is_continuation()
                    && plan.provider_call.scope() == adopted.scope()
                    && plan.rules.fingerprint() == adopted.rule_fingerprint() =>
            {
                plan
            }
            Err(error) => {
                let code =
                    planner_failure_code(&lease, "subscription_continuation_plan_failed", &error);
                return self.finish_failed(&lease, &guard, &code).await;
            }
            Ok(_) => {
                return self
                    .finish_failed(&lease, &guard, "subscription_continuation_plan_invalid")
                    .await;
            }
        };
        let usage = adopted.rule_usage();
        self.execute_turn(lease, guard, plan, usage, None, None, Some(&adopted))
            .await
    }
}
