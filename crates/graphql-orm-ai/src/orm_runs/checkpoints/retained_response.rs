//! Stored-response ledger recording for provider-retained turn outputs.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::TransactionMode;

use super::super::fencing::{canonical_second, retry_transaction};
use super::super::types::{AiRunLease, OrmAiRunService};
use crate::AiError;
use crate::orm_support::map_transaction;
use crate::persistence::AiRunRecord;

impl OrmAiRunService {
    /// Records a response the provider retains in the stored-response ledger
    /// as soon as the turn returns.
    ///
    /// The response exists at the provider whatever happens to the turn next
    /// (a rule or budget refusal, cancellation, lease loss or a failed write),
    /// so this needs no live lease: it checks only that the result belongs to
    /// the lease's run and session, and that the run belongs to that session.
    /// Recording is idempotent.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when the result's run or session
    /// differs from the lease's, so one run's response is never filed under
    /// another session and deleted with it.
    pub(crate) async fn record_retained_provider_response(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
    ) -> Result<(), AiError> {
        if result.run_id() != lease.run_id || result.session_id() != lease.session_id {
            return Err(AiError::InvalidInput(
                "provider result does not belong to the lease's run".to_owned(),
            ));
        }
        let (Some(profile), Some(response_id)) = (
            result.retained_response_profile(),
            result.provider_response_id().map(str::to_owned),
        ) else {
            return Ok(());
        };
        let provider_kind = result.provider_kind().as_str().to_owned();
        let run_id = lease.run_id.0;
        let session_id = lease.session_id.0;
        let now = canonical_second(self.clock.now()).unix_timestamp();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let profile = profile.clone();
            let response_id = response_id.clone();
            let provider_kind = provider_kind.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let run = tx
                            .find_by_id::<AiRunRecord>(&run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.session_id != session_id {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        crate::orm_session_retention::record_retained_provider_response(
                            tx,
                            session_id,
                            &provider_kind,
                            &profile,
                            &response_id,
                            now,
                        )
                        .await
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
