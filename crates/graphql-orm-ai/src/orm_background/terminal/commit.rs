//! Transactional terminal state-machine commit for OpenAI background responses.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, MutationContext, TransactionError, TransactionMode,
};
use time::OffsetDateTime;

use crate::AiOrmBackend;
use crate::orm_runs::{
    PreparedProviderOutput, append_terminal_run_event_with_filtering, exact_state,
    recovery_filtering_excluded,
};
use crate::persistence::{
    AiAuditEventRecord, AiBudgetReservationRecord, AiProviderBackgroundSubmissionRecord,
    AiRunAttemptOutcomeRecord, AiRunRecord, CreateAiAuditEventRecordInput,
    CreateAiRunAttemptOutcomeRecordInput, UpdateAiProviderBackgroundSubmissionRecordInput,
    UpdateAiRunRecordInput,
};
use crate::{AiBudgetAmounts, AiRunState, ProviderBackgroundStatus};

use super::super::graph::{
    BackgroundClaimGraph, background_status_value, close_background_recovery,
    exact_background_state, load_background_claim_graph, validate_claim_graph,
    validate_current_reconciliation_claim,
};
use super::super::receipts::{
    close_duplicate_terminal_receipts, commit_matched_terminal_receipt, expected_receipt_kind,
    match_background_receipt,
};
use super::super::types::{
    AiOpenAiBackgroundRetrievalObservation, AiOpenAiBackgroundTerminalOutcome,
    BackgroundSubmissionState, MatchedBackgroundReceipt,
};
use super::output::persist_background_provider_output;
use super::service::OrmAiOpenAiBackgroundTerminalService;
use super::validation::validate_terminal_budget_binding;

