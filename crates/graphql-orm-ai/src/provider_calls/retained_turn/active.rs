//! Dispatch of a prepared retained turn under its session claim.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::lifecycle::{CompletedRetainedTurn, PreparedRetainedTurn};
use crate::orm_support::heap_future;
use crate::provider_calls::dispatch::{TurnProviderSession, lease_after_delay};
use crate::provider_calls::maintenance;
use crate::{AiError, AiProviderCallExecutor};

impl AiProviderCallExecutor {
    pub(super) async fn execute_prepared_retained_turn(
        &self,
        prepared: Box<PreparedRetainedTurn>,
    ) -> Result<CompletedRetainedTurn, AiError> {
        let PreparedRetainedTurn {
            lease_state,
            plan,
            session_plan,
            session_service,
            dynamic_execution,
            claim,
            opened,
            resumed_from_rest,
            historical_image_units,
        } = *prepared;
        let shared_claim = Arc::new(Mutex::new(claim.clone()));
        let session = TurnProviderSession::new(opened, shared_claim.clone());
        let unused = session.unused.clone();
        let withheld_plan = plan.clone();
        // The retained turn stays live across claim renewals. Heap-pin its
        // state instead of embedding every ORM/transport branch in this frame.
        let mut turn = heap_future(|| {
            self.execute_inner(
                lease_state.clone(),
                plan,
                dynamic_execution,
                Some(session),
                historical_image_units,
            )
        });
        let mut current_claim = claim;
        let outcome = loop {
            let remaining = current_claim.claim_expires_at() - self.clock.now();
            let delay_seconds = (remaining.whole_seconds() / 2).clamp(1, 30);
            let delay = std::time::Duration::from_secs(
                u64::try_from(delay_seconds).map_err(|_| AiError::Conflict)?,
            );
            tokio::select! {
                result = &mut turn => break result,
                current_lease = lease_after_delay(&lease_state, delay) => {
                    let (renewal, completed_turn) = maintenance::poll_provider_during_maintenance(
                        turn.as_mut(),
                        session_service.heartbeat(&current_lease, &current_claim),
                    ).await;
                    current_claim = match renewal {
                        Ok(claim) => claim,
                        Err(error) => {
                            drop(current_lease);
                            let _ = self.interrupt_run(&lease_state.lock().await.clone()).await;
                            let _ = session_service
                                .require_cleanup(
                                    &current_claim,
                                    "provider_session_heartbeat_failed",
                                )
                                .await;
                            return Err(error);
                        }
                    };
                    *shared_claim.lock().await = current_claim.clone();
                    drop(current_lease);
                    if let Some(result) = completed_turn {
                        break result;
                    }
                }
            }
        };
        // The turn is complete. Drop its polling/construction frame before
        // any withheld-context cleanup or replacement session is attempted.
        Ok(CompletedRetainedTurn {
            outcome,
            lease_state,
            withheld_plan,
            session_plan,
            session_service,
            current_claim,
            session_unused: unused.get().copied().filter(|_| resumed_from_rest),
        })
    }
}
