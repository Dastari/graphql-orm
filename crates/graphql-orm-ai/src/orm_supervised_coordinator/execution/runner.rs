//! Iterative turn runner and heap-boxed turn-step driver for the supervised
//! coordinator.

use super::super::coordinator::AiSupervisedAgentCoordinator;
use super::super::plan::AiSupervisedAgentTurnPlan;
use super::super::types::AiSupervisedAgentRunOutcome;
use super::preflight::PreflightOutcome;
use super::provider::ProviderPhaseOutcome;
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedSupervisedToolBatch, AiAgentLoopGuard, AiError,
    AiRuleRunUsage, AiRunLease,
};

// A definitely unstarted replacement is a new polling pass, not a nested
// invocation retaining the first pass's entire frame and local proofs.
pub(super) struct UnstartedTurnRetry {
    pub(super) lease: AiRunLease,
    pub(super) guard: AiAgentLoopGuard,
    pub(super) plan: AiSupervisedAgentTurnPlan,
    pub(super) rule_usage: AiRuleRunUsage,
}

pub(super) enum SupervisedTurnStep {
    Finished(AiSupervisedAgentRunOutcome),
    Retry(Box<UnstartedTurnRetry>),
}

impl AiSupervisedAgentCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::orm_supervised_coordinator) async fn execute_turn(
        &self,
        mut lease: AiRunLease,
        mut guard: AiAgentLoopGuard,
        mut plan: AiSupervisedAgentTurnPlan,
        mut rule_usage: AiRuleRunUsage,
        mut adopted: Option<&AiAdoptedSupervisedToolBatch>,
        mut adopted_automatic: Option<&AiAdoptedAutomaticMutationBatch>,
        mut adopted_subscription: Option<&crate::AiAdoptedReadOnlyToolBatch>,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let mut retried = false;
        loop {
            let step = self
                .boxed_turn_step(
                    lease,
                    guard,
                    plan,
                    rule_usage,
                    adopted.take(),
                    adopted_automatic.take(),
                    adopted_subscription.take(),
                    !retried,
                )
                .await?;
            match step {
                SupervisedTurnStep::Finished(outcome) => return Ok(outcome),
                SupervisedTurnStep::Retry(next) => {
                    if retried {
                        return Err(AiError::Conflict);
                    }
                    let UnstartedTurnRetry {
                        lease: next_lease,
                        guard: next_guard,
                        plan: next_plan,
                        rule_usage: next_usage,
                    } = *next;
                    lease = next_lease;
                    guard = next_guard;
                    plan = next_plan;
                    rule_usage = next_usage;
                    retried = true;
                }
            }
        }
    }

    // Construct a pass here, then release construction temporaries before
    // polling it. The driver drops a complete pass before one replacement.
    #[allow(clippy::too_many_arguments)]
    fn boxed_turn_step<'a>(
        &'a self,
        lease: AiRunLease,
        guard: AiAgentLoopGuard,
        plan: AiSupervisedAgentTurnPlan,
        rule_usage: AiRuleRunUsage,
        adopted: Option<&'a AiAdoptedSupervisedToolBatch>,
        adopted_automatic: Option<&'a AiAdoptedAutomaticMutationBatch>,
        adopted_subscription: Option<&'a crate::AiAdoptedReadOnlyToolBatch>,
        allow_unstarted_retry: bool,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<SupervisedTurnStep, AiError>> + Send + 'a>,
    > {
        crate::orm_support::heap_future(|| {
            self.execute_turn_step(
                lease,
                guard,
                plan,
                rule_usage,
                adopted,
                adopted_automatic,
                adopted_subscription,
                allow_unstarted_retry,
            )
        })
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_turn_step(
        &self,
        lease: AiRunLease,
        guard: AiAgentLoopGuard,
        plan: AiSupervisedAgentTurnPlan,
        rule_usage: AiRuleRunUsage,
        adopted: Option<&AiAdoptedSupervisedToolBatch>,
        adopted_automatic: Option<&AiAdoptedAutomaticMutationBatch>,
        adopted_subscription: Option<&crate::AiAdoptedReadOnlyToolBatch>,
        allow_unstarted_retry: bool,
    ) -> Result<SupervisedTurnStep, AiError> {
        let prepared = match crate::orm_support::heap_future(|| {
            self.prepare_turn_preflight(
                lease,
                guard,
                plan,
                rule_usage,
                adopted,
                adopted_automatic,
                adopted_subscription,
                allow_unstarted_retry,
            )
        })
        .await?
        {
            PreflightOutcome::Finished(outcome) => {
                return Ok(SupervisedTurnStep::Finished(outcome));
            }
            PreflightOutcome::Ready(prepared) => *prepared,
        };
        let executed = match crate::orm_support::heap_future(|| {
            self.execute_provider_phase(prepared)
        })
        .await?
        {
            ProviderPhaseOutcome::Finished(outcome) => {
                return Ok(SupervisedTurnStep::Finished(outcome));
            }
            ProviderPhaseOutcome::Retry(next) => return Ok(SupervisedTurnStep::Retry(next)),
            ProviderPhaseOutcome::Completed(executed) => *executed,
        };
        crate::orm_support::heap_future(|| self.observe_and_finish_turn(executed))
            .await
            .map(SupervisedTurnStep::Finished)
    }
}
