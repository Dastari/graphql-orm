//! Post-provider observation, cancellation, rule re-verification, and budget acceptance.

use std::sync::Arc;

use super::super::coordinator::AiReadOnlyAgentCoordinator;
use super::super::dynamic_tools::ReadOnlyDynamicToolExecution;
use super::super::types::{
    AiAgentRecoveryPhase, AiReadOnlyAgentRunOutcome, AiReadOnlyAgentRunOutcome::Cancelled,
};
use crate::{
    AiAgentLoopGuard, AiAgentLoopTurn, AiError, AiProviderCallResult, AiResolvedRuleSet,
    AiRuleRunUsage, AiRunLease, AiScope,
};

pub(super) struct ProviderTurnObservation<'a> {
    pub(super) result: &'a AiProviderCallResult,
    pub(super) scope: &'a AiScope,
    pub(super) planned_rules: &'a AiResolvedRuleSet,
    pub(super) dynamic_execution: Option<&'a Arc<ReadOnlyDynamicToolExecution>>,
}

pub(super) enum ObservedProviderTurnOutcome {
    Observed(AiAgentLoopTurn),
    Finished(AiReadOnlyAgentRunOutcome),
}

impl AiReadOnlyAgentCoordinator {
    pub(super) async fn observe_provider_turn(
        &self,
        lease: &AiRunLease,
        guard: &mut AiAgentLoopGuard,
        rule_usage: &mut AiRuleRunUsage,
        observation: ProviderTurnObservation<'_>,
    ) -> Result<ObservedProviderTurnOutcome, AiError> {
        let ProviderTurnObservation {
            result,
            scope,
            planned_rules,
            dynamic_execution,
        } = observation;
        if let Some(execution) = dynamic_execution {
            *rule_usage = execution.rule_usage().await;
        }

        if self.run_control.cancellation(lease).await?.is_some() {
            self.invalidate_result_provider_session(
                result,
                "provider_session_cancelled_after_turn",
            )
            .await;
            return Ok(ObservedProviderTurnOutcome::Finished(Cancelled {
                provider_turns: guard.provider_turns(),
                total_tool_calls: guard.total_tool_calls(),
            }));
        }

        let observed = match guard.observe_provider_turn(result) {
            Ok(observed) => observed,
            Err(_) => {
                self.invalidate_result_provider_session(
                    result,
                    "provider_session_result_binding_failed",
                )
                .await;
                return self
                    .finish_recovery(
                        lease,
                        guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "provider_turn_binding_failed",
                        result.provider_response_id(),
                    )
                    .await
                    .map(ObservedProviderTurnOutcome::Finished);
            }
        };
        let current_rules = match self.rule_resolver.resolve_rules(lease, scope).await {
            Ok(current) if current.rules().fingerprint() == planned_rules.fingerprint() => current,
            _ => {
                self.invalidate_result_provider_session(result, "provider_session_rule_changed")
                    .await;
                return self
                    .finish_recovery(
                        lease,
                        guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "agent_rule_changed_after_provider",
                        result.provider_response_id(),
                    )
                    .await
                    .map(ObservedProviderTurnOutcome::Finished);
            }
        };
        *rule_usage = match rule_usage.accept_provider_with_web_searches(
            result.usage(),
            result.builtin_usage().web_search_calls(),
            &current_rules,
        ) {
            Ok(usage) => usage,
            Err(_) => {
                self.invalidate_result_provider_session(result, "provider_session_budget_exceeded")
                    .await;
                return self
                    .finish_recovery(
                        lease,
                        guard,
                        AiAgentRecoveryPhase::ProviderTurn,
                        "agent_rule_budget_exceeded",
                        result.provider_response_id(),
                    )
                    .await
                    .map(ObservedProviderTurnOutcome::Finished);
            }
        };
        Ok(ObservedProviderTurnOutcome::Observed(observed))
    }
}
