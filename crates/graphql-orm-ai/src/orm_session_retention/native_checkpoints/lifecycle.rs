//! Attempt-outcome verification and native approval candidate lifecycle checks.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::RetentionContext;
use uuid::Uuid;

use super::super::validation::stamped_by_end_of_attempt;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiApprovalRecord, AiNativeApprovalCandidateRecord, AiRunAttemptOutcomeRecord,
    AiRunAttemptOutcomeRecordWhereInput, AiRunAttemptRecord, AiRunAttemptRecordWhereInput,
    AiRunCheckpointRetentionProjection, AiToolCallRecord,
};

async fn attempt_outcome(
    tx: &mut RetentionContext<'_, AiOrmBackend>,
    checkpoint: &AiRunCheckpointRetentionProjection,
) -> Result<Option<AiRunAttemptOutcomeRecord>, OrmPublicError> {
    let attempts = tx
        .query::<AiRunAttemptRecord>()
        .filter(AiRunAttemptRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(checkpoint.attempt_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let outcomes = tx
        .query::<AiRunAttemptOutcomeRecord>()
        .filter(AiRunAttemptOutcomeRecordWhereInput {
            attempt_id: Some(UuidFilter {
                eq: Some(checkpoint.attempt_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if attempts.len() != 1 || outcomes.len() != 1 {
        return Ok(None);
    }
    let attempt = &attempts[0];
    let outcome = &outcomes[0];
    if attempt.id != checkpoint.attempt_id
        || attempt.run_id != checkpoint.run_id
        || attempt.lease_generation != checkpoint.lease_generation
        || attempt.worker_id.trim().is_empty()
        || attempt.worker_id.len() > 256
        || attempt.worker_id.chars().any(char::is_control)
        || attempt.claimed_at > checkpoint.created_at
        || outcome.attempt_id != attempt.id
        || outcome.run_id != attempt.run_id
        || outcome.lease_generation != attempt.lease_generation
        || outcome.worker_id != attempt.worker_id
        || !stamped_by_end_of_attempt(checkpoint, outcome)
        || outcome.finished_at < attempt.claimed_at
        || outcome.outcome_code.trim().is_empty()
        || outcome.outcome_code.len() > 200
        || outcome.outcome_code.chars().any(char::is_control)
    {
        return Ok(None);
    }
    Ok(outcomes.into_iter().next())
}

pub(super) async fn verify_candidate_lifecycle(
    tx: &mut RetentionContext<'_, AiOrmBackend>,
    source: &AiRunCheckpointRetentionProjection,
    outcome: Option<&AiRunCheckpointRetentionProjection>,
    candidate: &AiNativeApprovalCandidateRecord,
    approval: Option<&AiApprovalRecord>,
    calls: &[AiToolCallRecord],
    session_id: Uuid,
) -> Result<bool, OrmPublicError> {
    let Some(source_attempt) = attempt_outcome(tx, source).await? else {
        return Ok(false);
    };
    let pending = calls.iter().find(|call| call.id == candidate.id);
    let Some(pending) = pending else {
        return Ok(false);
    };
    match candidate.state.as_str() {
        "abandoned" => {
            if candidate.final_approval_id.is_some()
                || candidate.settled_checkpoint_id.is_some()
                || candidate.finalized_at.is_some()
                || pending.approval_id.is_some()
                || pending.state != "cancelled"
                || pending.lease_generation != source.lease_generation
                || outcome.is_some()
                || !matches!(
                    source_attempt.final_state.as_str(),
                    "failed" | "cancelled" | "retry_scheduled"
                )
            {
                return Ok(false);
            }
        }
        "finalized" => {
            let Some(approval) = approval else {
                return Ok(false);
            };
            if candidate.settled_checkpoint_id != Some(source.id)
                || candidate.finalized_at.is_none()
                || source_attempt.final_state != crate::AiRunState::WaitingApproval.as_str()
                || source_attempt.outcome_code != "approval_wait_parked"
                || source_attempt.provider_response_id != source.provider_response_id
                || approval.tool_call_id != candidate.id
                || approval.session_id != session_id
                || approval.binding_hash != candidate.binding_hash
                || approval.action_preview_hash != candidate.preview_hash
                || pending.approval_id != Some(approval.id)
                || approval.argument_hash != pending.argument_hash
                || approval.tool_fingerprint != pending.tool_fingerprint
            {
                return Ok(false);
            }
            if approval.state == "consumed" {
                let Some(outcome) = outcome else {
                    return Ok(false);
                };
                if approval.maximum_uses != 1
                    || approval.consumed_uses != 1
                    || approval.consumed_at.is_none()
                    || approval.decided_at.is_none()
                    || approval.approver_subject.is_none()
                    || source.lease_generation.checked_add(1) != Some(outcome.lease_generation)
                    || outcome.attempt_id == source.attempt_id
                    || outcome.created_at < source.created_at
                    || pending.lease_generation != outcome.lease_generation
                    || pending.authorization_policy_version.as_deref()
                        != Some(approval.policy_version.as_str())
                    || pending.authorization_state_digest.as_deref()
                        != Some(approval.authorization_state_digest.as_str())
                {
                    return Ok(false);
                }
                let Some(terminal) = attempt_outcome(tx, outcome).await? else {
                    return Ok(false);
                };
                // The resumed attempt used the outcome before it ended. If it
                // ended in another wait, that wait has its own checkpoints.
                if !matches!(
                    terminal.final_state.as_str(),
                    "completed"
                        | "failed"
                        | "cancelled"
                        | "retry_scheduled"
                        | "waiting_approval"
                        | "waiting_subscription"
                ) {
                    return Ok(false);
                }
            } else if !matches!(approval.state.as_str(), "denied" | "expired" | "revoked")
                || approval.consumed_uses != 0
                || approval.consumed_at.is_some()
                || outcome.is_some()
                || (pending.lease_generation != source.lease_generation
                    && source.lease_generation.checked_add(1) != Some(pending.lease_generation))
            {
                return Ok(false);
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}
