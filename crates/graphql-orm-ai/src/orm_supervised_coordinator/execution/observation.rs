//! Post-provider observation fencing, rule/budget verification, checkpoint persistence, and dispatch.

use super::provider::DispatchedProviderTurn;
use crate::orm_supervised_coordinator::coordinator::AiSupervisedAgentCoordinator;
use crate::orm_supervised_coordinator::types::AiSupervisedAgentRunOutcome;
use crate::{AiAgentLoopTurn, AiAgentRecoveryPhase, AiError};

impl AiSupervisedAgentCoordinator {
    pub(super) async fn observe_provider_turn_result(
        &self,
        dispatched: Box<DispatchedProviderTurn>,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let DispatchedProviderTurn {
            mut lease,
            mut guard,
            classified_bindings,
            native_execution,
            result,
            scope,
            correlation_id,
            route,
            planned_rules,
            mut rule_usage,
        } = *dispatched;
        if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
            .await?
            .is_some()
        {
            crate::orm_support::heap_future(|| {
                self.invalidate_result_provider_session(
                    &result,
                    "provider_session_cancelled_after_turn",
                )
            })
            .await;
            return Ok(AiSupervisedAgentRunOutcome::Cancelled {
                provider_turns: guard.provider_turns(),
                total_tool_calls: guard.total_tool_calls(),
            });
        }
        let observed = match guard.observe_provider_turn(&result) {
            Ok(observed) => observed,
            Err(_) => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_turn_binding_failed",
                    )
                })
                .await;
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_provider_turn_binding_failed",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        let current_rules = match crate::orm_support::heap_future(|| {
            self.rule_resolver.resolve_rules(&lease, &scope)
        })
        .await
        {
            Ok(current) if current.rules().fingerprint() == planned_rules.fingerprint() => current,
            _ => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_rule_changed_after_provider",
                    )
                })
                .await;
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_rule_changed_after_provider",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        if let Some(execution) = &native_execution {
            rule_usage = execution.state.lock().await.usage;
        }
        rule_usage = match rule_usage.accept_provider_with_web_searches(
            result.usage(),
            result.builtin_usage().web_search_calls(),
            &current_rules,
        ) {
            Ok(usage) => usage,
            Err(_) => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_rule_budget_exceeded",
                    )
                })
                .await;
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_rule_budget_exceeded",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        if let Some(execution) = &native_execution {
            let pending = execution.state.lock().await.pending.clone();
            if let Some(pending) = pending {
                return crate::orm_support::heap_future(|| {
                    self.finalize_native_pending_approval(
                        lease,
                        &guard,
                        execution,
                        &pending,
                        &result,
                        &scope,
                        &correlation_id,
                        &route,
                        &planned_rules,
                        rule_usage,
                    )
                })
                .await;
            }
        }
        lease = match crate::orm_support::heap_future(|| {
            self.checkpoint_writer.persist_provider_turn(
                &lease,
                &result,
                &scope,
                &correlation_id,
                &route,
                &planned_rules,
                rule_usage,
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
                        "provider_session_checkpoint_uncertain",
                    )
                })
                .await;
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_provider_checkpoint_uncertain",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        match observed {
            AiAgentLoopTurn::Completed => {
                crate::orm_support::heap_future(|| {
                    self.finish_completed_turn(lease, &guard, &result)
                })
                .await
            }
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index,
                call_count,
            } => {
                crate::orm_support::heap_future(|| {
                    self.handle_tool_call_turn(
                        lease,
                        guard,
                        &classified_bindings,
                        &result,
                        &scope,
                        &correlation_id,
                        &route,
                        &planned_rules,
                        rule_usage,
                        provider_turn_index,
                        call_count,
                    )
                })
                .await
            }
        }
    }
}
