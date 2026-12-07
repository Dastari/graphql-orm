//! Read-only application-tool batch resolution, checkpointing, and continuation handoff.

use super::coordinator::AiReadOnlyAgentCoordinator;
use super::plan::AiReadOnlyAgentTurnPlan;
use super::types::{
    AiAgentRecoveryPhase, AiReadOnlyAgentRunOutcome, AiReadOnlyAgentRunOutcome::Cancelled,
};
use crate::run_state::planner_failure_code;
use crate::{
    AiAgentLoopGuard, AiApplicationToolCallContext, AiError, AiProviderCallResult,
    AiResolvedRuleSet, AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
};

pub(super) struct ToolBatchContext<'a> {
    pub(super) result: &'a AiProviderCallResult,
    pub(super) scope: &'a AiScope,
    pub(super) correlation_id: &'a str,
    pub(super) route: &'a AiToolResultEgressRoute,
    pub(super) planned_rules: &'a AiResolvedRuleSet,
    pub(super) capability_delivery: Option<&'a crate::AiCapabilityDeliveryTurn>,
    pub(super) provider_turn_index: u32,
    pub(super) call_count: usize,
}

pub(super) enum ToolBatchOutcome {
    NextTurn(Box<AiReadOnlyAgentTurnPlan>),
    Finished(AiReadOnlyAgentRunOutcome),
}

