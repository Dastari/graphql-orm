//! Shared durable claim-graph loading, state validation, and recovery closure helpers.

use agql_auth::{PrincipalReference, PrincipalReferenceKind};
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{append_terminal_run_event, exact_state, validate_worker_id};
use crate::persistence::{
    AiAuditEventRecord, AiBudgetReservationRecord, AiEgressEventRecord,
    AiEgressEventRecordWhereInput, AiProviderBackgroundSubmissionRecord,
    AiProviderBackgroundSubmissionRecordWhereInput, AiRunAttemptOutcomeRecord,
    AiRunAttemptOutcomeRecordWhereInput, AiRunAttemptRecord, AiRunAttemptRecordWhereInput,
    AiRunRecord, AiSessionRecord, CreateAiAuditEventRecordInput,
    CreateAiRunAttemptOutcomeRecordInput, UpdateAiProviderBackgroundSubmissionRecordInput,
    UpdateAiRunRecordInput,
};
use crate::sha256::valid_sha256_any_case;
use crate::{AiBudgetReservationId, AiError, AiRunId, AiRunState, AiScope, DataClassification};

use super::receipts::close_matched_receipt_recovery;
use super::types::{
    AiOpenAiBackgroundReconciliationClaim, BackgroundSubmissionState,
    MAXIMUM_STORED_RESPONSE_WINDOW, MAXIMUM_TEMPORARY_RESPONSE_WINDOW, MatchedBackgroundReceipt,
};

pub(super) fn claim_scope(claim: &AiOpenAiBackgroundReconciliationClaim) -> AiScope {
    AiScope {
        kind: claim.scope_kind.clone(),
        id: claim.scope_id.clone(),
        tenant_id: claim.tenant_id.clone(),
    }
}

pub(super) fn validate_claim_graph(
    claim: &AiOpenAiBackgroundReconciliationClaim,
    graph: &BackgroundClaimGraph,
) -> Result<(), OrmPublicError> {
    if graph.principal_reference != claim.principal_reference
        || graph.scope_kind != claim.scope_kind
        || graph.scope_id != claim.scope_id
        || graph.tenant_id != claim.tenant_id
        || graph.original_egress_destination != claim.original_egress_destination
        || graph.original_maximum_classification != claim.original_maximum_classification
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

pub(super) const fn background_status_value(
    status: crate::ProviderBackgroundStatus,
) -> &'static str {
    match status {
        crate::ProviderBackgroundStatus::Queued => "queued",
        crate::ProviderBackgroundStatus::InProgress => "in_progress",
        crate::ProviderBackgroundStatus::Completed => "completed",
        crate::ProviderBackgroundStatus::Failed => "failed",
        crate::ProviderBackgroundStatus::Incomplete => "incomplete",
        crate::ProviderBackgroundStatus::Cancelled => "cancelled",
    }
}

pub(super) struct BackgroundClaimGraph {
    pub(super) principal_reference: PrincipalReference,
    pub(super) attempt_worker_id: String,
    pub(super) scope_kind: String,
    pub(super) scope_id: String,
    pub(super) tenant_id: Option<String>,
    pub(super) original_egress_destination: String,
    pub(super) original_maximum_classification: DataClassification,
}

