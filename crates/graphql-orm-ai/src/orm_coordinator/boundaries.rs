//! Service boundary traits and default ORM/executor adapters for the coordinator.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Mutex;

use crate::{
    AiAgentRuleResolution, AiApplicationToolCallContext, AiError, AiPersistedApplicationToolCall,
    AiPersistedProviderOutput, AiProviderCallExecutor, AiProviderCallPlan, AiProviderCallResult,
    AiProviderDynamicToolExecution, AiRunCompletion, AiRunLease, AiScope, AiToolResultEgressRoute,
    OrmAiApplicationToolCallService, OrmAiProviderOutputService, OrmAiRunService,
};

/// Fresh current-principal hierarchical-rule resolution for one run boundary.
///
/// Implementations must rehydrate the lease principal and resolve the complete
/// host-authored hierarchy. A result narrows planning only and never grants
/// provider, tool, resolver, egress, budget, or approval authority.
#[async_trait]
pub trait AiAgentRuleResolver: Send + Sync {
    /// Resolves current rules for the exact fenced lease and target scope.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale principal state, scope mismatch,
    /// incomplete/unauthorized hierarchy, or persistence ambiguity.
    async fn resolve_rules(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
    ) -> Result<AiAgentRuleResolution, AiError>;
}

/// Minimal fenced run operations required by the coordinator.
///
/// Alternative implementations must preserve the same attempt, generation,
/// expiry, and row-version checks as [`OrmAiRunService`]. This seam is intended
/// for conformance testing and deployment wrapping, not weaker persistence.
#[async_trait]
pub trait AiAgentRunControl: Send + Sync {
    /// Moves a freshly claimed lease to `Running` and renews its proof.
    ///
    /// # Errors
    ///
    /// Fails closed when the claim is expired, stale, malformed, or cannot be
    /// persisted.
    async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError>;

    /// Renews one current running proof.
    ///
    /// # Errors
    ///
    /// Fails closed when the fence is expired, stale, malformed, or cannot be
    /// persisted.
    async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError>;

    /// Reads an already-terminal owner cancellation for the exact attempt.
    async fn cancellation(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<crate::AiRunCancellation>, AiError> {
        Ok(None)
    }

    /// Waits up to a bounded interval for cancellation. Implementations may
    /// accelerate this with process-local notifications, but durable state is
    /// authoritative.
    async fn wait_for_cancellation(
        &self,
        lease: &AiRunLease,
        maximum_wait: std::time::Duration,
    ) -> Result<Option<crate::AiRunCancellation>, AiError> {
        tokio::time::sleep(maximum_wait).await;
        self.cancellation(lease).await
    }

    /// Commits one exact terminal/recovery outcome.
    ///
    /// # Errors
    ///
    /// Fails closed when the fence/outcome is stale, invalid, duplicate, or
    /// cannot be persisted.
    async fn finish(&self, lease: &AiRunLease, completion: AiRunCompletion) -> Result<(), AiError>;

    /// Relinquishes the current fence and schedules a bounded retry.
    ///
    /// The default denies so alternate run-control implementations do not
    /// acquire retry semantics implicitly.
    ///
    /// # Errors
    ///
    /// Fails closed when the delay/code is invalid, the retry ceiling is
    /// exhausted, or the fence cannot be persisted.
    async fn schedule_retry(
        &self,
        _lease: &AiRunLease,
        _delay: time::Duration,
        _error_code: &str,
    ) -> Result<(), AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Records a response the provider retains, as soon as the turn returns,
    /// so the stored-response ledger can delete it after the session is
    /// deleted, whatever happens to the turn afterwards.
    ///
    /// The default records nothing; the ORM run service records OpenAI
    /// responses sent with `store: true`.
    ///
    /// # Errors
    ///
    /// Fails closed when the run cannot be read or the record cannot be
    /// persisted.
    async fn record_retained_provider_response(
        &self,
        _lease: &AiRunLease,
        _result: &crate::AiProviderCallResult,
    ) -> Result<(), AiError> {
        Ok(())
    }
}

#[async_trait]
impl AiAgentRunControl for OrmAiRunService {
    async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        OrmAiRunService::start(self, lease).await
    }

