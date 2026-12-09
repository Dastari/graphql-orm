//! Shared parked-wait identity, proof, native-source, and wait-graph validation helpers.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::MutationContext;
use time::OffsetDateTime;

use super::super::record::AiProviderSessionBindingRecord;
use super::super::validation::{ai_error_to_orm, validate_binding_record};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiNativeApprovalCandidateRecord, AiNativeApprovalCandidateRecordWhereInput,
    AiRunCheckpointRecord, AiRunRecord, AiSubscriptionWaiterRecord, AiToolCallRecord,
};
use crate::{
    AiProviderSessionParkedWait, AiProviderSessionState, AiProviderSessionWaitIdentity,
    AiProviderSessionWaitKind, AiRunState,
};

pub(super) async fn validate_native_wait_source(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    checkpoint: &AiRunCheckpointRecord,
    wait: AiProviderSessionWaitIdentity,
    finalized: bool,
) -> Result<(), OrmPublicError> {
    if checkpoint.checkpoint_kind != "native_approval_provider_turn_persisted" {
        return Ok(());
    }
    if wait.kind() != AiProviderSessionWaitKind::Approval {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let candidate = if finalized {
        let approval = tx
            .find_by_id::<AiApprovalRecord>(&wait.wait_id())
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
        tx.find_by_id::<AiNativeApprovalCandidateRecord>(&approval.tool_call_id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?
    } else {
        let mut candidates = tx
            .query::<AiNativeApprovalCandidateRecord>()
            .filter(AiNativeApprovalCandidateRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(checkpoint.run_id),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    eq: Some("prepared".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(2)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if candidates.len() != 1 {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        candidates.remove(0)
    };
    if candidate.run_id != checkpoint.run_id
        || candidate.attempt_id != checkpoint.attempt_id
        || candidate.lease_generation != checkpoint.lease_generation
        || Some(candidate.budget_reservation_id) != checkpoint.budget_reservation_id
        || candidate.protected_preparation.is_none()
        || candidate.protected_control_receipt.is_none()
        || candidate.control_egress_decision_id.is_none()
        || candidate
            .control_egress_manifest_hash
            .as_deref()
            .is_none_or(|hash| !crate::valid_sha256(hash))
        || candidate.payload_purged_at.is_some()
        || if finalized {
            candidate.state != "finalized"
                || candidate.final_approval_id != Some(wait.wait_id())
                || candidate.settled_checkpoint_id != Some(checkpoint.id)
        } else {
            candidate.state != "prepared"
                || candidate.final_approval_id.is_some()
                || candidate.settled_checkpoint_id.is_some()
        }
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) fn validate_parked_proof(
    record: &AiProviderSessionBindingRecord,
    parked: &AiProviderSessionParkedWait,
) -> Result<(), OrmPublicError> {
    validate_binding_record(record)?;
    if record.id != parked.binding_id
        || record.session_id != parked.session_id.0
        || record.state != AiProviderSessionState::ParkedWait.as_str()
        || record.claimed_run_id != Some(parked.source_run_id.0)
        || record.claimed_attempt_id != Some(parked.source_attempt_id)
        || record.claimed_run_lease_generation != Some(parked.source_run_lease_generation)
        || record.claim_generation != parked.source_binding_claim_generation
        || record.park_generation != parked.park_generation
        || persisted_wait_identity(record)? != parked.wait
        || record.parked_source_checkpoint_id != Some(parked.source_checkpoint_id)
        || record.parked_source_checkpoint_fingerprint.as_deref()
            != Some(parked.source_checkpoint_fingerprint.as_str())
        || record.parked_continuation_fingerprint.as_deref()
            != Some(parked.continuation_fingerprint.as_str())
        || (record.parked_confirmed_at.is_none()
            && record.row_version != parked.binding_row_version)
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) fn persisted_wait_identity(
    record: &AiProviderSessionBindingRecord,
) -> Result<AiProviderSessionWaitIdentity, OrmPublicError> {
    let kind = record
        .parked_wait_kind
        .as_deref()
        .and_then(AiProviderSessionWaitKind::from_persisted)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let wait_id = record
        .parked_wait_id
        .filter(|value| !value.is_nil())
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    AiProviderSessionWaitIdentity::from_parts(kind, wait_id).map_err(ai_error_to_orm)
}

pub(super) async fn validate_wait_confirmation(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    binding: &AiProviderSessionBindingRecord,
    run: &AiRunRecord,
    source_checkpoint: &AiRunCheckpointRecord,
    parked_checkpoint: &AiRunCheckpointRecord,
    wait: AiProviderSessionWaitIdentity,
    now: OffsetDateTime,
) -> Result<i64, OrmPublicError> {
    if run.id
        != binding
            .claimed_run_id
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
        || run.session_id != binding.session_id
        || source_checkpoint.id
            != binding
                .parked_source_checkpoint_id
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
        || parked_checkpoint.id == source_checkpoint.id
        || parked_checkpoint.run_id != run.id
        || parked_checkpoint.provider_response_id != source_checkpoint.provider_response_id
        || parked_checkpoint.budget_reservation_id != source_checkpoint.budget_reservation_id
        || parked_checkpoint.protected_state.is_none()
        || !crate::valid_sha256(&parked_checkpoint.checkpoint_hash)
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    match wait.kind() {
        AiProviderSessionWaitKind::Approval => {
            let approval = tx
                .find_by_id::<AiApprovalRecord>(&wait.wait_id())
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            let call = tx
                .find_by_id::<AiToolCallRecord>(&approval.tool_call_id)
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            let outcome = tx
                .query::<crate::persistence::AiRunAttemptOutcomeRecord>()
                .filter(crate::persistence::AiRunAttemptOutcomeRecordWhereInput {
                    attempt_id: Some(UuidFilter {
                        eq: Some(source_checkpoint.attempt_id),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .internal_limit(1)
                .fetch_one()
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            if run.state != AiRunState::WaitingApproval.as_str()
                || run.attempt_id.is_some()
                || run.lease_owner.is_some()
                || run.lease_expires_at.is_some()
                || run.lease_heartbeat_at.is_some()
                || run.lease_generation != source_checkpoint.lease_generation
                || run.latest_checkpoint_id != Some(parked_checkpoint.id)
                || parked_checkpoint.checkpoint_kind != "approval_wait_parked"
                || parked_checkpoint.attempt_id != source_checkpoint.attempt_id
                || parked_checkpoint.lease_generation != source_checkpoint.lease_generation
                || approval.session_id != run.session_id
                || approval.tool_call_id != call.id
                || !matches!(approval.state.as_str(), "pending" | "approved")
                || approval.consumed_uses != 0
                || approval.consumed_at.is_some()
                || approval.expires_at <= now.unix_timestamp()
                || call.run_id != run.id
                || call.approval_id != Some(approval.id)
                || call.state != ToolCallState::WaitingApproval.as_str()
                || call.lease_generation != source_checkpoint.lease_generation
                || call.provider_response_id != source_checkpoint.provider_response_id
                || call.budget_reservation_id != source_checkpoint.budget_reservation_id
                || outcome.attempt_id != source_checkpoint.attempt_id
                || outcome.run_id != run.id
                || outcome.lease_generation != source_checkpoint.lease_generation
                || outcome.final_state != AiRunState::WaitingApproval.as_str()
                || outcome.outcome_code != "approval_wait_parked"
                || outcome.provider_response_id != source_checkpoint.provider_response_id
            {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            Ok(approval.expires_at)
        }
        AiProviderSessionWaitKind::Subscription => {
            let waiter = tx
                .find_by_id::<AiSubscriptionWaiterRecord>(&wait.wait_id())
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            let call = tx
                .find_by_id::<AiToolCallRecord>(&waiter.tool_call_id)
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            if run.state != AiRunState::WaitingSubscription.as_str()
                || run.attempt_id.is_some()
                || run.latest_checkpoint_id != Some(parked_checkpoint.id)
                || parked_checkpoint.checkpoint_kind != "subscription_wait_parked"
                || parked_checkpoint.attempt_id != waiter.source_attempt_id
                || parked_checkpoint.lease_generation != waiter.source_lease_generation
                || waiter.run_id != run.id
                || waiter.session_id != run.session_id
                || waiter.source_attempt_id != source_checkpoint.attempt_id
                || waiter.source_lease_generation != source_checkpoint.lease_generation
                || waiter.source_checkpoint_id != source_checkpoint.id
                || waiter.source_checkpoint_fingerprint != source_checkpoint.checkpoint_hash
                || waiter.parked_checkpoint_id != parked_checkpoint.id
                || waiter.parked_checkpoint_fingerprint != parked_checkpoint.checkpoint_hash
                || waiter.state != "waiting"
                || waiter.expires_at <= now.unix_timestamp()
                || call.id != waiter.tool_call_id
                || call.run_id != run.id
                || call.state != "waiting_subscription"
                || call.completed_at.is_some()
            {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            Ok(waiter.expires_at)
        }
    }
}
