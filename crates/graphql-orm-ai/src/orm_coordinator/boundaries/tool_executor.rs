//! Protected read-only application-tool execution boundary and default ORM adapter.

use async_trait::async_trait;

use crate::{
    AiApplicationToolCallContext, AiError, AiPersistedApplicationToolCall, AiProviderCallResult,
    AiRunLease, AiToolResultEgressRoute, OrmAiApplicationToolCallService,
};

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
