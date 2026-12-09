//! Transactional state transitions for approval request persistence and parked-wait proofs.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::request_validation::ValidatedApprovalRequest;
use crate::orm_runs::events::append_attempt_outcome;
use crate::orm_runs::fencing::{exact_state, lease_from_record};
use crate::orm_runs::prepared::{PreparedApprovalProviderWait, PreparedApprovalRequest};
use crate::orm_runs::types::AiRunLease;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiNativeApprovalCandidateRecord, AiNativeApprovalCandidateRecordWhereInput,
    AiRunCheckpointRecord, AiRunRecord, AiRunStepRecord, AiRunStepRecordWhereInput,
    AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput, AiToolCallRecord,
    AiToolCallRecordWhereInput, CreateAiApprovalRecordInput, CreateAiRunCheckpointRecordInput,
    CreateAiSessionEventRecordInput, UpdateAiNativeApprovalCandidateRecordInput,
    UpdateAiRunRecordInput, UpdateAiRunStepRecordInput, UpdateAiSessionRecordInput,
    UpdateAiToolCallRecordInput,
};
use crate::{AiOrmBackend, AiRunState, AiSessionWakeup};

pub(super) async fn commit_approval_request(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    approval: PreparedApprovalRequest,
    validated: ValidatedApprovalRequest,
    now: OffsetDateTime,
    lease_ttl: Duration,
) -> Result<AiRunLease, OrmPublicError> {
    let ValidatedApprovalRequest {
        current,
        session,
        call,
        native_candidate,
        parked_provider_wait,
    } = validated;
    let event_sequence = session
        .stream_head
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let session_update = crate::orm_support::heap_future(|| {
        tx.compare_and_swap::<AiSessionRecord>(
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                stream_head: Some(event_sequence),
                last_activity_at: Some(now.unix_timestamp()),
                ..Default::default()
            },
        )
    })
    .await
    .map_err(OrmPublicError::from)?;
    if !matches!(session_update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    if let Some((candidate, checkpoint_id)) = native_candidate {
        crate::orm_support::heap_future(|| {
            finalize_native_approval_candidate(
                tx,
                lease,
                &current,
                candidate,
                checkpoint_id,
                approval.id,
                now,
            )
        })
        .await?;
    }
    let call_update = crate::orm_support::heap_future(|| {
        tx.compare_and_swap::<AiToolCallRecord>(
            &call.id,
            call.row_version,
            AiToolCallRecordWhereInput::default(),
            UpdateAiToolCallRecordInput {
                approval_id: Some(Some(approval.id)),
                state: Some(ToolCallState::WaitingApproval.as_str().to_owned()),
                ..Default::default()
            },
        )
    })
    .await
    .map_err(OrmPublicError::from)?;
    if !matches!(call_update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let has_parked_provider_wait = parked_provider_wait.is_some();
    let run_update_input = if let Some((parked, _)) = parked_provider_wait.as_ref() {
        UpdateAiRunRecordInput {
            recovery_examined_at: (current.recovery_examined_at != 0).then_some(0),
            state: Some(AiRunState::WaitingApproval.as_str().to_owned()),
            attempt_id: Some(None),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            next_attempt_at: Some(None),
            latest_checkpoint_id: Some(Some(parked.parked_checkpoint_id)),
            error_code: Some(Some("approval_wait_parked".to_owned())),
            ..Default::default()
        }
    } else {
        let expiry = now
            .checked_add(lease_ttl)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        UpdateAiRunRecordInput {
            recovery_examined_at: (current.recovery_examined_at != 0).then_some(0),
            state: Some(AiRunState::WaitingApproval.as_str().to_owned()),
            lease_expires_at: Some(Some(expiry.unix_timestamp())),
            lease_heartbeat_at: Some(Some(now.unix_timestamp())),
            ..Default::default()
        }
    };
    let run_update = crate::orm_support::heap_future(|| {
        tx.compare_and_swap::<AiRunRecord>(
            &current.id,
            current.row_version,
            exact_state(AiRunState::Running.as_str()),
            run_update_input,
        )
    })
    .await
    .map_err(OrmPublicError::from)?;
    let updated_run = match run_update {
        ConditionalUpdateOutcome::Updated(updated) => updated,
        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    };
    crate::orm_support::heap_future(|| {
        tx.insert::<AiApprovalRecord>(CreateAiApprovalRecordInput {
            id: approval.id,
            tool_call_id: approval.tool_call_id,
            session_id: lease.session_id.0,
            principal_subject: approval.principal_subject,
            principal_reference_fingerprint: approval.principal_reference_fingerprint,
            delegated_actor_subject: approval.delegated_actor_subject,
            delegation_reference: approval.delegation_reference,
            argument_hash: approval.argument_hash,
            tool_fingerprint: approval.tool_fingerprint,
            binding_hash: approval.binding_hash,
            execution_target_id: approval.execution_target_id,
            target_schema_fingerprint: approval.target_schema_fingerprint,
            operation_name: approval.operation_name,
            operation_document_hash: approval.operation_document_hash,
            result_projection_fingerprint: approval.result_projection_fingerprint,
            disclosure_schema_fingerprint: approval.disclosure_schema_fingerprint,
            policy_version: approval.policy_version,
            authorization_state_digest: approval.authorization_state_digest,
            protected_resource_bindings: Some(approval.protected_resource_bindings),
            protected_action_preview: Some(approval.protected_action_preview),
            payload_purged_at: None,
            action_preview_hash: approval.action_preview_hash,
            state: "pending".to_owned(),
            recent_mfa_required: approval.recent_mfa_required,
            approver_subject: None,
            expires_at: approval.expires_at,
            decided_at: None,
            maximum_uses: 1,
            consumed_uses: 0,
            consumed_at: None,
        })
    })
    .await
    .map_err(OrmPublicError::from)?;
    if let Some((parked, source)) = parked_provider_wait {
        crate::orm_support::heap_future(|| {
            insert_parked_provider_wait(tx, lease, &current, parked, source, now)
        })
        .await?;
    }
    crate::orm_support::heap_future(|| {
        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
            id: approval.event_id,
            session_id: session.id,
            sequence: event_sequence,
            event_type: "approval_requested".to_owned(),
            run_id: Some(lease.run_id.0),
            causation_id: Some(approval.tool_call_id.to_string()),
            correlation_id: approval.correlation_id,
            protected_payload: approval.protected_event,
        })
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.queue_event(AiSessionWakeup {
        session_id: session.id,
        sequence: event_sequence,
    });
    crate::orm_support::heap_future(|| {
        crate::orm_session_triage::on_pending_approval(tx, &session, now.unix_timestamp())
    })
    .await?;
    if has_parked_provider_wait {
        approval_wait_proof_from_record(lease, &updated_run)
    } else {
        lease_from_record(&updated_run)
    }
}

async fn finalize_native_approval_candidate(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    current: &AiRunRecord,
    candidate: AiNativeApprovalCandidateRecord,
    checkpoint_id: Uuid,
    approval_id: Uuid,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let step = crate::orm_support::heap_future(|| tx.find_by_id::<AiRunStepRecord>(&candidate.id))
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    if step.run_id != current.id
        || step.lease_generation != lease.lease_generation
        || step.state != "approval_prepared"
        || step.finished_at.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    if !matches!(
        crate::orm_support::heap_future(|| tx.compare_and_swap::<AiRunStepRecord>(
            &step.id,
            step.row_version,
            AiRunStepRecordWhereInput::default(),
            UpdateAiRunStepRecordInput {
                state: Some("running".to_owned()),
                ..Default::default()
            }
        ))
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    if !matches!(
        crate::orm_support::heap_future(|| tx.compare_and_swap::<AiNativeApprovalCandidateRecord>(
            &candidate.id,
            candidate.row_version,
            AiNativeApprovalCandidateRecordWhereInput::default(),
            UpdateAiNativeApprovalCandidateRecordInput {
                state: Some("finalized".to_owned()),
                final_approval_id: Some(Some(approval_id)),
                settled_checkpoint_id: Some(Some(checkpoint_id)),
                finalized_at: Some(Some(now.unix_timestamp())),
                ..Default::default()
            }
        ))
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

async fn insert_parked_provider_wait(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    current: &AiRunRecord,
    parked: PreparedApprovalProviderWait,
    source: AiRunCheckpointRecord,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    crate::orm_support::heap_future(|| {
        tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
            id: parked.parked_checkpoint_id,
            run_id: current.id,
            attempt_id: lease.attempt_id,
            lease_generation: lease.lease_generation,
            checkpoint_kind: "approval_wait_parked".to_owned(),
            provider_response_id: parked.provider_response_id.clone(),
            budget_reservation_id: Some(parked.budget_reservation_id),
            assistant_message_id: None,
            protected_state: Some(parked.protected_parked_checkpoint.clone()),
            checkpoint_hash: parked.parked_checkpoint_fingerprint.clone(),
        })
    })
    .await
    .map_err(OrmPublicError::from)?;
    append_attempt_outcome(
        tx,
        lease,
        AiRunState::WaitingApproval,
        "approval_wait_parked".to_owned(),
        source.provider_response_id,
        now,
    )
    .await?;
    Ok(())
}

fn approval_wait_proof_from_record(
    source: &AiRunLease,
    record: &AiRunRecord,
) -> Result<AiRunLease, OrmPublicError> {
    if record.id != source.run_id.0
        || record.session_id != source.session_id.0
        || record.input_message_id != source.input_message_id
        || record.attempt_id.is_some()
        || record.lease_owner.is_some()
        || record.lease_expires_at.is_some()
        || record.lease_heartbeat_at.is_some()
        || record.state != AiRunState::WaitingApproval.as_str()
        || record.latest_checkpoint_id.is_none()
        || record.lease_generation != source.lease_generation
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let mut proof = source.clone();
    proof.row_version = record.row_version;
    proof.state = AiRunState::WaitingApproval;
    proof.latest_checkpoint_id = record.latest_checkpoint_id;
    Ok(proof)
}
