//! Claimed-run entry point and fenced terminal outcomes.

use crate::{
    AiAgentLoopGuard, AiAgentRecoveryPhase, AiError, AiProviderCallResult,
    AiReadOnlyAgentCoordinator,
    AiReadOnlyAgentRunOutcome::{self, Cancelled, Completed, Failed, RecoveryRequired},
    AiRunCompletion, AiRunLease, AiRunState,
};

impl AiReadOnlyAgentCoordinator {
    /// Executes one freshly claimed lease through a bounded terminal outcome.
    ///
    /// A successful return means the corresponding terminal or
    /// `RecoveryRequired` state was durably committed. An error means that the
    /// attempt ended without one: either that final write could not be proven,
    /// or a temporary failure kept the attempt from adopting or consuming its
    /// checkpoint. Normal expired-lease/restore reconciliation must remain
    /// authoritative. It queues a run with an unconsumed checkpoint again, up to
    /// the run's retry limit.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale/invalid claim, failed terminal write, lost
    /// heartbeat fence, or malformed service result. Returns
    /// [`AiError::PersistenceFailed`] or [`AiError::RuntimeNotReady`] when the
    /// checkpoint could not be adopted or consumed for now; a refusal there is
    /// a durable [`RecoveryRequired`] outcome. Provider/tool/output
    /// ambiguity is converted to a durable [`RecoveryRequired`] outcome when
    /// the current fence can still commit it.
    pub async fn execute_claimed(
        &self,
        claimed: &AiRunLease,
    ) -> Result<AiReadOnlyAgentRunOutcome, AiError> {
        let result = self.execute_claimed_inner(claimed).await;
        let reason = match &result {
            Ok(AiReadOnlyAgentRunOutcome::Completed { .. }) => {
                crate::AiProviderRunCloseReason::Completed
            }
            Ok(AiReadOnlyAgentRunOutcome::Cancelled { .. }) => {
                crate::AiProviderRunCloseReason::Cancelled
            }
            Ok(AiReadOnlyAgentRunOutcome::RecoveryRequired { .. }) => {
                crate::AiProviderRunCloseReason::RecoveryRequired
            }
            Ok(AiReadOnlyAgentRunOutcome::Deferred { .. }) => {
                crate::AiProviderRunCloseReason::Cancelled
            }
            Ok(AiReadOnlyAgentRunOutcome::Failed { .. }) => crate::AiProviderRunCloseReason::Failed,
            Err(_) => crate::AiProviderRunCloseReason::LeaseLost,
        };
        // The durable outcome remains authoritative even if graceful provider
        // cleanup reports an error. Stateful adapters must remove the exact
        // resource from admission and retain a synchronous kill-on-drop
        // fallback before returning that error.
        let _ = self.provider_executor.close_run(claimed, reason).await;
        result
    }

