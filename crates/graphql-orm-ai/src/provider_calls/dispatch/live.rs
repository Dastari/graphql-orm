//! Lease-aware live provider stream polling and durable delta/activity persistence.

use std::time::Instant;

use futures::StreamExt;
use tokio::sync::Mutex;

use super::super::executor::AiProviderCallExecutor;
use crate::orm_support::heap_future;
use crate::{
    AiBudgetReservationId, AiError, AiLiveDeltaBatch, AiLiveDeltaCoalescer,
    AiLiveDeltaPersistenceContext, AiProviderActivity, AiProviderActivityCoalescer, AiRunLease,
    AiScope, ProviderError, ProviderEvent, ProviderKind,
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

pub(super) struct LiveStreamPersistence<'a> {
    live_coalescer: Option<AiLiveDeltaCoalescer>,
    activity_coalescer: Option<AiProviderActivityCoalescer>,
    scope: &'a AiScope,
    correlation_id: &'a str,
    provider_kind: &'a ProviderKind,
    provider_model: &'a str,
    budget_reservation_id: AiBudgetReservationId,
}

impl<'a> LiveStreamPersistence<'a> {
    pub(super) fn new(
        executor: &AiProviderCallExecutor,
        scope: &'a AiScope,
        correlation_id: &'a str,
        provider_kind: &'a ProviderKind,
        provider_model: &'a str,
        budget_reservation_id: AiBudgetReservationId,
    ) -> Self {
        Self {
            live_coalescer: executor
                .live_delta_sink
                .as_ref()
                .map(|_| AiLiveDeltaCoalescer::new(executor.live_delta_limits)),
            activity_coalescer: executor
                .provider_activity_sink
                .as_ref()
                .map(|_| AiProviderActivityCoalescer::new(executor.live_delta_limits)),
            scope,
            correlation_id,
            provider_kind,
            provider_model,
            budget_reservation_id,
        }
    }

    pub(super) fn is_enabled(&self) -> bool {
        self.live_coalescer.is_some() || self.activity_coalescer.is_some()
    }

    pub(super) async fn flush_due(
        &mut self,
        executor: &AiProviderCallExecutor,
        active_lease: &AiRunLease,
        provider_response_id: Option<&str>,
    ) -> Result<(), AiError> {
        if let Some(coalescer) = self.live_coalescer.as_mut() {
            let batches = coalescer.flush_due(Instant::now())?;
            heap_future(|| {
                executor.persist_live_batches(
                    active_lease,
                    self.scope,
                    self.correlation_id,
                    self.provider_kind,
                    self.provider_model,
                    provider_response_id,
                    self.budget_reservation_id,
                    &batches,
                )
            })
            .await?;
        }
        if let Some(coalescer) = self.activity_coalescer.as_mut() {
            let activities = coalescer.flush_due(Instant::now())?;
            heap_future(|| {
                executor.persist_provider_activities(
                    active_lease,
                    self.scope,
                    self.correlation_id,
                    self.provider_kind,
                    self.provider_model,
                    provider_response_id,
                    self.budget_reservation_id,
                    &activities,
                )
            })
            .await?;
        }
        Ok(())
    }

    pub(super) async fn push_event(
        &mut self,
        executor: &AiProviderCallExecutor,
        lease_state: &Mutex<AiRunLease>,
        event: &ProviderEvent,
        provider_response_id: Option<&str>,
    ) -> Result<(), AiError> {
        if let Some(coalescer) = self.live_coalescer.as_mut() {
            let batches = coalescer.push_event(event, Instant::now())?;
            let active_lease = lease_state.lock().await.clone();
            heap_future(|| {
                executor.persist_live_batches(
                    &active_lease,
                    self.scope,
                    self.correlation_id,
                    self.provider_kind,
                    self.provider_model,
                    provider_response_id,
                    self.budget_reservation_id,
                    &batches,
                )
            })
            .await?;
        }
        if let Some(coalescer) = self.activity_coalescer.as_mut() {
            let activities = coalescer.push_event(event, Instant::now())?;
            let active_lease = lease_state.lock().await.clone();
            heap_future(|| {
                executor.persist_provider_activities(
                    &active_lease,
                    self.scope,
                    self.correlation_id,
                    self.provider_kind,
                    self.provider_model,
                    provider_response_id,
                    self.budget_reservation_id,
                    &activities,
                )
            })
            .await?;
        }
        Ok(())
    }

    pub(super) async fn flush_all(
        &mut self,
        executor: &AiProviderCallExecutor,
        lease_state: &Mutex<AiRunLease>,
        provider_response_id: Option<&str>,
    ) -> Result<(), AiError> {
        if let Some(coalescer) = self.live_coalescer.as_mut() {
            let batches = coalescer.flush_all()?;
            let active_lease = lease_state.lock().await.clone();
            heap_future(|| {
                executor.persist_live_batches(
                    &active_lease,
                    self.scope,
                    self.correlation_id,
                    self.provider_kind,
                    self.provider_model,
                    provider_response_id,
                    self.budget_reservation_id,
                    &batches,
                )
            })
            .await?;
        }
        if let Some(coalescer) = self.activity_coalescer.as_mut() {
            let activities = coalescer.flush_all()?;
            let active_lease = lease_state.lock().await.clone();
            heap_future(|| {
                executor.persist_provider_activities(
                    &active_lease,
                    self.scope,
                    self.correlation_id,
                    self.provider_kind,
                    self.provider_model,
                    provider_response_id,
                    self.budget_reservation_id,
                    &activities,
                )
            })
            .await?;
        }
        Ok(())
    }
}

impl AiProviderCallExecutor {
    #[allow(clippy::too_many_arguments)]
    async fn persist_live_batches(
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
    async fn persist_provider_activities(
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
