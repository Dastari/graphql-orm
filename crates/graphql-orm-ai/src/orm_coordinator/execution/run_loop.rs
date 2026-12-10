//! Top-level fenced turn loop driving each prepared, dispatched, and handed-off turn.

use super::super::adoption::InitialTurnOutcome;
use super::super::coordinator::AiReadOnlyAgentCoordinator;
use super::super::types::{AiReadOnlyAgentRunOutcome, AiReadOnlyAgentRunOutcome::Cancelled};
use super::handoff::{ObservedTurnHandoff, TurnHandoffOutcome};
use super::observe::{ObservedProviderTurnOutcome, ProviderTurnObservation};
use super::prepare::{CapabilityDeliveryTracker, PreparedTurnOutcome};
use super::provider_turn::ProviderTurnOutcome;
use crate::{AiError, AiRunLease};

impl AiReadOnlyAgentCoordinator {
    pub(in crate::orm_coordinator) async fn execute_claimed_inner(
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
        let mut capability_delivery = CapabilityDeliveryTracker::new();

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
            let prepared = match self
                .prepare_turn_execution(
                    &lease,
                    &guard,
                    turn_plan,
                    &mut rule_usage,
                    &mut capability_delivery,
                )
                .await?
            {
                PreparedTurnOutcome::Ready(prepared) => *prepared,
                PreparedTurnOutcome::Finished(outcome) => return Ok(outcome),
            };
            let result = match self
                .dispatch_provider_turn(
                    &mut lease,
                    &guard,
                    prepared.provider_plan,
                    prepared.provider_session_plan,
                    prepared.dynamic_execution.as_ref(),
                )
                .await?
            {
                ProviderTurnOutcome::Response(result) => *result,
                ProviderTurnOutcome::Finished(outcome) => return Ok(outcome),
            };
            let observed = match self
                .observe_provider_turn(
                    &lease,
                    &mut guard,
                    &mut rule_usage,
                    ProviderTurnObservation {
                        result: &result,
                        scope: &prepared.scope,
                        planned_rules: &prepared.planned_rules,
                        dynamic_execution: prepared.dynamic_execution.as_ref(),
                    },
                )
                .await?
            {
                ObservedProviderTurnOutcome::Observed(observed) => observed,
                ObservedProviderTurnOutcome::Finished(outcome) => return Ok(outcome),
            };
            match self
                .handoff_observed_turn(
                    &mut lease,
                    &mut guard,
                    &mut rule_usage,
                    ObservedTurnHandoff {
                        mode: prepared.mode,
                        result: &result,
                        scope: &prepared.scope,
                        correlation_id: &prepared.correlation_id,
                        planned_rules: &prepared.planned_rules,
                        capability_delivery: capability_delivery.current(),
                        observed,
                    },
                )
                .await?
            {
                TurnHandoffOutcome::NextTurn(next_plan) => turn_plan = *next_plan,
                TurnHandoffOutcome::Finished(outcome) => return Ok(outcome),
            }
        }
    }
}
