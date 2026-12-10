//! Turn-mode completion, provider-turn checkpoint persistence, and tool-batch handoff.

use super::super::coordinator::AiReadOnlyAgentCoordinator;
use super::super::plan::{AiReadOnlyAgentTurnMode, AiReadOnlyAgentTurnPlan};
use super::super::tool_batch::{ToolBatchContext, ToolBatchOutcome};
use super::super::types::{AiAgentRecoveryPhase, AiReadOnlyAgentRunOutcome};
use crate::{
    AiAgentLoopGuard, AiAgentLoopTurn, AiError, AiProviderCallResult, AiResolvedRuleSet,
    AiRuleRunUsage, AiRunLease, AiScope,
};

pub(super) struct ObservedTurnHandoff<'a> {
    pub(super) mode: AiReadOnlyAgentTurnMode,
    pub(super) result: &'a AiProviderCallResult,
    pub(super) scope: &'a AiScope,
    pub(super) correlation_id: &'a str,
    pub(super) planned_rules: &'a AiResolvedRuleSet,
    pub(super) capability_delivery: Option<&'a crate::AiCapabilityDeliveryTurn>,
    pub(super) observed: AiAgentLoopTurn,
}

pub(super) enum TurnHandoffOutcome {
    NextTurn(Box<AiReadOnlyAgentTurnPlan>),
    Finished(AiReadOnlyAgentRunOutcome),
}

impl AiReadOnlyAgentCoordinator {
    pub(super) async fn handoff_observed_turn(
        &self,
        lease: &mut AiRunLease,
        guard: &mut AiAgentLoopGuard,
        rule_usage: &mut AiRuleRunUsage,
        handoff: ObservedTurnHandoff<'_>,
    ) -> Result<TurnHandoffOutcome, AiError> {
        let ObservedTurnHandoff {
            mode,
            result,
            scope,
            correlation_id,
            planned_rules,
            capability_delivery,
            observed,
        } = handoff;
        let route = match mode {
            AiReadOnlyAgentTurnMode::ChatOnly => match observed {
                AiAgentLoopTurn::Completed => {
                    return self
                        .finish_completed_provider_turn(lease, guard, result)
                        .await
                        .map(TurnHandoffOutcome::Finished);
                }
                AiAgentLoopTurn::ToolCalls { .. } => {
                    self.invalidate_result_provider_session(
                        result,
                        "provider_session_unexpected_tool_batch",
                    )
                    .await;
                    return self
                        .finish_recovery(
                            lease,
                            guard,
                            AiAgentRecoveryPhase::ProviderTurn,
                            "chat_turn_returned_application_tools",
                            result.provider_response_id(),
                        )
                        .await
                        .map(TurnHandoffOutcome::Finished);
                }
            },
            AiReadOnlyAgentTurnMode::ApplicationTools(route) => route,
            AiReadOnlyAgentTurnMode::ExperimentalDynamicTools(_) => match observed {
                AiAgentLoopTurn::Completed => {
                    return self
                        .finish_completed_provider_turn(lease, guard, result)
                        .await
                        .map(TurnHandoffOutcome::Finished);
                }
                AiAgentLoopTurn::ToolCalls { .. } => {
                    self.invalidate_result_provider_session(
                        result,
                        "provider_session_dynamic_turn_incomplete",
                    )
                    .await;
                    return self
                        .finish_recovery(
                            lease,
                            guard,
                            AiAgentRecoveryPhase::ProviderTurn,
                            "experimental_dynamic_tool_turn_incomplete",
                            result.provider_response_id(),
                        )
                        .await
                        .map(TurnHandoffOutcome::Finished);
                }
            },
        };
        *lease = match self
            .checkpoint_writer
            .persist_provider_turn(
                lease,
                result,
                scope,
                correlation_id,
                &route,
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
                        AiAgentRecoveryPhase::ProviderTurn,
                        "provider_turn_checkpoint_uncertain",
                        result.provider_response_id(),
                    )
                    .await
                    .map(TurnHandoffOutcome::Finished);
            }
        };
        match observed {
            AiAgentLoopTurn::Completed => self
                .finish_completed_provider_turn(lease, guard, result)
                .await
                .map(TurnHandoffOutcome::Finished),
            AiAgentLoopTurn::ToolCalls {
                provider_turn_index,
                call_count,
            } => {
                let context = ToolBatchContext {
                    result,
                    scope,
                    correlation_id,
                    route: &route,
                    planned_rules,
                    capability_delivery,
                    provider_turn_index,
                    call_count,
                };
                match self
                    .execute_tool_batch(lease, guard, rule_usage, context)
                    .await?
                {
                    ToolBatchOutcome::NextTurn(next_plan) => {
                        Ok(TurnHandoffOutcome::NextTurn(next_plan))
                    }
                    ToolBatchOutcome::Finished(outcome) => {
                        Ok(TurnHandoffOutcome::Finished(outcome))
                    }
                }
            }
        }
    }
}
