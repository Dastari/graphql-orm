//! Coordinator-owned execution contract and outcome types for dynamic tools.

use async_trait::async_trait;

use super::super::result::AiProviderCallResult;
use crate::{AiError, AiPersistedApplicationToolCall, AiRunLease, ModelInputBlock};

/// Durable callback outcome for an explicitly classified native turn.
///
/// A runtime control receipt states that no domain effect occurred and is never
/// interchangeable with a completed application result or an approval grant.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum AiProviderDynamicToolOutcome {
    /// Ordinary protected resolver result or a durable safe application failure.
    Application(Box<AiPersistedApplicationToolCall>),
    /// Exact protected and egress-authorized runtime no-effect reply.
    NativeControl(Box<crate::AiNativeToolControlReceipt>),
}

impl AiProviderDynamicToolOutcome {
    pub(in crate::provider_calls) fn lease(&self) -> &AiRunLease {
        match self {
            Self::Application(result) => result.lease(),
            Self::NativeControl(receipt) => receipt.lease(),
        }
    }

    pub(in crate::provider_calls) fn model_input(&self) -> Option<&ModelInputBlock> {
        match self {
            Self::Application(result) => result.model_input(),
            Self::NativeControl(receipt) => Some(receipt.model_input()),
        }
    }
}

/// Coordinator-owned execution boundary for one provider-native in-flight
/// application-tool request.
///
/// Implementations must apply the same current rule, cancellation, registered
/// tool, resolver, disclosure, egress, and durable fencing checks as the
/// ordinary completed-turn tool loop. The provider adapter receives only the
/// authorized model input from the persisted application result or, with
/// explicit classified-native opt-in, an opaque framework control receipt.
/// A control receipt reports that the requested effect was not executed.
#[async_trait]
pub trait AiProviderDynamicToolExecution: Send + Sync {
    /// Owning retained result service for typed images and fresh source policy. The compatibility
    /// default prevents required-media effects before execution; this service never reruns effects.
    fn tool_result_source_service(&self) -> Option<&crate::OrmAiApplicationToolCallService> {
        None
    }
    /// Executes one exact normalized call from a still-active provider turn.
    ///
    /// # Errors
    ///
    /// Returns a safe library error for stale authority, cancellation,
    /// execution, disclosure, egress, budget, or persistence failure.
    async fn execute_dynamic_tool(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        tool_call_index: usize,
    ) -> Result<AiPersistedApplicationToolCall, AiError>;

    /// Accounts for an admitted callback that will not enter execution, then
    /// persists its deterministic failure. Implementations must apply current
    /// rules, cancellation and per-run tool accounting before persistence.
    ///
    /// # Errors
    /// Returns a safe error for stale authority, budget, cancellation or failed persistence.
    async fn persist_unexecuted_dynamic_failure(
        &self,
        lease: &AiRunLease,
        result: &AiProviderCallResult,
        index: usize,
        code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        self.persist_dynamic_failure(lease, result, index, code)
            .await
    }

    /// Executes one callback with an explicit domain-result or no-effect control outcome.
    ///
    /// Existing implementations retain their ordinary application-result path.
    /// Control receipts are accepted only by explicitly classified native plans.
    ///
    /// # Errors
    ///
    /// Returns the same safe errors as ordinary dynamic execution; uncertain
    /// consequential outcomes must never be converted into retryable failures.
    async fn execute_dynamic_outcome(
        &self,
        lease: &AiRunLease,
        provider_result: &AiProviderCallResult,
        tool_call_index: usize,
    ) -> Result<AiProviderDynamicToolOutcome, AiError> {
        self.execute_dynamic_tool(lease, provider_result, tool_call_index)
            .await
            .map(|result| AiProviderDynamicToolOutcome::Application(Box::new(result)))
    }

    /// Latest durable fence after a failed multi-stage callback, if preparation advanced it.
    ///
    /// This carries no result or retry authority. The responder uses it only to close the owner safely.
    async fn failed_callback_lease(&self) -> Option<AiRunLease> {
        None
    }

    /// Persists a deterministic failure for the exact normalized call through
    /// the same durable broker used by ordinary completed-turn execution.
    async fn persist_dynamic_failure(
        &self,
        _lease: &AiRunLease,
        _provider_result: &AiProviderCallResult,
        _tool_call_index: usize,
        _code: crate::AiApplicationToolFailureCode,
    ) -> Result<AiPersistedApplicationToolCall, AiError> {
        Err(AiError::InvalidConfiguration(
            "durable dynamic-tool failures are not implemented".to_owned(),
        ))
    }
}
