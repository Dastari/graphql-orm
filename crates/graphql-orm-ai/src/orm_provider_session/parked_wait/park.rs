//! Provider-session wait parking transition and source-checkpoint validation.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::audit::append_audit;
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::validation::{
    ai_error_to_orm, descriptor_from_record, validate_active_claim, validate_binding_record,
};
use super::validation::{persisted_wait_identity, validate_native_wait_source};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, load_and_validate_active_lease};
use crate::orm_support::{map_orm, map_transaction, record_scope};
use crate::persistence::{AiRunCheckpointRecord, AiRunCheckpointRecordWhereInput, AiSessionRecord};
use crate::{
    AiError, AiProviderSessionParkedWait, AiProviderSessionState, AiProviderSessionWaitParkRequest,
    AiRunId, AiRunLease, AiRunState, AiSessionId,
};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn park_for_wait_inner(
        &self,
        lease: &AiRunLease,
        request: AiProviderSessionWaitParkRequest,
    ) -> Result<AiProviderSessionParkedWait, AiError> {
        if request.wait.wait_id().is_nil()
            || request.session_id() != lease.session_id()
            || request.run_id() != lease.run_id()
            || request.attempt_id() != lease.attempt_id()
            || request.run_lease_generation() != lease.lease_generation()
            || !crate::valid_sha256(&request.source_checkpoint_fingerprint)
            || !crate::valid_sha256(&request.continuation_fingerprint)
            || !request.has_valid_fingerprint()
        {
            return Err(AiError::Conflict);
        }
        let claim = request.claim.clone();
        if claim.session_id() != lease.session_id()
            || claim.run_id() != lease.run_id()
            || claim.attempt_id() != lease.attempt_id()
            || claim.run_lease_generation() != lease.lease_generation()
        {
            return Err(AiError::Conflict);
        }
        let continuation_fingerprint = request.continuation_fingerprint.clone();
        let wait = request.wait;
        let (current, observed_session, scope) = self.load_owned_active_context(lease).await?;
        self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let lease = lease.clone();
        let record = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let run = load_and_validate_active_lease(tx, &lease, now).await?;
                    if run.state != AiRunState::Running.as_str() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&lease.session_id().0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if session != observed_session || record_scope(&session) != scope {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let binding = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&claim.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_active_claim(&binding, &claim, &lease, now)?;
                    let source_checkpoint_id = run
                        .latest_checkpoint_id
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let checkpoint = tx
                        .query::<AiRunCheckpointRecord>()
                        .filter(AiRunCheckpointRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(source_checkpoint_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_one()
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_native_wait_source(tx, &checkpoint, wait, false).await?;
                    validate_provider_turn_checkpoint(&checkpoint, &binding, &lease, &request)?;
                    let park_generation = binding
                        .park_generation
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let parked_expires_at = binding
                        .claim_expires_at
                        .filter(|expiry| *expiry > now.unix_timestamp())
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            binding.row_version,
                            AiProviderSessionBindingRecordWhereInput {
                                state: Some(StringFilter {
                                    eq: Some(AiProviderSessionState::Claimed.as_str().to_owned()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiProviderSessionBindingRecordInput {
                                state: Some(AiProviderSessionState::ParkedWait.as_str().to_owned()),
                                park_generation: Some(park_generation),
                                parked_wait_kind: Some(Some(wait.kind().as_str().to_owned())),
                                parked_wait_id: Some(Some(wait.wait_id())),
                                parked_source_checkpoint_id: Some(Some(checkpoint.id)),
                                parked_source_checkpoint_fingerprint: Some(Some(
                                    checkpoint.checkpoint_hash.clone(),
                                )),
                                parked_checkpoint_id: Some(None),
                                parked_checkpoint_fingerprint: Some(None),
                                parked_continuation_fingerprint: Some(Some(
                                    continuation_fingerprint.clone(),
                                )),
                                parked_confirmed_at: Some(None),
                                parked_expires_at: Some(Some(parked_expires_at)),
                                parked_reclaimed_at: Some(None),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let ConditionalUpdateOutcome::Updated(updated) = outcome else {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    };
                    append_audit(
                        tx,
                        "ai.provider_session.wait_parked",
                        binding.id,
                        "provider_session_wait_parked_unconfirmed",
                        lease.run_id().0,
                        now,
                    )
                    .await?;
                    Ok(updated)
                })
            })
            .await
            .map_err(map_transaction)?;
        parked_wait_from_record(&record)
    }
}

fn validate_provider_turn_checkpoint(
    checkpoint: &AiRunCheckpointRecord,
    binding: &AiProviderSessionBindingRecord,
    lease: &AiRunLease,
    request: &AiProviderSessionWaitParkRequest,
) -> Result<(), OrmPublicError> {
    if checkpoint.id != request.source_checkpoint_id
        || checkpoint.checkpoint_hash != request.source_checkpoint_fingerprint
        || checkpoint.run_id != lease.run_id().0
        || checkpoint.attempt_id != lease.attempt_id()
        || checkpoint.lease_generation != lease.lease_generation()
        || !matches!(
            checkpoint.checkpoint_kind.as_str(),
            "provider_turn_persisted" | "native_approval_provider_turn_persisted"
        )
        || checkpoint.provider_response_id.is_none()
        || checkpoint.budget_reservation_id.is_none()
        || checkpoint.assistant_message_id.is_some()
        || checkpoint.protected_state.is_none()
        || binding.id != request.binding_id()
        || descriptor_from_record(binding).map_err(ai_error_to_orm)? != *request.descriptor()
        || binding.transcript_fingerprint != request.transcript_fingerprint()
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

fn parked_wait_from_record(
    record: &AiProviderSessionBindingRecord,
) -> Result<AiProviderSessionParkedWait, AiError> {
    validate_binding_record(record).map_err(map_orm)?;
    if record.state != AiProviderSessionState::ParkedWait.as_str() {
        return Err(AiError::Conflict);
    }
    Ok(AiProviderSessionParkedWait {
        binding_id: record.id,
        session_id: AiSessionId(record.session_id),
        source_run_id: AiRunId(record.claimed_run_id.ok_or(AiError::PersistenceFailed)?),
        source_attempt_id: record
            .claimed_attempt_id
            .ok_or(AiError::PersistenceFailed)?,
        source_run_lease_generation: record
            .claimed_run_lease_generation
            .ok_or(AiError::PersistenceFailed)?,
        source_binding_claim_generation: record.claim_generation,
        park_generation: record.park_generation,
        wait: persisted_wait_identity(record).map_err(map_orm)?,
        source_checkpoint_id: record
            .parked_source_checkpoint_id
            .ok_or(AiError::PersistenceFailed)?,
        source_checkpoint_fingerprint: record
            .parked_source_checkpoint_fingerprint
            .clone()
            .ok_or(AiError::PersistenceFailed)?,
        continuation_fingerprint: record
            .parked_continuation_fingerprint
            .clone()
            .ok_or(AiError::PersistenceFailed)?,
        binding_row_version: record.row_version,
    })
}