impl AiReadOnlyAgentCoordinator {
    pub(super) async fn execute_tool_batch(
        &self,
        lease: &mut AiRunLease,
        guard: &mut AiAgentLoopGuard,
        rule_usage: &mut AiRuleRunUsage,
        batch: ToolBatchContext<'_>,
    ) -> Result<ToolBatchOutcome, AiError> {
        let ToolBatchContext {
            result,
            scope,
            correlation_id,
            route,
            planned_rules,
            capability_delivery,
            provider_turn_index,
            call_count,
        } = batch;
        let tool_rules = match self.rule_resolver.resolve_rules(lease, scope).await {
            Ok(current) if current.rules().fingerprint() == planned_rules.fingerprint() => current,
            _ => {
                return self
                    .finish_failed(lease, guard, "agent_rule_changed_before_tools")
                    .await
                    .map(ToolBatchOutcome::Finished);
            }
        };
        let completed_rule_usage = match rule_usage.accept_tool_calls(call_count, &tool_rules) {
            Ok(usage) => usage,
            Err(_) => {
                return self
                    .finish_failed(lease, guard, "agent_rule_steps_exceeded")
                    .await
                    .map(ToolBatchOutcome::Finished);
            }
        };
        let mut completed_tools = Vec::with_capacity(call_count);
        for tool_call_index in 0..call_count {
            if self.run_control.cancellation(lease).await?.is_some() {
                return Ok(ToolBatchOutcome::Finished(Cancelled {
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                }));
            }
            match self.rule_resolver.resolve_rules(lease, scope).await {
                Ok(current) if current.rules().fingerprint() == planned_rules.fingerprint() => {
                    if current.rules().constrain_tool(
                        result.tool_calls()[tool_call_index].tool_fingerprint(),
                        crate::ToolMaturity::ReadOnly,
                        crate::AiApprovalRule::None,
                    ) != Some(crate::AiApprovalRule::None)
                    {
                        return self
                            .finish_failed(lease, guard, "agent_rule_tool_denied")
                            .await
                            .map(ToolBatchOutcome::Finished);
                    }
                }
                _ => {
                    return self
                        .finish_failed(lease, guard, "agent_rule_changed_before_tool")
                        .await
                        .map(ToolBatchOutcome::Finished);
                }
            }
            let context = AiApplicationToolCallContext::new(
                provider_turn_index,
                tool_call_index,
                scope.clone(),
                correlation_id.to_owned(),
                result.budget_reservation_id().0.to_string(),
            )?;
            let failure_context = context.clone();
            let broker_operation = crate::AiCapabilityBrokerOperation::from_tool_id(
                result.tool_calls()[tool_call_index].tool_id(),
            );
            let dispatch = match (broker_operation, capability_delivery) {
                (None, _) => {
                    self.tool_executor
                        .execute_tool(lease, result, context, route.clone())
                        .await
                }
                (Some(_), Some(delivery)) => {
                    self.tool_executor
                        .execute_capability_broker(lease, result, context, route.clone(), delivery)
                        .await
                }
                (Some(_), None) => Err(AiError::Forbidden),
            };
            let persisted = match dispatch {
                Ok(persisted) => persisted,
                Err(error) => {
                    if self.run_control.cancellation(lease).await?.is_some() {
                        return Ok(ToolBatchOutcome::Finished(Cancelled {
                            provider_turns: guard.provider_turns(),
                            total_tool_calls: guard.total_tool_calls(),
                        }));
                    }
                    if let Some(code) = crate::classify_safe_application_tool_error(&error) {
                        match self
                            .tool_executor
                            .persist_safe_failure(
                                lease,
                                result,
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
                                        lease,
                                        guard,
                                        AiAgentRecoveryPhase::ApplicationTool,
                                        "application_tool_persistence_uncertain",
                                        result.provider_response_id(),
                                    )
                                    .await
                                    .map(ToolBatchOutcome::Finished);
                            }
                        }
                    } else {
                        return self
                            .finish_recovery(
                                lease,
                                guard,
                                AiAgentRecoveryPhase::ApplicationTool,
                                "application_tool_uncertain",
                                result.provider_response_id(),
                            )
                            .await
                            .map(ToolBatchOutcome::Finished);
                    }
                }
            };
            let renewed = persisted.lease().clone();
            if guard.observe_tool_result(&persisted).is_err() {
                return self
                    .finish_failed(&renewed, guard, "application_tool_result_unavailable")
                    .await
                    .map(ToolBatchOutcome::Finished);
            }
            *lease = renewed;
            if self.run_control.cancellation(lease).await?.is_some() {
                return Ok(ToolBatchOutcome::Finished(Cancelled {
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                }));
            }
            completed_tools.push(persisted);
        }
        let continuation = match guard.continuation() {
            Ok(continuation) => continuation,
            Err(_) => {
                return self
                    .finish_recovery(
                        lease,
                        guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "application_tool_batch_invalid",
                        result.provider_response_id(),
                    )
                    .await
                    .map(ToolBatchOutcome::Finished);
            }
        };
        *rule_usage = completed_rule_usage;
        *lease = match self
            .checkpoint_writer
            .persist_tool_batch(
                lease,
                result,
                &completed_tools,
                &continuation,
                scope,
                correlation_id,
                route,
                planned_rules,
                *rule_usage,
                guard.provider_turns(),
                guard.total_tool_calls(),
            )
            .await
        {
            Ok(renewed) => renewed,
            Err(_) => {
                return self
                    .finish_recovery(
                        lease,
                        guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "application_tool_batch_checkpoint_uncertain",
                        result.provider_response_id(),
                    )
                    .await
                    .map(ToolBatchOutcome::Finished);
            }
        };
        if let Some(delivery) = capability_delivery
            && delivery.requires_deferred_installation()
        {
            let installed = self
                .tool_executor
                .loaded_capability_definitions(lease, result.provider_kind(), delivery)
                .await
                .and_then(|definitions| delivery.install_deferred_definitions(definitions));
            if installed.is_err() {
                return self
                    .finish_failed(lease, guard, "capability_delivery_install_failed")
                    .await
                    .map(ToolBatchOutcome::Finished);
            }
        }
        let turn_plan = match self
            .planner
            .continuation_plan_with_capability_delivery(
                lease,
                guard.provider_turns(),
                continuation,
                capability_delivery,
            )
            .await
        {
            Ok(plan) if plan.is_continuation() => plan,
            Err(error) => {
                let code = planner_failure_code(lease, "continuation_plan_failed", &error);
                return self
                    .finish_failed(lease, guard, &code)
                    .await
                    .map(ToolBatchOutcome::Finished);
            }
            Ok(_) => {
                return self
                    .finish_failed(lease, guard, "continuation_plan_phase_invalid")
                    .await
                    .map(ToolBatchOutcome::Finished);
            }
        };
        if !guard.can_begin_provider_turn() {
            return self
                .finish_failed(lease, guard, "provider_turn_limit_reached")
                .await
                .map(ToolBatchOutcome::Finished);
        }
        let checkpoint_id = match lease.latest_checkpoint_id() {
            Some(checkpoint_id) => checkpoint_id,
            None => {
                return self
                    .finish_recovery(
                        lease,
                        guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "application_tool_checkpoint_missing",
                        result.provider_response_id(),
                    )
                    .await
                    .map(ToolBatchOutcome::Finished);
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
                        guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "application_tool_checkpoint_consumption_failed",
                        result.provider_response_id(),
                    )
                    .await
                    .map(ToolBatchOutcome::Finished);
            }
        };
        Ok(ToolBatchOutcome::NextTurn(Box::new(turn_plan)))
    }
}
