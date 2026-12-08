//! Active provider-session claim, protected cursor opening, and claim-lease heartbeat.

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
    ai_error_to_orm, claim_from_record, descriptor_from_record, record_scope_from_binding,
    validate_active_claim, validate_binding_record,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, load_and_validate_active_lease};
use crate::orm_support::{map_transaction, record_scope};
use crate::persistence::{AiMessageRecord, AiSessionRecord};
use crate::{
    AiError, AiOpenedProviderSession, AiProviderSessionClaim, AiProviderSessionDescriptor,
    AiProviderSessionState, AiRunLease, AiRunState,
};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn claim_for_run_inner(
        &self,
        lease: &AiRunLease,
        expected: &AiProviderSessionDescriptor,
        expected_transcript_fingerprint: &str,
    ) -> Result<AiProviderSessionClaim, AiError> {
        if !crate::valid_sha256(expected_transcript_fingerprint) {
            return Err(AiError::InvalidInput(
                "invalid provider-session transcript fingerprint".to_owned(),
            ));
        }
        let (current, observed_session, scope) = self.load_owned_active_context(lease).await?;
        self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let claim_expires_at = now
            .checked_add(self.limits.claim_lease_ttl())
            .map(|expiry| expiry.min(lease.lease_expires_at()))
            .filter(|expiry| *expiry > now)
            .ok_or(AiError::Conflict)?;
        let expected = expected.clone();
        let expected_transcript_fingerprint = expected_transcript_fingerprint.to_owned();
        let lease = lease.clone();
        let claim_principal_reference = lease.principal_reference().clone();
        let serialized_principal_reference = serde_json::to_value(&claim_principal_reference)
            .map_err(|_| AiError::PersistenceFailed)?;
        self.database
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
                    let input = tx
                        .find_by_id::<AiMessageRecord>(&lease.input_message_id())
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let records = tx
                        .query::<AiProviderSessionBindingRecord>()
                        .filter(AiProviderSessionBindingRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session.id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if records.len() != 1 {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let binding = &records[0];
                    validate_binding_record(binding)?;
                    if binding.state != AiProviderSessionState::Active.as_str()
                        || descriptor_from_record(binding).map_err(ai_error_to_orm)? != expected
                        || binding.owner_principal_kind != session.owner_principal_kind
                        || binding.owner_subject != session.owner_subject
                        || record_scope_from_binding(binding) != scope
                        || input.session_id != session.id
                        || input.message_role != "user"
                        || input.completion_state != "complete"
                        || input.sequence != session.message_head
                        || binding.through_message_sequence.checked_add(1) != Some(input.sequence)
                        || binding.transcript_fingerprint != expected_transcript_fingerprint
                        || binding.idle_expires_at <= now.unix_timestamp()
                        || binding.absolute_expires_at <= now.unix_timestamp()
                        || binding
                            .provider_expires_at
                            .is_some_and(|expiry| expiry <= now.unix_timestamp())
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let generation = binding
                        .claim_generation
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let principal_rotated =
                        binding.principal_reference != serialized_principal_reference;
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            binding.row_version,
                            AiProviderSessionBindingRecordWhereInput {
                                state: Some(StringFilter {
                                    eq: Some(AiProviderSessionState::Active.as_str().to_owned()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiProviderSessionBindingRecordInput {
                                principal_reference: Some(serialized_principal_reference),
                                state: Some(AiProviderSessionState::Claimed.as_str().to_owned()),
                                claimed_run_id: Some(Some(lease.run_id().0)),
                                claimed_attempt_id: Some(Some(lease.attempt_id())),
                                claimed_run_lease_generation: Some(Some(lease.lease_generation())),
                                claim_owner: Some(Some(lease.worker_id().to_owned())),
                                claim_generation: Some(generation),
                                claim_expires_at: Some(Some(claim_expires_at.unix_timestamp())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let ConditionalUpdateOutcome::Updated(updated) = outcome else {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    };
                    if principal_rotated {
                        append_audit(
                            tx,
                            "ai.provider_session.principal_rotated",
                            updated.id,
                            "provider_session_current_principal_rotated",
                            lease.run_id().0,
                            now,
                        )
                        .await?;
                    }
                    claim_from_record(&updated, &claim_principal_reference).map_err(ai_error_to_orm)
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(in crate::orm_provider_session) async fn open_for_run_inner(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
    ) -> Result<AiOpenedProviderSession, AiError> {
        let (current, session, scope) = self.load_owned_active_context(lease).await?;
        let policy = self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let lease_for_read = lease.clone();
        let claim_for_read = claim.clone();
        let record = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    load_and_validate_active_lease(tx, &lease_for_read, now).await?;
                    let record = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&claim_for_read.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_active_claim(&record, &claim_for_read, &lease_for_read, now)?;
                    Ok(record)
                })
            })
            .await
            .map_err(map_transaction)?;
        if record.session_id != session.id || record_scope_from_binding(&record) != scope {
            return Err(AiError::Conflict);
        }
        let cursor = self.open_cursor(&record, &policy).await?;
        Ok(AiOpenedProviderSession::new(claim.clone(), cursor))
    }

    pub(in crate::orm_provider_session) async fn heartbeat_inner(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
    ) -> Result<AiProviderSessionClaim, AiError> {
        let (current, _session, scope) = self.load_owned_active_context(lease).await?;
        self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let expiry = now
            .checked_add(self.limits.claim_lease_ttl())
            .map(|expiry| expiry.min(lease.lease_expires_at()))
            .filter(|expiry| *expiry > now)
            .ok_or(AiError::Conflict)?;
        let lease = lease.clone();
        let claim_principal_reference = lease.principal_reference().clone();
        let claim = claim.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    load_and_validate_active_lease(tx, &lease, now).await?;
                    let record = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&claim.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_active_claim(&record, &claim, &lease, now)?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &record.id,
                            record.row_version,
                            AiProviderSessionBindingRecordWhereInput::default(),
                            UpdateAiProviderSessionBindingRecordInput {
                                claim_expires_at: Some(Some(expiry.unix_timestamp())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let ConditionalUpdateOutcome::Updated(updated) = outcome else {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    };
                    claim_from_record(&updated, &claim_principal_reference).map_err(ai_error_to_orm)
                })
            })
            .await
            .map_err(map_transaction)
    }
}
