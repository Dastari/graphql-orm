//! Heartbeat-fenced provider turn runners and provider failure classification.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::coordinator::AiReadOnlyAgentCoordinator;
use crate::{
    AiError, AiProviderCallPlan, AiProviderCallResult, AiProviderDynamicToolExecution, AiRunLease,
};

pub(super) enum ProviderTurnFailure {
    Provider(&'static str),
    BudgetDenied,
    PreTransportProvider,
    StatelessNativeItemRejected,
    Deferred,
    LeaseLost(AiError),
    /// Owner cancellation won the fence; the value reports what the resulting
    /// interrupt proved about the provider's retained thread.
    Cancelled(crate::AiRunInterruptSettlement),
}

/// Separates proof-bearing refusals from an uncertain provider turn.
///
/// The budget reservation is taken before the transport boundary and inside
/// the same call that later dispatches. A budget denial or a typed adapter
/// pre-dispatch rejection, protected-source withholding, or locally proven
/// preflight refusal therefore proves that no business input crossed the provider
/// boundary, that no provider turn was consumed, and that the atomic
/// reservation transaction left nothing held. A stateless
/// native-item refusal is separately proof-bearing only after the
/// executor has committed authoritative usage and proven that no answer or
/// admitted host tool effect exists. Every other executor error keeps the
/// fail-closed uncertain classification.
const fn classify_provider_turn_failure(error: &AiError) -> ProviderTurnFailure {
    match error {
        AiError::PreTransportBudgetDenied => ProviderTurnFailure::BudgetDenied,
        AiError::PreTransportProviderFailed | AiError::PreTransportToolSourceUnavailable => {
            ProviderTurnFailure::PreTransportProvider
        }
        AiError::StatelessNativeItemRejected => ProviderTurnFailure::StatelessNativeItemRejected,
        AiError::ProviderExecutionLimit => {
            ProviderTurnFailure::Provider("provider_turn_limit_reached_uncertain")
        }
        AiError::ProviderUsageIncomplete => {
            ProviderTurnFailure::Provider("provider_usage_incomplete")
        }
        AiError::ProviderUsageInvalid => ProviderTurnFailure::Provider("provider_usage_invalid"),
        _ => ProviderTurnFailure::Provider("provider_turn_uncertain"),
    }
}

impl AiReadOnlyAgentCoordinator {
    pub(super) async fn execute_provider_with_heartbeats(
        &self,
        lease: &mut AiRunLease,
        plan: AiProviderCallPlan,
    ) -> Result<AiProviderCallResult, ProviderTurnFailure> {
        let provider_lease = lease.clone();
        let provider = self.provider_executor.execute_turn(&provider_lease, plan);
        tokio::pin!(provider);
        let heartbeat_delay = self.limits.heartbeat_interval.unsigned_abs();
        loop {
            let cancellation_lease = lease.clone();
            let cancellation = self
                .run_control
                .wait_for_cancellation(&cancellation_lease, heartbeat_delay);
            tokio::pin!(cancellation);
            tokio::select! {
                result = &mut provider => {
                    return result.map_err(|error| classify_provider_turn_failure(&error));
                }
                result = &mut cancellation => {
                    match result.map_err(ProviderTurnFailure::LeaseLost)? {
                        Some(_) => {
                            let settlement = self
                                .provider_executor
                                .interrupt_run(lease)
                                .await
                                .unwrap_or(crate::AiRunInterruptSettlement::RequestedUnsettled);
                            return Err(ProviderTurnFailure::Cancelled(settlement));
                        }
                        None => {
                            let (renewal, completed_provider) =
                                crate::provider_calls::maintenance::poll_provider_during_maintenance(
                                    provider.as_mut(), self.run_control.heartbeat(lease),
                                ).await;
                            match renewal {
                                Ok(renewed) => *lease = renewed,
                                Err(error) => {
                                    let _ = self.provider_executor.interrupt_run(lease).await;
                                    return Err(ProviderTurnFailure::LeaseLost(error));
                                }
                            }
                            if let Some(result) = completed_provider {
                                return result.map_err(|error| classify_provider_turn_failure(&error));
                            }
                        }
                    }
                }
            }
        }
    }

