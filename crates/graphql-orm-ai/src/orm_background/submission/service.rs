use std::sync::Arc;

use agql_auth::Clock;

use crate::{
    AiBudgetReconciliation, AiBudgetReconciliationOutcome, AiBudgetReservationId, AiBudgetService,
    AiEgressDecisionAudit, AiError, AiProviderCallPlan, AiRunLease, AiRuntime, OrmAiRunService,
    ProviderBackgroundBinding, ProviderBackgroundSubmission, ProviderRequestContext,
};

use super::super::types::{AiOpenAiBackgroundReconciliationWindows, AiOpenAiBackgroundSubmission};
use super::validation::{
    PreparedBackgroundSubmission, request_hash, require_access, submission_identity, validate_plan,
};

/// ORM-backed executor for one exact OpenAI background response submission.
///
/// This executor intentionally supports only an initial, provider-retained,
/// tool-free and attachment-free turn. The restriction keeps asynchronous
/// tool execution, provider files, and mixed continuation outside the
/// submission boundary until their independent reconciliation contracts are
/// implemented.
pub struct OrmAiOpenAiBackgroundSubmissionService {
    pub(super) run_service: OrmAiRunService,
    runtime: Arc<AiRuntime>,
    budget_service: Arc<dyn AiBudgetService>,
    egress_audit: Arc<dyn AiEgressDecisionAudit>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) reconciliation_windows: AiOpenAiBackgroundReconciliationWindows,
}

impl OrmAiOpenAiBackgroundSubmissionService {
    /// Creates a fenced OpenAI background-submission service.
    ///
    /// The egress audit must durably include the generated-ORM allow event in
    /// the run service's database. [`crate::OrmAiEgressDecisionAudit`] is the
    /// supplied implementation; a composite audit may add sinks but must not
    /// replace that authoritative row.
    pub fn new(
        run_service: OrmAiRunService,
        runtime: Arc<AiRuntime>,
        budget_service: Arc<dyn AiBudgetService>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self {
            run_service,
            runtime,
            budget_service,
            egress_audit,
            clock,
            reconciliation_windows: AiOpenAiBackgroundReconciliationWindows::default(),
        }
    }

    /// Overrides the fixed provider-response availability windows captured for
    /// subsequently accepted submissions.
    ///
    /// Narrower deployment values are appropriate when a logical provider
    /// profile has a shorter reviewed retention contract. This does not alter
    /// already persisted deadlines.
    #[must_use]
    pub fn with_reconciliation_windows(
        mut self,
        windows: AiOpenAiBackgroundReconciliationWindows,
    ) -> Self {
        self.reconciliation_windows = windows;
        self
    }

