//! Per-turn capability delivery tracking, rule re-resolution, and dynamic-tool bridge setup.

use std::sync::Arc;

use super::super::coordinator::AiReadOnlyAgentCoordinator;
use super::super::dynamic_tools::ReadOnlyDynamicToolExecution;
use super::super::plan::{AiReadOnlyAgentTurnMode, AiReadOnlyAgentTurnPlan};
use super::super::types::AiReadOnlyAgentRunOutcome;
use crate::{
    AiAgentLoopGuard, AiError, AiProviderCallPlan, AiResolvedRuleSet, AiRuleRunUsage, AiRunLease,
    AiScope,
};

pub(super) struct CapabilityDeliveryTracker {
    current: Option<crate::AiCapabilityDeliveryTurn>,
    initialized: bool,
}

impl CapabilityDeliveryTracker {
    pub(super) const fn new() -> Self {
        Self {
            current: None,
            initialized: false,
        }
    }

    pub(super) fn current(&self) -> Option<&crate::AiCapabilityDeliveryTurn> {
        self.current.as_ref()
    }

    fn validate_and_update(
        &mut self,
        offered_tools: &[crate::ModelToolDefinition],
        turn_capability_delivery: Option<crate::AiCapabilityDeliveryTurn>,
    ) -> bool {
        match (self.initialized, &self.current, &turn_capability_delivery) {
            (false, _, None) => {
                self.initialized = true;
                true
            }
            (false, _, Some(delivery)) if delivery.matches_offered_tools(offered_tools) => {
                self.current = turn_capability_delivery;
                self.initialized = true;
                true
            }
            (true, None, None) => true,
            (true, Some(existing), Some(delivery))
                if delivery.matches_offered_tools(offered_tools)
                    && existing.shares_run_state(delivery) =>
            {
                self.current = turn_capability_delivery;
                true
            }
            _ => false,
        }
    }
}

pub(super) struct PreparedTurn {
    pub(super) provider_plan: AiProviderCallPlan,
    pub(super) scope: AiScope,
    pub(super) correlation_id: String,
    pub(super) mode: AiReadOnlyAgentTurnMode,
    pub(super) planned_rules: AiResolvedRuleSet,
    pub(super) provider_session_plan: Option<crate::AiProviderSessionTurnPlan>,
    pub(super) dynamic_execution: Option<Arc<ReadOnlyDynamicToolExecution>>,
}

pub(super) enum PreparedTurnOutcome {
    Ready(Box<PreparedTurn>),
    Finished(AiReadOnlyAgentRunOutcome),
}

impl AiReadOnlyAgentCoordinator {
    pub(super) async fn prepare_turn_execution(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        turn_plan: AiReadOnlyAgentTurnPlan,
        rule_usage: &mut AiRuleRunUsage,
        capability_delivery: &mut CapabilityDeliveryTracker,
    ) -> Result<PreparedTurnOutcome, AiError> {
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
        if !capability_delivery
            .validate_and_update(provider_plan.offered_tools(), turn_capability_delivery)
        {
            return self
                .finish_failed(lease, guard, "capability_delivery_surface_invalid")
                .await
                .map(PreparedTurnOutcome::Finished);
        }
        let resolution = match self.rule_resolver.resolve_rules(lease, &scope).await {
            Ok(resolution) if resolution.rules().fingerprint() == planned_rules.fingerprint() => {
                resolution
            }
            _ => {
                return self
                    .finish_failed(lease, guard, "agent_rule_plan_stale")
                    .await
                    .map(PreparedTurnOutcome::Finished);
            }
        };
        let started_rule_usage = match rule_usage.validate(&resolution) {
            Ok(usage) => usage,
            Err(_) => {
                return self
                    .finish_failed(lease, guard, "agent_rule_duration_exceeded")
                    .await
                    .map(PreparedTurnOutcome::Finished);
            }
        };
        if provider_plan
            .project_rule_usage(&resolution, started_rule_usage, uses_byok)
            .is_err()
        {
            return self
                .finish_failed(lease, guard, "agent_rule_plan_denied")
                .await
                .map(PreparedTurnOutcome::Finished);
        }
        *rule_usage = started_rule_usage;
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
                    *rule_usage,
                    capability_delivery.current().cloned(),
                )))
            }
            AiReadOnlyAgentTurnMode::ChatOnly | AiReadOnlyAgentTurnMode::ApplicationTools(_) => {
                None
            }
        };
        Ok(PreparedTurnOutcome::Ready(Box::new(PreparedTurn {
            provider_plan,
            scope,
            correlation_id,
            mode,
            planned_rules,
            provider_session_plan,
            dynamic_execution,
        })))
    }
}
