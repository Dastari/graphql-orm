//! Executor construction, entry points and failure classification.

use std::sync::Arc;

use agql_auth::Clock;
use tokio::sync::Mutex;

use crate::orm_support::heap_future;
use crate::{
    AiBudgetReconciliation, AiBudgetReconciliationOutcome, AiBudgetReservation, AiBudgetService,
    AiEgressDecisionAudit, AiError, AiLiveDeltaCoalescerLimits, AiLiveDeltaSink,
    AiProviderActivitySink, AiProviderAttachmentResolutionLimits, AiProviderAttachmentResolver,
    AiProviderCallLimits, AiProviderCallPlan, AiProviderCallResult, AiProviderDynamicToolExecution,
    AiProviderFailureCategory, AiProviderFailureDiagnosticSink, AiProviderUsageAccounting,
    AiRunLease, AiRuntime, ModelContinuationMode, ProviderError,
};

/// Security-ordered executor for one provider turn.
///
/// The executor requires a running fenced lease, freshly reauthorizes session
/// and scope access, reserves budget atomically, durably records every egress
/// decision, releases definitely unstarted calls, marks the reservation
/// uncertain only after the adapter reports possible dispatch, enforces
/// bounded normalized output, and commits authoritative usage. It
/// deliberately leaves run completion and transcript persistence to the next
/// fenced orchestration layer.
pub struct AiProviderCallExecutor {
    pub(super) runtime: Arc<AiRuntime>,
    pub(super) budget_service: Arc<dyn AiBudgetService>,
    pub(super) egress_audit: Arc<dyn AiEgressDecisionAudit>,
    pub(super) usage_accounting: Arc<dyn AiProviderUsageAccounting>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) limits: AiProviderCallLimits,
    pub(super) live_delta_sink: Option<Arc<dyn AiLiveDeltaSink>>,
    pub(super) provider_activity_sink: Option<Arc<dyn AiProviderActivitySink>>,
    pub(super) live_delta_limits: AiLiveDeltaCoalescerLimits,
    pub(super) attachment_resolver: Option<Arc<dyn AiProviderAttachmentResolver>>,
    pub(super) attachment_limits: AiProviderAttachmentResolutionLimits,
    failure_diagnostic_sink: Option<Arc<dyn AiProviderFailureDiagnosticSink>>,
    pub(super) tool_result_source_service: Option<Arc<crate::OrmAiApplicationToolCallService>>,
    pub(super) static_offering_deletion: Option<Arc<dyn crate::AiProviderSessionDeletionService>>,
    pub(super) compaction_selection: Option<Arc<dyn crate::AiRunExecutionSelectionReader>>,
}

impl AiProviderCallExecutor {
    /// Creates a provider-turn executor.
    pub fn new(
        runtime: Arc<AiRuntime>,
        budget_service: Arc<dyn AiBudgetService>,
        egress_audit: Arc<dyn AiEgressDecisionAudit>,
        usage_accounting: Arc<dyn AiProviderUsageAccounting>,
        clock: Arc<dyn Clock>,
        limits: AiProviderCallLimits,
    ) -> Self {
        Self {
            runtime,
            budget_service,
            egress_audit,
            usage_accounting,
            clock,
            limits,
            live_delta_sink: None,
            provider_activity_sink: None,
            live_delta_limits: AiLiveDeltaCoalescerLimits::default(),
            attachment_resolver: None,
            attachment_limits: AiProviderAttachmentResolutionLimits::default(),
            failure_diagnostic_sink: None,
            tool_result_source_service: None,
            static_offering_deletion: None,
            compaction_selection: None,
        }
    }

    /// Installs the owning current protected-result loader for history and continuation.
    /// Required for source-specific allowances: a result UUID/JSON or a prior allow decision
    /// never substitutes for current protected origin/resource/grant checks.
    ///
    /// # Errors
    /// Returns a configuration error when the service belongs to a different runtime.
    pub fn with_tool_result_source_service(
        mut self,
        service: Arc<crate::OrmAiApplicationToolCallService>,
    ) -> Result<Self, AiError> {
        if !std::ptr::eq(self.runtime.as_ref(), service.runtime()) {
            return Err(AiError::InvalidConfiguration(
                "tool-result source service belongs to another runtime".into(),
            ));
        }
        self.tool_result_source_service = Some(service);
        Ok(self)
    }

