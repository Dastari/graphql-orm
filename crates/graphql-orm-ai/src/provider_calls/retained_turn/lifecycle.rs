//! Retained-turn state and entry point.

use std::sync::Arc;

use tokio::sync::Mutex;

use crate::orm_support::heap_future;
use crate::{
    AiError, AiProviderCallExecutor, AiProviderCallPlan, AiProviderCallResult,
    AiProviderDynamicToolExecution, AiRunLease,
};

// Preparation and active transport are separate polling phases. Keeping the
// completed preparation future off the active turn's stack also bounds nested
// native approval/coordinator polling in unoptimized host builds.
pub(super) struct PreparedRetainedTurn {
    pub(super) lease_state: Arc<Mutex<AiRunLease>>,
    pub(super) plan: AiProviderCallPlan,
    pub(super) session_plan: crate::AiProviderSessionTurnPlan,
    pub(super) session_service: Arc<dyn crate::AiProviderSessionService>,
    pub(super) dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    pub(super) claim: crate::AiProviderSessionClaim,
    pub(super) opened: crate::AiOpenedProviderSession,
    /// This call took the claim from an idle, active binding that no earlier
    /// step of the run had used.
    pub(super) resumed_from_rest: bool,
    pub(super) historical_image_units: u64,
}

pub(super) struct CompletedRetainedTurn {
    pub(super) outcome: Result<AiProviderCallResult, AiError>,
    pub(super) lease_state: Arc<Mutex<AiRunLease>>,
    pub(super) withheld_plan: AiProviderCallPlan,
    pub(super) session_plan: crate::AiProviderSessionTurnPlan,
    pub(super) session_service: Arc<dyn crate::AiProviderSessionService>,
    pub(super) current_claim: crate::AiProviderSessionClaim,
    /// Why the adapter refused without using the session. Set only for a
    /// claim that this call took from rest.
    pub(super) session_unused: Option<crate::AiProviderUnusedSessionReason>,
}

pub(super) enum RetainedTurnPreparation {
    Ready(Box<PreparedRetainedTurn>),
    Finished(Box<AiProviderCallResult>),
}

impl AiProviderCallExecutor {
    /// Executes through one exact durable provider-session binding.
    pub async fn execute_with_provider_session(
        &self,
        lease_state: Arc<Mutex<AiRunLease>>,
        plan: AiProviderCallPlan,
        session_plan: crate::AiProviderSessionTurnPlan,
        session_service: Arc<dyn crate::AiProviderSessionService>,
        dynamic_execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    ) -> Result<AiProviderCallResult, AiError> {
        // The complete retained lifecycle owns several mutually exclusive ORM/transport
        // paths. Keep that state on the heap rather than embedding it in each coordinator
        // continuation frame; native execution must work on the ordinary thread stack.
        let prepared = heap_future(|| {
            self.prepare_retained_provider_turn(
                lease_state,
                plan,
                session_plan,
                session_service,
                dynamic_execution,
            )
        })
        .await?;
        match prepared {
            RetainedTurnPreparation::Finished(result) => Ok(*result),
            RetainedTurnPreparation::Ready(prepared) => {
                let completed =
                    heap_future(|| self.execute_prepared_retained_turn(prepared)).await?;
                heap_future(|| self.finish_retained_turn(completed)).await
            }
        }
    }
}
