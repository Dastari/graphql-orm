//! Main fenced coordinator turn loop and provider-turn orchestration.

use std::sync::Arc;

use super::adoption::InitialTurnOutcome;
use super::coordinator::AiReadOnlyAgentCoordinator;
use super::dynamic_tools::ReadOnlyDynamicToolExecution;
use super::heartbeat::ProviderTurnFailure;
use super::plan::AiReadOnlyAgentTurnMode;
use super::tool_batch::{ToolBatchContext, ToolBatchOutcome};
use super::types::{
    AiAgentRecoveryPhase, AiProviderSessionDeferralReason, AiReadOnlyAgentRunOutcome,
    AiReadOnlyAgentRunOutcome::{Cancelled, Deferred},
};
use crate::{AiAgentLoopTurn, AiError, AiProviderDynamicToolExecution, AiRunLease};

impl AiReadOnlyAgentCoordinator {
    pub(super) async fn execute_claimed_inner(
        &self,
        claimed: &AiRunLease,
    ) -> Result<AiReadOnlyAgentRunOutcome, AiError> {
        let mut lease = match self.run_control.start(claimed).await {
            Ok(lease) => lease,
            Err(error) => {
                if self.run_control.cancellation(claimed).await?.is_some() {
                    return Ok(Cancelled {
                        provider_turns: 0,
                        total_tool_calls: 0,
                    });
                }
                return Err(error);
            }
        };
        if self.run_control.cancellation(&lease).await?.is_some() {
            return Ok(Cancelled {
                provider_turns: 0,
                total_tool_calls: 0,
            });
        }
        let (mut guard, mut turn_plan, mut rule_usage) = match self
            .prepare_initial_turn(&mut lease)
            .await?
        {
            InitialTurnOutcome::Ready(state) => (state.guard, state.turn_plan, state.rule_usage),
            InitialTurnOutcome::Finished(outcome) => return Ok(outcome),
        };
        let mut capability_delivery: Option<crate::AiCapabilityDeliveryTurn> = None;
        let mut capability_delivery_initialized = false;

        loop {
            if self.run_control.cancellation(&lease).await?.is_some() {
                return Ok(Cancelled {
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                });
            }
            if !guard.can_begin_provider_turn() {
                return self
                    .finish_failed(&lease, &guard, "provider_turn_limit_reached")
                    .await;
            }
            let (
                provider_plan,
                scope,
                correlation_id,
                mode,
                planned_rules,
                uses_byok,
                provider_session_plan,
                turn_capability_delivery,
            ) = turn_plan.into_parts();
            match (
                capability_delivery_initialized,
                &capability_delivery,
                &turn_capability_delivery,
            ) {
                (false, _, None) => {
                    capability_delivery_initialized = true;
                }
                (false, _, Some(delivery))
                    if delivery.matches_offered_tools(provider_plan.offered_tools()) =>
                {
                    capability_delivery = turn_capability_delivery.clone();
                    capability_delivery_initialized = true;
                }
                (true, None, None) => {}
                (true, Some(existing), Some(delivery))
                    if delivery.matches_offered_tools(provider_plan.offered_tools())
                        && existing.shares_run_state(delivery) =>
                {
                    capability_delivery = turn_capability_delivery.clone();
                }
                _ => {
                    return self
                        .finish_failed(&lease, &guard, "capability_delivery_surface_invalid")
                        .await;
                }
            }
            let resolution = match self.rule_resolver.resolve_rules(&lease, &scope).await {
                Ok(resolution)
                    if resolution.rules().fingerprint() == planned_rules.fingerprint() =>
                {
                    resolution
                }
                _ => {
                    return self
                        .finish_failed(&lease, &guard, "agent_rule_plan_stale")
                        .await;
                }
            };
            let started_rule_usage = match rule_usage.validate(&resolution) {
                Ok(usage) => usage,
                Err(_) => {
                    return self
                        .finish_failed(&lease, &guard, "agent_rule_duration_exceeded")
                        .await;
                }
            };
            if provider_plan
                .project_rule_usage(&resolution, started_rule_usage, uses_byok)
                .is_err()
            {
                return self
                    .finish_failed(&lease, &guard, "agent_rule_plan_denied")
                    .await;
            }
            rule_usage = started_rule_usage;
            let dynamic_execution = match &mode {
                AiReadOnlyAgentTurnMode::ExperimentalDynamicTools(route) => {
                    Some(Arc::new(ReadOnlyDynamicToolExecution::new(
                        self.run_control.clone(),
                        self.tool_executor.clone(),
                        self.rule_resolver.clone(),
                        scope.clone(),
                        correlation_id.clone(),
                        route.clone(),
                        planned_rules.fingerprint().to_owned(),
                        guard.provider_turns(),
                        guard.remaining_tool_capacity(),
                        rule_usage,
                        capability_delivery.clone(),
                    )))
                }
                AiReadOnlyAgentTurnMode::ChatOnly
                | AiReadOnlyAgentTurnMode::ApplicationTools(_) => None,
            };
            let provider_result = if let Some(session_plan) = provider_session_plan {
                let Some(session_service) = &self.provider_session_service else {
                    return self
                        .finish_failed(&lease, &guard, "provider_session_service_unavailable")
                        .await;
                };
                let execution_for_provider = dynamic_execution
                    .as_ref()
                    .map(|execution| execution.clone() as Arc<dyn AiProviderDynamicToolExecution>);
                self.execute_retained_provider_with_heartbeats(
                    &mut lease,
                    provider_plan,
                    session_plan,
                    session_service.clone(),
                    execution_for_provider,
                )
                .await
            } else if let Some(execution) = &dynamic_execution {
                let execution_for_provider: Arc<dyn AiProviderDynamicToolExecution> =
                    execution.clone();
                self.execute_dynamic_provider_with_heartbeats(
                    &mut lease,
                    provider_plan,
                    execution_for_provider,
                )
                .await
            } else {
                self.execute_provider_with_heartbeats(&mut lease, provider_plan)
                    .await
            };
            let result = match provider_result {
                Ok(result) => {
                    // Before any later check can fail the turn: the provider
                    // already holds the response.
                    self.run_control
                        .record_retained_provider_response(&lease, &result)
                        .await?;
                    result
                }
                Err(ProviderTurnFailure::Deferred) => {
                    const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(5);
                    // The durable retry is what makes a message accepted during
                    // provider-session cleanup converge without an operator: the
                    // run becomes retry-scheduled and is reclaimed after the
                    // deadline, across a host restart. The `Deferred` outcome is
                    // a report, not the mechanism.
                    match self
                        .run_control
                        .schedule_retry(
                            &lease,
                            time::Duration::seconds(5),
                            "provider_session_cleanup_pending",
                        )
                        .await
                    {
                        Ok(()) => {
                            return Ok(Deferred {
                                reason: AiProviderSessionDeferralReason::CleanupPending,
                                retry_after: RETRY_AFTER,
                                provider_turns: guard.provider_turns(),
                                total_tool_calls: guard.total_tool_calls(),
                            });
                        }
                        Err(AiError::Conflict) => {
                            // The retry ceiling ran out while cleanup stayed
                            // pending. Nothing was executed on this attempt: no
                            // provider call, no tool, no persisted output. Close
                            // the run as a clean visible failure rather than
                            // letting the lease expire into `RecoveryRequired`,
                            // which would be both misclassified and stuck until
                            // an operator looked at it. A stale fence makes the
                            // terminal write fail too, so ordinary expired-lease
                            // reconciliation still owns that case.
                            return self
                                .finish_failed(
                                    &lease,
                                    &guard,
                                    "provider_session_cleanup_unavailable",
                                )
                                .await;
                        }
                        Err(error) => return Err(error),
                    }
                }
                Err(ProviderTurnFailure::Provider(code)) => {
                    if self.run_control.cancellation(&lease).await?.is_some() {
                        return Ok(Cancelled {
                            provider_turns: guard.provider_turns(),
                            total_tool_calls: guard.total_tool_calls(),
                        });
                    }
                    return self
                        .finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ProviderTurn,
                            code,
                            None,
                        )
                        .await;
                }
                Err(ProviderTurnFailure::BudgetDenied) => {
                    // The atomic reservation is taken before the transport
                    // boundary, so a denial is a certain, local, pre-transport
                    // refusal: no provider turn was consumed and the
                    // reservation transaction held nothing. Closing the run
                    // for recovery here would report a proven refusal as
                    // unprovable provider uncertainty and permanently refuse
                    // retry admission for a run that is safe to author again
                    // once capacity exists.
                    return self
                        .finish_failed(&lease, &guard, "provider_budget_denied")
                        .await;
                }
                Err(ProviderTurnFailure::PreTransportProvider) => {
                    return self
                        .finish_failed(&lease, &guard, "provider_pre_transport_failed")
                        .await;
                }
                Err(ProviderTurnFailure::StatelessNativeItemRejected) => {
                    return self
                        .finish_failed(&lease, &guard, "provider_native_item_rejected")
                        .await;
                }
                Err(ProviderTurnFailure::LeaseLost(error)) => return Err(error),
                Err(ProviderTurnFailure::Cancelled(settlement)) => {
                    self.settle_interrupted_provider_session(&lease, &guard, settlement)
                        .await;
                    return Ok(Cancelled {
                        provider_turns: guard.provider_turns(),
                        total_tool_calls: guard.total_tool_calls(),
                    });
                }
            };
            if let Some(execution) = &dynamic_execution {
                rule_usage = execution.rule_usage().await;
            }

            if self.run_control.cancellation(&lease).await?.is_some() {
                self.invalidate_result_provider_session(
                    &result,
                    "provider_session_cancelled_after_turn",
                )
                .await;
                return Ok(Cancelled {
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                });
            }

            let observed = match guard.observe_provider_turn(&result) {
                Ok(observed) => observed,
                Err(_) => {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_result_binding_failed",
                    )
                    .await;
                    return self
                        .finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ProviderTurn,
                            "provider_turn_binding_failed",
                            result.provider_response_id(),
                        )
                        .await;
                }
            };
            let current_rules = match self.rule_resolver.resolve_rules(&lease, &scope).await {
                Ok(current) if current.rules().fingerprint() == planned_rules.fingerprint() => {
                    current
                }
                _ => {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_rule_changed",
                    )
                    .await;
                    return self
                        .finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ProviderTurn,
                            "agent_rule_changed_after_provider",
                            result.provider_response_id(),
                        )
                        .await;
                }
            };
            rule_usage = match rule_usage.accept_provider_with_web_searches(
                result.usage(),
                result.builtin_usage().web_search_calls(),
                &current_rules,
            ) {
                Ok(usage) => usage,
                Err(_) => {
                    self.invalidate_result_provider_session(
                        &result,
                        "provider_session_budget_exceeded",
                    )
                    .await;
                    return self
                        .finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ProviderTurn,
                            "agent_rule_budget_exceeded",
                            result.provider_response_id(),
                        )
                        .await;
                }
            };
            let route = match mode {
                AiReadOnlyAgentTurnMode::ChatOnly => match observed {
                    AiAgentLoopTurn::Completed => {
                        return self
                            .finish_completed_provider_turn(&lease, &guard, &result)
                            .await;
                    }
                    AiAgentLoopTurn::ToolCalls { .. } => {
                        self.invalidate_result_provider_session(
                            &result,
                            "provider_session_unexpected_tool_batch",
                        )
                        .await;
                        return self
                            .finish_recovery(
                                &lease,
                                &guard,
                                AiAgentRecoveryPhase::ProviderTurn,
                                "chat_turn_returned_application_tools",
                                result.provider_response_id(),
                            )
                            .await;
                    }
                },
                AiReadOnlyAgentTurnMode::ApplicationTools(route) => route,
                AiReadOnlyAgentTurnMode::ExperimentalDynamicTools(_) => match observed {
                    AiAgentLoopTurn::Completed => {
                        return self
                            .finish_completed_provider_turn(&lease, &guard, &result)
                            .await;
                    }
                    AiAgentLoopTurn::ToolCalls { .. } => {
                        self.invalidate_result_provider_session(
                            &result,
                            "provider_session_dynamic_turn_incomplete",
                        )
                        .await;
                        return self
                            .finish_recovery(
                                &lease,
                                &guard,
                                AiAgentRecoveryPhase::ProviderTurn,
                                "experimental_dynamic_tool_turn_incomplete",
                                result.provider_response_id(),
                            )
                            .await;
                    }
                },
            };
            lease = match self
                .checkpoint_writer
                .persist_provider_turn(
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
                .await
            {
                Ok(renewed) => renewed,
                Err(_) => {
                    return self
                        .finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ProviderTurn,
                            "provider_turn_checkpoint_uncertain",
                            result.provider_response_id(),
                        )
                        .await;
                }
            };
            match observed {
                AiAgentLoopTurn::Completed => {
                    return self
                        .finish_completed_provider_turn(&lease, &guard, &result)
                        .await;
                }
                AiAgentLoopTurn::ToolCalls {
                    provider_turn_index,
                    call_count,
                } => {
                    let context = ToolBatchContext {
                        result: &result,
                        scope: &scope,
                        correlation_id: &correlation_id,
                        route: &route,
                        planned_rules: &planned_rules,
                        capability_delivery: capability_delivery.as_ref(),
                        provider_turn_index,
                        call_count,
                    };
                    match self
                        .execute_tool_batch(&mut lease, &mut guard, &mut rule_usage, context)
                        .await?
                    {
                        ToolBatchOutcome::NextTurn(next_plan) => turn_plan = *next_plan,
                        ToolBatchOutcome::Finished(outcome) => return Ok(outcome),
                    }
                }
            }
        }
    }
}
