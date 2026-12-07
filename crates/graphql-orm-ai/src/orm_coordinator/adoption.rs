//! Initial turn planning and checkpoint-adoption setup for a started attempt.

use super::coordinator::AiReadOnlyAgentCoordinator;
use super::plan::AiReadOnlyAgentTurnPlan;
use super::types::{AiAgentRecoveryPhase, AiReadOnlyAgentRunOutcome};
use crate::run_state::planner_failure_code;
use crate::{AiAgentLoopGuard, AiError, AiRuleRunUsage, AiRunLease};

pub(super) struct InitialTurnState {
    pub(super) guard: AiAgentLoopGuard,
    pub(super) turn_plan: AiReadOnlyAgentTurnPlan,
    pub(super) rule_usage: AiRuleRunUsage,
}

pub(super) enum InitialTurnOutcome {
    Ready(Box<InitialTurnState>),
    Finished(AiReadOnlyAgentRunOutcome),
}

impl AiReadOnlyAgentCoordinator {
    pub(super) async fn prepare_initial_turn(
        &self,
        lease: &mut AiRunLease,
    ) -> Result<InitialTurnOutcome, AiError> {
        if lease.latest_checkpoint_id().is_some() {
            let adopted = match self.checkpoint_adopter.adopt_tool_batch(lease).await {
                Ok(Some(adopted)) => adopted,
                Ok(None) | Err(_) => {
                    let guard = AiAgentLoopGuard::new(lease, self.limits.loop_limits);
                    return self
                        .finish_recovery(
                            lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "checkpoint_adoption_failed",
                            None,
                        )
                        .await
                        .map(InitialTurnOutcome::Finished);
                }
            };
            let continuation_reference = match adopted.continuation().chain_reference() {
                Ok(reference) => reference,
                Err(_) => {
                    let guard = AiAgentLoopGuard::new(lease, self.limits.loop_limits);
                    return self
                        .finish_recovery(
                            lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "checkpoint_adoption_reference_invalid",
                            None,
                        )
                        .await
                        .map(InitialTurnOutcome::Finished);
                }
            };
            let guard = match AiAgentLoopGuard::resume_after_tool_batch(
                lease,
                self.limits.loop_limits,
                adopted.provider_turns(),
                adopted.total_tool_calls(),
                &continuation_reference,
            ) {
                Ok(guard) => guard,
                Err(_) => {
                    let guard = AiAgentLoopGuard::new(lease, self.limits.loop_limits);
                    return self
                        .finish_recovery(
                            lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "checkpoint_adoption_limits_invalid",
                            None,
                        )
                        .await
                        .map(InitialTurnOutcome::Finished);
                }
            };
            let (
                checkpoint_id,
                provider_turns,
                adopted_scope,
                continuation,
                adopted_rule_fingerprint,
                adopted_usage,
            ) = adopted.into_adoption_parts();
            if !guard.can_begin_provider_turn() {
                return self
                    .finish_failed(lease, &guard, "adopted_provider_turn_limit_reached")
                    .await
                    .map(InitialTurnOutcome::Finished);
            }
            let plan = match self
                .planner
                .continuation_plan(lease, provider_turns, continuation)
                .await
            {
                Ok(plan)
                    if plan.is_continuation()
                        && plan.scope() == &adopted_scope
                        && plan.rule_fingerprint() == adopted_rule_fingerprint =>
                {
                    plan
                }
                Err(error) => {
                    let code =
                        planner_failure_code(lease, "adopted_continuation_plan_failed", &error);
                    return self
                        .finish_failed(lease, &guard, &code)
                        .await
                        .map(InitialTurnOutcome::Finished);
                }
                Ok(_) => {
                    return self
                        .finish_failed(lease, &guard, "adopted_continuation_plan_invalid")
                        .await
                        .map(InitialTurnOutcome::Finished);
                }
            };
            *lease = match self
                .checkpoint_adopter
                .consume_before_provider(lease, checkpoint_id)
                .await
            {
                Ok(renewed) => renewed,
                Err(_) => {
                    return self
                        .finish_recovery(
                            lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "checkpoint_consumption_failed",
                            None,
                        )
                        .await
                        .map(InitialTurnOutcome::Finished);
                }
            };
            Ok(InitialTurnOutcome::Ready(Box::new(InitialTurnState {
                guard,
                turn_plan: plan,
                rule_usage: adopted_usage,
            })))
        } else {
            let guard = AiAgentLoopGuard::new(lease, self.limits.loop_limits);
            let plan = match self.planner.initial_plan(lease).await {
                Ok(plan) if !plan.is_continuation() => plan,
                Err(error) => {
                    let code = planner_failure_code(lease, "initial_plan_failed", &error);
                    return self
                        .finish_failed(lease, &guard, &code)
                        .await
                        .map(InitialTurnOutcome::Finished);
                }
                Ok(_) => {
                    let code = "initial_plan_phase_invalid";
                    tracing::warn!(
                        run_id = %lease.run_id().0,
                        code,
                        "AI run planner returned a continuation for an initial turn"
                    );
                    return self
                        .finish_failed(lease, &guard, code)
                        .await
                        .map(InitialTurnOutcome::Finished);
                }
            };
            Ok(InitialTurnOutcome::Ready(Box::new(InitialTurnState {
                guard,
                turn_plan: plan,
                rule_usage: AiRuleRunUsage::default(),
            })))
        }
    }
}
