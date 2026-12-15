//! Fenced execution, checkpointing, adoption, and continuation for automatic
//! mutations.

use super::super::coordinator::AiSupervisedAgentCoordinator;
use super::super::types::AiSupervisedAgentRunOutcome;
use crate::run_state::is_operational_failure;
use crate::{
    AiAgentLoopGuard, AiAgentRecoveryPhase, AiApplicationToolCallContext, AiError,
    AiResolvedRuleSet, AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
};

impl AiSupervisedAgentCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn execute_automatic_mutation_turn(
        &self,
        mut lease: AiRunLease,
        mut guard: AiAgentLoopGuard,
        result: crate::AiProviderCallResult,
        context: AiApplicationToolCallContext,
        scope: AiScope,
        correlation_id: String,
        route: AiToolResultEgressRoute,
        planned_rules: AiResolvedRuleSet,
        completed_rule_usage: AiRuleRunUsage,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let outcome = match crate::orm_support::heap_future(|| {
            self.automatic_executor
                .execute(&lease, &result, context, route.clone())
        })
        .await
        {
            Ok(outcome) => outcome,
            Err(_) => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_automatic_mutation_uncertain",
                    )
                })
                .await;
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "automatic_mutation_uncertain",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        let Some(persisted) = outcome.persisted() else {
            crate::orm_support::heap_future(|| {
                self.invalidate_result_provider_session(
                    &result,
                    "provider_session_automatic_mutation_recovery",
                )
            })
            .await;
            return Ok(AiSupervisedAgentRunOutcome::RecoveryRequired {
                phase: AiAgentRecoveryPhase::ApplicationTool,
                provider_turns: guard.provider_turns(),
                total_tool_calls: guard.total_tool_calls(),
            });
        };
        if guard.observe_tool_result(persisted).is_err() {
            crate::orm_support::heap_future(|| {
                self.invalidate_result_provider_session(
                    &result,
                    "provider_session_automatic_result_invalid",
                )
            })
            .await;
            return crate::orm_support::heap_future(|| {
                self.finish_recovery(
                    persisted.lease(),
                    &guard,
                    AiAgentRecoveryPhase::ApplicationTool,
                    "automatic_mutation_result_invalid",
                    result.provider_response_id(),
                )
            })
            .await;
        }
        if crate::orm_support::heap_future(|| self.run_control.cancellation(persisted.lease()))
            .await?
            .is_some()
        {
            crate::orm_support::heap_future(|| {
                self.invalidate_result_provider_session(
                    &result,
                    "provider_session_automatic_cancelled_after_effect",
                )
            })
            .await;
            return crate::orm_support::heap_future(|| {
                self.finish_recovery(
                    persisted.lease(),
                    &guard,
                    AiAgentRecoveryPhase::ApplicationTool,
                    "automatic_mutation_cancelled_after_effect",
                    result.provider_response_id(),
                )
            })
            .await;
        }
        let continuation = match guard.continuation() {
            Ok(continuation) => continuation,
            Err(_) => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_automatic_continuation_invalid",
                    )
                })
                .await;
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        persisted.lease(),
                        &guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "automatic_mutation_continuation_invalid",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        lease = match crate::orm_support::heap_future(|| {
            self.checkpoint_writer.persist_automatic_mutation_batch(
                persisted.lease(),
                &result,
                persisted,
                &continuation,
                &scope,
                &correlation_id,
                &route,
                &planned_rules,
                completed_rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
        })
        .await
        {
            Ok(renewed) => renewed,
            Err(_) => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_automatic_checkpoint_uncertain",
                    )
                })
                .await;
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        persisted.lease(),
                        &guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "automatic_mutation_checkpoint_uncertain",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        let adopted = match crate::orm_support::heap_future(|| {
            self.checkpoint_control.adopt_automatic(&lease)
        })
        .await
        {
            Ok(Some(adopted)) => adopted,
            // The mutation has run and its result is protected in this
            // checkpoint, so another attempt can continue from it.
            Err(error) if is_operational_failure(&error) => {
                return crate::orm_support::heap_future(|| {
                    self.leave_to_next_attempt(
                        &lease,
                        "automatic_mutation_checkpoint_adoption_failed",
                        error,
                        guard.provider_turns(),
                        guard.total_tool_calls(),
                    )
                })
                .await;
            }
            Ok(None) | Err(_) => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_automatic_adoption_failed",
                    )
                })
                .await;
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "automatic_mutation_checkpoint_adoption_failed",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        crate::orm_support::heap_future(|| self.continue_from_automatic(lease, adopted)).await
    }
}
