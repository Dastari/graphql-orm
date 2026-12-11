//! Native approval preparation, blocked calls, and durable receipts.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext, TransactionMode};

use super::start::NativeBlockedCall;
use crate::orm_native_approvals::{
    AiPreparedNativeApproval, PreparedNativeApprovalCandidate, PreparedNativeApprovalReceipt,
    PreparedNativeBlockedReceipt,
};
use crate::orm_runs::fencing::valid_digest;
use crate::orm_runs::{
    AiRunLease, OrmAiRunService, PreparedToolCallStart, canonical_second, exact_state,
    lease_from_record, load_and_validate_active_lease, retry_transaction,
};
use crate::orm_support::{heap_future, map_transaction};
use crate::persistence::{
    AiNativeApprovalCandidateRecord, AiNativeApprovalCandidateRecordWhereInput, AiRunRecord,
    AiToolCallRecord, UpdateAiNativeApprovalCandidateRecordInput, UpdateAiRunRecordInput,
};
use crate::{AiError, AiOrmBackend, AiToolCallId};

impl OrmAiRunService {
    pub(crate) async fn prepare_native_approval(
        &self,
        lease: &AiRunLease,
        mut call: PreparedToolCallStart,
        candidate: PreparedNativeApprovalCandidate,
    ) -> Result<AiPreparedNativeApproval, AiError> {
        if !candidate.valid() || call.risk == "read_only" || call.started_event.is_some() {
            return Err(AiError::InvalidInput(
                "invalid native approval preparation".to_owned(),
            ));
        }
        let tool_call_id = AiToolCallId(call.id);
        let provider_call_id = call.provider_call_id.clone();
        let PreparedNativeApprovalCandidate {
            binding_hash,
            preview_hash,
            protected_preparation,
            prepared_event,
        } = candidate;
        call.started_event = Some(prepared_event);
        let lease = heap_future(|| {
            self.begin_tool_call_inner(
                lease,
                call,
                Some((binding_hash, preview_hash, protected_preparation)),
                None,
            )
        })
        .await?;
        Ok(AiPreparedNativeApproval {
            tool_call_id,
            provider_call_id,
            lease,
        })
    }

    pub(crate) async fn persist_blocked_native_call(
        &self,
        lease: &AiRunLease,
        mut call: PreparedToolCallStart,
        blocked: PreparedNativeBlockedReceipt,
    ) -> Result<AiRunLease, AiError> {
        if call.risk == "read_only"
            || call.started_event.is_some()
            || blocked.candidate_id.0 == call.id
            || !valid_digest(&blocked.disclosure_schema_fingerprint)
            || blocked.receipt.egress_decision_id.is_nil()
            || !valid_digest(&blocked.receipt.receipt_hash)
            || !valid_digest(&blocked.receipt.egress_manifest_hash)
            || !blocked.receipt.protected_receipt.is_object()
            || serde_json::to_vec(&blocked.receipt.protected_receipt)
                .map_or(true, |bytes| bytes.len() > 256 * 1024)
        {
            return Err(AiError::Conflict);
        }
        call.started_event = Some(blocked.event);
        heap_future(|| {
            self.begin_tool_call_inner(
                lease,
                call,
                None,
                Some(NativeBlockedCall {
                    candidate_id: blocked.candidate_id,
                    receipt: blocked.receipt,
                    disclosure_schema_fingerprint: blocked.disclosure_schema_fingerprint,
                }),
            )
        })
        .await
    }

    pub(crate) async fn load_prepared_native_approval(
        &self,
        lease: &AiRunLease,
        id: AiToolCallId,
    ) -> Result<AiNativeApprovalCandidateRecord, AiError> {
        let now = canonical_second(self.clock.now());
        let lease = lease.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let run = load_and_validate_active_lease(tx, &lease, now).await?;
                    if run.state != "running" {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    load_native_candidate(tx, &lease, id).await
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(crate) async fn persist_native_approval_receipt(
        &self,
        lease: &AiRunLease,
        id: AiToolCallId,
        receipt: PreparedNativeApprovalReceipt,
    ) -> Result<AiRunLease, AiError> {
        if receipt.egress_decision_id.is_nil()
            || !valid_digest(&receipt.receipt_hash)
            || !valid_digest(&receipt.egress_manifest_hash)
            || !receipt.protected_receipt.is_object()
            || serde_json::to_vec(&receipt.protected_receipt)
                .map_or(true, |bytes| bytes.len() > 256 * 1024)
        {
            return Err(AiError::InvalidInput(
                "invalid native control receipt".to_owned(),
            ));
        }
        let now = canonical_second(self.clock.now());
        let lease = lease.clone();
        let ttl = self.limits.lease_ttl;
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let receipt = receipt.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = load_and_validate_active_lease(tx, &lease, now).await?;
                        if current.state != "running" {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let candidate = load_native_candidate(tx, &lease, id).await?;
                        if let Some(hash) = candidate.control_receipt_hash {
                            if hash == receipt.receipt_hash
                                && candidate.control_egress_decision_id
                                    == Some(receipt.egress_decision_id)
                                && candidate.control_egress_manifest_hash.as_deref()
                                    == Some(receipt.egress_manifest_hash.as_str())
                                && candidate.protected_control_receipt.as_ref()
                                    == Some(&receipt.protected_receipt)
                            {
                                return lease_from_record(&current);
                            }
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if candidate.protected_control_receipt.is_some()
                            || candidate.control_egress_decision_id.is_some()
                            || candidate.control_egress_manifest_hash.is_some()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiNativeApprovalCandidateRecord>(
                                &candidate.id,
                                candidate.row_version,
                                AiNativeApprovalCandidateRecordWhereInput::default(),
                                UpdateAiNativeApprovalCandidateRecordInput {
                                    protected_control_receipt: Some(Some(
                                        receipt.protected_receipt
                                    )),
                                    control_receipt_hash: Some(Some(receipt.receipt_hash)),
                                    control_egress_decision_id: Some(Some(
                                        receipt.egress_decision_id
                                    )),
                                    control_egress_manifest_hash: Some(Some(
                                        receipt.egress_manifest_hash
                                    )),
                                    ..Default::default()
                                }
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expiry = now
                            .checked_add(ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        match tx
                            .compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state("running"),
                                UpdateAiRunRecordInput {
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?
                        {
                            ConditionalUpdateOutcome::Updated(run) => lease_from_record(&run),
                            _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                        }
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}

pub(in crate::orm_runs) async fn load_native_candidate(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    id: AiToolCallId,
) -> Result<AiNativeApprovalCandidateRecord, OrmPublicError> {
    let candidate = tx
        .find_by_id::<AiNativeApprovalCandidateRecord>(&id.0)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let call = tx
        .find_by_id::<AiToolCallRecord>(&id.0)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    if candidate.run_id != lease.run_id.0
        || candidate.attempt_id != lease.attempt_id
        || candidate.lease_generation != lease.lease_generation
        || candidate.state != "prepared"
        || candidate.protected_preparation.is_none()
        || candidate.payload_purged_at.is_some()
        || candidate.final_approval_id.is_some()
        || candidate.settled_checkpoint_id.is_some()
        || candidate.finalized_at.is_some()
        || call.run_id != lease.run_id.0
        || call.lease_generation != lease.lease_generation
        || call.state != "approval_prepared"
        || call.approval_id.is_some()
        || call.protected_arguments.is_none()
        || call.payload_purged_at.is_some()
        || call.budget_reservation_id != Some(candidate.budget_reservation_id)
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(candidate)
}
