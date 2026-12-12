//! Bounded host replanning for unstarted static offerings after atomic quota
//! denial.

use time::Duration;

use super::coordinator::AiSupervisedAgentCoordinator;
use super::plan::AiSupervisedAgentTurnPlan;
use crate::{AiError, AiRunLease};

impl AiSupervisedAgentCoordinator {
    pub(in crate::orm_supervised_coordinator) async fn replan_unstarted_static_offering_bounded(
        &self,
        lease: &AiRunLease,
        provider_turns: u32,
        context: &crate::AiUnstartedStaticOfferingReplan,
    ) -> Result<Option<AiSupervisedAgentTurnPlan>, AiError> {
        let remaining = lease.lease_expires_at() - self.clock.now();
        if !remaining.is_positive() {
            return Err(AiError::Conflict);
        }
        let deadline =
            tokio::time::Instant::now() + remaining.min(Duration::seconds(30)).unsigned_abs();
        let operation = async {
            let callback = self.planner.replan_unstarted_static_offering(
                lease,
                provider_turns,
                context.clone(),
            );
            tokio::pin!(callback);
            let replacement = loop {
                tokio::select! {
                    result = &mut callback => break result?,
                    cancellation = self.run_control.wait_for_cancellation(
                        lease, std::time::Duration::from_millis(250),
                    ) => {
                        if cancellation?.is_some()
                            || self.clock.now() >= lease.lease_expires_at()
                        {
                            return Err(AiError::Conflict);
                        }
                    }
                }
            };
            // No renewal occurs while the host plans. A completed callback does not
            // authorize a replacement after cancellation, expiry or changed custody.
            if self.clock.now() >= lease.lease_expires_at()
                || self.run_control.cancellation(lease).await?.is_some()
            {
                return Err(AiError::Conflict);
            }
            context
                .validate_current_unstarted_cleanup(
                    lease,
                    self.provider_session_service
                        .as_deref()
                        .ok_or(AiError::Conflict)?,
                    self.clock.now(),
                )
                .await?;
            Ok(replacement)
        };
        let replacement = tokio::time::timeout_at(deadline, operation)
            .await
            .map_err(|_| AiError::ProviderFailed)??;
        // A non-yielding host callback must also fail the same monotonic bound.
        if tokio::time::Instant::now() >= deadline {
            return Err(AiError::ProviderFailed);
        }
        Ok(replacement)
    }
}
