use super::stream::StreamPollStep;
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::types::{
    AiSubscriptionWaitClaim, AiSubscriptionWaitWorkerOutcome,
};
use crate::{AiError, AiRunState};

impl OrmAiSubscriptionWaitService {
    /// Processes at most one durable waiter through replay-then-live.
    ///
    /// One pass opens the replay source and consumes at most one item. The
    /// source timeout is strictly shorter than the waiter-worker claim, so a
    /// stream is always dropped before another worker can reclaim the row.
    /// The suspended run owns no run/coordinator/provider lease.
    ///
    /// # Errors
    ///
    /// Returns only safe service errors. Source unavailability releases the
    /// waiter for replay; retention reset is durably recovery-required.
    pub async fn process_next(
        &self,
        worker_id: impl Into<String>,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        let Some(claim) = self.claim_next(worker_id).await? else {
            return Ok(AiSubscriptionWaitWorkerOutcome::Idle);
        };
        self.process_claim(claim).await
    }

    pub(in crate::orm_subscription_waits) async fn process_claim(
        &self,
        claim: AiSubscriptionWaitClaim,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        let opened = match self.open_claim(&claim).await {
            Ok(opened) => opened,
            Err(AiError::Forbidden | AiError::NotFound | AiError::ReauthorizationFailed) => {
                self.close_claim(&claim, AiRunState::Failed, "subscription_authority_revoked")
                    .await?;
                return Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                });
            }
            Err(error) => return Err(error),
        };
        if opened.waiter.expires_at <= self.clock.now().unix_timestamp() {
            self.queue_limit_outcome(&claim, &opened, "timeout", None, None)
                .await?;
            return Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                waiter_id: claim.waiter_id,
                run_id: claim.run_id,
            });
        }
        let principal = self
            .runtime
            .resolve_current_principal(&opened.principal_reference)
            .await?;
        self.ensure_fresh(&principal, &opened.principal_reference)?;
        let resolved = self.sources.resolve_compiled(&opened.descriptor)?;
        let event = match self
            .poll_subscription_event(&claim, &opened, &principal, &resolved)
            .await?
        {
            StreamPollStep::Outcome(outcome) => return Ok(outcome),
            StreamPollStep::Event(event) => event,
        };
        self.process_subscription_event(&claim, &opened, &resolved, event)
            .await
    }
}
