//! Preflight validation, rule fencing, and classified mutation turn dispatch.

use crate::orm_supervised_coordinator::coordinator::AiSupervisedAgentCoordinator;
use crate::orm_supervised_coordinator::plan::plan_binding;
use crate::orm_supervised_coordinator::types::AiSupervisedAgentRunOutcome;
use crate::{
    AiAgentLoopGuard, AiApplicationToolCallContext, AiError, AiProviderCallPlan, AiResolvedRuleSet,
    AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
};

impl AiSupervisedAgentCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::orm_supervised_coordinator) async fn handle_tool_call_turn(
        &self,
        lease: AiRunLease,
        guard: AiAgentLoopGuard,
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
            return crate::orm_support::heap_future(|| {
                self.execute_automatic_mutation_turn(
                    lease,
                    guard,
                    result,
                    context,
                    scope,
                    correlation_id,
                    route,
                    planned_rules,
                    completed_rule_usage,
                )
            })
            .await;
        }
        crate::orm_support::heap_future(|| {
            self.stage_supervised_approval_turn(&lease, &guard, result, context)
        })
        .await
    }
}
