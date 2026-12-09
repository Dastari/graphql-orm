//! Provider-session cleanup initiation and shared cleanup-required transitions.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use super::super::audit::{append_audit, append_provider_session_disclosure};
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::validation::{
    load_single_session_binding, validate_binding_record, validate_claim_record_without_run,
    validate_reason_code,
};
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::{AiError, AiProviderSessionClaim, AiProviderSessionState, AiRunLease};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn require_cleanup_inner(
        &self,
        claim: &AiProviderSessionClaim,
        reason_code: &str,
    ) -> Result<(), AiError> {
        validate_reason_code(reason_code)?;
        let now = canonical_second(self.clock.now());
        let claim = claim.clone();
        let reason_code = reason_code.to_owned();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let binding = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&claim.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_claim_record_without_run(&binding, &claim)?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            binding.row_version,
                            AiProviderSessionBindingRecordWhereInput::default(),
                            cleanup_required_update(reason_code.clone(), claim.run_id.0),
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
                        claim.run_id.0,
                        now,
                    )
                    .await?;
                    append_provider_session_disclosure(
                        tx,
                        crate::orm_runs::PROVIDER_SESSION_RESET_EVENT,
                        binding.session_id,
                        binding.id,
                        &reason_code,
                        Some(claim.run_id.0),
                        now,
                    )
                    .await
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(in crate::orm_provider_session) async fn require_cleanup_for_run_inner(
        &self,
        lease: &AiRunLease,
        reason_code: &str,
    ) -> Result<(), AiError> {
        validate_reason_code(reason_code)?;
        let now = canonical_second(self.clock.now());
        let lease = lease.clone();
        let reason_code = reason_code.to_owned();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let binding = load_single_session_binding(tx, lease.session_id().0).await?;
                    validate_binding_record(&binding)?;
                    if binding.state != AiProviderSessionState::Claimed.as_str()
                        || binding.claimed_run_id != Some(lease.run_id().0)
                        || binding.claimed_attempt_id != Some(lease.attempt_id())
                        || binding.claimed_run_lease_generation != Some(lease.lease_generation())
                        || binding.claim_owner.as_deref() != Some(lease.worker_id())
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            binding.row_version,
                            AiProviderSessionBindingRecordWhereInput::default(),
                            cleanup_required_update(reason_code.clone(), lease.run_id().0),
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
                        lease.run_id().0,
                        now,
                    )
                    .await?;
                    append_provider_session_disclosure(
                        tx,
                        crate::orm_runs::PROVIDER_SESSION_RESET_EVENT,
                        binding.session_id,
                        binding.id,
                        &reason_code,
                        Some(lease.run_id().0),
                        now,
                    )
                    .await
                })
            })
            .await
            .map_err(map_transaction)
    }
}

pub(in crate::orm_provider_session) fn cleanup_required_update(
    reason_code: String,
    last_run_id: Uuid,
) -> UpdateAiProviderSessionBindingRecordInput {
    UpdateAiProviderSessionBindingRecordInput {
        state: Some(AiProviderSessionState::CleanupRequired.as_str().to_owned()),
        last_run_id: Some(Some(last_run_id)),
        claimed_run_id: Some(None),
        claimed_attempt_id: Some(None),
        claimed_run_lease_generation: Some(None),
        claim_owner: Some(None),
        claim_expires_at: Some(None),
        cleanup_owner: Some(None),
        cleanup_lease_expires_at: Some(None),
        cleanup_next_attempt_at: Some(Some(0)),
        cleanup_reason_code: Some(Some(reason_code)),
        ..Default::default()
    }
}

pub(in crate::orm_provider_session) fn is_pre_dispatch_rebind_cleanup_reason(
    reason_code: &str,
) -> bool {
    matches!(
        reason_code,
        "provider_session_descriptor_changed"
            | "provider_session_transcript_changed"
            | "provider_session_expired"
    )
}
