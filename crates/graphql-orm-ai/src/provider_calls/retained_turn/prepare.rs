//! Retained-session claim, binding and reset before dispatch.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::lifecycle::{PreparedRetainedTurn, RetainedTurnPreparation};
use crate::orm_support::heap_future;
use crate::provider_calls::executor::classify_unstarted_provider_error;
use crate::{
    AiError, AiProviderCallExecutor, AiProviderCallPlan, AiProviderDynamicToolExecution,
    AiProviderFailureCategory, AiRunLease, ModelInputBlock, ProviderError,
};

impl AiProviderCallExecutor {
    pub(super) async fn prepare_retained_provider_turn(
        &self,
        lease_state: Arc<Mutex<AiRunLease>>,
        mut plan: AiProviderCallPlan,
        mut session_plan: crate::AiProviderSessionTurnPlan,
        session_service: Arc<dyn crate::AiProviderSessionService>,
        dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    ) -> Result<RetainedTurnPreparation, AiError> {
        if let Some(offering) = &plan.capability_offering {
            offering
                .validate()
                .map_err(classify_unstarted_provider_error)?;
        }
        // A per-turn-share admission is redeemable only when the registered adapter freezes
        // its retained tool surface; refuse before any session claim or thread creation.
        if plan.frozen_tool_surface_admission
            && !self.runtime.provider_freezes_session_tool_surface(
                self.runtime
                    .provider_adapter(&plan.provider_kind, plan.provider_profile_id()),
            )
        {
            return Err(AiError::PreTransportBudgetDenied);
        }
        if !plan.matches_provider_session_descriptor(session_plan.descriptor())
            || !plan.uses_provider_retained_continuation()
            || dynamic_execution.is_some()
                != (plan.is_dynamic_tool_initial()
                    || (plan.allows_native_control()
                        && plan.request.continuation.is_some()
                        && plan.request.reasoning_summary.maximum_bytes().is_none()
                        && plan.request.output_schema.is_none()
                        && plan.request.input.iter().all(|input| {
                            !matches!(
                                input,
                                ModelInputBlock::ToolResult { .. }
                                    | ModelInputBlock::Attachment { .. }
                            )
                        })))
        {
            return Err(classify_unstarted_provider_error(AiError::Conflict));
        }
        let lease = lease_state.lock().await.clone();
        // No registered adapter serves the authorized kind and profile, and a
        // mismatched harness must never create or bind a session.
        let Some(adapter) = self
            .runtime
            .provider_adapter(&plan.provider_kind, plan.provider_profile_id())
            .cloned()
        else {
            self.record_provider_error(&ProviderError::UnknownAdapter);
            return Err(AiError::PreTransportProviderFailed);
        };
        if !self
            .runtime
            .provider_capabilities(&adapter)
            .is_some_and(|capabilities| capabilities.provider_retained_continuation)
        {
            self.record_provider_error(&ProviderError::Unsupported);
            return Err(AiError::PreTransportProviderFailed);
        }
        self.require_run_selected_adapter(&lease, &adapter).await?;
        let binding = crate::AiProviderRunBinding::from_lease(&lease)
            .map_err(classify_unstarted_provider_error)?;
        if let Some(context) = &plan.task_context {
            self.tool_result_source_service
                .as_ref()
                .ok_or(AiError::RuntimeNotReady)
                .map_err(classify_unstarted_provider_error)?
                .validate_task_continuation_context(&lease, &plan.budget.scope, context)
                .await
                .map_err(classify_unstarted_provider_error)?;
        }
        if let Some(evidence) = &plan.native_reset_evidence
            && plan.task_context.is_some()
        {
            session_plan.native_context = Some((evidence.clone(), plan.offering_fingerprint()));
        }
        let disposition = session_service
            .disposition_for_run(&lease, &session_plan)
            .await?;
        let mut resumed_from_rest = matches!(
            disposition,
            crate::AiProviderSessionRunDisposition::Resume(_)
        );
        let (mut claim, mut newly_bound_cursor) = match disposition {
            crate::AiProviderSessionRunDisposition::Resume(_) => (
                session_service
                    .claim_for_run(
                        &lease,
                        session_plan.descriptor(),
                        session_plan.transcript_fingerprint(),
                    )
                    .await?,
                None,
            ),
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
                (*claim, None)
            }
            crate::AiProviderSessionRunDisposition::New => {
                let cursor = heap_future(|| {
                    self.runtime.create_empty_provider_session(
                        &binding,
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
                match session_service.bind_for_run(&lease, request).await {
                    Ok(claim) => (claim, Some(cursor)),
                    Err(error) => {
                        let _ = crate::orm_support::heap_future(|| {
                            self.runtime.discard_empty_provider_session(
                                &binding,
                                session_plan.descriptor(),
                                &cursor,
                            )
                        })
                        .await;
                        return Err(error);
                    }
                }
            }
            crate::AiProviderSessionRunDisposition::RebindAllowed(authorization) => {
                let cursor = heap_future(|| {
                    self.runtime.create_empty_provider_session(
                        &binding,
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
                    .rebind_for_run(&lease, *authorization, request)
                    .await
                {
                    Ok(claim) => (claim, Some(cursor)),
                    Err(error) => {
                        self.record_provider_failure(
                            AiProviderFailureCategory::PersistenceFenceLoss,
                        );
                        let _ = crate::orm_support::heap_future(|| {
                            self.runtime.discard_empty_provider_session(
                                &binding,
                                session_plan.descriptor(),
                                &cursor,
                            )
                        })
                        .await;
                        return Err(match error {
                            // No business input is sent before the empty
                            // provider session is durably rebound. Losing that
                            // persistence fence is therefore a safe deferral,
                            // not an uncertain provider turn.
                            AiError::Conflict => AiError::ProviderSessionDeferred,
                            other => other,
                        });
                    }
                }
            }
            crate::AiProviderSessionRunDisposition::Unavailable(
                crate::AiProviderSessionState::ParkedWait,
            ) => {
                let claim = session_service.reclaim_after_wait(&lease).await?;
                if claim.descriptor() != session_plan.descriptor()
                    || claim.transcript_fingerprint() != session_plan.transcript_fingerprint()
                {
                    let _ = session_service
                        .require_cleanup(&claim, "provider_session_wait_plan_changed")
                        .await;
                    return Err(AiError::ProviderSessionDeferred);
                }
                (claim, None)
            }
            crate::AiProviderSessionRunDisposition::Unavailable(
                crate::AiProviderSessionState::Deleted,
            ) if plan.capability_offering.is_some()
                && plan.native_reset_evidence.is_some()
                && plan.task_context.is_some() =>
            {
                let current = lease_state.lock().await;
                let (claim, cursor) = heap_future(|| {
                    self.reset_static_offering(
                        &current,
                        &mut plan,
                        &session_plan,
                        &session_service,
                        None,
                    )
                })
                .await?;
                (claim, Some(cursor))
            }
            crate::AiProviderSessionRunDisposition::Unavailable(_) => {
                // No provider request has been dispatched. Durable stores use
                // the disposition transaction to fence an incompatible active
                // binding into cleanup; transient claimed/parked states also
                // converge through retry/expiry rather than manufacturing an
                // uncertain provider turn.
                return Err(AiError::ProviderSessionDeferred);
            }
        };
        if plan.capability_offering.is_some() {
            let view = session_service
                .inspect_for_run(&lease)
                .await?
                .ok_or(AiError::Conflict)?;
            if view.installed_offering_fingerprint.as_deref()
                != Some(plan.offering_fingerprint().as_str())
            {
                // The shared lease lock keeps heartbeats from rotating the row fence while this
                // finite cleanup transition holds it; owner cancellation remains independently fenced.
                let current = lease_state.lock().await;
                let reset = heap_future(|| {
                    self.reset_static_offering(
                        &current,
                        &mut plan,
                        &session_plan,
                        &session_service,
                        Some(&claim),
                    )
                })
                .await;
                match reset {
                    Ok((fresh_claim, cursor)) => {
                        claim = fresh_claim;
                        newly_bound_cursor = Some(cursor);
                        resumed_from_rest = false;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
        // A replacement thread has no retained prior history. Reopen only the SDK-owned
        // input/result projection against its actual new claim, after confirmed old cleanup.
        let history =
            heap_future(|| self.prepare_retained_tool_history(&lease, &mut plan, &claim)).await;
        let historical_image_units = match history {
            Ok(units) => units,
            Err(
                AiError::EgressDenied
                | AiError::ResultBudgetExceeded
                | AiError::ToolExecutionFailed
                | AiError::NotFound
                | AiError::Conflict,
            ) => {
                if plan.native_reset_evidence.is_some() && plan.task_context.is_some() {
                    return heap_future(|| {
                        self.execute_withheld_native_task_context(
                            lease_state,
                            plan,
                            &session_plan,
                            &session_service,
                            &claim,
                        )
                    })
                    .await
                    .map(|result| RetainedTurnPreparation::Finished(Box::new(result)));
                }
                session_service
                    .require_cleanup(&claim, "retained_tool_source_withheld")
                    .await?;
                let safe_plan =
                    heap_future(|| self.withheld_tool_history_plan(&lease, plan)).await?;
                return heap_future(|| self.execute_inner(lease_state, safe_plan, None, None, 0))
                    .await
                    .map(|result| RetainedTurnPreparation::Finished(Box::new(result)));
            }
            Err(error) => return Err(error),
        };
        let opened = match session_service.open_for_run(&lease, &claim).await {
            Ok(opened) => opened,
            Err(error) => {
                self.record_provider_failure(AiProviderFailureCategory::PersistenceFenceLoss);
                if let Some(cursor) = &newly_bound_cursor {
                    let _ = crate::orm_support::heap_future(|| {
                        self.runtime.discard_empty_provider_session(
                            &binding,
                            session_plan.descriptor(),
                            cursor,
                        )
                    })
                    .await;
                }
                let _ = session_service
                    .require_cleanup(&claim, "provider_session_open_failed")
                    .await;
                return Err(error);
            }
        };
        let opened = if let Some(cursor) = &newly_bound_cursor {
            match opened.activate_newly_bound_empty(binding, cursor) {
                Ok(opened) => opened,
                Err(error) => {
                    let _ = crate::orm_support::heap_future(|| {
                        self.runtime.discard_empty_provider_session(
                            &binding,
                            session_plan.descriptor(),
                            cursor,
                        )
                    })
                    .await;
                    let _ = session_service
                        .require_cleanup(&claim, "provider_session_activation_failed")
                        .await;
                    return Err(error);
                }
            }
        } else {
            opened
        };
        Ok(RetainedTurnPreparation::Ready(Box::new(
            PreparedRetainedTurn {
                lease_state,
                plan,
                session_plan,
                session_service,
                dynamic_execution,
                claim,
                opened,
                resumed_from_rest,
                historical_image_units,
            },
        )))
    }
}
