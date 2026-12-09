//! Transactional state transitions for approved run claims and elapsed approval expiry.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::orm_runs::fencing::{exact_state, lease_from_record};
use crate::orm_runs::types::AiApprovedRunClaim;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiAuditEventRecord, AiRunAttemptRecord,
    AiRunRecord, AiRunStepRecord, AiRunStepRecordWhereInput, AiToolCallRecord,
    AiToolCallRecordWhereInput, CreateAiAuditEventRecordInput, CreateAiRunAttemptRecordInput,
    UpdateAiApprovalRecordInput, UpdateAiRunRecordInput, UpdateAiRunStepRecordInput,
    UpdateAiToolCallRecordInput,
};
use crate::{AiApprovalId, AiOrmBackend, AiRunState, AiToolCallId};

/// Atomically expires an approved row whose expiry timestamp has elapsed and writes an audit event.
pub(super) async fn expire_elapsed_approval(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    approval: AiApprovalRecord,
    worker_id: &str,
) -> Result<(), OrmPublicError> {
    let expired = tx
        .compare_and_swap::<AiApprovalRecord>(
            &approval.id,
            approval.row_version,
            AiApprovalRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some("approved".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiApprovalRecordInput {
                state: Some("expired".to_owned()),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(expired, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: worker_id.to_owned(),
        action: "ai.approval.expired".to_owned(),
        resource_kind: "ai_approval".to_owned(),
        resource_reference: approval.id.to_string(),
        outcome: "denied".to_owned(),
        reason_code: "approval_expired_before_handoff".to_owned(),
        correlation_id: approval.id.to_string(),
        causation_id: Some(approval.tool_call_id.to_string()),
        policy_version: Some(approval.policy_version),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}

/// Atomically claims one validated approved wait graph and returns the fenced run claim.
#[allow(
    clippy::too_many_arguments,
    reason = "keeps all transactional handoff inputs explicit without intermediate wrapper noise"
)]
pub(super) async fn commit_approved_claim(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    approval: AiApprovalRecord,
    call: AiToolCallRecord,
    run: AiRunRecord,
    parked_wait: bool,
    epoch: Uuid,
    worker_id: &str,
    now: OffsetDateTime,
    lease_ttl: Duration,
) -> Result<AiApprovedRunClaim, OrmPublicError> {
    let expiry = now
        .checked_add(lease_ttl)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let resumed_attempt = if parked_wait {
        Some(create_resumed_attempt_and_refence(tx, &call, &run, worker_id, now).await?)
    } else {
        None
    };
    let approval_update = tx
        .compare_and_swap::<AiApprovalRecord>(
            &approval.id,
            approval.row_version,
            AiApprovalRecordWhereInput::default(),
            UpdateAiApprovalRecordInput {
                state: Some("resume_claimed".to_owned()),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(approval_update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let outcome = tx
        .compare_and_swap::<AiRunRecord>(
            &run.id,
            run.row_version,
            exact_state(AiRunState::WaitingApproval.as_str()),
            UpdateAiRunRecordInput {
                recovery_examined_at: (run.recovery_examined_at != 0).then_some(0),
                state: Some(AiRunState::WaitingTool.as_str().to_owned()),
                attempt_id: resumed_attempt.map(|(attempt_id, _)| Some(attempt_id)),
                lease_generation: resumed_attempt.map(|(_, generation)| generation),
                lease_owner: Some(Some(worker_id.to_owned())),
                recovery_epoch_id: Some(Some(epoch)),
                lease_expires_at: Some(Some(expiry.unix_timestamp())),
                lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                error_code: Some(Some("approval_resume_claimed".to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    let updated = match outcome {
        ConditionalUpdateOutcome::Updated(updated) => updated,
        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    };
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: worker_id.to_owned(),
        action: "ai.run.approval_resume_claimed".to_owned(),
        resource_kind: "ai_run".to_owned(),
        resource_reference: run.id.to_string(),
        outcome: "allowed".to_owned(),
        reason_code: "approved_wait_handoff".to_owned(),
        correlation_id: approval.id.to_string(),
        causation_id: Some(call.id.to_string()),
        policy_version: Some(approval.policy_version),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(AiApprovedRunClaim {
        approval_id: AiApprovalId(approval.id),
        tool_call_id: AiToolCallId(call.id),
        lease: lease_from_record(&updated)?,
    })
}

async fn create_resumed_attempt_and_refence(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    call: &AiToolCallRecord,
    run: &AiRunRecord,
    worker_id: &str,
    now: OffsetDateTime,
) -> Result<(Uuid, i64), OrmPublicError> {
    let generation = run
        .lease_generation
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let attempt = tx
        .insert::<AiRunAttemptRecord>(CreateAiRunAttemptRecordInput {
            run_id: run.id,
            lease_generation: generation,
            worker_id: worker_id.to_owned(),
            claimed_at: now.unix_timestamp(),
            finished_at: None,
            provider_response_id: None,
            outcome_code: None,
        })
        .await
        .map_err(OrmPublicError::from)?;
    let call_update = tx
        .compare_and_swap::<AiToolCallRecord>(
            &call.id,
            call.row_version,
            AiToolCallRecordWhereInput::default(),
            UpdateAiToolCallRecordInput {
                lease_generation: Some(generation),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(call_update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let step = tx
        .find_by_id::<AiRunStepRecord>(&call.id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if step.run_id != run.id
        || step.lease_generation != run.lease_generation
        || step.state != "running"
        || step.finished_at.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let step_update = tx
        .compare_and_swap::<AiRunStepRecord>(
            &step.id,
            step.row_version,
            AiRunStepRecordWhereInput::default(),
            UpdateAiRunStepRecordInput {
                lease_generation: Some(generation),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(step_update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok((attempt.id, generation))
}
