//! Terminal failure/recovery persistence and provider-turn failure
//! classification for the supervised coordinator.

use super::coordinator::AiSupervisedAgentCoordinator;
use super::types::AiSupervisedAgentRunOutcome;
use crate::{
    AiAgentLoopGuard, AiAgentRecoveryPhase, AiError, AiRunCompletion, AiRunLease, AiRunState,
};

impl AiSupervisedAgentCoordinator {
    pub(in crate::orm_supervised_coordinator) async fn finish_failed(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        code: &str,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let completion =
            AiRunCompletion::new(AiRunState::Failed, code, Some(code.to_owned()), None)?;
        self.run_control.finish(lease, completion).await?;
        Ok(AiSupervisedAgentRunOutcome::Failed {
            provider_turns: guard.provider_turns(),
            total_tool_calls: guard.total_tool_calls(),
        })
    }

    pub(in crate::orm_supervised_coordinator) async fn finish_recovery(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        phase: AiAgentRecoveryPhase,
        code: &str,
        provider_response_id: Option<&str>,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        self.finish_recovery_counts(
            lease,
            phase,
            code,
            provider_response_id,
            guard.provider_turns(),
            guard.total_tool_calls(),
        )
        .await
    }

    pub(in crate::orm_supervised_coordinator) async fn finish_recovery_counts(
        &self,
        lease: &AiRunLease,
        phase: AiAgentRecoveryPhase,
        code: &str,
        provider_response_id: Option<&str>,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let completion = AiRunCompletion::new(
            AiRunState::RecoveryRequired,
            code,
            Some(code.to_owned()),
            provider_response_id.map(str::to_owned),
        )?;
        self.run_control.finish(lease, completion).await?;
        Ok(AiSupervisedAgentRunOutcome::RecoveryRequired {
            phase,
            provider_turns,
            total_tool_calls,
        })
    }

    /// Ends this attempt without an outcome, because a temporary failure kept it
    /// from continuing with the linked checkpoint.
    ///
    /// Nothing was asked of the provider and the checkpoint stays linked.
    /// Expired-lease recovery queues the run again once the lease is over, and
    /// closes it as `checkpoint_adoption_retry_exhausted` when the run's retries
    /// are used up. The checkpoint holds the results of calls that ran, so the
    /// next attempt repeats none of them.
    pub(in crate::orm_supervised_coordinator) async fn leave_to_next_attempt(
        &self,
        lease: &AiRunLease,
        code: &str,
        error: AiError,
        provider_turns: u32,
        total_tool_calls: u32,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        if self.run_control.cancellation(lease).await?.is_some() {
            return Ok(AiSupervisedAgentRunOutcome::Cancelled {
                provider_turns,
                total_tool_calls,
            });
        }
        crate::run_state::log_interrupted_attempt(lease, code);
        Err(error)
    }
}

pub(in crate::orm_supervised_coordinator) enum SupervisedProviderTurnFailure {
    Provider,
    BudgetDenied,
    PreTransportProvider,
    StatelessNativeItemRejected,
    LeaseLost(AiError),
}

/// Separates proof-bearing refusals from an uncertain turn.
///
/// See the read-only coordinator for the full argument. Budget denial, typed
/// pre-dispatch rejection, and a provider-session cleanup deferral all prove
/// that no business turn crossed the provider boundary.
pub(in crate::orm_supervised_coordinator) const fn classify_supervised_turn_failure(
    error: &AiError,
) -> SupervisedProviderTurnFailure {
    match error {
        AiError::PreTransportBudgetDenied => SupervisedProviderTurnFailure::BudgetDenied,
        AiError::PreTransportProviderFailed
        | AiError::PreTransportToolSourceUnavailable
        | AiError::ProviderSessionDeferred => SupervisedProviderTurnFailure::PreTransportProvider,
        AiError::StatelessNativeItemRejected => {
            SupervisedProviderTurnFailure::StatelessNativeItemRejected
        }
        _ => SupervisedProviderTurnFailure::Provider,
    }
}
