//! Live polling, delta and activity persistence.

use futures::StreamExt;
use tokio::sync::Mutex;

use crate::{
    AiBudgetReservationId, AiError, AiLiveDeltaBatch, AiLiveDeltaPersistenceContext,
    AiProviderActivity, AiProviderCallExecutor, AiRunLease, AiScope, ProviderError, ProviderEvent,
    ProviderKind,
};

// Await this inside select! alongside the provider, never in a selected branch.
// The provider can own the lease while awaiting an inline tool. Selecting only
// the timer and subsequently waiting for the lease would stop polling its owner.
pub(in crate::provider_calls) async fn lease_after_delay(
    lease: &Mutex<AiRunLease>,
    delay: std::time::Duration,
) -> tokio::sync::MutexGuard<'_, AiRunLease> {
    tokio::time::sleep(delay).await;
    lease.lock().await
}

pub(in crate::provider_calls) enum LiveProviderPoll {
    Event(Option<Result<ProviderEvent, ProviderError>>),
    Flush(Box<AiRunLease>),
}

pub(in crate::provider_calls) async fn next_live_provider_event(
    stream: &mut crate::ProviderEventStream,
    lease: &Mutex<AiRunLease>,
    delay: std::time::Duration,
) -> LiveProviderPoll {
    tokio::select! {
        event = stream.next() => LiveProviderPoll::Event(event),
        guard = lease_after_delay(lease, delay) => LiveProviderPoll::Flush(Box::new(guard.clone())),
    }
}

impl AiProviderCallExecutor {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn persist_live_batches(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        correlation_id: &str,
        provider_kind: &ProviderKind,
        provider_model: &str,
        provider_response_id: Option<&str>,
        budget_reservation_id: AiBudgetReservationId,
        batches: &[AiLiveDeltaBatch],
    ) -> Result<(), AiError> {
        let Some(sink) = &self.live_delta_sink else {
            return Ok(());
        };
        for batch in batches {
            let context = AiLiveDeltaPersistenceContext::new(
                lease,
                scope.clone(),
                correlation_id.to_owned(),
                provider_kind.clone(),
                provider_model.to_owned(),
                provider_response_id.map(str::to_owned),
                budget_reservation_id,
            );
            sink.persist_batch(lease, &context, batch).await?;
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn persist_provider_activities(
        &self,
        lease: &AiRunLease,
        scope: &AiScope,
        correlation_id: &str,
        provider_kind: &ProviderKind,
        provider_model: &str,
        provider_response_id: Option<&str>,
        budget_reservation_id: AiBudgetReservationId,
        activities: &[AiProviderActivity],
    ) -> Result<(), AiError> {
        let Some(sink) = &self.provider_activity_sink else {
            return Ok(());
        };
        for activity in activities {
            let context = AiLiveDeltaPersistenceContext::new(
                lease,
                scope.clone(),
                correlation_id.to_owned(),
                provider_kind.clone(),
                provider_model.to_owned(),
                provider_response_id.map(str::to_owned),
                budget_reservation_id,
            );
            sink.persist_activity(lease, &context, activity).await?;
        }
        Ok(())
    }
}
