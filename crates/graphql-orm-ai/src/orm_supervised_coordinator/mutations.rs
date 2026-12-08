//! Classified mutation dispatch, approval staging, and native approval finalization.

use super::coordinator::AiSupervisedAgentCoordinator;
use super::native::NativeExecution;
use super::plan::plan_binding;
use super::types::AiSupervisedAgentRunOutcome;
use crate::{
    AiAgentLoopGuard, AiAgentRecoveryPhase, AiApplicationToolCallContext, AiError,
    AiProviderCallPlan, AiResolvedRuleSet, AiRuleRunUsage, AiRunLease, AiRunState, AiScope,
    AiToolResultEgressRoute,
};

impl AiSupervisedAgentCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn finalize_native_pending_approval(
        &self,
        mut lease: AiRunLease,
        guard: &AiAgentLoopGuard,
        execution: &NativeExecution,
        pending: &crate::AiPreparedNativeApproval,
        result: &crate::AiProviderCallResult,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        planned_rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        // Keep generated-write finalization out of every turn frame.
        let prepared = Box::pin(async {
            let renewed = execution
                .services
                .checkpoints
                .persist_native_approval_provider_turn(
                    &lease,
                    result,
                    pending,
                    scope,
                    correlation_id,
                    route,
                    planned_rules,
                    rule_usage,
                    guard.provider_turns(),
                    guard.total_tool_calls(),
                )
                .await?;
            lease = renewed;
            let expires = self
                .clock
                .now()
                .checked_add(self.limits.approval_ttl)
                .ok_or(AiError::PersistenceFailed)?;
            execution
                .services
                .consequential
                .finalize_prepared_approval(
                    &lease,
                    result,
                    pending,
                    expires,
                    self.limits.recent_mfa_required,
                )
                .await
        })
        .await;
        match prepared {
            Ok(wait) if wait.lease().state() == AiRunState::WaitingApproval => {
                Ok(AiSupervisedAgentRunOutcome::WaitingApproval {
                    approval_id: wait.approval_id(),
                    tool_call_id: wait.tool_call_id(),
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                })
            }
            _ => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        result,
                        "native_approval_finalization_uncertain",
                    )
                })
                .await;
                crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "native_approval_finalization_uncertain",
                        result.provider_response_id(),
                    )
                })
                .await
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn handle_tool_call_turn(
        &self,
        mut lease: AiRunLease,
        mut guard: AiAgentLoopGuard,
        classified_bindings: &AiProviderCallPlan,
        result: &crate::AiProviderCallResult,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        planned_rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
        provider_turn_index: u32,
        call_count: usize,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        if call_count != 1 || result.provider_response_id().is_none() {
            crate::orm_support::heap_future(|| {
                self.invalidate_result_provider_session(
                    result,
                    "provider_session_tool_batch_unsupported",
                )
            })
            .await;
            return crate::orm_support::heap_future(|| {
                self.finish_failed(&lease, &guard, "supervised_tool_batch_unsupported")
            })
            .await;
        }
        if !guard.has_provider_turn_capacity() {
            crate::orm_support::heap_future(|| {
                self.invalidate_result_provider_session(
                    result,
                    "provider_session_continuation_limit_reached",
                )
            })
            .await;
            return crate::orm_support::heap_future(|| {
                self.finish_failed(&lease, &guard, "supervised_continuation_limit_reached")
            })
            .await;
        }
        let binding = match plan_binding(classified_bindings, result) {
            Some(binding) => binding,
            None => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        result,
                        "provider_session_classified_binding_missing",
                    )
                })
                .await;
                return crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "classified_mutation_binding_missing")
                })
                .await;
            }
        };
        let rules = match crate::orm_support::heap_future(|| {
            self.rule_resolver.resolve_rules(&lease, scope)
        })
        .await
        {
            Ok(current)
                if current.rules().fingerprint() == planned_rules.fingerprint()
                    && current.rules().constrain_tool(
                        result.tool_calls()[0].tool_fingerprint(),
                        binding.0,
                        binding.1,
                    ) == Some(binding.1) =>
            {
                current
            }
            _ => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        result,
                        "provider_session_tool_rule_denied",
                    )
                })
                .await;
                return crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_tool_rule_denied")
                })
                .await;
            }
        };
        let completed_rule_usage = match rule_usage.accept_tool_calls(1, &rules) {
            Ok(usage) => usage,
            Err(_) => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        result,
                        "provider_session_rule_steps_exceeded",
                    )
                })
                .await;
                return crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_rule_steps_exceeded")
                })
                .await;
            }
        };
        let context = AiApplicationToolCallContext::new(
            provider_turn_index,
            0,
            scope.clone(),
            correlation_id.to_owned(),
            result.budget_reservation_id().0.to_string(),
        )?;
        if binding
            == (
                crate::ToolMaturity::AutonomousWrite,
                crate::AiApprovalRule::None,
            )
        {
            let outcome = match crate::orm_support::heap_future(|| {
                self.automatic_executor
                    .execute(&lease, result, context, route.clone())
            })
            .await
            {
                Ok(outcome) => outcome,
                Err(_) => {
                    crate::orm_support::heap_future(|| {
                        self.invalidate_result_provider_session(
                            result,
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
                        result,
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
                        result,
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
                        result,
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
                            result,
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
                    result,
                    persisted,
                    &continuation,
                    scope,
                    correlation_id,
                    route,
                    planned_rules,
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
                            result,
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
                Ok(None) | Err(_) => {
                    crate::orm_support::heap_future(|| {
                        self.invalidate_result_provider_session(
                            result,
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
            return crate::orm_support::heap_future(|| {
                self.continue_from_automatic(lease, adopted)
            })
            .await;
        }
        let expires_at = self
            .clock
            .now()
            .checked_add(self.limits.approval_ttl)
            .ok_or(AiError::PersistenceFailed)?;
        let wait = match crate::orm_support::heap_future(|| {
            self.approval_stager.stage(
                &lease,
                result,
                context,
                expires_at,
                self.limits.recent_mfa_required,
            )
        })
        .await
        {
            Ok(wait) => wait,
            Err(_) => {
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "supervised_approval_staging_uncertain",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        if wait.lease().state() != AiRunState::WaitingApproval {
            return Err(AiError::Conflict);
        }
        Ok(AiSupervisedAgentRunOutcome::WaitingApproval {
            approval_id: wait.approval_id(),
            tool_call_id: wait.tool_call_id(),
            provider_turns: guard.provider_turns(),
            total_tool_calls: guard.total_tool_calls(),
        })
    }
}
