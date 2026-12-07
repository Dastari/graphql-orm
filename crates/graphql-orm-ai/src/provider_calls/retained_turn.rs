//! Provider-retained session turn preparation, dispatch, and cleanup lifecycle.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::dispatch::lease_after_delay;
use super::dynamic_tools::AiProviderDynamicToolExecution;
use super::executor::{AiProviderCallExecutor, classify_unstarted_provider_error};
use super::maintenance;
use super::plan::AiProviderCallPlan;
use super::result::AiProviderCallResult;
use crate::orm_support::heap_future;
use crate::{AiError, AiProviderFailureCategory, AiRunLease, ModelInputBlock, ProviderError};

// Preparation and active transport are separate polling phases. Keeping the
// completed preparation future off the active turn's stack also bounds nested
// native approval/coordinator polling in unoptimized host builds.
struct PreparedRetainedTurn {
    lease_state: Arc<Mutex<AiRunLease>>,
    plan: AiProviderCallPlan,
    session_plan: crate::AiProviderSessionTurnPlan,
    session_service: Arc<dyn crate::AiProviderSessionService>,
    dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    claim: crate::AiProviderSessionClaim,
    opened: crate::AiOpenedProviderSession,
    historical_image_units: u64,
}

struct CompletedRetainedTurn {
    outcome: Result<AiProviderCallResult, AiError>,
    lease_state: Arc<Mutex<AiRunLease>>,
    withheld_plan: AiProviderCallPlan,
    session_plan: crate::AiProviderSessionTurnPlan,
    session_service: Arc<dyn crate::AiProviderSessionService>,
    current_claim: crate::AiProviderSessionClaim,
}

enum RetainedTurnPreparation {
    Ready(Box<PreparedRetainedTurn>),
    Finished(Box<AiProviderCallResult>),
}

impl AiProviderCallExecutor {
    /// Executes through one exact durable provider-session binding.
    pub async fn execute_with_provider_session(
        &self,
        lease_state: Arc<Mutex<AiRunLease>>,
        plan: AiProviderCallPlan,
        session_plan: crate::AiProviderSessionTurnPlan,
        session_service: Arc<dyn crate::AiProviderSessionService>,
        dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    ) -> Result<AiProviderCallResult, AiError> {
        // The complete retained lifecycle owns several mutually exclusive ORM/transport
        // paths. Keep that state on the heap rather than embedding it in each coordinator
        // continuation frame; native execution must work on the ordinary thread stack.
        let prepared = heap_future(|| {
            self.prepare_retained_provider_turn(
                lease_state,
                plan,
                session_plan,
                session_service,
                dynamic_execution,
            )
        })
        .await?;
        match prepared {
            RetainedTurnPreparation::Finished(result) => Ok(*result),
            RetainedTurnPreparation::Ready(prepared) => {
                let completed =
                    heap_future(|| self.execute_prepared_retained_turn(prepared)).await?;
                heap_future(|| self.finish_retained_turn(completed)).await
            }
        }
    }

    async fn prepare_retained_provider_turn(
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
            && !self
                .runtime
                .provider_freezes_session_tool_surface(&plan.provider_kind)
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
        let (mut claim, mut newly_bound_cursor) = match session_service
            .disposition_for_run(&lease, &session_plan)
            .await?
        {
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
                        session_plan.descriptor().provider_kind(),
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
                                session_plan.descriptor().provider_kind(),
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
                        session_plan.descriptor().provider_kind(),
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
                                session_plan.descriptor().provider_kind(),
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
                return heap_future(|| {
                    self.execute_inner(lease_state, safe_plan, None, None, None, 0)
                })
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
                            session_plan.descriptor().provider_kind(),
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
                            session_plan.descriptor().provider_kind(),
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
                historical_image_units,
            },
        )))
    }

    async fn execute_prepared_retained_turn(
        &self,
        prepared: Box<PreparedRetainedTurn>,
    ) -> Result<CompletedRetainedTurn, AiError> {
        let PreparedRetainedTurn {
            lease_state,
            plan,
            session_plan,
            session_service,
            dynamic_execution,
            claim,
            opened,
            historical_image_units,
        } = *prepared;
        let shared_claim = Arc::new(Mutex::new(claim.clone()));
        let withheld_plan = plan.clone();
        // The retained turn stays live across claim renewals. Heap-pin its
        // state instead of embedding every ORM/transport branch in this frame.
        let mut turn = heap_future(|| {
            self.execute_inner(
                lease_state.clone(),
                plan,
                dynamic_execution,
                Some(opened),
                Some(shared_claim.clone()),
                historical_image_units,
            )
        });
        let mut current_claim = claim;
        let outcome = loop {
            let remaining = current_claim.claim_expires_at() - self.clock.now();
            let delay_seconds = (remaining.whole_seconds() / 2).clamp(1, 30);
            let delay = std::time::Duration::from_secs(
                u64::try_from(delay_seconds).map_err(|_| AiError::Conflict)?,
            );
            tokio::select! {
                result = &mut turn => break result,
                current_lease = lease_after_delay(&lease_state, delay) => {
                    let (renewal, completed_turn) = maintenance::poll_provider_during_maintenance(
                        turn.as_mut(),
                        session_service.heartbeat(&current_lease, &current_claim),
                    ).await;
                    current_claim = match renewal {
                        Ok(claim) => claim,
                        Err(error) => {
                            drop(current_lease);
                            let _ = self.interrupt_run(&lease_state.lock().await.clone()).await;
                            let _ = session_service
                                .require_cleanup(
                                    &current_claim,
                                    "provider_session_heartbeat_failed",
                                )
                                .await;
                            return Err(error);
                        }
                    };
                    *shared_claim.lock().await = current_claim.clone();
                    drop(current_lease);
                    if let Some(result) = completed_turn {
                        break result;
                    }
                }
            }
        };
        // The turn is complete. Drop its polling/construction frame before
        // any withheld-context cleanup or replacement session is attempted.
        Ok(CompletedRetainedTurn {
            outcome,
            lease_state,
            withheld_plan,
            session_plan,
            session_service,
            current_claim,
        })
    }

    async fn finish_retained_turn(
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
                heap_future(|| self.execute_inner(lease_state, safe_plan, None, None, None, 0))
                    .await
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
