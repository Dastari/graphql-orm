//! Pre-transport validation, principal rehydration, budget reservation, egress audit, and context assembly.

use std::sync::Arc;

use agql_auth::ResolvedPrincipal;
use tokio::sync::Mutex;

use super::super::executor::{AiProviderCallExecutor, classify_unstarted_provider_error};
use super::super::plan::AiProviderCallPlan;
use super::super::tool_source_delivery::ToolSourceDelivery;
use crate::orm_support::heap_future;
use crate::{
    AiBudgetReservation, AiError, AiRunLease, AiRunState, AiScope, AiSessionAction,
    ModelInputBlock, ProviderRequestContext,
};

pub(super) struct PreflightExecution {
    pub(super) lease: AiRunLease,
    pub(super) reservation: AiBudgetReservation,
    pub(super) context: ProviderRequestContext,
    pub(super) current: ResolvedPrincipal,
    pub(super) historical_image_units: u64,
    pub(super) historical_image_bytes: u64,
}

impl AiProviderCallExecutor {
    pub(super) async fn prepare_provider_call(
        &self,
        lease_state: &Arc<Mutex<AiRunLease>>,
        plan: &mut AiProviderCallPlan,
        provider_session: Option<crate::AiOpenedProviderSession>,
        native_session_claim: Option<&Arc<Mutex<crate::AiProviderSessionClaim>>>,
        historical_image_units: u64,
    ) -> Result<PreflightExecution, AiError> {
        let (lease, principal) = self
            .validate_unstarted_plan_and_authorize(lease_state, plan, provider_session.is_some())
            .await?;

        let reservation = match crate::orm_support::heap_future(|| {
            self.budget_service.reserve(&principal, plan.budget.clone())
        })
        .await
        {
            Ok(reservation) => reservation,
            Err(AiError::BudgetDenied) => return Err(AiError::PreTransportBudgetDenied),
            Err(error) => return Err(error),
        };
        let authorized_budget = match reservation.authorize_provider_call_with_reasoning_effort(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            &plan.provider_kind,
            &plan.request.model,
            plan.request.reasoning_effort,
            plan.request.maximum_output_tokens.unwrap_or(0),
            plan.request.maximum_builtin_tool_calls(),
            self.clock.now(),
        ) {
            Ok(authorized) => authorized,
            Err(_) => {
                // The reservation exists but nothing was dispatched, so this is
                // a provable release rather than capacity that would sit in the
                // reserved column until its policy period rolled.
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(AiError::PreTransportBudgetDenied);
            }
        };

        let (context, historical_image_bytes, effective_transfers) = match heap_future(|| {
            self.authorize_and_audit_transfers(
                &lease,
                plan,
                authorized_budget,
                native_session_claim,
            )
        })
        .await
        {
            Ok(context) => context,
            Err(error) => {
                crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                    .await?;
                return Err(classify_unstarted_provider_error(error));
            }
        };

        plan.transfers = effective_transfers;
        // A fresh cursor has no old history rows, but the exact retained native outcome
        // can still disclose its current authorized pixels. Allocation and settlement use
        // the actual admitted typed transport, never just the old-cursor preflight count.
        let actual_image_units = u64::try_from(context.retained_tool_result_images().len())
            .map_err(|_| AiError::EgressDenied)?;
        if actual_image_units < historical_image_units {
            crate::orm_support::heap_future(|| self.release_unstarted(&lease, &reservation))
                .await?;
            return Err(AiError::PreTransportToolSourceUnavailable);
        }
        let historical_image_units = actual_image_units;

        let current = self
            .rehydrate_authorized_principal(&lease, &reservation, &plan.budget.scope)
            .await?;
        let (context, current) = self
            .attach_execution_context_extensions(
                lease_state,
                &lease,
                &reservation,
                plan,
                context,
                current,
                provider_session,
            )
            .await?;

        Ok(PreflightExecution {
            lease,
            reservation,
            context,
            current,
            historical_image_units,
            historical_image_bytes,
        })
    }

    async fn validate_unstarted_plan_and_authorize(
        &self,
        lease_state: &Arc<Mutex<AiRunLease>>,
        plan: &mut AiProviderCallPlan,
        has_provider_session: bool,
    ) -> Result<(AiRunLease, ResolvedPrincipal), AiError> {
        if let Some(offering) = &plan.capability_offering {
            offering
                .validate()
                .map_err(classify_unstarted_provider_error)?;
        }
        // Everything this call clones, snapshots, hashes or returns is built
        // from handles. Resolved reference data exists only in the dispatch
        // value built immediately before transport, below.
        crate::withhold_request_entity_references(&mut plan.request);
        // Without a bound retained session the whole surface may travel with this turn, so a
        // per-turn-share admission is refused here, before any reservation or transport.
        if plan.frozen_tool_surface_admission
            && (!has_provider_session
                || !self
                    .runtime
                    .provider_freezes_session_tool_surface(&plan.provider_kind))
        {
            return Err(AiError::PreTransportBudgetDenied);
        }
        let lease = lease_state.lock().await.clone();
        if let Some(context) = &plan.task_context {
            self.tool_result_source_service
                .as_ref()
                .ok_or(AiError::RuntimeNotReady)
                .map_err(classify_unstarted_provider_error)?
                .validate_task_continuation_context(&lease, &plan.budget.scope, context)
                .await
                .map_err(classify_unstarted_provider_error)?;
        }
        if !crate::orm_runtime_recovery::gate_admits_lease(self.runtime.start_gate(), &lease)
            || lease.state() != AiRunState::Running
            || plan.budget.session_id != lease.session_id()
            || plan.budget.run_id != lease.run_id()
            || plan.budget.attempt_id != lease.attempt_id()
            || plan.budget.lease_generation != lease.lease_generation()
            || plan
                .request
                .maximum_builtin_tool_calls
                .is_some_and(|calls| calls > self.limits.maximum_builtin_tool_calls as u64)
        {
            return Err(classify_unstarted_provider_error(AiError::Conflict));
        }

        let principal = heap_future(|| {
            self.runtime
                .resolve_current_principal(lease.principal_reference())
        })
        .await
        .map_err(classify_unstarted_provider_error)?;
        let scope_access = crate::orm_support::heap_future(|| {
            self.runtime.access_policy().can_access_scope(
                principal.principal(),
                &plan.budget.scope,
                AiSessionAction::Write,
            )
        })
        .await;
        let session_access = crate::orm_support::heap_future(|| {
            self.runtime.access_policy().can_access_session(
                principal.principal(),
                lease.session_id(),
                AiSessionAction::Write,
            )
        })
        .await;
        if !scope_access.is_allowed() || !session_access.is_allowed() {
            return Err(classify_unstarted_provider_error(AiError::Forbidden));
        }
        Ok((lease, principal))
    }

