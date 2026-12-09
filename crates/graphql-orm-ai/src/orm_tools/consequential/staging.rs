//! Approval staging and retained provider-session wait parking.

use graphql_orm::graphql::errors::OrmPublicError;

use crate::orm_support::map_orm;
use crate::persistence::AiRunCheckpointRecord;
use crate::{
    AiApprovalBinding, AiApprovalId, AiCanonicalActionPreview, AiError, AiProviderCallResult,
    AiRunLease, AiToolCallId,
};

use super::super::types::AiRequestedConsequentialToolCall;
use super::OrmAiConsequentialToolCallService;

impl OrmAiConsequentialToolCallService {
    #[allow(clippy::too_many_arguments)]
    pub(in crate::orm_tools) async fn request_prepared_approval_inner(
        &self,
        active_lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        id: AiToolCallId,
        binding: AiApprovalBinding,
        preview: AiCanonicalActionPreview,
        expires_at: time::OffsetDateTime,
        recent_mfa_required: bool,
        native: bool,
    ) -> Result<AiRequestedConsequentialToolCall, AiError> {
        let approval_id = AiApprovalId::new();
        let park_request = if let (Some(_), Some(_)) = (
            &self.provider_session_service,
            provider_result.provider_session_claim(),
        ) {
            let request = async {
                let checkpoint_id = active_lease
                    .latest_checkpoint_id()
                    .ok_or(AiError::Conflict)?;
                let checkpoint = AiRunCheckpointRecord::find_by_id(
                    self.application_tools.run_service.custody_database(),
                    &checkpoint_id,
                )
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::Conflict)?;
                if native {
                    provider_result.native_provider_session_wait_park_request(
                        active_lease,
                        crate::AiProviderSessionWaitIdentity::approval(approval_id),
                        checkpoint.id,
                        checkpoint.checkpoint_hash,
                    )
                } else {
                    provider_result.provider_session_wait_park_request(
                        active_lease,
                        crate::AiProviderSessionWaitIdentity::approval(approval_id),
                        checkpoint.id,
                        checkpoint.checkpoint_hash,
                    )
                }
            }
            .await;
            match request {
                Ok(request) => Some(request),
                Err(error) => {
                    return crate::orm_support::heap_future(|| {
                        self.converge_approval_staging_failure(
                            active_lease,
                            id,
                            provider_result,
                            None,
                            None,
                            "provider_session_approval_request_invalid",
                            error,
                        )
                    })
                    .await;
                }
            }
        } else {
            None
        };
        let parked = if let (Some(service), Some(request)) =
            (&self.provider_session_service, park_request.as_ref())
        {
            match service.park_for_wait(active_lease, request.clone()).await {
                Ok(parked) => Some(parked),
                Err(error) => {
                    return crate::orm_support::heap_future(|| {
                        self.converge_approval_staging_failure(
                            active_lease,
                            id,
                            provider_result,
                            Some(request),
                            None,
                            "provider_session_approval_park_ambiguous",
                            error,
                        )
                    })
                    .await;
                }
            }
        } else {
            None
        };
        let cancelled = match crate::orm_support::heap_future(|| {
            self.application_tools
                .run_service
                .cancellation(active_lease)
        })
        .await
        {
            Ok(cancelled) => cancelled.is_some(),
            Err(error) => {
                return crate::orm_support::heap_future(|| {
                    self.converge_approval_staging_failure(
                        active_lease,
                        id,
                        provider_result,
                        park_request.as_ref(),
                        parked.as_ref(),
                        "provider_session_approval_cancellation_unknown",
                        error,
                    )
                })
                .await;
            }
        };
        if cancelled {
            // Owner cancellation has already atomically terminalized the run,
            // active tool call, session stream and inbox stream. No resolver
            // side effect has occurred; only the retained provider cursor
            // needs exact quarantine before returning the stale-fence result.
            crate::orm_support::heap_future(|| {
                self.cleanup_approval_handoff(
                    provider_result,
                    park_request.as_ref(),
                    parked.as_ref(),
                    "provider_session_approval_wait_cancelled",
                )
            })
            .await;
            return Err(AiError::Conflict);
        }
        let requested = if native {
            let parked = parked.as_ref().ok_or(AiError::Conflict)?;
            crate::orm_support::heap_future(|| {
                self.approval_service
                    .request_prepared_native_approval_with_id(
                        active_lease,
                        approval_id,
                        binding,
                        preview,
                        expires_at,
                        recent_mfa_required,
                        parked,
                        id,
                    )
            })
            .await
        } else if let Some(parked) = parked.as_ref() {
            crate::orm_support::heap_future(|| {
                self.approval_service.request_parked_approval_with_id(
                    active_lease,
                    approval_id,
                    binding,
                    preview,
                    expires_at,
                    recent_mfa_required,
                    parked,
                )
            })
            .await
        } else {
            crate::orm_support::heap_future(|| {
                self.approval_service.request_approval_with_id(
                    active_lease,
                    approval_id,
                    binding,
                    preview,
                    expires_at,
                    recent_mfa_required,
                )
            })
            .await
        };
        let requested = match requested {
            Ok(requested) => requested,
            Err(error) => {
                return crate::orm_support::heap_future(|| {
                    self.converge_approval_staging_failure(
                        active_lease,
                        id,
                        provider_result,
                        park_request.as_ref(),
                        parked.as_ref(),
                        "provider_session_approval_staging_failed",
                        error,
                    )
                })
                .await;
            }
        };
        if let (Some(service), Some(parked)) = (&self.provider_session_service, parked.as_ref()) {
            // This confirmation is repairable from the exact durable approval
            // graph if the process stops after the waiting transaction wins.
            // The unconfirmed parked row and exact WaitingApproval graph are
            // durable. Restore reconciliation can confirm this exact pair
            // without replaying the provider call if this best-effort call is
            // ambiguous.
            let _ = service.confirm_parked_wait(parked).await;
        }
        Ok(AiRequestedConsequentialToolCall {
            tool_call_id: id,
            approval_id: requested.approval_id(),
            lease: requested.into_lease(),
        })
    }
}