    /// Submits one exactly authorized OpenAI request for background execution.
    ///
    /// The service first inserts a content-free `prepared` binding and renews
    /// the current fence in one transaction. It then rehydrates authority,
    /// marks the atomic budget reservation uncertain, and crosses the provider
    /// boundary once. A bounded exact acknowledgement is fenced into the
    /// binding while the run becomes lease-free `WaitingProvider`.
    ///
    /// A failure after the provider boundary is never retried automatically.
    /// The prepared binding, uncertain budget, and eventual webhook metadata
    /// allow a later independently authorized reconciler or operator to
    /// classify the ambiguity without replaying the request.
    ///
    /// # Errors
    ///
    /// Fails closed for runtime readiness, a stale lease or swapped plan,
    /// tools/attachments/continuations, absent exact temporary-retention
    /// authorization, current access or egress denial, budget failure,
    /// malformed provider acknowledgement, or any persistence conflict.
    pub async fn submit(
        &self,
        lease: &AiRunLease,
        plan: AiProviderCallPlan,
    ) -> Result<AiOpenAiBackgroundSubmission, AiError> {
        validate_plan(lease, &plan)?;
        if !crate::orm_runtime_recovery::gate_admits_lease(self.runtime.start_gate(), lease) {
            return Err(AiError::RuntimeNotReady);
        }

        let principal = self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await?;
        require_access(&self.runtime, &principal, lease, plan.budget_request()).await?;
        let adapter = self
            .runtime
            .provider_adapter(plan.provider_kind_ref(), plan.provider_profile_id())
            .cloned()
            .ok_or(AiError::PreTransportProviderFailed)?;
        let reservation = self
            .budget_service
            .reserve(&principal, plan.budget_request().clone())
            .await?;
        let authorized_budget = match reservation.authorize_provider_call_with_reasoning_effort(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            plan.provider_kind_ref(),
            &plan.request_ref().model,
            plan.request_ref().reasoning_effort,
            plan.request_ref().maximum_output_tokens.unwrap_or(0),
            plan.request_ref().maximum_builtin_tool_calls(),
            self.clock.now(),
        ) {
            Ok(authorized) => authorized,
            Err(_) => {
                self.release_unstarted(&principal, lease, reservation.id())
                    .await?;
                return Err(AiError::BudgetDenied);
            }
        };

        let manifest = plan.transfers()[0].clone();
        let decision = match self
            .runtime
            .authorize_egress(lease.principal_reference(), &manifest)
            .await
        {
            Ok(decision) => decision,
            Err(error) => {
                self.release_unstarted(&principal, lease, reservation.id())
                    .await?;
                return Err(error);
            }
        };
        if let Err(error) = self.egress_audit.record(&manifest, &decision).await {
            self.release_unstarted(&principal, lease, reservation.id())
                .await?;
            return Err(error);
        }
        let proof = match decision.authorize(&manifest) {
            Ok(proof) => proof,
            Err(error) => {
                self.release_unstarted(&principal, lease, reservation.id())
                    .await?;
                return Err(error);
            }
        };
        let context = match ProviderRequestContext::new(
            lease.session_id(),
            lease.run_id(),
            plan.correlation_id(),
            authorized_budget,
            manifest.clone(),
            proof,
        ) {
            Ok(context) => context,
            Err(error) => {
                self.release_unstarted(&principal, lease, reservation.id())
                    .await?;
                return Err(error);
            }
        };

        let current = match self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await
        {
            Ok(current) => current,
            Err(error) => {
                self.release_unstarted(&principal, lease, reservation.id())
                    .await?;
                return Err(error);
            }
        };
        if let Err(error) =
            require_access(&self.runtime, &current, lease, plan.budget_request()).await
        {
            self.release_unstarted(&current, lease, reservation.id())
                .await?;
            return Err(error);
        }

        let request_hash = request_hash(plan.request_ref())?;
        let (submission_key, submission_id) = submission_identity(
            lease,
            &manifest.provider_profile_id,
            &plan.request_ref().model,
            &request_hash,
            reservation.id(),
            &decision.manifest_hash,
        );
        let prepared = PreparedBackgroundSubmission {
            submission_id,
            submission_key: submission_key.clone(),
            provider_profile_id: manifest.provider_profile_id.clone(),
            provider_model: plan.request_ref().model.clone(),
            maximum_output_tokens: plan
                .request_ref()
                .maximum_output_tokens
                .ok_or(AiError::Conflict)?,
            request_hash,
            budget_reservation_id: reservation.id(),
            egress_decision_id: decision.id.0,
            egress_manifest_hash: decision.manifest_hash,
            scope_kind: plan.budget_request().scope.kind.clone(),
            scope_id: plan.budget_request().scope.id.clone(),
            tenant_id: plan.budget_request().scope.tenant_id.clone(),
        };
        let mut renewed = match self.prepare(lease, &prepared).await {
            Ok(renewed) => renewed,
            Err(error) => {
                self.release_unstarted(&current, lease, reservation.id())
                    .await?;
                return Err(error);
            }
        };

        if let Err(error) = self
            .budget_service
            .reconcile(
                &current,
                AiBudgetReconciliation {
                    reservation_id: reservation.id(),
                    attempt_id: renewed.attempt_id(),
                    lease_generation: renewed.lease_generation(),
                    actual: None,
                    cached_input_tokens: None,
                    outcome: AiBudgetReconciliationOutcome::MarkUncertain,
                },
            )
            .await
        {
            let release = self
                .release_unstarted(&current, &renewed, reservation.id())
                .await;
            self.close_ambiguity(&renewed, &prepared, "budget_uncertainty_not_persisted")
                .await?;
            release?;
            return Err(error);
        }

        // Background submission is a dispatch path of its own. The plan holds
        // entity-reference handles; resolve them here, for the principal
        // rehydrated above, into the one value that is sent and then dropped.
        let dispatch_request = self
            .runtime
            .resolve_dispatch_request(
                current.principal(),
                &plan.budget_request().scope,
                plan.request_ref().clone(),
            )
            .await;
        let acknowledgement = match self
            .submit_with_heartbeats(
                &mut renewed,
                &adapter,
                dispatch_request,
                context,
                ProviderBackgroundBinding::new(
                    submission_id,
                    submission_key,
                    manifest.provider_profile_id,
                ),
            )
            .await
        {
            Ok(acknowledgement) => acknowledgement,
            Err(_) => {
                self.close_ambiguity(&renewed, &prepared, "provider_submission_outcome_uncertain")
                    .await?;
                return Err(AiError::ProviderFailed);
            }
        };
        match self
            .accept(&renewed, prepared.clone(), acknowledgement)
            .await
        {
            Ok(accepted) => Ok(accepted),
            Err(error) => {
                self.close_ambiguity(
                    &renewed,
                    &prepared,
                    "provider_acknowledgement_not_persisted",
                )
                .await?;
                Err(error)
            }
        }
    }

    async fn submit_with_heartbeats(
        &self,
        lease: &mut AiRunLease,
        adapter: &crate::ProviderAdapterId,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        binding: ProviderBackgroundBinding,
    ) -> Result<ProviderBackgroundSubmission, AiError> {
        let submission = self
            .runtime
            .submit_provider_background_request(adapter, request, context, binding);
        tokio::pin!(submission);
        let heartbeat_delay = std::cmp::max(
            self.run_service.lease_ttl().unsigned_abs() / 3,
            std::time::Duration::from_nanos(1),
        );
        loop {
            let heartbeat = tokio::time::sleep(heartbeat_delay);
            tokio::pin!(heartbeat);
            tokio::select! {
                result = &mut submission => {
                    return result.map_err(|_| AiError::ProviderFailed);
                }
                () = &mut heartbeat => {
                    *lease = self.run_service.heartbeat(lease).await?;
                }
            }
        }
    }

    async fn release_unstarted(
        &self,
        principal: &agql_auth::ResolvedPrincipal,
        lease: &AiRunLease,
        reservation_id: AiBudgetReservationId,
    ) -> Result<(), AiError> {
        self.budget_service
            .reconcile(
                principal,
                AiBudgetReconciliation {
                    reservation_id,
                    attempt_id: lease.attempt_id(),
                    lease_generation: lease.lease_generation(),
                    actual: None,
                    cached_input_tokens: None,
                    outcome: AiBudgetReconciliationOutcome::ReleaseUnused,
                },
            )
            .await?;
        Ok(())
    }
}
