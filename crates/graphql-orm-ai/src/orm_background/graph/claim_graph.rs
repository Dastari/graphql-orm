//! Durable claim-graph loading and claim projection helpers.

use agql_auth::{PrincipalReference, PrincipalReferenceKind};
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::MutationContext;
use time::OffsetDateTime;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{session_accepts_terminal_event, validate_worker_id};
use crate::persistence::{
    AiBudgetReservationRecord, AiEgressEventRecord, AiEgressEventRecordWhereInput,
    AiProviderBackgroundSubmissionRecord, AiRunAttemptOutcomeRecord,
    AiRunAttemptOutcomeRecordWhereInput, AiRunAttemptRecord, AiRunAttemptRecordWhereInput,
    AiRunRecord, AiSessionRecord,
};
use crate::sha256::valid_sha256_any_case;
use crate::{AiBudgetReservationId, AiError, AiRunId, AiRunState, AiScope, DataClassification};

use super::super::types::{AiOpenAiBackgroundReconciliationClaim, MatchedBackgroundReceipt};
use super::defect::{submission_invalid, submission_link_missing, submission_session_ended};

pub(in crate::orm_background) fn claim_scope(
    claim: &AiOpenAiBackgroundReconciliationClaim,
) -> AiScope {
    AiScope {
        kind: claim.scope_kind.clone(),
        id: claim.scope_id.clone(),
        tenant_id: claim.tenant_id.clone(),
    }
}

pub(in crate::orm_background) fn validate_claim_graph(
    claim: &AiOpenAiBackgroundReconciliationClaim,
    graph: &BackgroundClaimGraph,
) -> Result<(), OrmPublicError> {
    if graph.principal_reference.as_ref() != Some(&claim.principal_reference)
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

pub(in crate::orm_background) struct BackgroundClaimGraph {
    principal_reference: Option<PrincipalReference>,
    pub(in crate::orm_background) attempt_worker_id: String,
    scope_kind: String,
    scope_id: String,
    tenant_id: Option<String>,
    original_egress_destination: String,
    original_maximum_classification: DataClassification,
}

/// Loads the rows `submission` is bound to and checks every binding.
///
/// The session must be active: neither a claim nor a provider retrieval may
/// work for a session its owner archived or deleted. If that is the only thing
/// wrong, the error is [`submission_session_ended`].
pub(in crate::orm_background) async fn load_background_claim_graph(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
) -> Result<BackgroundClaimGraph, OrmPublicError> {
    let (graph, session_state) = load_graph(tx, submission, false).await?;
    if session_state != "active" {
        return Err(submission_session_ended());
    }
    Ok(graph)
}

/// [`load_background_claim_graph`] for closing `submission` after its
/// deadline, with the same checks except that the session may also be archived
/// or being deleted (and a deleting session may carry an unreadable stored
/// principal reference). Its run must still close: retention keeps the content
/// of a deleted session while one of its runs is open.
pub(in crate::orm_background) async fn load_expired_background_graph(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
) -> Result<BackgroundClaimGraph, OrmPublicError> {
    Ok(load_graph(tx, submission, true).await?.0)
}

/// Takes the only row of a lookup by unique ID.
fn only_row<T>(rows: Vec<T>) -> Result<T, OrmPublicError> {
    let mut rows = rows.into_iter();
    match (rows.next(), rows.next()) {
        (Some(row), None) => Ok(row),
        (None, _) => Err(submission_link_missing()),
        (Some(_), Some(_)) => Err(submission_invalid()),
    }
}

/// The graph of `submission`, and the state of its session: active, archived or
/// deleting. Every other binding is checked.
async fn load_graph(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    submission: &AiProviderBackgroundSubmissionRecord,
    allow_unreadable_deleting_reference: bool,
) -> Result<(BackgroundClaimGraph, String), OrmPublicError> {
    let run = tx
        .find_by_id::<AiRunRecord>(&submission.run_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(submission_link_missing)?;
    let session = tx
        .find_by_id::<AiSessionRecord>(&submission.session_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(submission_link_missing)?;
    let deleting = session.state == "deleting" && session.deleted_at.is_some();
    let principal_reference: Option<PrincipalReference> =
        match serde_json::from_value(run.principal_reference.clone()) {
            Ok(reference) => Some(reference),
            Err(_) if allow_unreadable_deleting_reference && deleting => None,
            Err(_) => return Err(submission_invalid()),
        };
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
    let attempt = only_row(attempts)?;
    let budget = tx
        .find_by_id::<AiBudgetReservationRecord>(&submission.budget_reservation_id)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(submission_link_missing)?;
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
    let egress = only_row(egress_events)?;
    let provider_response_id = submission
        .provider_response_id
        .as_deref()
        .ok_or_else(submission_invalid)?;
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
            Some(only_row(events)?)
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
    let owner_matches_reference = match principal_reference.as_ref() {
        Some(reference) => {
            let expected_principal_kind = match &reference.kind {
                PrincipalReferenceKind::UserSession => "user".to_owned(),
                PrincipalReferenceKind::ApiToken { principal_kind } => {
                    format!("api_token:{principal_kind}")
                }
            };
            session.owner_principal_kind == expected_principal_kind
                && session.owner_subject == reference.subject
                && reference
                    .tenant_id
                    .as_ref()
                    .is_none_or(|tenant_id| session.tenant_id.as_ref() == Some(tenant_id))
        }
        None => allow_unreadable_deleting_reference && deleting,
    };
    let expected_subject = principal_reference
        .as_ref()
        .map_or(session.owner_subject.as_str(), |reference| {
            reference.subject.as_str()
        });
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
        || !session_accepts_terminal_event(&session)
        || !owner_matches_reference
        || session.scope_kind != budget.scope_kind
        || session.scope_id != budget.scope_id
        || session.tenant_id != budget.tenant_id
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
        || egress.principal_subject != expected_subject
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
                || retrieval.principal_subject != expected_subject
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
        return Err(submission_invalid());
    }
    let original_maximum_classification =
        persisted_classification(&egress.classification).ok_or_else(submission_invalid)?;
    let graph = BackgroundClaimGraph {
        principal_reference,
        attempt_worker_id: attempt.worker_id,
        scope_kind: session.scope_kind,
        scope_id: session.scope_id,
        tenant_id: session.tenant_id,
        original_egress_destination: egress.destination,
        original_maximum_classification,
    };
    Ok((graph, session.state))
}

pub(in crate::orm_background) fn claim_from_records(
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
        principal_reference: graph
            .principal_reference
            .ok_or(AiError::PersistenceFailed)?,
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
