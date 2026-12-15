//! The adoption claim compare-and-swap.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use crate::orm_runs::{canonical_second, load_and_validate_active_lease, retry_transaction};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaitAdoptionRecordWhereInput,
    UpdateAiSubscriptionWaitAdoptionRecordInput,
};
use crate::{AiError, AiRunLease};

/// Whether the attempt that holds `lease` may take this outcome.
///
/// A queued outcome is free. One that an earlier attempt took and did not
/// consume is free again: that attempt has lost its lease for good, and only
/// the claiming attempt can consume. The same attempt takes it only once.
pub(super) fn adoption_is_available(
    adoption: &AiSubscriptionWaitAdoptionRecord,
    lease: &AiRunLease,
) -> bool {
    adoption.consumed_at.is_none()
        && match (
            adoption.state.as_str(),
            adoption.claimed_attempt_id,
            adoption.claimed_lease_generation,
        ) {
            ("queued", None, None) => true,
            ("claimed", Some(attempt_id), Some(generation)) => {
                attempt_id != lease.attempt_id() && generation < lease.lease_generation()
            }
            _ => false,
        }
}

impl OrmAiSubscriptionWaitService {
    /// Takes an available outcome for the attempt that holds `lease`.
    pub(super) async fn claim_adoption(
        &self,
        lease: &AiRunLease,
        adoption: &AiSubscriptionWaitAdoptionRecord,
    ) -> Result<(), AiError> {
        let lease = lease.clone();
        let adoption = adoption.clone();
        let now = canonical_second(self.clock.now());
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let adoption = adoption.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        load_and_validate_active_lease(tx, &lease, now).await?;
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaitAdoptionRecord>(
                                &adoption.id,
                                adoption.row_version,
                                AiSubscriptionWaitAdoptionRecordWhereInput {
                                    state: Some(StringFilter {
                                        eq: Some(adoption.state.clone()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                UpdateAiSubscriptionWaitAdoptionRecordInput {
                                    state: Some("claimed".to_owned()),
                                    claimed_attempt_id: Some(Some(lease.attempt_id())),
                                    claimed_lease_generation: Some(Some(lease.lease_generation())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
