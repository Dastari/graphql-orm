//! Finalization of pending native approvals captured during mixed retained
//! provider turns.

use super::super::coordinator::AiSupervisedAgentCoordinator;
use super::super::native;
use super::super::types::AiSupervisedAgentRunOutcome;
use crate::{
    AiAgentLoopGuard, AiAgentRecoveryPhase, AiError, AiResolvedRuleSet, AiRuleRunUsage, AiRunLease,
    AiRunState, AiScope, AiToolResultEgressRoute,
};

impl AiSupervisedAgentCoordinator {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::orm_supervised_coordinator) async fn finalize_native_pending_approval(
        &self,
        mut lease: AiRunLease,
        guard: &AiAgentLoopGuard,
        result: &crate::AiProviderCallResult,
        execution: &native::NativeExecution,
        pending: crate::AiPreparedNativeApproval,
        scope: &AiScope,
        correlation_id: &str,
        route: &AiToolResultEgressRoute,
        planned_rules: &AiResolvedRuleSet,
        rule_usage: AiRuleRunUsage,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        // Keep generated-write finalization out of every turn frame.
        let prepared = crate::orm_support::heap_future(|| async {
            let renewed = crate::orm_support::heap_future(|| {
                execution
                    .services
                    .checkpoints
                    .persist_native_approval_provider_turn(
                        &lease,
                        result,
                        &pending,
                        scope,
                        correlation_id,
                        route,
                        planned_rules,
                        rule_usage,
                        guard.provider_turns(),
                        guard.total_tool_calls(),
                    )
            })
            .await?;
            lease = renewed;
            let expires = self
                .clock
                .now()
                .checked_add(self.limits.approval_ttl)
                .ok_or(AiError::PersistenceFailed)?;
            crate::orm_support::heap_future(|| {
                execution.services.consequential.finalize_prepared_approval(
                    &lease,
                    result,
                    &pending,
                    expires,
                    self.limits.recent_mfa_required,
                )
            })
            .await
        })
        .await;
        match prepared {
            Ok(wait) if wait.lease().state() == AiRunState::WaitingApproval => {
                Ok(AiSupervisedAgentRunOutcome::WaitingApproval {
                    approval_id: wait.approval_id(),
                    tool_call_id: wait.tool_call_id(),
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                })
            }
            _ => {
                crate::orm_support::heap_future(|| {
                    self.invalidate_result_provider_session(
                        result,
                        "native_approval_finalization_uncertain",
                    )
                })
                .await;
                crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "native_approval_finalization_uncertain",
                        result.provider_response_id(),
                    )
                })
                .await
            }
        }
    }
}
