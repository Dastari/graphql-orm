//! Supervised approval staging for non-autonomous classified mutations.

use crate::orm_supervised_coordinator::coordinator::AiSupervisedAgentCoordinator;
use crate::orm_supervised_coordinator::types::AiSupervisedAgentRunOutcome;
use crate::{
    AiAgentLoopGuard, AiAgentRecoveryPhase, AiApplicationToolCallContext, AiError, AiRunLease,
    AiRunState,
};

impl AiSupervisedAgentCoordinator {
    pub(super) async fn stage_supervised_approval_turn(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        result: &crate::AiProviderCallResult,
        context: AiApplicationToolCallContext,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let expires_at = self
            .clock
            .now()
            .checked_add(self.limits.approval_ttl)
            .ok_or(AiError::PersistenceFailed)?;
        let wait = match crate::orm_support::heap_future(|| {
            self.approval_stager.stage(
                lease,
                result,
                context,
                expires_at,
                self.limits.recent_mfa_required,
            )
        })
        .await
        {
            Ok(wait) => wait,
            Err(_) => {
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        lease,
                        guard,
                        AiAgentRecoveryPhase::ApplicationTool,
                        "supervised_approval_staging_uncertain",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        if wait.lease().state() != AiRunState::WaitingApproval {
            return Err(AiError::Conflict);
        }
        Ok(AiSupervisedAgentRunOutcome::WaitingApproval {
            approval_id: wait.approval_id(),
            tool_call_id: wait.tool_call_id(),
            provider_turns: guard.provider_turns(),
            total_tool_calls: guard.total_tool_calls(),
        })
    }
}
