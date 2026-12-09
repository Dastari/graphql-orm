//! Confirmation of unstarted static-offering cleanup before replanning.

use std::sync::Arc;

use super::super::executor::AiProviderCallExecutor;
use super::super::plan::AiProviderCallPlan;
use crate::{AiError, AiRunLease};

impl AiProviderCallExecutor {
    pub(in crate::provider_calls) async fn confirm_unstarted_static_offering_cleanup(
        &self,
        lease: &AiRunLease,
        plan: &AiProviderCallPlan,
        planned: &crate::AiProviderSessionTurnPlan,
        sessions: &Arc<dyn crate::AiProviderSessionService>,
        claim: &crate::AiProviderSessionClaim,
    ) -> Result<(), AiError> {
        let evidence = plan
            .native_reset_evidence
            .clone()
            .ok_or(AiError::Conflict)?;
        let context = plan.task_context.as_ref().ok_or(AiError::Conflict)?;
        let sources = self
            .tool_result_source_service
            .as_ref()
            .ok_or(AiError::RuntimeNotReady)?;
        let deletion = self
            .static_offering_deletion
            .as_ref()
            .ok_or(AiError::RuntimeNotReady)?;
        let request = crate::AiProviderStaticOfferingResetRequest {
            evidence,
            planned: planned.clone(),
            desired_offering_fingerprint: plan.offering_fingerprint(),
            definitely_unstarted_budget_denial: true,
        };
        let binding = crate::AiProviderRunBinding::from_lease(lease)?;
        let operation = async {
            sources
                .validate_task_continuation_context(lease, &plan.budget.scope, context)
                .await?;
            let (cleanup, deletion_request) = sessions
                .prepare_static_offering_reset(lease, claim, &request)
                .await?;
            self.runtime
                .close_all_provider_runs(&binding, crate::AiProviderRunCloseReason::Completed)
                .await
                .map_err(|_| AiError::ProviderFailed)?;
            let absence = deletion
                .delete_or_confirm_absent(&deletion_request)
                .await
                .map_err(|_| AiError::ProviderFailed)?;
            sessions.complete_cleanup(&cleanup, absence).await?;
            Ok::<(), AiError>(())
        };
        let seconds = u64::try_from(
            (lease.lease_expires_at() - self.clock.now())
                .whole_seconds()
                .clamp(1, 30),
        )
        .map_err(|_| AiError::Conflict)?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds);
        tokio::time::timeout_at(deadline, operation)
            .await
            .map_err(|_| AiError::ProviderFailed)??;
        if tokio::time::Instant::now() >= deadline {
            return Err(AiError::ProviderFailed);
        }
        Ok(())
    }
}