    pub(super) async fn execute_dynamic_provider_with_heartbeats(
        &self,
        lease: &mut AiRunLease,
        plan: AiProviderCallPlan,
        execution: Arc<dyn AiProviderDynamicToolExecution>,
    ) -> Result<AiProviderCallResult, ProviderTurnFailure> {
        let lease_state = Arc::new(Mutex::new(lease.clone()));
        let provider =
            self.provider_executor
                .execute_dynamic_turn(lease_state.clone(), plan, execution);
        tokio::pin!(provider);
        let heartbeat_delay = self.limits.heartbeat_interval.unsigned_abs();
        loop {
            // Lease acquisition must remain concurrently polled with the provider:
            // an inline responder may hold this fence across awaited tool I/O.
            // Move this future into select so its queued mutex waiter is dropped
            // before the provider-result branch reacquires the lease.
            let cancellation = async {
                let snapshot = lease_state.lock().await.clone();
                let result = self
                    .run_control
                    .wait_for_cancellation(&snapshot, heartbeat_delay)
                    .await;
                let guard = lease_state.lock().await;
                (result, guard)
            };
            tokio::select! {
                result = &mut provider => {
                    *lease = lease_state.lock().await.clone();
                    return result.map_err(|error| classify_provider_turn_failure(&error));
                }
                (result, mut current) = cancellation => {
                    match result.map_err(ProviderTurnFailure::LeaseLost)? {
                        Some(_) => {
                            let snapshot = current.clone();
                            drop(current);
                            let current = snapshot;
                            // A failed or unrecognized interrupt proves nothing,
                            // so it fails closed into invalidation.
                            let settlement = self
                                .provider_executor
                                .interrupt_run(&current)
                                .await
                                .unwrap_or(crate::AiRunInterruptSettlement::RequestedUnsettled);
                            *lease = current;
                            return Err(ProviderTurnFailure::Cancelled(settlement));
                        }
                        None => {
                            let (renewal, completed_provider) =
                                crate::provider_calls::maintenance::poll_provider_during_maintenance(
                                    provider.as_mut(), self.run_control.heartbeat(&current),
                                ).await;
                            match renewal {
                                Ok(renewed) => {
                                    *current = renewed.clone();
                                    *lease = renewed;
                                }
                                Err(error) => {
                                    let lost = current.clone();
                                    drop(current);
                                    let _ = self.provider_executor.interrupt_run(&lost).await;
                                    *lease = lost;
                                    return Err(ProviderTurnFailure::LeaseLost(error));
                                }
                            }
                            drop(current);
                            if let Some(result) = completed_provider {
                                return result.map_err(|error| classify_provider_turn_failure(&error));
                            }
                        }
                    }
                }
            }
        }
    }

    pub(super) async fn execute_retained_provider_with_heartbeats(
        &self,
        lease: &mut AiRunLease,
        plan: AiProviderCallPlan,
        session_plan: crate::AiProviderSessionTurnPlan,
        session_service: Arc<dyn crate::AiProviderSessionService>,
        execution: Option<Arc<dyn AiProviderDynamicToolExecution>>,
    ) -> Result<AiProviderCallResult, ProviderTurnFailure> {
        let lease_state = Arc::new(Mutex::new(lease.clone()));
        let provider = self.provider_executor.execute_retained_turn(
            lease_state.clone(),
            plan,
            session_plan,
            session_service,
            execution,
        );
        tokio::pin!(provider);
        let heartbeat_delay = self.limits.heartbeat_interval.unsigned_abs();
        loop {
            // Lease acquisition must remain concurrently polled with the provider:
            // an inline responder may hold this fence across awaited tool I/O.
            // Move this future into select so its queued mutex waiter is dropped
            // before the provider-result branch reacquires the lease.
            let cancellation = async {
                let snapshot = lease_state.lock().await.clone();
                let result = self
                    .run_control
                    .wait_for_cancellation(&snapshot, heartbeat_delay)
                    .await;
                let guard = lease_state.lock().await;
                (result, guard)
            };
            tokio::select! {
                result = &mut provider => {
                    *lease = lease_state.lock().await.clone();
                    return match result {
                        Ok(value) => Ok(value),
                        Err(AiError::ProviderSessionDeferred) => {
                            Err(ProviderTurnFailure::Deferred)
                        }
                        Err(error) => Err(classify_provider_turn_failure(&error)),
                    };
                }
                (result, mut current) = cancellation => {
                    match result.map_err(ProviderTurnFailure::LeaseLost)? {
                        Some(_) => {
                            let snapshot = current.clone();
                            drop(current);
                            let current = snapshot;
                            // A failed or unrecognized interrupt proves nothing,
                            // so it fails closed into invalidation.
                            let settlement = self
                                .provider_executor
                                .interrupt_run(&current)
                                .await
                                .unwrap_or(crate::AiRunInterruptSettlement::RequestedUnsettled);
                            *lease = current;
                            return Err(ProviderTurnFailure::Cancelled(settlement));
                        }
                        None => {
                            let (renewal, completed_provider) =
                                crate::provider_calls::maintenance::poll_provider_during_maintenance(
                                    provider.as_mut(), self.run_control.heartbeat(&current),
                                ).await;
                            match renewal {
                                Ok(renewed) => {
                                    *current = renewed.clone();
                                    *lease = renewed;
                                }
                                Err(error) => {
                                    let lost = current.clone();
                                    drop(current);
                                    let _ = self.provider_executor.interrupt_run(&lost).await;
                                    *lease = lost;
                                    return Err(ProviderTurnFailure::LeaseLost(error));
                                }
                            }
                            drop(current);
                            if let Some(result) = completed_provider {
                                return match result {
                                    Ok(value) => Ok(value),
                                    Err(AiError::ProviderSessionDeferred) => Err(ProviderTurnFailure::Deferred),
                                    Err(error) => Err(classify_provider_turn_failure(&error)),
                                };
                            }
                        }
                    }
                }
            }
        }
    }
}
