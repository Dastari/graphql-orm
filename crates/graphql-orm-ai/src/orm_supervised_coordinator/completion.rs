//! Terminal completion, failure, and recovery commits for the supervised coordinator.

use super::coordinator::AiSupervisedAgentCoordinator;
use super::types::AiSupervisedAgentRunOutcome;
use crate::{
    AiAgentLoopGuard, AiAgentRecoveryPhase, AiError, AiRunCompletion, AiRunLease, AiRunState,
};

impl AiSupervisedAgentCoordinator {
    pub(super) async fn finish_completed_turn(
        &self,
        mut lease: AiRunLease,
        guard: &AiAgentLoopGuard,
        result: &crate::AiProviderCallResult,
    ) -> Result<AiSupervisedAgentRunOutcome, AiError> {
        let persisted = match crate::orm_support::heap_future(|| {
            self.output_writer.persist_output(&lease, result)
        })
        .await
        {
            Ok(persisted) => persisted,
            Err(_) => {
                if let (Some(service), Some(claim)) = (
                    &self.provider_session_service,
                    result.provider_session_claim(),
                ) {
                    let _ = service
                        .require_cleanup(claim, "provider_session_output_uncertain")
                        .await;
                }
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        guard,
                        AiAgentRecoveryPhase::ProviderOutput,
                        "supervised_output_uncertain",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        let message_id = persisted.message_id();
        lease = persisted.into_lease();
        if crate::orm_support::heap_future(|| self.run_control.cancellation(&lease))
            .await?
            .is_some()
        {
            crate::orm_support::heap_future(|| {
                self.invalidate_result_provider_session(
                    result,
                    "provider_session_cancelled_after_output",
                )
            })
            .await;
            return Ok(AiSupervisedAgentRunOutcome::Cancelled {
                provider_turns: guard.provider_turns(),
                total_tool_calls: guard.total_tool_calls(),
            });
        }
        let provider_session_commit = match result.provider_session_commit(message_id) {
            Ok(Some(commit)) => {
                let Some(service) = &self.provider_session_service else {
                    crate::orm_support::heap_future(|| {
                        self.invalidate_result_provider_session(
                            result,
                            "provider_session_commit_service_unavailable",
                        )
                    })
                    .await;
                    return crate::orm_support::heap_future(|| {
                        self.finish_recovery(
                            &lease,
                            guard,
                            AiAgentRecoveryPhase::ProviderOutput,
                            "provider_session_commit_service_unavailable",
                            result.provider_response_id(),
                        )
                    })
                    .await;
                };
                let claim = result.provider_session_claim().ok_or(AiError::Conflict)?;
                Some((service.clone(), claim.clone(), commit))
            }
            Ok(None) => None,
            Err(_) => {
                if let (Some(service), Some(claim)) = (
                    &self.provider_session_service,
                    result.provider_session_claim(),
                ) {
                    let _ = service
                        .require_cleanup(claim, "provider_session_commit_proof_invalid")
                        .await;
                }
                return crate::orm_support::heap_future(|| {
                    self.finish_recovery(
                        &lease,
                        guard,
                        AiAgentRecoveryPhase::ProviderOutput,
                        "provider_session_commit_proof_invalid",
                        result.provider_response_id(),
                    )
                })
                .await;
            }
        };
        let completion = AiRunCompletion::new(
            AiRunState::Completed,
            "supervised_agent_completed",
            None,
            result.provider_response_id().map(str::to_owned),
        )?;
        if let Err(error) =
            crate::orm_support::heap_future(|| self.run_control.finish(&lease, completion)).await
        {
            if let Some((service, claim, _)) = &provider_session_commit {
                let _ = service
                    .require_cleanup(claim, "provider_session_terminal_write_uncertain")
                    .await;
            }
            return Err(error);
        }
        if let Some((service, claim, commit)) = provider_session_commit {
            if result.is_withheld_native_task_context() {
                // This tool-free thread is a restricted completed-task projection.
                // Do not leave its empty offering as the next ordinary run's thread.
                let _ = service
                    .require_cleanup(&claim, "native_withheld_task_context_completed")
                    .await;
            } else if service.commit_turn(&lease, &claim, commit).await.is_err() {
                let _ = service
                    .require_cleanup(&claim, "provider_session_commit_uncertain")
                    .await;
            }
        }
        Ok(AiSupervisedAgentRunOutcome::Completed {
            message_id,
            provider_turns: guard.provider_turns(),
            total_tool_calls: guard.total_tool_calls(),
        })
    }

    pub(super) async fn finish_failed(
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

    pub(super) async fn finish_recovery(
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

    pub(super) async fn finish_recovery_counts(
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
}
