//! The fenced provider/tool loop of one claimed attempt.

use std::sync::Arc;

use super::admission::{adoption_failure_code, apply_subscription_admission};
use super::dynamic_tools::ReadOnlyDynamicToolExecution;
use super::heartbeat::ProviderTurnFailure;
use super::plan::AiReadOnlyAgentTurnMode;
use crate::run_state::{is_operational_failure, planner_failure_code};
use crate::{
    AiAgentLoopGuard, AiAgentLoopTurn, AiAgentRecoveryPhase, AiApplicationToolCallContext, AiError,
    AiProviderDynamicToolExecution, AiProviderSessionDeferralReason, AiReadOnlyAgentCoordinator,
    AiReadOnlyAgentRunOutcome::{self, Cancelled, Deferred, Failed},
    AiRuleRunUsage, AiRunLease,
};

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
        let (mut guard, mut turn_plan, mut rule_usage) = if lease.latest_checkpoint_id().is_some() {
            let adoption = self.checkpoint_adopter.adopt_tool_batch(&lease).await;
            let adopted = match adoption {
                Ok(Some(adopted)) => adopted,
                Err(AiError::EgressDenied)
                    if self
                        .checkpoint_adopter
                        .subscription_adoption_egress_denied_closed(&lease)
                        .await? =>
                {
                    return Ok(Failed {
                        provider_turns: 0,
                        total_tool_calls: 0,
                    });
                }
                Err(error) if is_operational_failure(&error) => {
                    let guard = AiAgentLoopGuard::new(&lease, self.limits.loop_limits);
                    return self
                        .leave_to_next_attempt(&lease, &guard, "checkpoint_adoption_failed", error)
                        .await;
                }
                Ok(None) | Err(_) => {
                    let guard = AiAgentLoopGuard::new(&lease, self.limits.loop_limits);
                    return self
                        .finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            adoption_failure_code(&adoption, "checkpoint_adoption_failed"),
                            None,
                        )
                        .await;
                }
            };
            let continuation_reference = match adopted.continuation.chain_reference() {
                Ok(reference) => reference,
                Err(_) => {
                    let guard = AiAgentLoopGuard::new(&lease, self.limits.loop_limits);
                    return self
                        .finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "checkpoint_adoption_reference_invalid",
                            None,
                        )
                        .await;
                }
            };
            let guard = match AiAgentLoopGuard::resume_after_tool_batch(
                &lease,
                self.limits.loop_limits,
                adopted.provider_turns,
                adopted.total_tool_calls,
                &continuation_reference,
            ) {
                Ok(guard) => guard,
                Err(_) => {
                    let guard = AiAgentLoopGuard::new(&lease, self.limits.loop_limits);
                    return self
                        .finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            "checkpoint_adoption_limits_invalid",
                            None,
                        )
                        .await;
                }
            };
            let adopted_rule_fingerprint = adopted.rule_fingerprint.clone();
            let adopted_usage = adopted.rule_usage;
            if !guard.can_begin_provider_turn() {
                return self
                    .finish_failed(&lease, &guard, "adopted_provider_turn_limit_reached")
                    .await;
            }
            let plan = match self
                .planner
                .continuation_plan(&lease, adopted.provider_turns, adopted.continuation)
                .await
            {
                Ok(plan)
                    if plan.is_continuation()
                        && plan.provider_call.scope() == &adopted.scope
                        && plan.rule_fingerprint() == adopted_rule_fingerprint =>
                {
                    plan
                }
                Err(error) => {
                    let code =
                        planner_failure_code(&lease, "adopted_continuation_plan_failed", &error);
                    return self.finish_failed(&lease, &guard, &code).await;
                }
                Ok(_) => {
                    return self
                        .finish_failed(&lease, &guard, "adopted_continuation_plan_invalid")
                        .await;
                }
            };
            let consumed = self
                .checkpoint_adopter
                .consume_before_provider(&lease, adopted.checkpoint_id)
                .await;
            lease = match consumed {
                Ok(renewed) => renewed,
                Err(error) if is_operational_failure(&error) => {
                    return self
                        .leave_to_next_attempt(
                            &lease,
                            &guard,
                            "checkpoint_consumption_failed",
                            error,
                        )
                        .await;
                }
                Err(_) => {
                    return self
                        .finish_recovery(
                            &lease,
                            &guard,
                            AiAgentRecoveryPhase::ApplicationTool,
                            adoption_failure_code(&consumed, "checkpoint_consumption_failed"),
                            None,
                        )
                        .await;
                }
            };
            (guard, plan, adopted_usage)
        } else {
            let guard = AiAgentLoopGuard::new(&lease, self.limits.loop_limits);
            let plan = match self.planner.initial_plan(&lease).await {
                Ok(plan) if !plan.is_continuation() => plan,
                Err(error) => {
                    let code = planner_failure_code(&lease, "initial_plan_failed", &error);
                    return self.finish_failed(&lease, &guard, &code).await;
                }
                Ok(_) => {
                    let code = "initial_plan_phase_invalid";
                    tracing::warn!(
                        run_id = %lease.run_id().0,
                        code,
                        "AI run planner returned a continuation for an initial turn"
                    );
                    return self.finish_failed(&lease, &guard, code).await;
                }
            };
            (guard, plan, AiRuleRunUsage::default())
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
                mut provider_plan,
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
            // The authoritative final admission of every durable-wait result
            // this turn delivers or replays: after cancellation, rule
            // resolution and usage projection, and with nothing awaited
            // between its answer and the provider executor below.
            if let Err(code) = apply_subscription_admission(
                self.checkpoint_adopter
                    .admit_subscription_results(&lease)
                    .await,
                &mut provider_plan,
                &mut guard,
            ) {
                return self.finish_failed(&lease, &guard, code).await;
            }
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
                    // provider-session cleanup, or while its provider had no
                    // room, converge without an operator: the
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
                    let tool_rules = match self.rule_resolver.resolve_rules(&lease, &scope).await {
                        Ok(current)
                            if current.rules().fingerprint() == planned_rules.fingerprint() =>
                        {
                            current
                        }
                        _ => {
                            return self
                                .finish_failed(&lease, &guard, "agent_rule_changed_before_tools")
                                .await;
                        }
                    };
                    let completed_rule_usage =
                        match rule_usage.accept_tool_calls(call_count, &tool_rules) {
                            Ok(usage) => usage,
                            Err(_) => {
                                return self
                                    .finish_failed(&lease, &guard, "agent_rule_steps_exceeded")
                                    .await;
                            }
                        };
                    let mut completed_tools = Vec::with_capacity(call_count);
                    for tool_call_index in 0..call_count {
                        if self.run_control.cancellation(&lease).await?.is_some() {
                            return Ok(Cancelled {
                                provider_turns: guard.provider_turns(),
                                total_tool_calls: guard.total_tool_calls(),
                            });
                        }
                        match self.rule_resolver.resolve_rules(&lease, &scope).await {
                            Ok(current)
                                if current.rules().fingerprint() == planned_rules.fingerprint() =>
                            {
                                if current.rules().constrain_tool(
                                    result.tool_calls()[tool_call_index].tool_fingerprint(),
                                    crate::ToolMaturity::ReadOnly,
                                    crate::AiApprovalRule::None,
                                ) != Some(crate::AiApprovalRule::None)
                                {
                                    return self
                                        .finish_failed(&lease, &guard, "agent_rule_tool_denied")
                                        .await;
                                }
                            }
                            _ => {
                                return self
                                    .finish_failed(&lease, &guard, "agent_rule_changed_before_tool")
                                    .await;
                            }
                        }
                        let context = AiApplicationToolCallContext::new(
                            provider_turn_index,
                            tool_call_index,
                            scope.clone(),
                            correlation_id.clone(),
                            result.budget_reservation_id().0.to_string(),
                        )?;
                        let failure_context = context.clone();
                        let broker_operation = crate::AiCapabilityBrokerOperation::from_tool_id(
                            result.tool_calls()[tool_call_index].tool_id(),
                        );
                        let dispatch = match (broker_operation, capability_delivery.as_ref()) {
                            (None, _) => {
                                self.tool_executor
                                    .execute_tool(&lease, &result, context, route.clone())
                                    .await
                            }
                            (Some(_), Some(delivery)) => {
                                self.tool_executor
                                    .execute_capability_broker(
                                        &lease,
                                        &result,
                                        context,
                                        route.clone(),
                                        delivery,
                                    )
                                    .await
                            }
                            (Some(_), None) => Err(AiError::Forbidden),
                        };
                        let persisted = match dispatch {
                            Ok(persisted) => persisted,
                            Err(error) => {
                                if self.run_control.cancellation(&lease).await?.is_some() {
                                    return Ok(Cancelled {
                                        provider_turns: guard.provider_turns(),
                                        total_tool_calls: guard.total_tool_calls(),
                                    });
                                }
                                if let Some(code) =
                                    crate::classify_safe_application_tool_error(&error)
                                {
                                    match self
                                        .tool_executor
                                        .persist_safe_failure(
                                            &lease,
                                            &result,
                                            failure_context,
                                            route.clone(),
                                            code,
                                        )
                                        .await
                                    {
                                        Ok(persisted) => persisted,
                                        Err(_) => {
                                            return self
                                                .finish_recovery(
                                                    &lease,
                                                    &guard,
                                                    AiAgentRecoveryPhase::ApplicationTool,
                                                    "application_tool_persistence_uncertain",
                                                    result.provider_response_id(),
                                                )
                                                .await;
                                        }
                                    }
                                } else {
                                    return self
                                        .finish_recovery(
                                            &lease,
                                            &guard,
                                            AiAgentRecoveryPhase::ApplicationTool,
                                            "application_tool_uncertain",
                                            result.provider_response_id(),
                                        )
                                        .await;
                                }
                            }
                        };
                        let renewed = persisted.lease().clone();
                        if guard.observe_tool_result(&persisted).is_err() {
                            return self
                                .finish_failed(
                                    &renewed,
                                    &guard,
                                    "application_tool_result_unavailable",
                                )
                                .await;
                        }
                        lease = renewed;
                        if self.run_control.cancellation(&lease).await?.is_some() {
                            return Ok(Cancelled {
                                provider_turns: guard.provider_turns(),
                                total_tool_calls: guard.total_tool_calls(),
                            });
                        }
                        completed_tools.push(persisted);
                    }
                    let continuation = match guard.continuation() {
                        Ok(continuation) => continuation,
                        Err(_) => {
                            return self
                                .finish_recovery(
                                    &lease,
                                    &guard,
                                    AiAgentRecoveryPhase::ApplicationTool,
                                    "application_tool_batch_invalid",
                                    result.provider_response_id(),
                                )
                                .await;
                        }
                    };
                    rule_usage = completed_rule_usage;
                    lease = match self
                        .checkpoint_writer
                        .persist_tool_batch(
                            &lease,
                            &result,
                            &completed_tools,
                            &continuation,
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
                                    AiAgentRecoveryPhase::ApplicationTool,
                                    "application_tool_batch_checkpoint_uncertain",
                                    result.provider_response_id(),
                                )
                                .await;
                        }
                    };
                    if let Some(delivery) = capability_delivery.as_ref()
                        && delivery.requires_deferred_installation()
                    {
                        let installed = self
                            .tool_executor
                            .loaded_capability_definitions(&lease, result.provider_kind(), delivery)
                            .await
                            .and_then(|definitions| {
                                delivery.install_deferred_definitions(definitions)
                            });
                        if installed.is_err() {
                            return self
                                .finish_failed(&lease, &guard, "capability_delivery_install_failed")
                                .await;
                        }
                    }
                    turn_plan = match self
                        .planner
                        .continuation_plan_with_capability_delivery(
                            &lease,
                            guard.provider_turns(),
                            continuation,
                            capability_delivery.as_ref(),
                        )
                        .await
                    {
                        Ok(plan) if plan.is_continuation() => plan,
                        Err(error) => {
                            let code =
                                planner_failure_code(&lease, "continuation_plan_failed", &error);
                            return self.finish_failed(&lease, &guard, &code).await;
                        }
                        Ok(_) => {
                            return self
                                .finish_failed(&lease, &guard, "continuation_plan_phase_invalid")
                                .await;
                        }
                    };
                    if !guard.can_begin_provider_turn() {
                        return self
                            .finish_failed(&lease, &guard, "provider_turn_limit_reached")
                            .await;
                    }
                    let checkpoint_id = match lease.latest_checkpoint_id() {
                        Some(checkpoint_id) => checkpoint_id,
                        None => {
                            return self
                                .finish_recovery(
                                    &lease,
                                    &guard,
                                    AiAgentRecoveryPhase::ApplicationTool,
                                    "application_tool_checkpoint_missing",
                                    result.provider_response_id(),
                                )
                                .await;
                        }
                    };
                    lease = match self
                        .checkpoint_adopter
                        .consume_before_provider(&lease, checkpoint_id)
                        .await
                    {
                        Ok(renewed) => renewed,
                        Err(error) if is_operational_failure(&error) => {
                            return self
                                .leave_to_next_attempt(
                                    &lease,
                                    &guard,
                                    "application_tool_checkpoint_consumption_failed",
                                    error,
                                )
                                .await;
                        }
                        Err(_) => {
                            return self
                                .finish_recovery(
                                    &lease,
                                    &guard,
                                    AiAgentRecoveryPhase::ApplicationTool,
                                    "application_tool_checkpoint_consumption_failed",
                                    result.provider_response_id(),
                                )
                                .await;
                        }
                    };
                }
            }
        }
    }
}