    /// Installs the fenced selection reader required before context-compaction transport.
    ///
    /// The ORM reader checks that the live run and session still carry the same pin.
    /// Compaction requires a durable fence check from any custom reader.
    ///
    /// A runtime that holds several adapters of one provider kind needs the reader for
    /// every turn of that kind as well: the turn must go to the adapter that the run's
    /// selection routes to, and it is refused before any reservation without a reader
    /// or on a mismatch. A run without a selection is not compared.
    pub fn with_context_compaction_selection_reader(
        mut self,
        reader: Arc<dyn crate::AiRunExecutionSelectionReader>,
    ) -> Self {
        self.compaction_selection = Some(reader);
        self
    }

    /// Registers the owning exact deletion/absence adapter for static-offering resets.
    ///
    /// Defaults unavailable. The adapter receives only an SDK-derived exact old cursor; a
    /// successful deletion alone grants no rebind, egress, consent or effect authority.
    /// Cleanup ambiguity is recovery, and new input waits for the owning absence CAS.
    #[must_use]
    pub fn with_static_offering_reset_deletion_service(
        mut self,
        service: Arc<dyn crate::AiProviderSessionDeletionService>,
    ) -> Self {
        self.static_offering_deletion = Some(service);
        self
    }

    /// Enables content-free provider-failure operational diagnosis.
    ///
    /// The sink receives only a closed category. It cannot affect run state,
    /// authorize retry, or observe provider content, credentials, cursors, or
    /// application data.
    #[must_use]
    pub fn with_failure_diagnostic_sink(
        mut self,
        sink: Arc<dyn AiProviderFailureDiagnosticSink>,
    ) -> Self {
        self.failure_diagnostic_sink = Some(sink);
        self
    }

    pub(super) fn record_provider_failure(&self, category: AiProviderFailureCategory) {
        if let Some(sink) = &self.failure_diagnostic_sink {
            sink.record(category);
        }
    }

    pub(super) fn record_provider_error(&self, error: &ProviderError) {
        if let ProviderError::NewlyBoundTurnRejected(reason) = error
            && let Some(sink) = &self.failure_diagnostic_sink
        {
            sink.record_newly_bound_turn_rejection(*reason);
            return;
        }
        if let ProviderError::RetainedTurnRejected(reason) = error
            && let Some(sink) = &self.failure_diagnostic_sink
        {
            sink.record_retained_turn_rejection(*reason);
            return;
        }
        self.record_provider_failure(error.safe_category());
    }

    pub(super) fn classify_dispatched_provider_error(&self, error: &ProviderError) -> AiError {
        self.record_provider_error(error);
        match error.safe_category() {
            AiProviderFailureCategory::ExecutionLimit => AiError::ProviderExecutionLimit,
            AiProviderFailureCategory::UsageIncomplete => AiError::ProviderUsageIncomplete,
            AiProviderFailureCategory::UsageInvalid => AiError::ProviderUsageInvalid,
            _ => AiError::ProviderFailed,
        }
    }

    /// Enables protected durable visible-delta persistence for this executor.
    ///
    /// Without a sink the provider result remains fully bounded and durable
    /// final output is unchanged, but no provisional session events are
    /// emitted. The sink never receives structured tool arguments or hidden
    /// reasoning.
    #[must_use]
    pub fn with_live_delta_sink(
        mut self,
        sink: Arc<dyn AiLiveDeltaSink>,
        limits: AiLiveDeltaCoalescerLimits,
    ) -> Self {
        self.live_delta_sink = Some(sink);
        self.provider_activity_sink = None;
        self.live_delta_limits = limits;
        self
    }

    /// Enables protected durable ordered provider activity persistence.
    ///
    /// This supersedes the legacy visible-delta sink for the executor and
    /// additionally records validated hosted-tool lifecycle and citation
    /// metadata in exact provider order. Raw provider frames, hosted-tool
    /// result bodies, application-tool arguments, and hidden reasoning are
    /// never passed to the sink.
    #[must_use]
    pub fn with_provider_activity_sink(
        mut self,
        sink: Arc<dyn AiProviderActivitySink>,
        limits: AiLiveDeltaCoalescerLimits,
    ) -> Self {
        self.provider_activity_sink = Some(sink);
        self.live_delta_sink = None;
        self.live_delta_limits = limits;
        self
    }

    /// Enables exact released-attachment reopening for provider inputs.
    ///
    /// Without this resolver every provider plan containing an attachment
    /// fails before the uncertain/transport boundary.
    #[must_use]
    pub fn with_attachment_resolver(
        mut self,
        resolver: Arc<dyn AiProviderAttachmentResolver>,
        limits: AiProviderAttachmentResolutionLimits,
    ) -> Self {
        self.attachment_resolver = Some(resolver);
        self.attachment_limits = limits;
        self
    }

