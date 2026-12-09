//! Fenced approval creation and native-approval parking entrypoints.

use graphql_orm::graphql::orm::TransactionMode;

use super::request_commit::commit_approval_request;
use super::request_validation::validate_approval_request;
use crate::orm_runs::fencing::{canonical_second, retry_transaction};
use crate::orm_runs::prepared::PreparedApprovalRequest;
use crate::orm_runs::types::{AiRunLease, OrmAiRunService};
use crate::orm_support::map_transaction;
use crate::{AiError, AiToolCallId};

impl OrmAiRunService {
    pub(crate) async fn request_approval(
        &self,
        lease: &AiRunLease,
        approval: PreparedApprovalRequest,
    ) -> Result<AiRunLease, AiError> {
        self.request_approval_inner(lease, approval, None).await
    }

    pub(crate) async fn request_prepared_native_approval(
        &self,
        lease: &AiRunLease,
        approval: PreparedApprovalRequest,
        candidate_id: AiToolCallId,
    ) -> Result<AiRunLease, AiError> {
        if approval.parked_provider_wait.is_none() {
            return Err(AiError::Conflict);
        }
        crate::orm_support::heap_future(|| {
            self.request_approval_inner(lease, approval, Some(candidate_id))
        })
        .await
    }

    async fn request_approval_inner(
        &self,
        lease: &AiRunLease,
        approval: PreparedApprovalRequest,
        native_candidate_id: Option<AiToolCallId>,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let approval = approval.clone();
            let lease = lease.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let validated = crate::orm_support::heap_future(|| {
                            validate_approval_request(
                                tx,
                                &lease,
                                &approval,
                                native_candidate_id,
                                now,
                            )
                        })
                        .await?;
                        crate::orm_support::heap_future(|| {
                            commit_approval_request(tx, &lease, approval, validated, now, lease_ttl)
                        })
                        .await
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
