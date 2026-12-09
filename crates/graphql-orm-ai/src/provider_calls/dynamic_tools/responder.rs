//! Stateful in-flight responder state, inspection helpers, and lease retention.

use std::collections::BTreeSet;
use std::sync::Arc;

use tokio::sync::Mutex;

use super::super::result::AiProviderToolCall;
use super::execution::{AiProviderDynamicToolExecution, AiProviderDynamicToolOutcome};
use crate::{
    AiBudgetReservationId, AiEgressManifest, AiRunLease, AiRuntime, ModelRequest, ProviderError,
    ProviderKind,
};

pub(in crate::provider_calls) struct DynamicToolResponder {
    pub(in crate::provider_calls) runtime: Arc<AiRuntime>,
    pub(in crate::provider_calls) maximum_image_units: u64,
    pub(in crate::provider_calls) allocated_image_units: Mutex<u64>,
    pub(in crate::provider_calls) allocated_image_bytes: Mutex<u64>,
    pub(in crate::provider_calls) disclosed_image_units: Mutex<u64>,
    pub(in crate::provider_calls) lease: Arc<Mutex<AiRunLease>>,
    pub(in crate::provider_calls) execution: Arc<dyn AiProviderDynamicToolExecution>,
    pub(in crate::provider_calls) session_id: crate::AiSessionId,
    pub(in crate::provider_calls) run_id: crate::AiRunId,
    pub(in crate::provider_calls) attempt_id: uuid::Uuid,
    pub(in crate::provider_calls) lease_generation: i64,
    pub(in crate::provider_calls) provider_kind: ProviderKind,
    pub(in crate::provider_calls) provider_model: String,
    pub(in crate::provider_calls) budget_reservation_id: AiBudgetReservationId,
    pub(in crate::provider_calls) previous_response_id: Option<String>,
    pub(in crate::provider_calls) previous_continuation_reference: Option<String>,
    pub(in crate::provider_calls) request_snapshot: ModelRequest,
    pub(in crate::provider_calls) model_inference_manifest: AiEgressManifest,
    pub(in crate::provider_calls) maximum_tool_calls: usize,
    pub(in crate::provider_calls) allows_native_control: bool,
    pub(in crate::provider_calls) provider_session_claim:
        Option<Arc<Mutex<crate::AiProviderSessionClaim>>>,
    pub(in crate::provider_calls) callbacks: Mutex<()>,
    pub(in crate::provider_calls) calls: Mutex<Vec<AiProviderToolCall>>,
    pub(in crate::provider_calls) results: Mutex<Vec<AiProviderDynamicToolOutcome>>,
    pub(in crate::provider_calls) schema_rejections: Mutex<BTreeSet<String>>,
}

impl DynamicToolResponder {
    pub(in crate::provider_calls) async fn results(&self) -> Vec<AiProviderDynamicToolOutcome> {
        self.results.lock().await.clone()
    }

    pub(in crate::provider_calls) async fn has_persisted_schema_rejection(
        &self,
        call_id: &str,
        tool_id: &str,
        arguments: &serde_json::Value,
    ) -> bool {
        if !self.schema_rejections.lock().await.contains(call_id) {
            return false;
        }
        self.calls.lock().await.iter().any(|call| {
            call.call_id() == call_id
                && call.tool_id().as_str() == tool_id
                && call.arguments() == arguments
        })
    }

    pub(super) async fn retain_failed_callback_lease(
        &self,
        lease: &mut AiRunLease,
    ) -> Result<(), ProviderError> {
        if let Some(renewed) = self.execution.failed_callback_lease().await {
            if renewed.run_id() != lease.run_id()
                || renewed.session_id() != lease.session_id()
                || renewed.attempt_id() != lease.attempt_id()
                || renewed.lease_generation() != lease.lease_generation()
                || renewed.worker_id() != lease.worker_id()
            {
                return Err(ProviderError::Rejected);
            }
            *lease = renewed;
        }
        Ok(())
    }
}