    async fn rehydrate_authorized_principal(
        &self,
        lease: &AiRunLease,
        reservation: &AiBudgetReservation,
        scope: &AiScope,
    ) -> Result<ResolvedPrincipal, AiError> {
        let current = match heap_future(|| {
            self.runtime
                .resolve_current_principal(lease.principal_reference())
        })
        .await
        {
            Ok(current) => current,
            Err(error) => {
                crate::orm_support::heap_future(|| self.release_unstarted(lease, reservation))
                    .await?;
                return Err(classify_unstarted_provider_error(error));
            }
        };
        if !crate::orm_support::heap_future(|| {
            self.runtime.access_policy().can_access_scope(
                current.principal(),
                scope,
                AiSessionAction::Write,
            )
        })
        .await
        .is_allowed()
            || !crate::orm_support::heap_future(|| {
                self.runtime.access_policy().can_access_session(
                    current.principal(),
                    lease.session_id(),
                    AiSessionAction::Write,
                )
            })
            .await
            .is_allowed()
        {
            crate::orm_support::heap_future(|| self.release_unstarted(lease, reservation)).await?;
            return Err(classify_unstarted_provider_error(AiError::Forbidden));
        }
        Ok(current)
    }

    #[allow(clippy::too_many_arguments)]
    async fn attach_execution_context_extensions(
        &self,
        lease_state: &Arc<Mutex<AiRunLease>>,
        lease: &AiRunLease,
        reservation: &AiBudgetReservation,
        plan: &AiProviderCallPlan,
        mut context: ProviderRequestContext,
        mut current: ResolvedPrincipal,
        provider_session: Option<crate::AiOpenedProviderSession>,
    ) -> Result<(ProviderRequestContext, ResolvedPrincipal), AiError> {
        if plan
            .request
            .input
            .iter()
            .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
        {
            let Some(resolver) = &self.attachment_resolver else {
                crate::orm_support::heap_future(|| self.release_unstarted(lease, reservation))
                    .await?;
                return Err(AiError::PreTransportProviderFailed);
            };
            let resolved = match heap_future(|| {
                self.resolve_provider_attachments(
                    resolver.as_ref(),
                    &current,
                    lease,
                    &plan.budget.scope,
                    &plan.request,
                )
            })
            .await
            {
                Ok(resolved) => resolved,
                Err(error) => {
                    crate::orm_support::heap_future(|| self.release_unstarted(lease, reservation))
                        .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
            context = match context.with_resolved_attachments(&plan.request, resolved) {
                Ok(context) => context,
                Err(_) => {
                    crate::orm_support::heap_future(|| self.release_unstarted(lease, reservation))
                        .await?;
                    return Err(classify_unstarted_provider_error(
                        AiError::ReauthorizationFailed,
                    ));
                }
            };
            current = self
                .rehydrate_authorized_principal(lease, reservation, &plan.budget.scope)
                .await?;
        }
        if let Some(provider_session) = provider_session {
            context = match context.with_provider_session(provider_session) {
                Ok(context) => context,
                Err(error) => {
                    crate::orm_support::heap_future(|| self.release_unstarted(lease, reservation))
                        .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
        }
        if let Some(receipt) = &plan.static_offering_reset_receipt {
            context = match context.with_static_offering_reset_receipt(receipt.clone()) {
                Ok(context) => context,
                Err(error) => {
                    crate::orm_support::heap_future(|| self.release_unstarted(lease, reservation))
                        .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
        }
        if plan.task_context.is_some()
            || plan.transfers.iter().any(|manifest| {
                manifest.sources.iter().any(|source| {
                    source.kind == "application_tool_result" && source.reference.starts_with("v2:")
                })
            })
        {
            let delivery = match self
                .tool_result_source_service
                .as_ref()
                .ok_or(AiError::EgressDenied)
                .and_then(|service| {
                    ToolSourceDelivery::new(
                        service.clone(),
                        lease_state.clone(),
                        &plan.transfers,
                        reservation.reserved().image_units,
                        plan.task_context.clone(),
                    )
                }) {
                Ok(delivery) => delivery,
                Err(error) => {
                    crate::orm_support::heap_future(|| self.release_unstarted(lease, reservation))
                        .await?;
                    return Err(classify_unstarted_provider_error(error));
                }
            };
            context = context.with_tool_source_delivery(delivery);
        }
        Ok((context, current))
    }
}
