//! Approval staging cleanup and terminal consequential-recovery transitions.

use crate::{AiError, AiProviderCallResult, AiRunCompletion, AiRunLease, AiRunState, AiToolCallId};

use super::super::types::{AiConsequentialToolCallOutcome, AiRequestedConsequentialToolCall};
use super::OrmAiConsequentialToolCallService;

impl OrmAiConsequentialToolCallService {
    pub(super) async fn cleanup_approval_handoff(
        &self,
        provider_result: &AiProviderCallResult,
        request: Option<&crate::AiProviderSessionWaitParkRequest>,
        parked: Option<&crate::AiProviderSessionParkedWait>,
        reason_code: &str,
    ) {
        let Some(service) = &self.provider_session_service else {
            return;
        };
        if let Some(parked) = parked {
            let _ = service
                .require_parked_wait_cleanup(parked, reason_code)
                .await;
        } else if let Some(request) = request {
            let _ = service
                .require_wait_handoff_cleanup(request, reason_code)
                .await;
        } else if let Some(claim) = provider_result.provider_session_claim() {
            let _ = service.require_cleanup(claim, reason_code).await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn converge_approval_staging_failure(
        &self,
        active_lease: &AiRunLease,
        tool_call_id: AiToolCallId,
        provider_result: &AiProviderCallResult,
        request: Option<&crate::AiProviderSessionWaitParkRequest>,
        parked: Option<&crate::AiProviderSessionParkedWait>,
        reason_code: &str,
        original: AiError,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        self.cleanup_approval_handoff(provider_result, request, parked, reason_code)
            .await;
        match self
            .mark_consequential_recovery(
                active_lease,
                tool_call_id,
                provider_result.provider_response_id().map(str::to_owned),
            )
            .await
        {
            Ok(_) => Err(AiError::Conflict),
            Err(_) => Err(original),
        }
    }

    pub(in crate::orm_tools) async fn mark_consequential_recovery(
        &self,
        lease: &AiRunLease,
        tool_call_id: AiToolCallId,
        provider_response_id: Option<String>,
    ) -> Result<AiConsequentialToolCallOutcome, AiError> {
        self.application_tools
            .run_service
            .finish(
                lease,
                AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "consequential_tool_uncertain",
                    Some("consequential_tool_uncertain".to_owned()),
                    provider_response_id,
                )?,
            )
            .await?;
        Ok(AiConsequentialToolCallOutcome::RecoveryRequired { tool_call_id })
    }
}
