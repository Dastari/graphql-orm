//! Retained-turn commit and cleanup.

use super::lifecycle::CompletedRetainedTurn;
use crate::orm_support::heap_future;
use crate::{AiError, AiProviderCallExecutor, AiProviderCallResult};

impl AiProviderCallExecutor {
    pub(super) async fn finish_retained_turn(
        &self,
        completed: CompletedRetainedTurn,
    ) -> Result<AiProviderCallResult, AiError> {
        let CompletedRetainedTurn {
            outcome,
            lease_state,
            withheld_plan,
            session_plan,
            session_service,
            current_claim,
            session_unused,
        } = completed;
        match outcome {
            Ok(mut result) => {
                result.provider_session_claim = Some(current_claim);
                Ok(result)
            }
            Err(AiError::PreTransportToolSourceUnavailable) => {
                if withheld_plan.native_reset_evidence.is_some()
                    && withheld_plan.task_context.is_some()
                {
                    return heap_future(|| {
                        self.execute_withheld_native_task_context(
                            lease_state,
                            withheld_plan,
                            &session_plan,
                            &session_service,
                            &current_claim,
                        )
                    })
                    .await;
                }
                session_service
                    .require_cleanup(
                        &current_claim,
                        "retained_tool_source_withheld_before_dispatch",
                    )
                    .await?;
                let current_lease = lease_state.lock().await.clone();
                let safe_plan = crate::orm_support::heap_future(|| {
                    self.withheld_tool_history_plan(&current_lease, withheld_plan)
                })
                .await?;
                heap_future(|| self.execute_inner(lease_state, safe_plan, None, None, 0)).await
            }
            Err(error @ AiError::PreTransportBudgetDenied) => {
                if withheld_plan.capability_offering.is_some()
                    && withheld_plan.native_reset_evidence.is_some()
                    && withheld_plan.task_context.is_some()
                {
                    let current = lease_state.lock().await;
                    // No provider input or native callback was admitted. Confirm absence of
                    // this exact empty thread before exposing a static subset retry.
                    heap_future(|| {
                        self.confirm_unstarted_static_offering_cleanup(
                            &current,
                            &withheld_plan,
                            &session_plan,
                            &session_service,
                            &current_claim,
                        )
                    })
                    .await
                    .map_err(|_| AiError::ProviderFailed)?;
                }
                Err(error)
            }
            Err(AiError::PreTransportProviderFailed) => {
                if let Some(reason) = session_unused {
                    // Hold the lease as every other transition here does, so
                    // that a renewal cannot change its fence meanwhile. Any
                    // failure means that the proof is incomplete or that the
                    // outcome is unknown, and the session is cleaned up.
                    let current_lease = lease_state.lock().await;
                    let released = heap_future(|| {
                        session_service.release_unused_claim(&current_lease, &current_claim, reason)
                    })
                    .await;
                    if released.is_ok() {
                        return Err(AiError::ProviderSessionDeferred);
                    }
                }
                session_service
                    .require_cleanup(&current_claim, "provider_session_pre_transport_failure")
                    .await?;
                Err(AiError::ProviderSessionDeferred)
            }
            Err(error) => {
                let _ = session_service
                    .require_cleanup(&current_claim, "provider_session_turn_ambiguous")
                    .await;
                Err(error)
            }
        }
    }
}
