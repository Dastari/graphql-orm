//! One-turn provider execution boundary and default executor adapter.

use std::sync::Arc;

use async_trait::async_trait;
use tokio::sync::Mutex;

use crate::{
    AiError, AiProviderCallExecutor, AiProviderCallPlan, AiProviderCallResult,
    AiProviderDynamicToolExecution, AiRunLease,
};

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
