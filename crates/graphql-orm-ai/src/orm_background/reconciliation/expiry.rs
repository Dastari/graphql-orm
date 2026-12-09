use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter};
use graphql_orm::graphql::orm::{OrderDirection, TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::super::graph::{
    close_background_recovery, load_background_claim_graph, validate_expired_submission,
};
use super::super::types::BackgroundSubmissionState;
use super::service::OrmAiOpenAiBackgroundReconciliationService;
use crate::AiError;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiProviderBackgroundSubmissionRecord, AiProviderBackgroundSubmissionRecordOrderByInput,
    AiProviderBackgroundSubmissionRecordWhereInput,
};

impl OrmAiOpenAiBackgroundReconciliationService {
    /// Atomically closes a bounded batch whose provider-response deadline has
    /// expired.
    ///
    /// The submission and parked run move to `RecoveryRequired`, the original
    /// attempt receives one immutable outcome, and an already matched receipt
    /// is marked recovery-required in the same generated-ORM transaction. The
    /// uncertain budget remains reserved because expiry is not authoritative
    /// usage or provider-absence proof.
    ///
    /// # Errors
    ///
    /// Fails closed for malformed support graphs, conflicting receipt state,
    /// duplicate outcomes, or persistence failure.
    pub async fn close_expired(&self) -> Result<usize, AiError> {
        let now = canonical_second(self.clock.now());
        let filter_time =
            i32::try_from(now.unix_timestamp()).map_err(|_| AiError::PersistenceFailed)?;
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self.close_expired_once(now, filter_time).await {
                Ok(closed) => return Ok(closed),
                Err(TransactionError::Retryable(_))
                    if retry < self.limits.maximum_transaction_retries =>
                {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }

    #[allow(
        clippy::result_large_err,
        reason = "expiry cleanup preserves the transaction failure so the caller can retry the whole scan and close"
    )]
    async fn close_expired_once(
        &self,
        now: OffsetDateTime,
        filter_time: i32,
    ) -> Result<usize, TransactionError> {
        let database = self.worker_database.clone();
        let limits = self.limits;
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let candidates = tx
                        .query::<AiProviderBackgroundSubmissionRecord>()
                        .filter(AiProviderBackgroundSubmissionRecordWhereInput {
                            state: Some(StringFilter {
                                in_list: Some(vec![
                                    BackgroundSubmissionState::WaitingProvider
                                        .as_str()
                                        .to_owned(),
                                    BackgroundSubmissionState::Reconciling.as_str().to_owned(),
                                ]),
                                ..Default::default()
                            }),
                            reconciliation_deadline: Some(IntFilter {
                                lte: Some(filter_time),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .order_by(AiProviderBackgroundSubmissionRecordOrderByInput {
                            reconciliation_deadline: Some(OrderDirection::Asc),
                            created_at: Some(OrderDirection::Asc),
                            id: Some(OrderDirection::Asc),
                            ..Default::default()
                        })
                        .internal_limit(
                            i64::try_from(limits.maximum_candidate_scan)
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
                        )
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let closed = candidates.len();
                    for current in candidates {
                        validate_expired_submission(&current, now, limits.maximum_retries)?;
                        let graph = load_background_claim_graph(tx, &current).await?;
                        close_background_recovery(
                            tx,
                            &current,
                            &graph,
                            "provider_response_deadline_expired",
                            now,
                        )
                        .await?;
                    }
                    Ok(closed)
                })
            })
            .await
    }
}