impl OrmAiOpenAiBackgroundTerminalService {
    #[allow(
        clippy::result_large_err,
        reason = "terminal result commits preserve the ORM failure for retry and replay classification"
    )]
    pub(super) async fn commit_once(
        &self,
        observation: AiOpenAiBackgroundRetrievalObservation,
        prepared_output: Option<PreparedProviderOutput>,
        actual: AiBudgetAmounts,
        now: OffsetDateTime,
    ) -> Result<AiOpenAiBackgroundTerminalOutcome, TransactionError> {
        let database = self.worker_database.clone();
        let filtering_excluded = recovery_filtering_excluded(&database).await;
        let gate_epoch = self.runtime.start_gate().epoch_id();
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_gate_epoch(tx, gate_epoch).await?;
                    let claim = &observation.claim;
                    let current = tx
                        .find_by_id::<AiProviderBackgroundSubmissionRecord>(&claim.submission_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_current_reconciliation_claim(&current, claim, now)?;
                    let graph = load_background_claim_graph(tx, &current).await?;
                    validate_claim_graph(claim, &graph)?;
                    let matched = match_background_receipt(tx, &current, 64).await?;
                    if matched.as_ref().is_some_and(|receipt| {
                        receipt.provider_event_kind != expected_receipt_kind(observation.status())
                    }) {
                        close_background_recovery(
                            tx,
                            &current,
                            &graph,
                            "provider_terminal_receipt_conflict",
                            now,
                        )
                        .await?;
                        return Ok(AiOpenAiBackgroundTerminalOutcome::RecoveryRequired);
                    }
                    let budget = tx
                        .find_by_id::<AiBudgetReservationRecord>(&claim.budget_reservation_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_terminal_budget_binding(&budget, claim)
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    crate::orm_budget::commit_uncertain_background_budget(
                        tx,
                        &budget,
                        actual,
                        observation
                            .usage()
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
                            .cached_input_tokens(),
                        now,
                    )
                    .await?;
                    commit_background_terminal_graph(
                        tx,
                        &current,
                        &graph,
                        matched.as_ref(),
                        observation.status(),
                        prepared_output,
                        now,
                        filtering_excluded,
                    )
                    .await
                })
            })
            .await
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "internal transactional helper forwards the validated submission graph and filtering evidence"
)]
async fn commit_background_terminal_graph(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
    graph: &BackgroundClaimGraph,
    matched_receipt: Option<&MatchedBackgroundReceipt>,
    status: ProviderBackgroundStatus,
    prepared_output: Option<PreparedProviderOutput>,
    now: OffsetDateTime,
    filtering_excluded: bool,
) -> Result<AiOpenAiBackgroundTerminalOutcome, OrmPublicError> {
    let run = tx
        .find_by_id::<AiRunRecord>(&submission.run_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    if run.state != AiRunState::WaitingProvider.as_str()
        || run.attempt_id != Some(submission.attempt_id)
        || run.lease_generation != submission.lease_generation
        || run.lease_owner.is_some()
        || run.lease_expires_at.is_some()
        || run.lease_heartbeat_at.is_some()
        || run.next_attempt_at.is_some()
        || run.error_code.is_some()
        || run.latest_checkpoint_id.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let (run_state, submission_state, outcome_code, safe_error_code) = match status {
        ProviderBackgroundStatus::Completed => (
            AiRunState::Completed,
            BackgroundSubmissionState::Completed,
            "provider_response_completed",
            None,
        ),
        ProviderBackgroundStatus::Failed => (
            AiRunState::Failed,
            BackgroundSubmissionState::Failed,
            "provider_response_failed",
            Some("provider_response_failed"),
        ),
        ProviderBackgroundStatus::Incomplete => (
            AiRunState::Failed,
            BackgroundSubmissionState::Failed,
            "provider_response_incomplete",
            Some("provider_response_incomplete"),
        ),
        ProviderBackgroundStatus::Cancelled => (
            AiRunState::Cancelled,
            BackgroundSubmissionState::Cancelled,
            "provider_response_cancelled",
            Some("provider_response_cancelled"),
        ),
        ProviderBackgroundStatus::Queued | ProviderBackgroundStatus::InProgress => {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    };
    let message_id = prepared_output.as_ref().map(|output| output.message_id);
    if (status == ProviderBackgroundStatus::Completed) != message_id.is_some() {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if let Some(output) = prepared_output {
        persist_background_provider_output(tx, submission, &run, output, now).await?;
    }
    // A stored background response stays at the provider whatever its
    // terminal status, so it joins the stored-response ledger.
    if submission.provider_store == Some(true)
        && let Some(response_id) = submission.provider_response_id.as_deref()
    {
        crate::orm_session_retention::record_retained_provider_response(
            tx,
            run.session_id,
            &submission.provider_kind,
            &submission.provider_profile_id,
            response_id,
            now.unix_timestamp(),
        )
        .await?;
    }
    let run_update = tx
        .compare_and_swap::<AiRunRecord>(
            &run.id,
            run.row_version,
            exact_state(AiRunState::WaitingProvider.as_str()),
            UpdateAiRunRecordInput {
                state: Some(run_state.as_str().to_owned()),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                next_attempt_at: Some(None),
                error_code: Some(safe_error_code.map(str::to_owned)),
                latest_checkpoint_id: Some(message_id),
                // The answer is recorded on the run row as well, like the
                // answer of a provider turn.
                assistant_output_generation: message_id.map(|_| Some(run.lease_generation)),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(run_update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let submission_update = tx
        .compare_and_swap::<AiProviderBackgroundSubmissionRecord>(
            &submission.id,
            submission.row_version,
            exact_background_state(BackgroundSubmissionState::Reconciling.as_str()),
            UpdateAiProviderBackgroundSubmissionRecordInput {
                provider_status: Some(Some(background_status_value(status).to_owned())),
                state: Some(submission_state.as_str().to_owned()),
                safe_error_code: Some(safe_error_code.map(str::to_owned)),
                reconciliation_owner: Some(None),
                reconciliation_lease_expires_at: Some(None),
                reconciliation_next_attempt_at: Some(None),
                reconciled_at: Some(Some(now.unix_timestamp())),
                terminal_message_id: Some(message_id),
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
    if updated_submission.state != submission_state.as_str()
        || updated_submission.provider_status.as_deref() != Some(background_status_value(status))
        || updated_submission.safe_error_code.as_deref() != safe_error_code
        || updated_submission.reconciled_at != Some(now.unix_timestamp())
        || updated_submission.terminal_message_id != message_id
        || updated_submission.reconciliation_owner.is_some()
        || updated_submission.reconciliation_lease_expires_at.is_some()
        || updated_submission.reconciliation_next_attempt_at.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    if let Some(receipt) = matched_receipt {
        commit_matched_terminal_receipt(tx, submission, receipt, status, now).await?;
    }
    close_duplicate_terminal_receipts(tx, submission, status, now, 64).await?;
    tx.insert::<AiRunAttemptOutcomeRecord>(CreateAiRunAttemptOutcomeRecordInput {
        attempt_id: submission.attempt_id,
        run_id: submission.run_id,
        lease_generation: submission.lease_generation,
        worker_id: graph.attempt_worker_id.clone(),
        final_state: run_state.as_str().to_owned(),
        outcome_code: outcome_code.to_owned(),
        provider_response_id: submission.provider_response_id.clone(),
        finished_at: now.unix_timestamp(),
    })
    .await
    .map_err(OrmPublicError::from)?;
    append_terminal_run_event_with_filtering(
        tx,
        &run,
        run_state,
        Some(outcome_code),
        now,
        filtering_excluded,
    )
    .await?;
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "system".to_owned(),
        actor_subject: submission
            .reconciliation_owner
            .clone()
            .unwrap_or_else(|| "provider-background".to_owned()),
        action: "commit_provider_background_terminal".to_owned(),
        resource_kind: "ai_provider_background_submission".to_owned(),
        resource_reference: submission.id.to_string(),
        outcome: submission_state.as_str().to_owned(),
        reason_code: outcome_code.to_owned(),
        correlation_id: submission.id.to_string(),
        causation_id: Some(submission.run_id.to_string()),
        policy_version: Some("provider-background-reconciliation-v1".to_owned()),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(match status {
        ProviderBackgroundStatus::Completed => AiOpenAiBackgroundTerminalOutcome::Completed {
            message_id: message_id
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?,
        },
        ProviderBackgroundStatus::Failed | ProviderBackgroundStatus::Incomplete => {
            AiOpenAiBackgroundTerminalOutcome::Failed
        }
        ProviderBackgroundStatus::Cancelled => AiOpenAiBackgroundTerminalOutcome::Cancelled,
        ProviderBackgroundStatus::Queued | ProviderBackgroundStatus::InProgress => {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
    })
}
