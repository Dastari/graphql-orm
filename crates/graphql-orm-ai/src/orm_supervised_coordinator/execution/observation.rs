//! Post-provider observation, rule accounting, provider-turn checkpointing,
//! terminal output persistence, and delegation to mutation dispatch.

use super::super::coordinator::AiSupervisedAgentCoordinator;
use super::super::types::AiSupervisedAgentRunOutcome;
use super::provider::ExecutedProviderTurn;
use crate::{
    AiAgentLoopGuard, AiAgentLoopTurn, AiAgentRecoveryPhase, AiError, AiRunCompletion, AiRunLease,
    AiRunState,
};

impl AiSupervisedAgentCoordinator {
    pub(super) async fn observe_and_finish_turn(
        &self,
        executed: ExecutedProviderTurn,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let ExecutedProviderTurn {
            mut lease,
            mut guard,
            result,
            classified_bindings,
            native_execution,
            scope,
            correlation_id,
            route,
            planned_rules,
            mut rule_usage,
        } = executed;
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
                return self
                    .finalize_native_pending_approval(
                        lease,
                        &guard,
                        &result,
                        execution,
                        pending,
                        &scope,
                        &correlation_id,
                        &route,
                        &planned_rules,
                        rule_usage,
                    )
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
            AiAgentLoopTurn::Completed => self.complete_provider_turn(lease, &guard, &result).await,
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index,
                call_count,
            } => {
                self.handle_tool_call_turn(
                    lease,
                    guard,
                    result,
                    &classified_bindings,
                    scope,
                    correlation_id,
                    route,
                    planned_rules,
                    rule_usage,
                    provider_turn_index,
                    call_count,
                )
                .await
            }
        }
    }

    async fn complete_provider_turn(
        &self,
        mut lease: AiRunLease,
        guard: &AiAgentLoopGuard,
        result: &crate::AiProviderCallResult,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let persisted = match crate::orm_support::heap_future(|| {
            self.output_writer.persist_output(&lease, result)
        })
        .await
        {
            Ok(persisted) => persisted,
            Err(_) => {
                if let (Some(service), Some(claim)) = (
                    &self.provider_session_service,
                    result.provider_session_claim(),
                ) {
                    let _ = service
                        .require_cleanup(claim, "provider_session_output_uncertain")
                        .await;
                }
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        guard,
                        AiAgentRecoveryPhase::ProviderOutput,
                        "supervised_output_uncertain",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        let message_id = persisted.message_id();
        lease = persisted.into_lease();
        if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
            .await?
            .is_some()
        {
            crate::orm_support::heap_future(|| {
                self.invalidate_result_provider_session(
                    result,
                    "provider_session_cancelled_after_output",
                )
            })
            .await;
            return Ok(AiSupervisedAgentRunOutcome::Cancelled {
                provider_turns: guard.provider_turns(),
                total_tool_calls: guard.total_tool_calls(),
            });
        }
        let provider_session_commit = match result.provider_session_commit(message_id) {
            Ok(Some(commit)) => {
                let Some(service) = &self.provider_session_service else {
                    crate::orm_support::heap_future(|| {
                        self.invalidate_result_provider_session(
                            result,
                            "provider_session_commit_service_unavailable",
                        )
                    })
                    .await;
                    return crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            guard,
                            AiAgentRecoveryPhase::ProviderOutput,
                            "provider_session_commit_service_unavailable",
                            result.provider_response_id(),
                        )
                    })
                    .await;
                };
                let claim = result.provider_session_claim().ok_or(AiError::Conflict)?;
                Some((service.clone(), claim.clone(), commit))
            }
            Ok(None) => None,
            Err(_) => {
                if let (Some(service), Some(claim)) = (
                    &self.provider_session_service,
                    result.provider_session_claim(),
                ) {
                    let _ = service
                        .require_cleanup(claim, "provider_session_commit_proof_invalid")
                        .await;
                }
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        guard,
                        AiAgentRecoveryPhase::ProviderOutput,
                        "provider_session_commit_proof_invalid",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        let completion = AiRunCompletion::new(
            AiRunState::Completed,
            "supervised_agent_completed",
            None,
            result.provider_response_id().map(str::to_owned),
        )?;
        if let Err(error) =
            crate::orm_support::heap_future(|| self.run_control.finish(&lease, completion)).await
        {
            if let Some((service, claim, _)) = &provider_session_commit {
                let _ = service
                    .require_cleanup(claim, "provider_session_terminal_write_uncertain")
                    .await;
            }
            return Err(error);
        }
        if let Some((service, claim, commit)) = provider_session_commit {
            if result.is_withheld_native_task_context() {
                // This tool-free thread is a restricted completed-task projection.
                // Do not leave its empty offering as the next ordinary run's thread.
                let _ = service
                    .require_cleanup(&claim, "native_withheld_task_context_completed")
                    .await;
            } else if service.commit_turn(&lease, &claim, commit).await.is_err() {
                let _ = service
                    .require_cleanup(&claim, "provider_session_commit_uncertain")
                    .await;
            }
        }
        Ok(AiSupervisedAgentRunOutcome::Completed {
            message_id,
            provider_turns: guard.provider_turns(),
            total_tool_calls: guard.total_tool_calls(),
        })
    }
}