    async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        OrmAiRunService::heartbeat(self, lease).await
    }

    async fn cancellation(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiRunCancellation>, AiError> {
        OrmAiRunService::cancellation(self, lease).await
    }

    async fn wait_for_cancellation(
        &self,
        lease: &AiRunLease,
        maximum_wait: std::time::Duration,
    ) -> Result<Option<crate::AiRunCancellation>, AiError> {
        OrmAiRunService::wait_for_cancellation(self, lease, maximum_wait).await
    }

    async fn finish(&self, lease: &AiRunLease, completion: AiRunCompletion) -> Result<(), AiError> {
        OrmAiRunService::finish(self, lease, completion).await
    }

    async fn schedule_retry(
        &self,
        lease: &AiRunLease,
        delay: time::Duration,
        error_code: &str,
    ) -> Result<(), AiError> {
        OrmAiRunService::schedule_retry(self, lease, delay, error_code).await
    }

    async fn record_retained_provider_response(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
    ) -> Result<(), AiError> {
        OrmAiRunService::record_retained_provider_response(self, lease, result).await
    }
}

/// One-turn provider execution boundary used by the coordinator.
#[async_trait]
pub trait AiAgentProviderTurnExecutor: Send + Sync {
    /// Executes one exactly planned turn for the current attempt/generation.
    ///
    /// Returning [`AiError::PreTransportBudgetDenied`] is a proof-bearing
    /// contract: the denial must have occurred before provider transport, and
    /// no budget reservation may remain held. Returning
    /// [`AiError::StatelessNativeItemRejected`] is also proof-bearing: the
    /// completed StatelessReplay turn's authoritative usage must already be
    /// committed, no answer or admitted tool effect may exist, and the adapter
    /// must prove the refused native item was contained. Every other error
    /// after transport might have occurred must be [`AiError::ProviderFailed`]
    /// so the coordinator preserves uncertainty.
    ///
    /// # Errors
    ///
    /// Returns a safe library error for any authorization, budget, egress,
    /// provider, normalization, usage, fence, or persistence failure.
    async fn execute_turn(
        &self,
        lease: &AiRunLease,
        plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError>;

    /// Executes one explicitly planned experimental in-flight dynamic-tool
    /// turn using a lease shared with coordinator heartbeats.
    ///
    /// The default remains unavailable so existing executors and providers do
    /// not gain this capability implicitly.
    async fn execute_dynamic_turn(
        &self,
        _lease: Arc<Mutex<AiRunLease>>,
        _plan: AiProviderCallPlan,
        _execution: Arc<dyn AiProviderDynamicToolExecution>,
    ) -> Result<AiProviderCallResult, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Executes one turn through an exact durable provider-session binding.
    async fn execute_retained_turn(
        &self,
        _lease: Arc<Mutex<AiRunLease>>,
        _plan: AiProviderCallPlan,
        _session_plan: crate::AiProviderSessionTurnPlan,
        _session_service: Arc<dyn crate::AiProviderSessionService>,
        _execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    ) -> Result<AiProviderCallResult, AiError> {
        Err(AiError::RuntimeNotReady)
    }

    /// Interrupts an active run-scoped provider resource after durable
    /// cancellation or lease loss has already been observed.
    ///
    /// The returned settlement reports what the interruption proved. A default
    /// executor proves nothing, so it reports no live resource rather than
    /// implying the retained thread may be kept.
    async fn interrupt_run(
        &self,
        _lease: &AiRunLease,
    ) -> Result<crate::AiRunInterruptSettlement, AiError> {
        Ok(crate::AiRunInterruptSettlement::NotActive)
    }

    /// Closes all provider resources belonging to one exact run fence.
    async fn close_run(
        &self,
        _lease: &AiRunLease,
        _reason: crate::AiProviderRunCloseReason,
    ) -> Result<(), AiError> {
        Ok(())
    }
}

#[async_trait]
impl AiAgentProviderTurnExecutor for AiProviderCallExecutor {
    async fn execute_turn(
        &self,
        lease: &AiRunLease,
        plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, AiError> {
        self.execute(lease, plan).await
    }

    async fn execute_dynamic_turn(
        &self,
        lease: Arc<Mutex<AiRunLease>>,
        plan: AiProviderCallPlan,
        execution: Arc<dyn AiProviderDynamicToolExecution>,
    ) -> Result<AiProviderCallResult, AiError> {
        self.execute_with_dynamic_tools(lease, plan, execution)
            .await
    }

    async fn execute_retained_turn(
        &self,
        lease: Arc<Mutex<AiRunLease>>,
        plan: AiProviderCallPlan,
        session_plan: crate::AiProviderSessionTurnPlan,
        session_service: Arc<dyn crate::AiProviderSessionService>,
        execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    ) -> Result<AiProviderCallResult, AiError> {
        self.execute_with_provider_session(lease, plan, session_plan, session_service, execution)
            .await
    }

    async fn interrupt_run(
        &self,
        lease: &AiRunLease,
    ) -> Result<crate::AiRunInterruptSettlement, AiError> {
        AiProviderCallExecutor::interrupt_run(self, lease).await
    }

    async fn close_run(
        &self,
        lease: &AiRunLease,
        reason: crate::AiProviderRunCloseReason,
    ) -> Result<(), AiError> {
        AiProviderCallExecutor::close_run(self, lease, reason).await
    }
}

/// Protected read-only application-tool execution boundary.
#[async_trait]
pub trait AiAgentReadOnlyToolExecutor: Send + Sync {
    /// Owning protected result loader for typed media/current source disclosure. The default
    /// admits no media-required execution; a text-only executor cannot fabricate media authority.
    fn tool_result_source_service(&self) -> Option<&OrmAiApplicationToolCallService> {
        None
    }
    /// Executes and durably resolves one exact provider-requested query.
    ///
    /// # Errors
    ///
    /// Returns a safe library error for stale binding/fence, authorization,
    /// disclosure, protection, execution, egress, or persistence failure.
    async fn execute_tool(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<AiPersistedApplicationToolCall, AiError>;

    /// Persists one deterministic safe rejection through the ordinary durable
    /// tool broker.
    async fn persist_safe_failure(
        &self,
        _lease: &AiRunLease,
        _provider_result: &AiProviderCallResult,
        _context: AiApplicationToolCallContext,
        _route: AiToolResultEgressRoute,
        _code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        Err(AiError::InvalidConfiguration(
            "durable safe tool failures are not implemented by this executor".to_owned(),
        ))
    }

    /// Executes one frozen capability-broker call through the ordinary durable
    /// tool broker.
    ///
    /// Discovery and describe return bounded authority-neutral metadata; only
    /// execute reaches a resolver, through the exact loaded binding. The
    /// default remains unavailable so an existing executor does not gain the
    /// broker implicitly.
    ///
    /// # Errors
    ///
    /// Returns a safe library error for a stale binding/fence, a non-broker or
    /// unoffered tool, authorization, disclosure, protection, execution,
    /// egress, or persistence failure.
    async fn execute_capability_broker(
        &self,
        _lease: &AiRunLease,
        _provider_result: &AiProviderCallResult,
        _context: AiApplicationToolCallContext,
        _route: AiToolResultEgressRoute,
        _delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        Err(AiError::InvalidConfiguration(
            "capability broker dispatch is not implemented by this executor".to_owned(),
        ))
    }

    /// Projects the exact registered definitions for the capabilities a
    /// client-deferred broker run has already loaded.
    ///
    /// # Errors
    ///
    /// Returns a safe library error when a loaded capability is no longer a
    /// registered generated read capability.
    async fn loaded_capability_definitions(
        &self,
        _lease: &AiRunLease,
        _provider_kind: &crate::ProviderKind,
        _delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<Vec<crate::ModelToolDefinition>, AiError> {
        Err(AiError::InvalidConfiguration(
            "deferred capability projection is not implemented by this executor".to_owned(),
        ))
    }
}

#[async_trait]
impl AiAgentReadOnlyToolExecutor for OrmAiApplicationToolCallService {
    fn tool_result_source_service(&self) -> Option<&OrmAiApplicationToolCallService> {
        Some(self)
    }
    async fn execute_tool(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.execute_read_only(lease, provider_result, context, route)
            .await
    }

    async fn persist_safe_failure(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.persist_safe_read_failure(lease, provider_result, context, route, code)
            .await
    }

    async fn execute_capability_broker(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        context: AiApplicationToolCallContext,
        route: AiToolResultEgressRoute,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.execute_capability_broker_call(lease, provider_result, context, route, delivery)
            .await
    }

    async fn loaded_capability_definitions(
        &self,
        lease: &AiRunLease,
        provider_kind: &crate::ProviderKind,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<Vec<crate::ModelToolDefinition>, AiError> {
        OrmAiApplicationToolCallService::loaded_capability_definitions(
            self,
            lease,
            provider_kind,
            delivery,
        )
        .await
    }
}

/// Protected terminal assistant-output persistence boundary.
#[async_trait]
pub trait AiAgentProviderOutputWriter: Send + Sync {
    /// Persists one tool-free successful final provider result.
    ///
    /// # Errors
    ///
    /// Returns a safe library error for stale binding/fence, current-access or
    /// protection denial, malformed output, or persistence failure.
    async fn persist_output(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
    ) -> Result<AiPersistedProviderOutput, AiError>;
}

#[async_trait]
impl AiAgentProviderOutputWriter for OrmAiProviderOutputService {
    async fn persist_output(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
    ) -> Result<AiPersistedProviderOutput, AiError> {
        self.persist(lease, result).await
    }
}
