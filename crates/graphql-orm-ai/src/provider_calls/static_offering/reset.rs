//! Offering fingerprinting and verified fresh-thread static-offering reset.

use std::sync::Arc;

use super::super::executor::AiProviderCallExecutor;
use super::super::plan::AiProviderCallPlan;
use crate::orm_support::heap_future;
use crate::{AiEgressCapability, AiError, AiRunLease, ModelInputBlock};

impl AiProviderCallPlan {
    pub(in crate::provider_calls) fn offering_fingerprint(&self) -> String {
        crate::tools::canonical_json_digest(&serde_json::json!({
            "formatVersion":1,"kind":"installed_provider_definitions","tools":self.request.tools
        }))
    }
}

impl AiProviderCallExecutor {
    pub(in crate::provider_calls) async fn reset_static_offering(
        &self,
        lease: &AiRunLease,
        plan: &mut AiProviderCallPlan,
        planned: &crate::AiProviderSessionTurnPlan,
        sessions: &Arc<dyn crate::AiProviderSessionService>,
        claim: Option<&crate::AiProviderSessionClaim>,
    ) -> Result<
        (
            crate::AiProviderSessionClaim,
            crate::AiProviderSessionCursor,
        ),
        AiError,
    > {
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
        heap_future(|| {
            sources.validate_task_continuation_context(lease, &plan.budget.scope, context)
        })
        .await?;
        let original_outcome_hash = if plan.task_context_only {
            plan.replan_continuation
                .as_ref()
                .and_then(|original| original.input().first())
                .and_then(|block| match block {
                    ModelInputBlock::Json { value } => {
                        crate::provider::native_approved_outcome_hash(value)
                    }
                    _ => None,
                })
        } else {
            plan.request.native_approved_outcome_hash()
        };
        if original_outcome_hash.as_deref() != Some(evidence.outcome_hash.as_str())
            || evidence.session_id != lease.session_id()
            || evidence.run_id != lease.run_id()
            || evidence.attempt_id != lease.attempt_id()
            || evidence.lease_generation != lease.lease_generation()
            || plan.static_offering_reset_receipt.is_some()
        {
            return Err(AiError::Conflict);
        }
        let original_continuation_reference = if plan.task_context_only {
            plan.replan_continuation
                .as_ref()
                .ok_or(AiError::Conflict)?
                .chain_reference()?
        } else {
            plan.request
                .continuation
                .as_ref()
                .and_then(|continuation| continuation.chain_reference(&plan.request.input))
                .ok_or(AiError::Conflict)?
        };
        // Price the exact fresh projection before cleanup or empty-thread creation. The
        // executor may refuse a host quote; it never increases a monetary reservation.
        let mut fresh_request = plan.request.clone();
        fresh_request.continuation = None;
        let inference_bytes = fresh_request
            .conservative_provider_egress_bytes(&plan.provider_kind)
            .map_err(|_| AiError::EgressDenied)?;
        let inference_tokens = fresh_request
            .conservative_provider_egress_tokens(&plan.provider_kind)
            .map_err(|_| AiError::EgressDenied)?;
        // A per-turn-share admission re-proves the frozen surface before any cleanup: the fresh
        // thread installs the whole surface once at registration, and its turn carries only the
        // per-turn share. Every other plan keeps the whole fresh figure.
        let required_tokens = if plan.frozen_tool_surface_admission {
            if !self
                .runtime
                .provider_freezes_session_tool_surface(&plan.provider_kind)
            {
                return Err(AiError::PreTransportBudgetDenied);
            }
            inference_tokens.saturating_sub(
                fresh_request
                    .conservative_provider_tool_surface_tokens(&plan.provider_kind)
                    .map_err(|_| AiError::EgressDenied)?,
            )
        } else {
            inference_tokens
        };
        if plan.budget.estimate.input_tokens < required_tokens {
            return Err(AiError::PreTransportBudgetDenied);
        }
        let desired_offering_fingerprint = plan.offering_fingerprint();
        let request = crate::AiProviderStaticOfferingResetRequest {
            evidence: evidence.clone(),
            planned: planned.clone(),
            desired_offering_fingerprint: desired_offering_fingerprint.clone(),
            definitely_unstarted_budget_denial: claim.is_none(),
        };
        let binding = crate::AiProviderRunBinding::from_lease(lease)?;
        // Build the whole reset on the heap: it nests session cleanup, rebind and
        // provider-thread creation below the retained turn being prepared.
        let operation = {
            let plan: &AiProviderCallPlan = plan;
            let desired_offering_fingerprint = &desired_offering_fingerprint;
            heap_future(move || async move {
                let (authorization, original_cursor_fingerprint, cleanup_generation) =
                    if let Some(claim) = claim {
                        let (cleanup, deletion_request) = sessions
                            .prepare_static_offering_reset(lease, claim, &request)
                            .await?;
                        let original_cursor_fingerprint = deletion_request.cursor().fingerprint();
                        heap_future(|| {
                            self.runtime.close_all_provider_runs(
                                &binding,
                                crate::AiProviderRunCloseReason::Completed,
                            )
                        })
                        .await
                        .map_err(|_| AiError::ProviderFailed)?;
                        let absence = deletion
                            .delete_or_confirm_absent(&deletion_request)
                            .await
                            .map_err(|_| AiError::ProviderFailed)?;
                        sessions.complete_cleanup(&cleanup, absence).await?;
                        let authorization = sessions
                            .authorize_static_offering_rebind(lease, &cleanup, &request)
                            .await?;
                        (
                            authorization,
                            original_cursor_fingerprint,
                            cleanup.cleanup_generation(),
                        )
                    } else {
                        // Only the exact SDK-marked unstarted denial tombstone can reach this route.
                        // Its actual absence and original completed graph are freshly revalidated.
                        let (authorization, fingerprint) = sessions
                            .authorize_static_offering_budget_rebind(lease, &request)
                            .await?;
                        let generation = authorization.cleanup_generation;
                        (authorization, fingerprint, generation)
                    };
                heap_future(|| {
                    sources.validate_task_continuation_context(lease, &plan.budget.scope, context)
                })
                .await?;
                if let Some(offering) = &plan.capability_offering {
                    offering.validate()?;
                }
                let cursor = heap_future(|| {
                    self.runtime.create_empty_provider_session(
                        planned.descriptor().provider_kind(),
                        &binding,
                        planned.descriptor(),
                        &fresh_request,
                    )
                })
                .await
                .map_err(|_| AiError::ProviderFailed)?;
                if cursor.fingerprint() == original_cursor_fingerprint {
                    let _ = heap_future(|| {
                        self.runtime.discard_empty_provider_session(
                            planned.descriptor().provider_kind(),
                            &binding,
                            planned.descriptor(),
                            &cursor,
                        )
                    })
                    .await;
                    return Err(AiError::Conflict);
                }
                let bind = crate::AiProviderSessionBindRequest::new(
                    planned.descriptor().clone(),
                    cursor.clone(),
                    planned.transcript_fingerprint(),
                    None,
                )?
                .with_installed_offering(desired_offering_fingerprint.clone())?;
                let fresh_claim = match sessions.rebind_for_run(lease, authorization, bind).await {
                    Ok(claim) => claim,
                    Err(error) => {
                        let _ = heap_future(|| {
                            self.runtime.discard_empty_provider_session(
                                planned.descriptor().provider_kind(),
                                &binding,
                                planned.descriptor(),
                                &cursor,
                            )
                        })
                        .await;
                        return Err(error);
                    }
                };
                Ok((
                    fresh_claim,
                    cursor,
                    cleanup_generation,
                    original_cursor_fingerprint,
                    fresh_request,
                ))
            })
        };
        let remaining = lease.lease_expires_at() - self.clock.now();
        let seconds =
            u64::try_from(remaining.whole_seconds().clamp(1, 30)).map_err(|_| AiError::Conflict)?;
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(seconds);
        let (claim, cursor, cleanup_generation, original_cursor_fingerprint, fresh_request) =
            tokio::time::timeout_at(deadline, operation)
                .await
                .map_err(|_| AiError::ProviderFailed)??;
        // A non-yielding owning callback cannot outlive the same finite whole reset deadline.
        if tokio::time::Instant::now() >= deadline {
            return Err(AiError::ProviderFailed);
        }
        plan.request = fresh_request;
        let inference = plan
            .transfers
            .iter_mut()
            .find(|manifest| manifest.capability == AiEgressCapability::ModelInference)
            .ok_or(AiError::EgressDenied)?;
        inference.estimated_bytes = inference_bytes;
        inference.estimated_tokens = inference_tokens;
        plan.static_offering_reset_receipt = Some(Arc::new(
            crate::provider_session::AiStaticOfferingResetReceipt {
                session_id: lease.session_id(),
                run_id: lease.run_id(),
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                original_continuation_reference,
                original_cursor_fingerprint,
                replacement_cursor_fingerprint: cursor.fingerprint(),
                replacement_binding_id: claim.binding_id(),
                task_context_only: plan.task_context_only,
                cleanup_generation,
                offering_fingerprint: desired_offering_fingerprint,
                outcome_hash: evidence.outcome_hash.clone(),
            },
        ));
        Ok((claim, cursor))
    }
}
