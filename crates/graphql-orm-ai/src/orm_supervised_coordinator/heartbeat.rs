//! Heartbeat-fenced provider turn runners and supervised turn failure classification.

use std::sync::Arc;

use tokio::sync::Mutex;

use super::coordinator::AiSupervisedAgentCoordinator;
use crate::{AiError, AiProviderCallPlan, AiRunLease};

pub(super) enum SupervisedProviderTurnFailure {
    Provider,
    BudgetDenied,
    PreTransportProvider,
    StatelessNativeItemRejected,
    LeaseLost(AiError),
}

/// Separates proof-bearing refusals from an uncertain turn.
///
/// See the read-only coordinator for the full argument. Budget denial, typed
/// pre-dispatch rejection, and a provider-session cleanup deferral all prove
/// that no business turn crossed the provider boundary.
pub(super) const fn classify_supervised_turn_failure(
    error: &AiError,
) -> SupervisedProviderTurnFailure {
    match error {
        AiError::PreTransportBudgetDenied => SupervisedProviderTurnFailure::BudgetDenied,
        AiError::PreTransportProviderFailed
        | AiError::PreTransportToolSourceUnavailable
        | AiError::ProviderSessionDeferred => SupervisedProviderTurnFailure::PreTransportProvider,
        AiError::StatelessNativeItemRejected => {
            SupervisedProviderTurnFailure::StatelessNativeItemRejected
        }
        _ => SupervisedProviderTurnFailure::Provider,
    }
}

impl AiSupervisedAgentCoordinator {
    pub(super) async fn execute_provider_with_heartbeats(
        &self,
        lease: &mut AiRunLease,
        plan: AiProviderCallPlan,
    ) -> Result<crate::AiProviderCallResult, SupervisedProviderTurnFailure> {
        let provider_lease = lease.clone();
        let provider = self.provider_executor.execute_turn(&provider_lease, plan);
        tokio::pin!(provider);
        let delay = self.limits.heartbeat_interval.unsigned_abs();
        loop {
            let heartbeat = tokio::time::sleep(delay);
            tokio::pin!(heartbeat);
            tokio::select! {
                result = &mut provider => {
                    return result.map_err(|error| classify_supervised_turn_failure(&error));
                }
                () = &mut heartbeat => {
                    let (renewal, completed_provider) =
                        crate::provider_calls::maintenance::poll_provider_during_maintenance(
                            provider.as_mut(),
                            self.run_control.heartbeat(lease),
                        )
                        .await;
                    *lease = renewal.map_err(SupervisedProviderTurnFailure::LeaseLost)?;
                    if let Some(result) = completed_provider {
                        return result.map_err(|error| classify_supervised_turn_failure(&error));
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
        dynamic: Option<Arc<dyn crate::AiProviderDynamicToolExecution>>,
    ) -> Result<crate::AiProviderCallResult, SupervisedProviderTurnFailure> {
        let lease_state = Arc::new(Mutex::new(lease.clone()));
        let provider = self.provider_executor.execute_retained_turn(
            lease_state.clone(),
            plan,
            session_plan,
            session_service,
            dynamic,
        );
        tokio::pin!(provider);
        let delay = self.limits.heartbeat_interval.unsigned_abs();
        loop {
            let heartbeat = async {
                tokio::time::sleep(delay).await;
                lease_state.lock().await
            };
            tokio::pin!(heartbeat);
            tokio::select! {
                result = &mut provider => {
                    *lease = lease_state.lock().await.clone();
                    return result.map_err(|error| classify_supervised_turn_failure(&error));
                }
                mut current = &mut heartbeat => {
                    let (renewal, completed_provider) =
                        crate::provider_calls::maintenance::poll_provider_during_maintenance(
                            provider.as_mut(),
                            self.run_control.heartbeat(&current),
                        )
                        .await;
                    let renewed = renewal.map_err(SupervisedProviderTurnFailure::LeaseLost)?;
                    *lease = renewed.clone();
                    *current = renewed;
                    drop(current);
                    if let Some(result) = completed_provider {
                        return result.map_err(|error| classify_supervised_turn_failure(&error));
                    }
                }
            }
        }
    }
}
