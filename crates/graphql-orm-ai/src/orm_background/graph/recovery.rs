//! Durable fail-closed background recovery closure helper.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use time::OffsetDateTime;

use crate::orm_runs::{append_terminal_run_event, exact_state, terminal_event_session};
use crate::persistence::{
    AiAuditEventRecord, AiProviderBackgroundSubmissionRecord, AiRunAttemptOutcomeRecord,
    AiRunRecord, CreateAiAuditEventRecordInput, CreateAiRunAttemptOutcomeRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput, UpdateAiRunRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

use super::super::receipts::close_matched_receipt_recovery;
use super::super::types::BackgroundSubmissionState;
use super::claim_graph::BackgroundClaimGraph;
use super::defect::{submission_invalid, submission_link_missing};
use super::identity::exact_background_state;

pub(in crate::orm_background) async fn close_background_recovery(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
    graph: &BackgroundClaimGraph,
    safe_error_code: &'static str,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let run = tx
        .find_by_id::<AiRunRecord>(&submission.run_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(submission_link_missing)?;
    if run.state != AiRunState::WaitingProvider.as_str()
        || run.attempt_id != Some(submission.attempt_id)
        || run.lease_generation != submission.lease_generation
        || run.lease_owner.is_some()
        || run.lease_expires_at.is_some()
        || run.lease_heartbeat_at.is_some()
        || run.next_attempt_at.is_some()
        || run.error_code.is_some()
    {
        return Err(submission_invalid());
    }
    // The terminal event below refuses the same linkage, but as an error this
    // path could not tell from an operational one.
    terminal_event_session(tx, &run)
        .await?
        .map_err(|error| match error.code {
            OrmErrorCode::NotFound => submission_link_missing(),
            _ => submission_invalid(),
        })?;
    let submission_update = tx
        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
            &submission.id,
            submission.row_version,
            exact_background_state(&submission.state),
            UpdateAiProviderBackgroundSubmissionRecordInput {
                state: Some(
                    BackgroundSubmissionState::RecoveryRequired
                        .as_str()
                        .to_owned(),
                ),
                safe_error_code: Some(Some(safe_error_code.to_owned())),
                reconciliation_owner: Some(None),
                reconciliation_lease_expires_at: Some(None),
                reconciliation_next_attempt_at: Some(None),
                reconciliation_examine_after: Some(0),
                reconciliation_failure_kinds: Some(0),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    let updated_submission = match submission_update {
        ConditionalUpdateOutcome::Updated(updated) => updated,
        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    };
    if updated_submission.state != BackgroundSubmissionState::RecoveryRequired.as_str()
        || updated_submission.safe_error_code.as_deref() != Some(safe_error_code)
        || updated_submission.reconciliation_owner.is_some()
        || updated_submission.reconciliation_lease_expires_at.is_some()
        || updated_submission.reconciliation_next_attempt_at.is_some()
        || updated_submission.reconciled_at.is_some()
        || updated_submission.terminal_message_id.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let run_update = tx
        .compare_and_swap::<AiRunRecord>(
            &run.id,
            run.row_version,
            exact_state(AiRunState::WaitingProvider.as_str()),
            UpdateAiRunRecordInput {
                state: Some(AiRunState::RecoveryRequired.as_str().to_owned()),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                next_attempt_at: Some(None),
                error_code: Some(Some(safe_error_code.to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(run_update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    tx.insert::<AiRunAttemptOutcomeRecord>(CreateAiRunAttemptOutcomeRecordInput {
        attempt_id: submission.attempt_id,
        run_id: submission.run_id,
        lease_generation: submission.lease_generation,
        worker_id: graph.attempt_worker_id.clone(),
        final_state: AiRunState::RecoveryRequired.as_str().to_owned(),
        outcome_code: safe_error_code.to_owned(),
        provider_response_id: submission.provider_response_id.clone(),
        finished_at: now.unix_timestamp(),
    })
    .await
    .map_err(OrmPublicError::from)?;
    append_terminal_run_event(
        tx,
        &run,
        AiRunState::RecoveryRequired,
        Some(safe_error_code),
        now,
    )
    .await?;
    close_matched_receipt_recovery(tx, submission, safe_error_code, now).await?;
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "system".to_owned(),
        actor_subject: submission
            .reconciliation_owner
            .clone()
            .unwrap_or_else(|| "provider-background".to_owned()),
        action: "close_provider_background_reconciliation".to_owned(),
        resource_kind: "ai_provider_background_submission".to_owned(),
        resource_reference: submission.id.to_string(),
        outcome: "recovery_required".to_owned(),
        reason_code: safe_error_code.to_owned(),
        correlation_id: submission.id.to_string(),
        causation_id: Some(submission.run_id.to_string()),
        policy_version: Some("provider-background-reconciliation-v1".to_owned()),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
