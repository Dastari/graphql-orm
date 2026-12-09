//! Security-ordered provider turn orchestrator combining preflight, dispatch, streaming, and settlement.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::super::dynamic_tools::AiProviderDynamicToolExecution;
use super::super::executor::AiProviderCallExecutor;
use super::super::plan::AiProviderCallPlan;
use super::super::result::AiProviderCallResult;
use crate::{AiError, AiRunLease};

impl AiProviderCallExecutor {
    pub(in crate::provider_calls) async fn execute_inner(
        &self,
        lease_state: Arc<Mutex<AiRunLease>>,
        mut plan: AiProviderCallPlan,
        dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
        provider_session: Option<crate::AiOpenedProviderSession>,
        native_session_claim: Option<Arc<Mutex<crate::AiProviderSessionClaim>>>,
        historical_image_units: u64,
    ) -> Result<AiProviderCallResult, AiError> {
        let preflight = self
            .prepare_provider_call(
                &lease_state,
                &mut plan,
                provider_session,
                native_session_claim.as_ref(),
                historical_image_units,
            )
            .await?;
        let mut dispatched = self
            .dispatch_provider_turn(
                &lease_state,
                plan,
                preflight,
                dynamic_execution,
                native_session_claim,
            )
            .await?;
        let stream = self
            .consume_provider_stream(&lease_state, &mut dispatched)
            .await?;
        self.settle_provider_turn(dispatched, stream).await
    }
}
