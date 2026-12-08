//! Per-turn execution loop, checkpoint consumption, provider dispatch, and observation fencing.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::coordinator::{AiSupervisedAgentCoordinator, SupervisedTurnStep, UnstartedTurnRetry};
use super::heartbeat::SupervisedProviderTurnFailure;
use super::native::{NativeExecution, NativeState};
use super::plan::AiSupervisedAgentTurnPlan;
use super::replan::UnstartedReplanOutcome;
use super::types::AiSupervisedAgentRunOutcome;
use crate::{
    AiAdoptedAutomaticMutationBatch, AiAdoptedSupervisedToolBatch, AiAgentLoopGuard,
    AiAgentLoopTurn, AiAgentRecoveryPhase, AiError, AiRuleRunUsage, AiRunLease,
};

impl AiSupervisedAgentCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn execute_turn(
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
        mut lease: AiRunLease,
        mut guard: AiAgentLoopGuard,
        plan: AiSupervisedAgentTurnPlan,
        mut rule_usage: AiRuleRunUsage,
        adopted: Option<&AiAdoptedSupervisedToolBatch>,
        adopted_automatic: Option<&AiAdoptedAutomaticMutationBatch>,
        adopted_subscription: Option<&crate::AiAdoptedReadOnlyToolBatch>,
        allow_unstarted_retry: bool,
    ) -> Result<SupervisedTurnStep, AiError> {
        if !guard.can_begin_provider_turn() {
            return (crate::orm_support::heap_future(|| {
                self.finish_failed(&lease, &guard, "supervised_provider_turn_limit_reached")
            })
            .await)
                .map(SupervisedTurnStep::Finished);
        }
        let native_mode = plan.native;
        let (
            provider_plan,
            provider_session,
            scope,
            correlation_id,
            route,
            planned_rules,
            uses_byok,
            capability_delivery,
        ) = plan.into_parts();
        let resolution = match crate::orm_support::heap_future(|| {
            self.rule_resolver.resolve_rules(&lease, &scope)
        })
        .await
        {
            Ok(resolution) if resolution.rules().fingerprint() == planned_rules.fingerprint() => {
                resolution
            }
            _ => {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_rule_plan_stale")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        };
        let started_usage = match rule_usage.validate(&resolution) {
            Ok(usage) => usage,
            Err(_) => {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_rule_duration_exceeded")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        };
        if (if native_mode {
            provider_plan.project_classified_rule_usage(&resolution, started_usage, uses_byok)
        } else {
            provider_plan.project_supervised_rule_usage(&resolution, started_usage, uses_byok)
        })
        .is_err()
        {
            return (crate::orm_support::heap_future(|| {
                self.finish_failed(&lease, &guard, "supervised_rule_plan_denied")
            })
            .await)
                .map(SupervisedTurnStep::Finished);
        }
        rule_usage = started_usage;
        if let Some(adopted) = adopted {
            lease = match crate::orm_support::heap_future(|| {
                self.checkpoint_control.consume(&lease, adopted)
            })
            .await
            {
                Ok(renewed) => renewed,
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "supervised_checkpoint_consumption_failed",
                            None,
                        )
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            let final_rules = match crate::orm_support::heap_future(|| {
                self.rule_resolver.resolve_rules(&lease, &scope)
            })
            .await
            {
                Ok(current)
                    if current.rules().fingerprint() == planned_rules.fingerprint()
                        && rule_usage.validate(&current).is_ok() =>
                {
                    current
                }
                _ => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_failed(&lease, &guard, "supervised_rule_changed_after_consume")
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            if (if native_mode {
                provider_plan.project_classified_rule_usage(&final_rules, rule_usage, uses_byok)
            } else {
                provider_plan.project_supervised_rule_usage(&final_rules, rule_usage, uses_byok)
            })
            .is_err()
            {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "supervised_rule_denied_after_consume")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        } else if let Some(adopted) = adopted_automatic {
            lease = match crate::orm_support::heap_future(|| {
                self.checkpoint_control.consume_automatic(&lease, adopted)
            })
            .await
            {
                Ok(renewed) => renewed,
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "automatic_checkpoint_consumption_failed",
                            None,
                        )
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            let final_rules = match crate::orm_support::heap_future(|| {
                self.rule_resolver.resolve_rules(&lease, &scope)
            })
            .await
            {
                Ok(current)
                    if current.rules().fingerprint() == planned_rules.fingerprint()
                        && rule_usage.validate(&current).is_ok() =>
                {
                    current
                }
                _ => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_failed(&lease, &guard, "automatic_rule_changed_after_consume")
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            if (if native_mode {
                provider_plan.project_classified_rule_usage(&final_rules, rule_usage, uses_byok)
            } else {
                provider_plan.project_supervised_rule_usage(&final_rules, rule_usage, uses_byok)
            })
            .is_err()
            {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "automatic_rule_denied_after_consume")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        } else if let Some(adopted) = adopted_subscription {
            lease = match crate::orm_support::heap_future(|| {
                self.checkpoint_control
                    .consume_subscription(&lease, adopted)
            })
            .await
            {
                Ok(renewed) => renewed,
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "subscription_checkpoint_consumption_failed",
                            None,
                        )
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            let final_rules = match crate::orm_support::heap_future(|| {
                self.rule_resolver.resolve_rules(&lease, &scope)
            })
            .await
            {
                Ok(current)
                    if current.rules().fingerprint() == planned_rules.fingerprint()
                        && rule_usage.validate(&current).is_ok() =>
                {
                    current
                }
                _ => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_failed(
                            &lease,
                            &guard,
                            "subscription_rule_changed_after_consume",
                        )
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            };
            if (if native_mode {
                provider_plan.project_classified_rule_usage(&final_rules, rule_usage, uses_byok)
            } else {
                provider_plan.project_supervised_rule_usage(&final_rules, rule_usage, uses_byok)
            })
            .is_err()
            {
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "subscription_rule_denied_after_consume")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        }
        let unstarted_replan = if native_mode && allow_unstarted_retry {
            capability_delivery
                .as_ref()
                .zip(provider_session.as_ref())
                .and_then(|(delivery, session)| {
                    crate::AiUnstartedStaticOfferingReplan::prepare(
                        &provider_plan,
                        delivery,
                        session,
                    )
                })
        } else {
            None
        };
        let classified_bindings = provider_plan.clone();
        let resumed_checkpoint =
            adopted.is_some() || adopted_automatic.is_some() || adopted_subscription.is_some();
        let reclaimed = if resumed_checkpoint && provider_session.is_some() {
            let Some(service) = &self.provider_session_service else {
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "provider_session_reclaim_service_unavailable",
                        None,
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            };
            match service.reclaim_after_wait(&lease).await {
                Ok(claim) => Some((service.clone(), claim)),
                Err(_) => {
                    return (crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ProviderTurn,
                            "provider_session_wait_reclaim_failed",
                            None,
                        )
                    })
                    .await)
                        .map(SupervisedTurnStep::Finished);
                }
            }
        } else {
            None
        };
        let native_execution = if native_mode {
            let services = self
                .native_services
                .clone()
                .ok_or(AiError::RuntimeNotReady)?;
            if provider_session.is_none() {
                return Err(AiError::Conflict);
            }
            Some(Arc::new(NativeExecution {
                services,
                run_control: self.run_control.clone(),
                rules: self.rule_resolver.clone(),
                scope: scope.clone(),
                correlation: correlation_id.clone(),
                route: route.clone(),
                fingerprint: planned_rules.fingerprint().to_owned(),
                turn: guard.provider_turns(),
                maximum_calls: guard.remaining_tool_capacity(),
                plan: provider_plan.clone(),
                capability_delivery,
                state: Mutex::new(NativeState {
                    usage: rule_usage,
                    calls: 0,
                    pending: None,
                    failure_lease: None,
                }),
            }))
        } else {
            None
        };
        let provider_result = if let Some(session_plan) = provider_session {
            let Some(service) = &self.provider_session_service else {
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "provider_session_service_unavailable",
                        None,
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            };
            // Provider execution nests reset, cleanup and generated fenced writes.
            // Heap-pin its state so those frames do not accumulate with this step.
            crate::orm_support::heap_future(|| {
                self.execute_retained_provider_with_heartbeats(
                    &mut lease,
                    provider_plan,
                    session_plan,
                    service.clone(),
                    native_execution.clone().map(|execution| {
                        execution as Arc<dyn crate::AiProviderDynamicToolExecution>
                    }),
                )
            })
            .await
        } else {
            crate::orm_support::heap_future(|| {
                self.execute_provider_with_heartbeats(&mut lease, provider_plan)
            })
            .await
        };
        let result = match provider_result {
            Ok(result) => {
                // Before any later check can fail the turn: the provider
                // already holds the response.
                crate::orm_support::heap_future(|| {
                    self.run_control
                        .record_retained_provider_response(&lease, &result)
                })
                .await?;
                result
            }
            Err(SupervisedProviderTurnFailure::Provider) => {
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
                    .await?
                    .is_some()
                {
                    return Ok(SupervisedTurnStep::Finished(
                        AiSupervisedAgentRunOutcome::Cancelled {
                            provider_turns: guard.provider_turns(),
                            total_tool_calls: guard.total_tool_calls(),
                        },
                    ));
                }
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_provider_turn_uncertain",
                        None,
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
            Err(SupervisedProviderTurnFailure::BudgetDenied) => {
                if let Some(context) = unstarted_replan {
                    // The completed execution future owns no transport/effect. Release every
                    // SDK clone before offering mutable static configuration to the host.
                    drop(classified_bindings);
                    drop(native_execution);
                    match crate::orm_support::heap_future(|| {
                        self.handle_unstarted_budget_denial_replan(
                            &lease,
                            &guard,
                            &context,
                            uses_byok,
                            &route,
                            &planned_rules,
                        )
                    })
                    .await?
                    {
                        UnstartedReplanOutcome::Finished(outcome) => {
                            return Ok(SupervisedTurnStep::Finished(outcome));
                        }
                        UnstartedReplanOutcome::Retry(next) => {
                            // The original checkpoint was already consumed; the replacement pass only
                            // prices/discloses the same continuation and never consumes or invokes it again.
                            return Ok(SupervisedTurnStep::Retry(Box::new(UnstartedTurnRetry {
                                lease,
                                guard,
                                plan: *next,
                                rule_usage,
                            })));
                        }
                        UnstartedReplanOutcome::NoReplacement => {}
                    }
                }
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                // A pre-transport reservation denial is certain and local: it
                // consumed no provider turn and left no reservation held.
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_budget_denied")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
            Err(SupervisedProviderTurnFailure::PreTransportProvider) => {
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                // The adapter proved that no business turn crossed the
                // provider boundary. The reservation has already been
                // released and retained-session cleanup, when applicable,
                // has been durably fenced by the call executor.
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_pre_transport_failed")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
            Err(SupervisedProviderTurnFailure::StatelessNativeItemRejected) => {
                if let Some((service, claim)) = &reclaimed {
                    let _ = service
                        .require_cleanup(claim, "provider_session_reclaimed_handoff_failed")
                        .await;
                }
                return (crate::orm_support::heap_future(|| {
                    self.finish_failed(&lease, &guard, "provider_native_item_rejected")
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
            Err(SupervisedProviderTurnFailure::LeaseLost(error)) => return Err(error),
        };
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
            return Ok(SupervisedTurnStep::Finished(
                AiSupervisedAgentRunOutcome::Cancelled {
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                },
            ));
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
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_provider_turn_binding_failed",
                        result.provider_response_id(),
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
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
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_rule_changed_after_provider",
                        result.provider_response_id(),
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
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
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_rule_budget_exceeded",
                        result.provider_response_id(),
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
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
                .await
                .map(SupervisedTurnStep::Finished);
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
                return (crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        &guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "supervised_provider_checkpoint_uncertain",
                        result.provider_response_id(),
                    )
                })
                .await)
                    .map(SupervisedTurnStep::Finished);
            }
        };
        let outcome = match observed {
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
        };
        outcome.map(SupervisedTurnStep::Finished)
    }
}
