//! Quarantine transitions for failed or ambiguous parked-wait handoffs.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::audit::{append_audit, append_provider_session_disclosure};
use super::super::cleanup::cleanup_required_update;
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::validation::{
    ai_error_to_orm, descriptor_from_record, validate_binding_record, validate_reason_code,
};
use super::validation::{persisted_wait_identity, validate_parked_proof};
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::{
    AiError, AiProviderSessionParkedWait, AiProviderSessionState, AiProviderSessionWaitParkRequest,
};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn require_parked_wait_cleanup_inner(
        &self,
        parked: &AiProviderSessionParkedWait,
        reason_code: &str,
    ) -> Result<(), AiError> {
        validate_reason_code(reason_code)?;
        let now = canonical_second(self.clock.now());
        let parked = parked.clone();
        let reason_code = reason_code.to_owned();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let binding = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&parked.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_parked_proof(&binding, &parked)?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            binding.row_version,
                            AiProviderSessionBindingRecordWhereInput {
                                state: Some(StringFilter {
                                    eq: Some(
                                        AiProviderSessionState::ParkedWait.as_str().to_owned(),
                                    ),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            cleanup_required_update(reason_code.clone(), parked.source_run_id.0),
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_audit(
                        tx,
                        "ai.provider_session.cleanup_required",
                        binding.id,
                        &reason_code,
                        parked.source_run_id.0,
                        now,
                    )
                    .await?;
                    append_provider_session_disclosure(
                        tx,
                        crate::orm_runs::PROVIDER_SESSION_RESET_EVENT,
                        binding.session_id,
                        binding.id,
                        &reason_code,
                        Some(parked.source_run_id.0),
                        now,
                    )
                    .await
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(in crate::orm_provider_session) async fn require_wait_handoff_cleanup_inner(
        &self,
        request: &AiProviderSessionWaitParkRequest,
        reason_code: &str,
    ) -> Result<(), AiError> {
        validate_reason_code(reason_code)?;
        if !request.has_valid_fingerprint() {
            return Err(AiError::Conflict);
        }
        let now = canonical_second(self.clock.now());
        let request = request.clone();
        let reason_code = reason_code.to_owned();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let binding = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&request.claim.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_wait_handoff_record(&binding, &request)?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            binding.row_version,
                            AiProviderSessionBindingRecordWhereInput::default(),
                            cleanup_required_update(reason_code.clone(), request.claim.run_id.0),
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_audit(
                        tx,
                        "ai.provider_session.cleanup_required",
                        binding.id,
                        &reason_code,
                        request.claim.run_id.0,
                        now,
                    )
                    .await?;
                    append_provider_session_disclosure(
                        tx,
                        crate::orm_runs::PROVIDER_SESSION_RESET_EVENT,
                        binding.session_id,
                        binding.id,
                        &reason_code,
                        Some(request.claim.run_id.0),
                        now,
                    )
                    .await
                })
            })
            .await
            .map_err(map_transaction)
    }
}

fn validate_wait_handoff_record(
    record: &AiProviderSessionBindingRecord,
    request: &AiProviderSessionWaitParkRequest,
) -> Result<(), OrmPublicError> {
    validate_binding_record(record)?;
    let exact_claim = record.id == request.claim.binding_id
        && record.session_id == request.claim.session_id.0
        && record.claimed_run_id == Some(request.claim.run_id.0)
        && record.claimed_attempt_id == Some(request.claim.attempt_id)
        && record.claimed_run_lease_generation == Some(request.claim.run_lease_generation)
        && record.claim_generation == request.claim.binding_claim_generation
        && record.through_message_sequence == request.claim.through_message_sequence
        && record.transcript_fingerprint == request.claim.transcript_fingerprint
        && descriptor_from_record(record).map_err(ai_error_to_orm)? == request.claim.descriptor;
    let exact_state = if record.state == AiProviderSessionState::Claimed.as_str() {
        record.row_version == request.claim.binding_row_version
    } else if record.state == AiProviderSessionState::ParkedWait.as_str() {
        persisted_wait_identity(record)? == request.wait
            && record.parked_source_checkpoint_id == Some(request.source_checkpoint_id)
            && record.parked_source_checkpoint_fingerprint.as_deref()
                == Some(request.source_checkpoint_fingerprint.as_str())
            && record.parked_continuation_fingerprint.as_deref()
                == Some(request.continuation_fingerprint.as_str())
            && record.parked_confirmed_at.is_none()
    } else {
        false
    };
    if !exact_claim || !exact_state {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}
