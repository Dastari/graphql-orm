//! Provider-turn dispatch across retained, dynamic, and stateless modes with failure mapping.

use std::sync::Arc;

use super::super::coordinator::AiReadOnlyAgentCoordinator;
use super::super::dynamic_tools::ReadOnlyDynamicToolExecution;
use super::super::heartbeat::ProviderTurnFailure;
use super::super::types::{
    AiAgentRecoveryPhase, AiProviderSessionDeferralReason, AiReadOnlyAgentRunOutcome,
    AiReadOnlyAgentRunOutcome::{Cancelled, Deferred},
};
use crate::{
    AiAgentLoopGuard, AiError, AiProviderCallPlan, AiProviderCallResult,
    AiProviderDynamicToolExecution, AiRunLease,
};

pub(super) enum ProviderTurnOutcome {
    Response(Box<AiProviderCallResult>),
    Finished(AiReadOnlyAgentRunOutcome),
}

impl AiReadOnlyAgentCoordinator {
    pub(super) async fn dispatch_provider_turn(
        &self,
        lease: &mut AiRunLease,
        guard: &AiAgentLoopGuard,
        provider_plan: AiProviderCallPlan,
        provider_session_plan: Option<crate::AiProviderSessionTurnPlan>,
        dynamic_execution: Option<&Arc<ReadOnlyDynamicToolExecution>>,
    ) -> Result<ProviderTurnOutcome, AiError> {
        let provider_result = if let Some(session_plan) = provider_session_plan {
            let Some(session_service) = &self.provider_session_service else {
                return self
                    .finish_failed(lease, guard, "provider_session_service_unavailable")
                    .await
                    .map(ProviderTurnOutcome::Finished);
            };
            let execution_for_provider = dynamic_execution
                .map(|execution| execution.clone() as Arc<dyn AiProviderDynamicToolExecution>);
            self.execute_retained_provider_with_heartbeats(
                lease,
                provider_plan,
                session_plan,
                session_service.clone(),
                execution_for_provider,
            )
            .await
        } else if let Some(execution) = dynamic_execution {
            let execution_for_provider: Arc<dyn AiProviderDynamicToolExecution> = execution.clone();
            self.execute_dynamic_provider_with_heartbeats(
                lease,
                provider_plan,
                execution_for_provider,
            )
            .await
        } else {
            self.execute_provider_with_heartbeats(lease, provider_plan)
                .await
        };
        self.handle_provider_turn_result(lease, guard, provider_result)
            .await
    }

    async fn handle_provider_turn_result(
        &self,
        lease: &AiRunLease,
        guard: &AiAgentLoopGuard,
        provider_result: Result<AiProviderCallResult, ProviderTurnFailure>,
    ) -> Result<ProviderTurnOutcome, AiError> {
        match provider_result {
            Ok(result) => {
                // Before any later check can fail the turn: the provider
                // already holds the response.
                self.run_control
                    .record_retained_provider_response(lease, &result)
                    .await?;
                Ok(ProviderTurnOutcome::Response(Box::new(result)))
            }
            Err(ProviderTurnFailure::Deferred) => {
                const RETRY_AFTER: std::time::Duration = std::time::Duration::from_secs(5);
                // The durable retry is what makes a message accepted during
                // provider-session cleanup converge without an operator: the
                // run becomes retry-scheduled and is reclaimed after the
                // deadline, across a host restart. The `Deferred` outcome is
                // a report, not the mechanism.
                match self
                    .run_control
                    .schedule_retry(
                        lease,
                        time::Duration::seconds(5),
                        "provider_session_cleanup_pending",
                    )
                    .await
                {
                    Ok(()) => Ok(ProviderTurnOutcome::Finished(Deferred {
                        reason: AiProviderSessionDeferralReason::CleanupPending,
                        retry_after: RETRY_AFTER,
                        provider_turns: guard.provider_turns(),
                        total_tool_calls: guard.total_tool_calls(),
                    })),
                    Err(AiError::Conflict) => {
                        // The retry ceiling ran out while cleanup stayed
                        // pending. Nothing was executed on this attempt: no
                        // provider call, no tool, no persisted output. Close
                        // the run as a clean visible failure rather than
                        // letting the lease expire into `RecoveryRequired`,
                        // which would be both misclassified and stuck until
                        // an operator looked at it. A stale fence makes the
                        // terminal write fail too, so ordinary expired-lease
                        // reconciliation still owns that case.
                        self.finish_failed(lease, guard, "provider_session_cleanup_unavailable")
                            .await
                            .map(ProviderTurnOutcome::Finished)
                    }
                    Err(error) => Err(error),
                }
            }
            Err(ProviderTurnFailure::Provider(code)) => {
                if self.run_control.cancellation(lease).await?.is_some() {
                    return Ok(ProviderTurnOutcome::Finished(Cancelled {
                        provider_turns: guard.provider_turns(),
                        total_tool_calls: guard.total_tool_calls(),
                    }));
                }
                self.finish_recovery(lease, guard, AiAgentRecoveryPhase::ProviderTurn, code, None)
                    .await
                    .map(ProviderTurnOutcome::Finished)
            }
            Err(ProviderTurnFailure::BudgetDenied) => {
                // The atomic reservation is taken before the transport
                // boundary, so a denial is a certain, local, pre-transport
                // refusal: no provider turn was consumed and the
                // reservation transaction held nothing. Closing the run
                // for recovery here would report a proven refusal as
                // unprovable provider uncertainty and permanently refuse
                // retry admission for a run that is safe to author again
                // once capacity exists.
                self.finish_failed(lease, guard, "provider_budget_denied")
                    .await
                    .map(ProviderTurnOutcome::Finished)
            }
            Err(ProviderTurnFailure::PreTransportProvider) => self
                .finish_failed(lease, guard, "provider_pre_transport_failed")
                .await
                .map(ProviderTurnOutcome::Finished),
            Err(ProviderTurnFailure::StatelessNativeItemRejected) => self
                .finish_failed(lease, guard, "provider_native_item_rejected")
                .await
                .map(ProviderTurnOutcome::Finished),
            Err(ProviderTurnFailure::LeaseLost(error)) => Err(error),
            Err(ProviderTurnFailure::Cancelled(settlement)) => {
                self.settle_interrupted_provider_session(lease, guard, settlement)
                    .await;
                Ok(ProviderTurnOutcome::Finished(Cancelled {
                    provider_turns: guard.provider_turns(),
                    total_tool_calls: guard.total_tool_calls(),
                }))
            }
        }
    }
}