pub(super) async fn load_background_claim_graph(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
) -> Result<BackgroundClaimGraph, OrmPublicError> {
    let run = tx
        .find_by_id::<AiRunRecord>(&submission.run_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let principal_reference: PrincipalReference =
        serde_json::from_value(run.principal_reference.clone())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let session = tx
        .find_by_id::<AiSessionRecord>(&submission.session_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let attempts = tx
        .query::<AiRunAttemptRecord>()
        .filter(AiRunAttemptRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(submission.attempt_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let [attempt] = attempts.as_slice() else {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    };
    let budget = tx
        .find_by_id::<AiBudgetReservationRecord>(&submission.budget_reservation_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let egress_events = tx
        .query::<AiEgressEventRecord>()
        .filter(AiEgressEventRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(submission.egress_decision_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let [egress] = egress_events.as_slice() else {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    };
    let provider_response_id = submission
        .provider_response_id
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let retrieval_egress = match submission.retrieval_egress_decision_id {
        Some(decision_id) => {
            let events = tx
                .query::<AiEgressEventRecord>()
                .filter(AiEgressEventRecordWhereInput {
                    id: Some(UuidFilter {
                        eq: Some(decision_id),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .internal_limit(2)
                .fetch_all()
                .await
                .map_err(OrmPublicError::from)?;
            let [event] = events.as_slice() else {
                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
            };
            Some(event.clone())
        }
        None => None,
    };
    let outcomes = tx
        .query::<AiRunAttemptOutcomeRecord>()
        .filter(AiRunAttemptOutcomeRecordWhereInput {
            attempt_id: Some(UuidFilter {
                eq: Some(submission.attempt_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(2)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let expected_principal_kind = match &principal_reference.kind {
        PrincipalReferenceKind::UserSession => "user".to_owned(),
        PrincipalReferenceKind::ApiToken { principal_kind } => {
            format!("api_token:{principal_kind}")
        }
    };
    if run.id != submission.run_id
        || run.session_id != submission.session_id
        || run.state != AiRunState::WaitingProvider.as_str()
        || run.attempt_id != Some(submission.attempt_id)
        || run.lease_generation != submission.lease_generation
        || run.lease_owner.is_some()
        || run.lease_expires_at.is_some()
        || run.lease_heartbeat_at.is_some()
        || run.next_attempt_at.is_some()
        || run.error_code.is_some()
        || run.latest_checkpoint_id.is_some()
        || run.row_version < 0
        || session.id != submission.session_id
        || session.state != "active"
        || session.deleted_at.is_some()
        || session.owner_principal_kind != expected_principal_kind
        || session.owner_subject != principal_reference.subject
        || session.scope_kind != budget.scope_kind
        || session.scope_id != budget.scope_id
        || session.tenant_id != budget.tenant_id
        || principal_reference
            .tenant_id
            .as_ref()
            .is_some_and(|tenant_id| session.tenant_id.as_ref() != Some(tenant_id))
        || attempt.id != submission.attempt_id
        || attempt.run_id != submission.run_id
        || attempt.lease_generation != submission.lease_generation
        || validate_worker_id(&attempt.worker_id).is_err()
        || attempt.claimed_at <= 0
        || attempt.finished_at.is_some()
        || attempt.provider_response_id.is_some()
        || attempt.outcome_code.is_some()
        || !outcomes.is_empty()
        || budget.id != submission.budget_reservation_id
        || budget.session_id != submission.session_id
        || budget.run_id != submission.run_id
        || budget.attempt_id != submission.attempt_id
        || budget.lease_generation != submission.lease_generation
        || budget.scope_kind != session.scope_kind
        || budget.scope_id != session.scope_id
        || budget.tenant_id != session.tenant_id
        || budget.principal_kind != session.owner_principal_kind
        || budget.principal_subject != session.owner_subject
        || budget.provider_kind != "openai"
        || budget.provider_model != submission.provider_model
        || budget.reserved_input_tokens < 0
        || budget.reserved_output_tokens < submission.maximum_output_tokens
        || budget.reserved_tool_units != 0
        || budget.reserved_image_units != 0
        || budget.reserved_cost_microunits < 0
        || budget.reserved_runs != 1
        || budget.state != "uncertain"
        || budget.reconciled_at.is_none()
        || budget.actual_input_tokens.is_some()
        || budget.actual_cached_input_tokens.is_some()
        || budget.actual_output_tokens.is_some()
        || budget.actual_tool_units.is_some()
        || budget.actual_image_units.is_some()
        || budget.actual_cost_microunits.is_some()
        || budget.actual_runs.is_some()
        || egress.id != submission.egress_decision_id
        || egress.run_id != Some(submission.run_id)
        || egress.principal_subject != principal_reference.subject
        || egress.scope_kind != session.scope_kind
        || egress.scope_id != session.scope_id
        || egress.manifest_hash != submission.egress_manifest_hash
        || egress.destination.trim().is_empty()
        || egress.capability != "model_inference"
        || egress.outcome != "allow"
        || egress.policy_version.trim().is_empty()
        || egress.estimated_bytes < 0
        || egress.estimated_tokens < 0
        || retrieval_egress.is_some_and(|retrieval| {
            Some(retrieval.id) != submission.retrieval_egress_decision_id
                || retrieval.run_id != Some(submission.run_id)
                || retrieval.principal_subject != principal_reference.subject
                || retrieval.scope_kind != session.scope_kind
                || retrieval.scope_id != session.scope_id
                || retrieval.destination != egress.destination
                || retrieval.capability != "model_inference"
                || retrieval.classification != egress.classification
                || retrieval.outcome != "allow"
                || retrieval.reason_code != "allowed"
                || !valid_sha256_any_case(&retrieval.manifest_hash)
                || retrieval.policy_version.trim().is_empty()
                || u64::try_from(retrieval.estimated_bytes).ok()
                    != Some(provider_response_id.len() as u64)
                || retrieval.estimated_tokens != 0
        })
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let original_maximum_classification = persisted_classification(&egress.classification)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    Ok(BackgroundClaimGraph {
        principal_reference,
        attempt_worker_id: attempt.worker_id.clone(),
        scope_kind: session.scope_kind,
        scope_id: session.scope_id,
        tenant_id: session.tenant_id,
        original_egress_destination: egress.destination.clone(),
        original_maximum_classification,
    })
}

pub(super) fn validate_expired_submission(
    submission: &AiProviderBackgroundSubmissionRecord,
    now: OffsetDateTime,
    maximum_retries: u32,
) -> Result<(), OrmPublicError> {
    let state = BackgroundSubmissionState::from_persisted(&submission.state)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let next_attempt_at = submission
        .reconciliation_next_attempt_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let deadline = submission
        .reconciliation_deadline
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let submitted_at = submission
        .submitted_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_response_id = submission
        .provider_response_id
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_status = submission
        .provider_status
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_store = submission
        .provider_store
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_created_at = submission
        .provider_created_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let maximum_window = if provider_store {
        MAXIMUM_STORED_RESPONSE_WINDOW
    } else {
        MAXIMUM_TEMPORARY_RESPONSE_WINDOW
    };
    let maximum_deadline = provider_created_at
        .min(submitted_at)
        .checked_add(maximum_window.whole_seconds())
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let (submission_key, submission_id) = submission_identity_from_parts(
        submission.run_id,
        submission.attempt_id,
        submission.lease_generation,
        &submission.provider_profile_id,
        &submission.provider_model,
        &submission.request_hash,
        submission.budget_reservation_id,
        &submission.egress_manifest_hash,
    );
    let state_fields_valid = match state {
        BackgroundSubmissionState::WaitingProvider => {
            submission.reconciliation_owner.is_none()
                && submission.reconciliation_lease_expires_at.is_none()
                && submission.retrieval_egress_decision_id.is_none()
        }
        BackgroundSubmissionState::Reconciling => {
            submission.reconciliation_generation > 0
                && submission
                    .reconciliation_owner
                    .as_deref()
                    .is_some_and(|owner| validate_worker_id(owner).is_ok())
                && submission.reconciliation_lease_expires_at == Some(next_attempt_at)
                && next_attempt_at <= deadline
        }
        BackgroundSubmissionState::Prepared
        | BackgroundSubmissionState::Completed
        | BackgroundSubmissionState::Failed
        | BackgroundSubmissionState::Cancelled
        | BackgroundSubmissionState::RecoveryRequired => false,
    };
    if submission.id != submission_id
        || submission.submission_key != submission_key
        || submission.provider_kind != "openai"
        || submission.provider_profile_id.trim().is_empty()
        || submission.provider_profile_id.len() > 200
        || submission.provider_model.trim().is_empty()
        || submission.provider_model.len() > 1_024
        || submission.maximum_output_tokens <= 0
        || !valid_sha256_any_case(&submission.request_hash)
        || !valid_sha256_any_case(&submission.egress_manifest_hash)
        || !valid_response_id(provider_response_id)
        || !valid_provider_status(provider_status)
        || submission.created_at <= 0
        || provider_created_at <= 0
        || submitted_at <= 0
        || submitted_at < submission.created_at
        || next_attempt_at < submitted_at
        || deadline > now.unix_timestamp()
        || deadline <= submitted_at
        || deadline > maximum_deadline
        || submission.safe_error_code.is_some()
        || submission.reconciliation_generation < 0
        || submission.reconciliation_retry_count < 0
        || submission.reconciliation_retry_count > submission.reconciliation_generation
        || u32::try_from(submission.reconciliation_retry_count)
            .map_or(true, |count| count > maximum_retries)
        || submission.reconciled_at.is_some()
        || submission.terminal_message_id.is_some()
        || submission.row_version < 1
        || !state_fields_valid
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(super) fn validate_claimable_submission(
    submission: &AiProviderBackgroundSubmissionRecord,
    now: OffsetDateTime,
    maximum_retries: u32,
) -> Result<(), OrmPublicError> {
    let state = BackgroundSubmissionState::from_persisted(&submission.state)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let next_attempt_at = submission
        .reconciliation_next_attempt_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let deadline = submission
        .reconciliation_deadline
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let submitted_at = submission
        .submitted_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_response_id = submission
        .provider_response_id
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_status = submission
        .provider_status
        .as_deref()
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_store = submission
        .provider_store
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let provider_created_at = submission
        .provider_created_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let maximum_window = if provider_store {
        MAXIMUM_STORED_RESPONSE_WINDOW
    } else {
        MAXIMUM_TEMPORARY_RESPONSE_WINDOW
    };
    let maximum_deadline = provider_created_at
        .min(submitted_at)
        .checked_add(maximum_window.whole_seconds())
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let (submission_key, submission_id) = submission_identity_from_parts(
        submission.run_id,
        submission.attempt_id,
        submission.lease_generation,
        &submission.provider_profile_id,
        &submission.provider_model,
        &submission.request_hash,
        submission.budget_reservation_id,
        &submission.egress_manifest_hash,
    );
    if submission.id != submission_id
        || submission.submission_key != submission_key
        || submission.provider_kind != "openai"
        || submission.provider_profile_id.trim().is_empty()
        || submission.provider_profile_id.len() > 200
        || submission.provider_model.trim().is_empty()
        || submission.provider_model.len() > 1_024
        || submission.maximum_output_tokens <= 0
        || !valid_sha256_any_case(&submission.request_hash)
        || !valid_sha256_any_case(&submission.egress_manifest_hash)
        || !valid_response_id(provider_response_id)
        || !valid_provider_status(provider_status)
        || submission.created_at <= 0
        || provider_created_at <= 0
        || submitted_at <= 0
        || submitted_at < submission.created_at
        || next_attempt_at < submitted_at
        || next_attempt_at > now.unix_timestamp()
        || deadline <= now.unix_timestamp()
        || deadline <= submitted_at
        || deadline > maximum_deadline
        || submission.safe_error_code.is_some()
        || submission.reconciliation_generation < 0
        || submission.reconciliation_retry_count < 0
        || submission.reconciliation_retry_count > submission.reconciliation_generation
        || u32::try_from(submission.reconciliation_retry_count)
            .map_or(true, |count| count > maximum_retries)
        || submission.reconciled_at.is_some()
        || submission.terminal_message_id.is_some()
        || submission.row_version < 1
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    match state {
        BackgroundSubmissionState::WaitingProvider
            if submission.reconciliation_owner.is_none()
                && submission.reconciliation_lease_expires_at.is_none()
                && submission.retrieval_egress_decision_id.is_none()
                && ((submission.reconciliation_generation == 0
                    && submission.reconciliation_retry_count == 0)
                    || (submission.reconciliation_generation > 0
                        && submission.reconciliation_retry_count > 0)) =>
        {
            Ok(())
        }
        BackgroundSubmissionState::Reconciling
            if submission.reconciliation_generation > 0
                && submission
                    .reconciliation_owner
                    .as_deref()
                    .is_some_and(|owner| validate_worker_id(owner).is_ok())
                && submission.reconciliation_lease_expires_at == Some(next_attempt_at)
                && next_attempt_at <= now.unix_timestamp() =>
        {
            Ok(())
        }
        BackgroundSubmissionState::Prepared
        | BackgroundSubmissionState::WaitingProvider
        | BackgroundSubmissionState::Reconciling
        | BackgroundSubmissionState::Completed
        | BackgroundSubmissionState::Failed
        | BackgroundSubmissionState::Cancelled
        | BackgroundSubmissionState::RecoveryRequired => {
            Err(OrmPublicError::new(OrmErrorCode::InternalError))
        }
    }
}

pub(super) fn validate_active_reconciliation_record(
    submission: &AiProviderBackgroundSubmissionRecord,
    worker_id: &str,
    generation: i64,
    retrieval_egress_decision_id: Option<Uuid>,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let expiry = submission
        .reconciliation_lease_expires_at
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if BackgroundSubmissionState::from_persisted(&submission.state)
        != Some(BackgroundSubmissionState::Reconciling)
        || submission.reconciliation_owner.as_deref() != Some(worker_id)
        || submission.reconciliation_generation != generation
        || submission.reconciliation_next_attempt_at != Some(expiry)
        || expiry <= now.unix_timestamp()
        || submission
            .reconciliation_deadline
            .is_none_or(|deadline| expiry > deadline)
        || submission.safe_error_code.is_some()
        || submission.reconciled_at.is_some()
        || submission.retrieval_egress_decision_id != retrieval_egress_decision_id
        || submission.terminal_message_id.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(super) fn validate_current_reconciliation_claim(
    submission: &AiProviderBackgroundSubmissionRecord,
    claim: &AiOpenAiBackgroundReconciliationClaim,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    if submission.id != claim.submission_id
        || submission.submission_key != claim.submission_key
        || submission.session_id != claim.session_id.0
        || submission.run_id != claim.run_id.0
        || submission.attempt_id != claim.attempt_id
        || submission.lease_generation != claim.original_lease_generation
        || submission.provider_profile_id != claim.provider_profile_id
        || submission.provider_model != claim.provider_model
        || u64::try_from(submission.maximum_output_tokens).ok() != Some(claim.maximum_output_tokens)
        || submission.provider_store != Some(claim.provider_store)
        || submission.provider_response_id.as_deref() != Some(claim.provider_response_id.as_str())
        || submission.provider_created_at != Some(claim.provider_created_at)
        || submission.request_hash != claim.request_hash
        || submission.budget_reservation_id != claim.budget_reservation_id.0
        || submission.egress_decision_id != claim.original_egress_decision_id
        || submission.egress_manifest_hash != claim.original_egress_manifest_hash
        || submission.retrieval_egress_decision_id != claim.retrieval_egress_decision_id
        || submission.reconciliation_owner.as_deref() != Some(&claim.worker_id)
        || submission.reconciliation_generation != claim.reconciliation_generation
        || submission.reconciliation_lease_expires_at
            != Some(claim.reconciliation_lease_expires_at.unix_timestamp())
        || submission.reconciliation_next_attempt_at != submission.reconciliation_lease_expires_at
        || submission.reconciliation_retry_count != i64::from(claim.retry_count)
        || submission.reconciliation_deadline
            != Some(claim.reconciliation_deadline.unix_timestamp())
        || submission.row_version != claim.row_version
        || claim.reconciliation_lease_expires_at <= now
        || claim.reconciliation_deadline <= now
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    validate_active_reconciliation_record(
        submission,
        &claim.worker_id,
        claim.reconciliation_generation,
        claim.retrieval_egress_decision_id,
        now,
    )
}

pub(super) fn validate_released_reconciliation_record(
    submission: &AiProviderBackgroundSubmissionRecord,
    generation: i64,
    retry_count: i64,
    eligible_at: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    if BackgroundSubmissionState::from_persisted(&submission.state)
        != Some(BackgroundSubmissionState::WaitingProvider)
        || submission.reconciliation_owner.is_some()
        || submission.reconciliation_generation != generation
        || submission.reconciliation_lease_expires_at.is_some()
        || submission.reconciliation_next_attempt_at != Some(eligible_at.unix_timestamp())
        || submission.reconciliation_retry_count != retry_count
        || submission
            .reconciliation_deadline
            .is_none_or(|deadline| eligible_at.unix_timestamp() >= deadline)
        || submission.safe_error_code.is_some()
        || submission.reconciled_at.is_some()
        || submission.retrieval_egress_decision_id.is_some()
        || submission.terminal_message_id.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    Ok(())
}

pub(super) async fn close_background_recovery(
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
        .ok_or_else(OrmPublicError::not_found)?;
    if run.state != AiRunState::WaitingProvider.as_str()
        || run.attempt_id != Some(submission.attempt_id)
        || run.lease_generation != submission.lease_generation
        || run.lease_owner.is_some()
        || run.lease_expires_at.is_some()
        || run.lease_heartbeat_at.is_some()
        || run.next_attempt_at.is_some()
        || run.error_code.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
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

pub(super) fn claim_from_records(
    submission: &AiProviderBackgroundSubmissionRecord,
    graph: BackgroundClaimGraph,
    matched_receipt: Option<MatchedBackgroundReceipt>,
) -> Result<AiOpenAiBackgroundReconciliationClaim, AiError> {
    Ok(AiOpenAiBackgroundReconciliationClaim {
        submission_id: submission.id,
        submission_key: submission.submission_key.clone(),
        session_id: crate::AiSessionId(submission.session_id),
        run_id: AiRunId(submission.run_id),
        attempt_id: submission.attempt_id,
        original_lease_generation: submission.lease_generation,
        principal_reference: graph.principal_reference,
        worker_id: submission
            .reconciliation_owner
            .clone()
            .ok_or(AiError::PersistenceFailed)?,
        reconciliation_generation: submission.reconciliation_generation,
        reconciliation_lease_expires_at: submission
            .reconciliation_lease_expires_at
            .and_then(|value| OffsetDateTime::from_unix_timestamp(value).ok())
            .ok_or(AiError::PersistenceFailed)?,
        row_version: submission.row_version,
        retry_count: u32::try_from(submission.reconciliation_retry_count)
            .map_err(|_| AiError::PersistenceFailed)?,
        reconciliation_deadline: submission
            .reconciliation_deadline
            .and_then(|value| OffsetDateTime::from_unix_timestamp(value).ok())
            .ok_or(AiError::PersistenceFailed)?,
        provider_profile_id: submission.provider_profile_id.clone(),
        provider_model: submission.provider_model.clone(),
        maximum_output_tokens: u64::try_from(submission.maximum_output_tokens)
            .map_err(|_| AiError::PersistenceFailed)?,
        provider_store: submission
            .provider_store
            .ok_or(AiError::PersistenceFailed)?,
        provider_response_id: submission
            .provider_response_id
            .clone()
            .ok_or(AiError::PersistenceFailed)?,
        provider_created_at: submission
            .provider_created_at
            .ok_or(AiError::PersistenceFailed)?,
        request_hash: submission.request_hash.clone(),
        budget_reservation_id: AiBudgetReservationId(submission.budget_reservation_id),
        original_egress_decision_id: submission.egress_decision_id,
        original_egress_manifest_hash: submission.egress_manifest_hash.clone(),
        original_egress_destination: graph.original_egress_destination,
        original_maximum_classification: graph.original_maximum_classification,
        retrieval_egress_decision_id: submission.retrieval_egress_decision_id,
        scope_kind: graph.scope_kind,
        scope_id: graph.scope_id,
        tenant_id: graph.tenant_id,
        matched_receipt,
    })
}

pub(super) fn exact_background_state(
    state: &str,
) -> AiProviderBackgroundSubmissionRecordWhereInput {
    AiProviderBackgroundSubmissionRecordWhereInput {
        state: Some(StringFilter {
            eq: Some(state.to_owned()),
            ..Default::default()
        }),
        ..Default::default()
    }
}

fn persisted_classification(value: &str) -> Option<DataClassification> {
    match value {
        "public" => Some(DataClassification::Public),
        "internal" => Some(DataClassification::Internal),
        "confidential" => Some(DataClassification::Confidential),
        "restricted" => Some(DataClassification::Restricted),
        "secret" => Some(DataClassification::Secret),
        _ => None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn submission_identity_from_parts(
    run_id: Uuid,
    attempt_id: Uuid,
    lease_generation: i64,
    provider_profile_id: &str,
    provider_model: &str,
    request_hash: &str,
    budget_reservation_id: Uuid,
    egress_manifest_hash: &str,
) -> (String, Uuid) {
    let mut hasher = Sha256::new();
    hasher.update(b"graphql-orm-ai/provider-background-submission/v1\0");
    hasher.update(run_id.as_bytes());
    hasher.update(attempt_id.as_bytes());
    hasher.update(lease_generation.to_be_bytes());
    hasher.update(provider_profile_id.as_bytes());
    hasher.update([0]);
    hasher.update(provider_model.as_bytes());
    hasher.update([0]);
    hasher.update(request_hash.as_bytes());
    hasher.update(budget_reservation_id.as_bytes());
    hasher.update(egress_manifest_hash.as_bytes());
    let digest = hasher.finalize();
    let mut id = [0_u8; 16];
    id.copy_from_slice(&digest[..16]);
    (hex::encode(digest), Uuid::from_bytes(id))
}

pub(super) fn valid_response_id(value: &str) -> bool {
    value.starts_with("resp_")
        && (6..=200).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn valid_provider_status(value: &str) -> bool {
    matches!(
        value,
        "queued" | "in_progress" | "completed" | "failed" | "incomplete" | "cancelled"
    )
}
