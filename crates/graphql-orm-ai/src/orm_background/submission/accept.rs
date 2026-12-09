use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use crate::orm_runs::{canonical_second, exact_state, load_and_validate_active_lease};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiProviderBackgroundSubmissionRecord,
    AiProviderBackgroundSubmissionRecordWhereInput, AiRunRecord, CreateAiAuditEventRecordInput,
    UpdateAiProviderBackgroundSubmissionRecordInput, UpdateAiRunRecordInput,
};
use crate::{AiError, AiRunLease, AiRunState, ProviderBackgroundSubmission};

use super::super::graph::{valid_provider_status, valid_response_id};
use super::super::types::{AiOpenAiBackgroundSubmission, BackgroundSubmissionState};
use super::service::OrmAiOpenAiBackgroundSubmissionService;
use super::validation::{PreparedBackgroundSubmission, submission_matches};

impl OrmAiOpenAiBackgroundSubmissionService {
    pub(super) async fn accept(
        &self,
        lease: &AiRunLease,
        prepared: PreparedBackgroundSubmission,
        acknowledgement: ProviderBackgroundSubmission,
    ) -> Result<AiOpenAiBackgroundSubmission, AiError> {
        if !valid_response_id(acknowledgement.response_id())
            || !valid_provider_status(acknowledgement.status())
            || acknowledgement.created_at() <= 0
            || acknowledgement.provider_model() != prepared.provider_model
            || acknowledgement.maximum_output_tokens() != prepared.maximum_output_tokens
        {
            return Err(AiError::ProviderFailed);
        }
        let now = canonical_second(self.clock.now());
        let response_window = self
            .reconciliation_windows
            .for_storage(acknowledgement.provider_store())
            .whole_seconds();
        let provider_deadline = acknowledgement
            .created_at()
            .checked_add(response_window)
            .ok_or(AiError::ProviderFailed)?;
        let local_deadline = now
            .unix_timestamp()
            .checked_add(response_window)
            .ok_or(AiError::ProviderFailed)?;
        let reconciliation_deadline = provider_deadline.min(local_deadline);
        if reconciliation_deadline <= now.unix_timestamp() {
            return Err(AiError::ProviderFailed);
        }
        let result_run_id = lease.run_id();
        let result_attempt_id = lease.attempt_id();
        let result_lease_generation = lease.lease_generation();
        let lease = lease.clone();
        let acknowledgement_for_tx = acknowledgement.clone();
        let prepared_for_tx = prepared.clone();
        self.run_service
            .custody_database()
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = load_and_validate_active_lease(tx, &lease, now).await?;
                    if AiRunState::from_persisted(&current.state) != Some(AiRunState::Running) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let submission = tx
                        .find_by_id::<AiProviderBackgroundSubmissionRecord>(
                            &prepared_for_tx.submission_id,
                        )
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if !submission_matches(&submission, &lease, &prepared_for_tx)
                        || BackgroundSubmissionState::from_persisted(&submission.state)
                            != Some(BackgroundSubmissionState::Prepared)
                        || submission.provider_response_id.is_some()
                        || submission.provider_status.is_some()
                        || submission.provider_store.is_some()
                        || submission.provider_created_at.is_some()
                        || submission.submitted_at.is_some()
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
                                provider_response_id: Some(Some(
                                    acknowledgement_for_tx.response_id().to_owned(),
                                )),
                                provider_status: Some(Some(
                                    acknowledgement_for_tx.status().to_owned(),
                                )),
                                provider_store: Some(Some(acknowledgement_for_tx.provider_store())),
                                state: Some(
                                    BackgroundSubmissionState::WaitingProvider
                                        .as_str()
                                        .to_owned(),
                                ),
                                provider_created_at: Some(Some(
                                    acknowledgement_for_tx.created_at(),
                                )),
                                submitted_at: Some(Some(now.unix_timestamp())),
                                reconciliation_next_attempt_at: Some(Some(now.unix_timestamp())),
                                reconciliation_deadline: Some(Some(reconciliation_deadline)),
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
                    if !valid_waiting_submission(&updated_submission) {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    let run_update = tx
                        .compare_and_swap::<AiRunRecord>(
                            &current.id,
                            current.row_version,
                            exact_state(AiRunState::Running.as_str()),
                            UpdateAiRunRecordInput {
                                state: Some(AiRunState::WaitingProvider.as_str().to_owned()),
                                lease_owner: Some(None),
                                lease_expires_at: Some(None),
                                lease_heartbeat_at: Some(None),
                                next_attempt_at: Some(None),
                                error_code: Some(None),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(run_update, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                        actor_principal_kind: "system".to_owned(),
                        actor_subject: "provider-background".to_owned(),
                        action: "accept_provider_background_submission".to_owned(),
                        resource_kind: "ai_provider_background_submission".to_owned(),
                        resource_reference: prepared_for_tx.submission_id.to_string(),
                        outcome: "waiting_provider".to_owned(),
                        reason_code: "provider_acknowledgement_bound".to_owned(),
                        correlation_id: prepared_for_tx.submission_id.to_string(),
                        causation_id: Some(lease.run_id().0.to_string()),
                        policy_version: Some("provider-background-v1".to_owned()),
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    Ok(())
                })
            })
            .await
            .map_err(map_transaction)?;

        Ok(AiOpenAiBackgroundSubmission {
            submission_id: prepared.submission_id,
            run_id: result_run_id,
            attempt_id: result_attempt_id,
            lease_generation: result_lease_generation,
            provider_profile_id: prepared.provider_profile_id,
            provider_model: prepared.provider_model,
            maximum_output_tokens: prepared.maximum_output_tokens,
            provider_store: acknowledgement.provider_store(),
            provider_response_id: acknowledgement.response_id().to_owned(),
            provider_status: acknowledgement.status().to_owned(),
            budget_reservation_id: prepared.budget_reservation_id,
        })
    }
}

fn valid_waiting_submission(submission: &AiProviderBackgroundSubmissionRecord) -> bool {
    let Some(submitted_at) = submission.submitted_at else {
        return false;
    };
    let Some(next_attempt_at) = submission.reconciliation_next_attempt_at else {
        return false;
    };
    let Some(deadline) = submission.reconciliation_deadline else {
        return false;
    };
    BackgroundSubmissionState::from_persisted(&submission.state)
        == Some(BackgroundSubmissionState::WaitingProvider)
        && submission.provider_store.is_some()
        && submission.provider_response_id.is_some()
        && submission.provider_status.is_some()
        && submission.provider_created_at.is_some()
        && submission.safe_error_code.is_none()
        && submission.reconciliation_owner.is_none()
        && submission.reconciliation_generation == 0
        && submission.reconciliation_lease_expires_at.is_none()
        && submission.reconciliation_retry_count == 0
        && submitted_at <= next_attempt_at
        && next_attempt_at < deadline
        && submission.reconciled_at.is_none()
        && submission.retrieval_egress_decision_id.is_none()
        && submission.terminal_message_id.is_none()
}
