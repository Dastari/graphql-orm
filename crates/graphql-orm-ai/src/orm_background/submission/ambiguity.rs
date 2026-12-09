use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use crate::orm_runs::{
    append_attempt_outcome, append_terminal_run_event, canonical_second, exact_state,
    load_and_validate_active_lease,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiProviderBackgroundSubmissionRecord,
    AiProviderBackgroundSubmissionRecordWhereInput, AiRunRecord, CreateAiAuditEventRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput, UpdateAiRunRecordInput,
};
use crate::{AiError, AiRunLease, AiRunState};

use super::super::types::BackgroundSubmissionState;
use super::service::OrmAiOpenAiBackgroundSubmissionService;
use super::validation::{PreparedBackgroundSubmission, submission_matches};

impl OrmAiOpenAiBackgroundSubmissionService {
    pub(super) async fn close_ambiguity(
        &self,
        lease: &AiRunLease,
        prepared: &PreparedBackgroundSubmission,
        safe_error_code: &'static str,
    ) -> Result<(), AiError> {
        let now = canonical_second(self.clock.now());
        let lease = lease.clone();
        let prepared = prepared.clone();
        self.run_service
            .custody_database()
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = load_and_validate_active_lease(tx, &lease, now).await?;
                    if AiRunState::from_persisted(&current.state) != Some(AiRunState::Running) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let submission = tx
                        .find_by_id::<AiProviderBackgroundSubmissionRecord>(&prepared.submission_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if !submission_matches(&submission, &lease, &prepared)
                        || BackgroundSubmissionState::from_persisted(&submission.state)
                            != Some(BackgroundSubmissionState::Prepared)
                        || submission.provider_response_id.is_some()
                        || submission.provider_status.is_some()
                        || submission.provider_store.is_some()
                        || submission.provider_created_at.is_some()
                        || submission.submitted_at.is_some()
                        || submission.safe_error_code.is_some()
                        || submission.reconciliation_owner.is_some()
                        || submission.reconciliation_generation != 0
                        || submission.reconciliation_lease_expires_at.is_some()
                        || submission.reconciliation_next_attempt_at.is_some()
                        || submission.reconciliation_retry_count != 0
                        || submission.reconciliation_deadline.is_some()
                        || submission.reconciled_at.is_some()
                        || submission.retrieval_egress_decision_id.is_some()
                        || submission.terminal_message_id.is_some()
                        || submission.row_version != 0
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let submission_update = tx
                        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
                            &submission.id,
                            submission.row_version,
                            AiProviderBackgroundSubmissionRecordWhereInput::default(),
                            UpdateAiProviderBackgroundSubmissionRecordInput {
                                state: Some(
                                    BackgroundSubmissionState::RecoveryRequired
                                        .as_str()
                                        .to_owned(),
                                ),
                                safe_error_code: Some(Some(safe_error_code.to_owned())),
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
                    if BackgroundSubmissionState::from_persisted(&updated_submission.state)
                        != Some(BackgroundSubmissionState::RecoveryRequired)
                        || updated_submission.safe_error_code.as_deref() != Some(safe_error_code)
                        || !reconciliation_fields_are_empty(&updated_submission)
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    let run_update = tx
                        .compare_and_swap::<AiRunRecord>(
                            &current.id,
                            current.row_version,
                            exact_state(AiRunState::Running.as_str()),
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
                    append_attempt_outcome(
                        tx,
                        &lease,
                        AiRunState::RecoveryRequired,
                        safe_error_code.to_owned(),
                        None,
                        now,
                    )
                    .await?;
                    append_terminal_run_event(
                        tx,
                        &current,
                        AiRunState::RecoveryRequired,
                        Some(safe_error_code),
                        now,
                    )
                    .await?;
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "system".to_owned(),
                        actor_subject: "provider-background".to_owned(),
                        action: "close_provider_background_submission_ambiguity".to_owned(),
                        resource_kind: "ai_provider_background_submission".to_owned(),
                        resource_reference: prepared.submission_id.to_string(),
                        outcome: "recovery_required".to_owned(),
                        reason_code: safe_error_code.to_owned(),
                        correlation_id: prepared.submission_id.to_string(),
                        causation_id: Some(lease.run_id().0.to_string()),
                        policy_version: Some("provider-background-v1".to_owned()),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(())
                })
            })
            .await
            .map_err(map_transaction)
    }
}

fn reconciliation_fields_are_empty(submission: &AiProviderBackgroundSubmissionRecord) -> bool {
    submission.reconciliation_owner.is_none()
        && submission.reconciliation_generation == 0
        && submission.reconciliation_lease_expires_at.is_none()
        && submission.reconciliation_next_attempt_at.is_none()
        && submission.reconciliation_retry_count == 0
        && submission.reconciliation_deadline.is_none()
        && submission.reconciled_at.is_none()
        && submission.retrieval_egress_decision_id.is_none()
        && submission.terminal_message_id.is_none()
}