    pub(crate) async fn interrupt_run(
        &self,
        lease: &AiRunLease,
    ) -> Result<crate::AiRunInterruptSettlement, AiError> {
        let binding = crate::AiProviderRunBinding::from_lease(lease)?;
        // Acknowledgement is not settlement. The aggregate carries only the two
        // provider-side legs — the interrupt was acknowledged, and the adapter
        // proved no unresolved dynamic tool call plus version-observed discard
        // of the interrupted partial turn. The caller owns the third leg and
        // must apply
        // `AiRunInterruptSettlement::with_durable_turn_evidence` before it
        // treats `retains_thread` as permission to keep a binding.
        self.runtime
            .interrupt_all_provider_runs_with_settlement(&binding)
            .await
            .map_err(|_| AiError::ProviderFailed)
    }

    pub(crate) async fn close_run(
        &self,
        lease: &AiRunLease,
        reason: crate::AiProviderRunCloseReason,
    ) -> Result<(), AiError> {
        let binding = crate::AiProviderRunBinding::from_lease(lease)?;
        self.runtime
            .close_all_provider_runs(&binding, reason)
            .await
            .map(|_| ())
            .map_err(|_| AiError::ProviderFailed)
    }

    /// Executes one exact provider turn for a current running lease.
    ///
    /// Provider/stream failures after the transport boundary intentionally
    /// leave the budget reservation `Uncertain`; expired-run reconciliation
    /// then moves the run to `RecoveryRequired` instead of replaying it.
    ///
    /// # Errors
    ///
    /// Fails closed for runtime readiness, stale/bad plan binding, current
    /// principal or access denial, budget denial, egress/audit denial, provider
    /// error, custom-tool output, missing completion/usage, output bounds, or
    /// reconciliation failure. Closed local preflight refusals return
    /// [`AiError::PreTransportProviderFailed`] only before reservation or after
    /// durable release, before transport. Budget transaction errors, unknown
    /// variants, and errors after possible dispatch retain uncertainty.
    pub async fn execute(
        &self,
        lease: &AiRunLease,
        plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError> {
        heap_future(|| {
            self.execute_inner(
                Arc::new(Mutex::new(lease.clone())),
                plan,
                None,
                None,
                None,
                0,
            )
        })
        .await
    }

    /// Executes one provider turn whose application tools are answered by an
    /// explicit coordinator-owned in-flight bridge.
    ///
    /// This path is intended for reviewed provider-native synchronous tool
    /// protocols. It does not let the provider adapter execute a tool or
    /// receive application credentials, and it leaves all ordinary
    /// authorization, persistence, egress, and resolver checks to
    /// `execution`.
    ///
    /// # Errors
    ///
    /// In addition to the ordinary provider-turn errors, fails closed unless
    /// the request is a provider-retained initial turn with at least one exact
    /// registered application tool.
    pub async fn execute_with_dynamic_tools(
        &self,
        lease: Arc<Mutex<AiRunLease>>,
        plan: AiProviderCallPlan,
        execution: Arc<dyn AiProviderDynamicToolExecution>,
    ) -> Result<AiProviderCallResult, AiError> {
        if plan.request.tools.is_empty()
            || plan.request.continuation.is_some()
            || plan.request.continuation_mode != ModelContinuationMode::ProviderRetained
        {
            return Err(classify_unstarted_provider_error(AiError::Conflict));
        }
        heap_future(|| self.execute_inner(lease, plan, Some(execution), None, None, 0)).await
    }

    pub(super) async fn release_unstarted(
        &self,
        lease: &AiRunLease,
        reservation: &AiBudgetReservation,
    ) -> Result<(), AiError> {
        let current = self
            .runtime
            .resolve_current_principal(lease.principal_reference())
            .await?;
        self.budget_service
            .reconcile(
                &current,
                AiBudgetReconciliation {
                    reservation_id: reservation.id(),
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

/// Classifies only closed local refusals from an execution path that has not
/// called transport. Call only before reservation, or after durable release.
/// Reservation/release failures and all post-dispatch errors bypass this helper.
pub(super) fn classify_unstarted_provider_error(error: AiError) -> AiError {
    match error {
        AiError::BudgetDenied => AiError::PreTransportBudgetDenied,
        AiError::InvalidConfiguration(_)
        | AiError::InvalidInput(_)
        | AiError::NotFound
        | AiError::Conflict
        | AiError::Forbidden
        | AiError::EgressDenied
        | AiError::ReauthorizationFailed
        | AiError::RuntimeNotReady
        | AiError::SessionExecutionUnavailable
        | AiError::PersistenceFailed => AiError::PreTransportProviderFailed,
        // An unknown callback error is not proof of a clean refusal. In
        // particular, a generic provider/tool failure may describe an effect.
        error => error,
    }
}

pub(super) fn valid_provider_call_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}
