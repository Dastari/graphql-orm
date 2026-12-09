//! Provider-session disposition handling, binding, rebinding, and wait reclaim.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::super::executor::AiProviderCallExecutor;
use super::super::plan::AiProviderCallPlan;
use crate::orm_support::heap_future;
use crate::{AiError, AiProviderFailureCategory, AiRunLease, ProviderError};

impl AiProviderCallExecutor {
    pub(super) async fn acquire_retained_session_claim(
        &self,
        lease_state: &Arc<Mutex<AiRunLease>>,
        lease: &AiRunLease,
        binding: &crate::AiProviderRunBinding,
        plan: &mut AiProviderCallPlan,
        session_plan: &crate::AiProviderSessionTurnPlan,
        session_service: &Arc<dyn crate::AiProviderSessionService>,
    ) -> Result<
        (
            crate::AiProviderSessionClaim,
            Option<crate::AiProviderSessionCursor>,
        ),
        AiError,
    > {
        match session_service
            .disposition_for_run(lease, session_plan)
            .await?
        {
            crate::AiProviderSessionRunDisposition::Resume(_) => Ok((
                session_service
                    .claim_for_run(
                        lease,
                        session_plan.descriptor(),
                        session_plan.transcript_fingerprint(),
                    )
                    .await?,
                None,
            )),
            crate::AiProviderSessionRunDisposition::Reclaimed(claim) => {
                if claim.session_id() != lease.session_id()
                    || claim.run_id() != lease.run_id()
                    || claim.attempt_id() != lease.attempt_id()
                    || claim.run_lease_generation() != lease.lease_generation()
                    || claim.descriptor() != session_plan.descriptor()
                    || claim.transcript_fingerprint() != session_plan.transcript_fingerprint()
                {
                    return Err(AiError::Conflict);
                }
                Ok((*claim, None))
            }
            crate::AiProviderSessionRunDisposition::New => {
                let cursor = heap_future(|| {
                    self.runtime.create_empty_provider_session(
                        session_plan.descriptor().provider_kind(),
                        binding,
                        session_plan.descriptor(),
                        &plan.request,
                    )
                })
                .await
                .map_err(|error| {
                    self.record_provider_failure(error.safe_category());
                    // Empty-session admission has not sent business input.
                    // Capacity refusal here proves a safe deferral; the
                    // same provider error during a turn remains uncertain.
                    if matches!(error, ProviderError::RateLimited) {
                        AiError::ProviderSessionDeferred
                    } else {
                        AiError::ProviderFailed
                    }
                })?;
                let request = crate::AiProviderSessionBindRequest::new(
                    session_plan.descriptor().clone(),
                    cursor.clone(),
                    session_plan.transcript_fingerprint(),
                    None,
                )?
                .with_installed_offering(plan.offering_fingerprint())?;
                match session_service.bind_for_run(lease, request).await {
                    Ok(claim) => Ok((claim, Some(cursor))),
                    Err(error) => {
                        let _ = crate::orm_support::heap_future(|| {
                            self.runtime.discard_empty_provider_session(
                                session_plan.descriptor().provider_kind(),
                                binding,
                                session_plan.descriptor(),
                                &cursor,
                            )
                        })
                        .await;
                        Err(error)
                    }
                }
            }
            crate::AiProviderSessionRunDisposition::RebindAllowed(authorization) => {
                let cursor = heap_future(|| {
                    self.runtime.create_empty_provider_session(
                        session_plan.descriptor().provider_kind(),
                        binding,
                        session_plan.descriptor(),
                        &plan.request,
                    )
                })
                .await
                .map_err(|error| {
                    self.record_provider_failure(error.safe_category());
                    // Empty-session admission has not sent business input.
                    // Capacity refusal here proves a safe deferral; the
                    // same provider error during a turn remains uncertain.
                    if matches!(error, ProviderError::RateLimited) {
                        AiError::ProviderSessionDeferred
                    } else {
                        AiError::ProviderFailed
                    }
                })?;
                let request = crate::AiProviderSessionBindRequest::new(
                    session_plan.descriptor().clone(),
                    cursor.clone(),
                    session_plan.transcript_fingerprint(),
                    None,
                )?
                .with_installed_offering(plan.offering_fingerprint())?;
                match session_service
                    .rebind_for_run(lease, *authorization, request)
                    .await
                {
                    Ok(claim) => Ok((claim, Some(cursor))),
                    Err(error) => {
                        self.record_provider_failure(
                            AiProviderFailureCategory::PersistenceFenceLoss,
                        );
                        let _ = crate::orm_support::heap_future(|| {
                            self.runtime.discard_empty_provider_session(
                                session_plan.descriptor().provider_kind(),
                                binding,
                                session_plan.descriptor(),
                                &cursor,
                            )
                        })
                        .await;
                        Err(match error {
                            // No business input is sent before the empty
                            // provider session is durably rebound. Losing that
                            // persistence fence is therefore a safe deferral,
                            // not an uncertain provider turn.
                            AiError::Conflict => AiError::ProviderSessionDeferred,
                            other => other,
                        })
                    }
                }
            }
            crate::AiProviderSessionRunDisposition::Unavailable(
                crate::AiProviderSessionState::ParkedWait,
            ) => {
                let claim = session_service.reclaim_after_wait(lease).await?;
                if claim.descriptor() != session_plan.descriptor()
                    || claim.transcript_fingerprint() != session_plan.transcript_fingerprint()
                {
                    let _ = session_service
                        .require_cleanup(&claim, "provider_session_wait_plan_changed")
                        .await;
                    return Err(AiError::ProviderSessionDeferred);
                }
                Ok((claim, None))
            }
            crate::AiProviderSessionRunDisposition::Unavailable(
                crate::AiProviderSessionState::Deleted,
            ) if plan.capability_offering.is_some()
                && plan.native_reset_evidence.is_some()
                && plan.task_context.is_some() =>
            {
                let current = lease_state.lock().await;
                let (claim, cursor) = heap_future(|| {
                    self.reset_static_offering(&current, plan, session_plan, session_service, None)
                })
                .await?;
                Ok((claim, Some(cursor)))
            }
            crate::AiProviderSessionRunDisposition::Unavailable(_) => {
                // No provider request has been dispatched. Durable stores use
                // the disposition transaction to fence an incompatible active
                // binding into cleanup; transient claimed/parked states also
                // converge through retry/expiry rather than manufacturing an
                // uncertain provider turn.
                Err(AiError::ProviderSessionDeferred)
            }
        }
    }
}
