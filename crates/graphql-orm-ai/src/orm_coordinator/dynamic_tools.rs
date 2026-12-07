//! Coordinator-owned in-flight dynamic tool execution bridge.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Mutex;

use super::boundaries::{AiAgentReadOnlyToolExecutor, AiAgentRuleResolver, AiAgentRunControl};
use crate::{
    AiApplicationToolCallContext, AiError, AiPersistedApplicationToolCall, AiProviderCallResult,
    AiProviderDynamicToolExecution, AiRuleRunUsage, AiRunLease, AiScope, AiToolResultEgressRoute,
    OrmAiApplicationToolCallService,
};

pub(super) struct DynamicToolExecutionState {
    pub(super) rule_usage: AiRuleRunUsage,
    pub(super) accepted_calls: u32,
}

pub(super) struct ReadOnlyDynamicToolExecution {
    run_control: Arc<dyn AiAgentRunControl>,
    tool_executor: Arc<dyn AiAgentReadOnlyToolExecutor>,
    rule_resolver: Arc<dyn AiAgentRuleResolver>,
    scope: AiScope,
    correlation_id: String,
    route: AiToolResultEgressRoute,
    rule_fingerprint: String,
    provider_turn_index: u32,
    maximum_calls: u32,
    capability_delivery: Option<crate::AiCapabilityDeliveryTurn>,
    pub(super) state: Mutex<DynamicToolExecutionState>,
}

impl ReadOnlyDynamicToolExecution {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        run_control: Arc<dyn AiAgentRunControl>,
        tool_executor: Arc<dyn AiAgentReadOnlyToolExecutor>,
        rule_resolver: Arc<dyn AiAgentRuleResolver>,
        scope: AiScope,
        correlation_id: String,
        route: AiToolResultEgressRoute,
        rule_fingerprint: String,
        provider_turn_index: u32,
        maximum_calls: u32,
        rule_usage: AiRuleRunUsage,
        capability_delivery: Option<crate::AiCapabilityDeliveryTurn>,
    ) -> Self {
        Self {
            run_control,
            tool_executor,
            rule_resolver,
            scope,
            correlation_id,
            route,
            rule_fingerprint,
            provider_turn_index,
            maximum_calls,
            capability_delivery,
            state: Mutex::new(DynamicToolExecutionState {
                rule_usage,
                accepted_calls: 0,
            }),
        }
    }

    async fn admit_dynamic_call(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        tool_call_index: usize,
    ) -> Result<bool, AiError> {
        if self.run_control.cancellation(lease).await?.is_some() {
            return Err(AiError::Conflict);
        }
        let current_rules = self.rule_resolver.resolve_rules(lease, &self.scope).await?;
        let call = provider_result
            .tool_calls()
            .get(tool_call_index)
            .ok_or(AiError::Conflict)?;
        if current_rules.rules().fingerprint() != self.rule_fingerprint
            || current_rules.rules().constrain_tool(
                call.tool_fingerprint(),
                crate::ToolMaturity::ReadOnly,
                crate::AiApprovalRule::None,
            ) != Some(crate::AiApprovalRule::None)
        {
            return Err(AiError::Forbidden);
        }
        let limit_reached = {
            let mut state = self.state.lock().await;
            state.accepted_calls = state
                .accepted_calls
                .checked_add(1)
                .filter(|calls| *calls <= self.maximum_calls)
                .ok_or(AiError::BudgetDenied)?;
            state.rule_usage = state.rule_usage.accept_tool_calls(1, &current_rules)?;
            state.accepted_calls == self.maximum_calls
        };
        Ok(limit_reached)
    }

    pub(super) async fn rule_usage(&self) -> AiRuleRunUsage {
        self.state.lock().await.rule_usage
    }
}

#[async_trait]
impl AiProviderDynamicToolExecution for ReadOnlyDynamicToolExecution {
    fn tool_result_source_service(&self) -> Option<&OrmAiApplicationToolCallService> {
        self.tool_executor.tool_result_source_service()
    }
    async fn execute_dynamic_tool(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        tool_call_index: usize,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let limit_reached = self
            .admit_dynamic_call(lease, provider_result, tool_call_index)
            .await?;
        let call = provider_result
            .tool_calls()
            .get(tool_call_index)
            .ok_or(AiError::Conflict)?;
        // Keep the last run-level slot available for an explanation rather
        // than dispatching another read and abruptly losing the whole answer.
        if limit_reached {
            return self
                .persist_dynamic_failure(
                    lease,
                    provider_result,
                    tool_call_index,
                    crate::AiApplicationToolFailureCode::ToolCallLimitReached,
                )
                .await;
        }
        let context = AiApplicationToolCallContext::new(
            self.provider_turn_index,
            tool_call_index,
            self.scope.clone(),
            self.correlation_id.clone(),
            provider_result.budget_reservation_id().0.to_string(),
        )?;
        let persisted = match (
            crate::AiCapabilityBrokerOperation::from_tool_id(call.tool_id()),
            self.capability_delivery.as_ref(),
        ) {
            (None, _) => {
                self.tool_executor
                    .execute_tool(lease, provider_result, context, self.route.clone())
                    .await?
            }
            (Some(_), Some(delivery)) => {
                self.tool_executor
                    .execute_capability_broker(
                        lease,
                        provider_result,
                        context,
                        self.route.clone(),
                        delivery,
                    )
                    .await?
            }
            (Some(_), None) => return Err(AiError::Forbidden),
        };
        if self
            .run_control
            .cancellation(persisted.lease())
            .await?
            .is_some()
        {
            return Err(AiError::Conflict);
        }
        Ok(persisted)
    }

    async fn persist_unexecuted_dynamic_failure(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        index: usize,
        code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let limit_reached = self.admit_dynamic_call(lease, result, index).await?;
        let code = if limit_reached {
            crate::AiApplicationToolFailureCode::ToolCallLimitReached
        } else {
            code
        };
        self.persist_dynamic_failure(lease, result, index, code)
            .await
    }

    async fn persist_dynamic_failure(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        tool_call_index: usize,
        code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        let context = AiApplicationToolCallContext::new(
            self.provider_turn_index,
            tool_call_index,
            self.scope.clone(),
            self.correlation_id.clone(),
            provider_result.budget_reservation_id().0.to_string(),
        )?;
        self.tool_executor
            .persist_safe_failure(lease, provider_result, context, self.route.clone(), code)
            .await
    }
}
