//! Withheld tool-history native task-context fallback execution.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::super::executor::AiProviderCallExecutor;
use super::super::plan::AiProviderCallPlan;
use super::super::result::AiProviderCallResult;
use crate::{AiError, AiRunLease};

impl AiProviderCallExecutor {
    pub(in crate::provider_calls) async fn execute_withheld_native_task_context(
        &self,
        lease_state: Arc<Mutex<AiRunLease>>,
        plan: AiProviderCallPlan,
        planned: &crate::AiProviderSessionTurnPlan,
        sessions: &Arc<dyn crate::AiProviderSessionService>,
        claim: &crate::AiProviderSessionClaim,
    ) -> Result<AiProviderCallResult, AiError> {
        let current = lease_state.lock().await;
        let mut safe =
            crate::orm_support::heap_future(|| self.withheld_tool_history_plan(&current, plan))
                .await?;
        // A preceding proved empty-thread reset may already carry a bridge. This new
        // definitely-unstarted source withholding deletes that actual cursor and mints a
        // replacement bridge to the SAME original continuation, never a relabeled response.
        safe.static_offering_reset_receipt = None;
        if !safe.task_context_only
            || !safe.request.tools.is_empty()
            || safe.budget.estimate.image_units != 0
        {
            return Err(AiError::Conflict);
        }
        // Reset includes generated fenced writes. Keep its state machine out of
        // this retained-provider polling frame, which can already be deeply nested.
        let (fresh_claim, cursor) = Box::pin(self.reset_static_offering(
            &current,
            &mut safe,
            planned,
            sessions,
            Some(claim),
        ))
        .await?;
        let binding = crate::AiProviderRunBinding::from_lease(&current)?;
        let opened = sessions
            .open_for_run(&current, &fresh_claim)
            .await?
            .activate_newly_bound_empty(binding, &cursor)?;
        drop(current);
        let shared_claim = Arc::new(Mutex::new(fresh_claim.clone()));
        let outcome = Box::pin(self.execute_inner(
            lease_state,
            safe,
            None,
            Some(opened),
            Some(shared_claim),
            0,
        ))
        .await;
        match outcome {
            Ok(mut result) => {
                result.provider_session_claim = Some(fresh_claim);
                Ok(result)
            }
            Err(error) => {
                let _ = sessions
                    .require_cleanup(&fresh_claim, "native_withheld_task_context_failed")
                    .await;
                // This quote already has zero images; it cannot mint another image reduction.
                Err(if matches!(error, AiError::PreTransportBudgetDenied) {
                    AiError::PreTransportProviderFailed
                } else {
                    error
                })
            }
        }
    }
}