    pub(super) async fn finish_completed_provider_turn(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        result: &AiProviderCallResult,
    ) -> Result<AiReadOnlyAgentRunOutcome, AiError> {
        if self.run_control.cancellation(lease).await?.is_some() {
            self.invalidate_result_provider_session(
                result,
                "provider_session_cancelled_before_output",
            )
            .await;
            return Ok(Cancelled {
                provider_turns: guard.provider_turns(),
                total_tool_calls: guard.total_tool_calls(),
            });
        }
        let persisted = match self.output_writer.persist_output(lease, result).await {
            Ok(persisted) => persisted,
            Err(_) => {
                self.invalidate_result_provider_session(
                    result,
                    "provider_session_output_uncertain",
                )
                .await;
                return self
                    .finish_recovery(
                        lease,
                        guard,
                        AiAgentRecoveryPhase::ProviderOutput,
                        "provider_output_uncertain",
                        result.provider_response_id(),
                    )
                    .await;
            }
        };
        let message_id = persisted.message_id();
        let lease = persisted.into_lease();
        if self.run_control.cancellation(&lease).await?.is_some() {
            if let (Some(service), Some(claim)) = (
                &self.provider_session_service,
                result.provider_session_claim(),
            ) {
                let _ = service
                    .require_cleanup(claim, "provider_session_cancelled_after_output")
                    .await;
            }
            return Ok(Cancelled {
                provider_turns: guard.provider_turns(),
                total_tool_calls: guard.total_tool_calls(),
            });
        }
        let provider_session_commit = match result.provider_session_commit(message_id) {
            Ok(commit) => commit,
            Err(_) => {
                self.invalidate_result_provider_session(
                    result,
                    "provider_session_commit_proof_invalid",
                )
                .await;
                None
            }
        };
        let provider_session_commit = if let Some(commit) = provider_session_commit {
            let Some(service) = &self.provider_session_service else {
                return self
                    .finish_recovery(
                        &lease,
                        guard,
                        AiAgentRecoveryPhase::ProviderOutput,
                        "provider_session_commit_service_unavailable",
                        result.provider_response_id(),
                    )
                    .await;
            };
            let claim = result.provider_session_claim().ok_or(AiError::Conflict)?;
            Some((service.clone(), claim.clone(), commit))
        } else {
            None
        };
        let completion = AiRunCompletion::new(
            AiRunState::Completed,
            "agent_completed",
            None,
            result.provider_response_id().map(str::to_owned),
        )?;
        if let Err(error) = self.run_control.finish(&lease, completion).await {
            if let Some((service, claim, _)) = &provider_session_commit {
                let _ = service
                    .require_cleanup(claim, "provider_session_terminal_write_uncertain")
                    .await;
            }
            return Err(error);
        }
        if let Some((service, claim, commit)) = provider_session_commit
            && service.commit_turn(&lease, &claim, commit).await.is_err()
        {
            // The answer and canonical terminal run already won their fence.
            // Provider retention is an optimization, so quarantine the cursor
            // rather than changing the successful user-visible outcome.
            let _ = service
                .require_cleanup(&claim, "provider_session_commit_uncertain")
                .await;
        }
        Ok(Completed {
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
    ) -> Result<AiReadOnlyAgentRunOutcome, AiError> {
        if self.run_control.cancellation(lease).await?.is_some() {
            return Ok(Cancelled {
                provider_turns: guard.provider_turns(),
                total_tool_calls: guard.total_tool_calls(),
            });
        }
        let completion =
            AiRunCompletion::new(AiRunState::Failed, code, Some(code.to_owned()), None)?;
        self.run_control.finish(lease, completion).await?;
        Ok(Failed {
            provider_turns: guard.provider_turns(),
            total_tool_calls: guard.total_tool_calls(),
        })
    }

    /// Ends this attempt without an outcome, because a temporary failure kept it
    /// from adopting or consuming the linked checkpoint.
    ///
    /// Nothing was asked of the provider and the checkpoint stays linked.
    /// Expired-lease recovery queues the run again once the lease is over, and
    /// closes it as `checkpoint_adoption_retry_exhausted` when the run's retries
    /// are used up.
    pub(super) async fn leave_to_next_attempt(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        code: &str,
        error: AiError,
    ) -> Result<AiReadOnlyAgentRunOutcome, AiError> {
        if self.run_control.cancellation(lease).await?.is_some() {
            return Ok(Cancelled {
                provider_turns: guard.provider_turns(),
                total_tool_calls: guard.total_tool_calls(),
            });
        }
        crate::run_state::log_interrupted_attempt(lease, code);
        Err(error)
    }

    pub(super) async fn finish_recovery(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        phase: AiAgentRecoveryPhase,
        code: &str,
        provider_response_id: Option<&str>,
    ) -> Result<AiReadOnlyAgentRunOutcome, AiError> {
        if self.run_control.cancellation(lease).await?.is_some() {
            return Ok(Cancelled {
                provider_turns: guard.provider_turns(),
                total_tool_calls: guard.total_tool_calls(),
            });
        }
        let completion = AiRunCompletion::new(
            AiRunState::RecoveryRequired,
            code,
            Some(code.to_owned()),
            provider_response_id.map(str::to_owned),
        )?;
        self.run_control.finish(lease, completion).await?;
        Ok(RecoveryRequired {
            phase,
            provider_turns: guard.provider_turns(),
            total_tool_calls: guard.total_tool_calls(),
        })
    }
}
