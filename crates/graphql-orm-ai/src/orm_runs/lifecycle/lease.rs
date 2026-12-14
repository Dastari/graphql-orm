//! Lease renewal, adoption fencing, and the claimed-to-running transition.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::Duration;
use uuid::Uuid;

use crate::orm_runs::fencing::persisted_state;
use crate::orm_runs::{
    AiRunLease, OrmAiRunService, canonical_second, exact_state, lease_from_record,
    load_and_validate_active_lease, retry_transaction,
};
use crate::orm_support::map_transaction;
use crate::persistence::{AiRunRecord, UpdateAiRunRecordInput};
use crate::{AiError, AiRunState};

impl OrmAiRunService {
    /// Renews a current leased/running claim and returns its new row-version
    /// proof. Classified retryable database transactions use the configured
    /// transaction retry bound; provider requests and tools are never retried.
    ///
    /// # Errors
    ///
    /// Fails closed for an expired, superseded, malformed, non-active, or
    /// otherwise stale fence, and for persistence failures.
    pub async fn heartbeat(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        self.update_active_lease(lease, LeaseUpdate::Heartbeat)
            .await
    }

    pub(crate) async fn verify_adoption_fence(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<(), AiError> {
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let clock = self.clock.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current =
                            load_and_validate_active_lease(tx, &lease, clock.now()).await?;
                        if persisted_state(&current)? != AiRunState::Running
                            || current.cancellation_request_id.is_some()
                            || current.latest_checkpoint_id != Some(checkpoint_id)
                            || current
                                .lease_expires_at
                                .is_none_or(|expires| expires <= clock.now().unix_timestamp())
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    /// Drives `execution` to completion while renewing `lease` at a third of
    /// the lease TTL, and returns its output with the latest lease proof.
    ///
    /// Application tools run outside any transaction and may take up to their
    /// configured execution limit, which can exceed the lease TTL. Without
    /// renewal, lease recovery could close a live attempt mid-tool. A failed
    /// renewal (for example after cancellation) keeps the previous proof; the
    /// later fenced write reports the lost lease as before.
    pub(crate) async fn run_with_lease_heartbeat<T>(
        &self,
        lease: &AiRunLease,
        execution: impl std::future::Future<Output = T>,
    ) -> (T, AiRunLease) {
        let third: Duration = self.limits.lease_ttl / 3;
        let interval = third.max(Duration::SECOND).unsigned_abs();
        let mut current = lease.clone();
        // Boxed so wrapping a large tool future does not grow every caller.
        let mut execution = Box::pin(execution);
        loop {
            tokio::select! {
                output = &mut execution => return (output, current),
                () = tokio::time::sleep(interval) => {
                    if let Ok(renewed) = self.heartbeat(&current).await {
                        current = renewed;
                    }
                }
            }
        }
    }

    /// Transitions a freshly claimed run from `Leased` to `Running`.
    ///
    /// A running run must be treated as externally uncertain after its budget
    /// reservation crosses the provider-transport boundary.
    ///
    /// # Errors
    ///
    /// Fails closed for an expired or stale fence, invalid state, or
    /// persistence failure.
    pub async fn start(&self, lease: &AiRunLease) -> Result<AiRunLease, AiError> {
        self.update_active_lease(lease, LeaseUpdate::Start).await
    }

    async fn update_active_lease(
        &self,
        lease: &AiRunLease,
        update: LeaseUpdate,
    ) -> Result<AiRunLease, AiError> {
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self.update_active_lease_once(lease, update).await {
                Ok(renewed) => return Ok(renewed),
                Err(TransactionError::Retryable(_))
                    if retry < self.limits.maximum_transaction_retries =>
                {
                    // Only the rolled-back fenced state transition repeats.
                    // A small bounded delay lets the competing writer finish.
                    tokio::time::sleep(std::time::Duration::from_millis(5 << retry.min(5))).await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }

    #[allow(
        clippy::result_large_err,
        reason = "lease updates preserve transaction failure classification for the fenced retry path"
    )]
    async fn update_active_lease_once(
        &self,
        lease: &AiRunLease,
        update: LeaseUpdate,
    ) -> Result<AiRunLease, TransactionError> {
        let lease = lease.clone();
        let lease_ttl = self.limits.lease_ttl;
        let clock = self.clock.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    // Lock admission may itself wait. Check the current time
                    // after acquiring it, so contention cannot revive expiry.
                    let now = canonical_second(clock.now());
                    let current = load_and_validate_active_lease(tx, &lease, now).await?;
                    let current_state = persisted_state(&current)?;
                    let next_state = match update {
                        LeaseUpdate::Heartbeat
                            if matches!(
                                current_state,
                                AiRunState::Leased | AiRunState::Running
                            ) =>
                        {
                            current_state
                        }
                        LeaseUpdate::Start if current_state == AiRunState::Leased => {
                            AiRunState::Running
                        }
                        _ => return Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                    };
                    let expiry = now
                        .checked_add(lease_ttl)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    let outcome = tx
                        .compare_and_swap::<AiRunRecord>(
                            &current.id,
                            current.row_version,
                            exact_state(&current.state),
                            UpdateAiRunRecordInput {
                                recovery_examined_at: (current.recovery_examined_at != 0)
                                    .then_some(0),
                                state: Some(next_state.as_str().to_owned()),
                                lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    match outcome {
                        ConditionalUpdateOutcome::Updated(updated) => lease_from_record(&updated),
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            Err(OrmPublicError::new(OrmErrorCode::Conflict))
                        }
                    }
                })
            })
            .await
    }
}

#[derive(Clone, Copy)]
enum LeaseUpdate {
    Heartbeat,
    Start,
}
