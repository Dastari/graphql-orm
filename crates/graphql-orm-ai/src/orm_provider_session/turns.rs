//! Provider-session turn commit and interrupted-turn settlement.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext, TransactionMode};

use super::audit::append_audit;
use super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::service::OrmAiProviderSessionService;
use super::validation::{
    binding_view, load_single_session_binding, record_scope_from_binding, validate_active_claim,
    validate_binding_record,
};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{
    DEFAULT_TRANSACTION_RETRIES, canonical_second, load_and_validate_active_lease,
    retry_transaction, visible_provider_reservation_open,
};
use crate::orm_support::{map_transaction, principal_identity, record_scope};
use crate::persistence::{
    AiMessageRecord, AiMessageRecordWhereInput, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput, AiRunRecord, AiSessionRecord, AiToolCallRecord,
    AiToolCallRecordWhereInput,
};
use crate::{
    AiError, AiProviderSessionBindingView, AiProviderSessionClaim, AiProviderSessionCommit,
    AiProviderSessionState, AiRunId, AiRunLease, AiRunState, AiSessionId,
};

impl OrmAiProviderSessionService {
    pub(super) async fn commit_turn_inner(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
        commit: AiProviderSessionCommit,
    ) -> Result<AiProviderSessionBindingView, AiError> {
        let (current, observed_session, scope) = self.load_owned_active_context(lease).await?;
        self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let idle_expires_at = now
            .checked_add(self.limits.idle_ttl())
            .ok_or(AiError::PersistenceFailed)?;
        let lease = lease.clone();
        let claim = claim.clone();
        let record = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let run = load_and_validate_completed_run(tx, &lease).await?;
                    let binding = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&claim.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_active_claim(&binding, &claim, &lease, now)?;
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&lease.session_id().0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let message = tx
                        .find_by_id::<AiMessageRecord>(&commit.assistant_message_id())
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let checkpoint_id = run
                        .latest_checkpoint_id
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let checkpoint = tx
                        .query::<AiRunCheckpointRecord>()
                        .filter(AiRunCheckpointRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(checkpoint_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_one()
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    if session != observed_session
                        || message.session_id != session.id
                        || message.run_id != Some(lease.run_id().0)
                        || message.message_role != "assistant"
                        || message.completion_state != "complete"
                        || message.finalized_at.is_none()
                        || message.protected_preview.is_none()
                        || message.sequence != session.message_head
                        || message.sequence != commit.through_message_sequence()
                        || message.sequence <= binding.through_message_sequence
                        || checkpoint.run_id != lease.run_id().0
                        || checkpoint.attempt_id != lease.attempt_id()
                        || checkpoint.lease_generation != lease.lease_generation()
                        || checkpoint.checkpoint_kind != "assistant_output_persisted"
                        || checkpoint.assistant_message_id != Some(message.id)
                        || checkpoint.protected_state.is_some()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let bounded_idle_expiry = idle_expires_at
                        .unix_timestamp()
                        .min(binding.absolute_expires_at)
                        .min(binding.provider_expires_at.unwrap_or(i64::MAX));
                    if bounded_idle_expiry <= now.unix_timestamp() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            binding.row_version,
                            AiProviderSessionBindingRecordWhereInput::default(),
                            UpdateAiProviderSessionBindingRecordInput {
                                through_message_sequence: Some(commit.through_message_sequence()),
                                transcript_fingerprint: Some(
                                    commit.transcript_fingerprint().to_owned(),
                                ),
                                last_run_id: Some(Some(lease.run_id().0)),
                                last_assistant_message_id: Some(Some(message.id)),
                                state: Some(AiProviderSessionState::Active.as_str().to_owned()),
                                claimed_run_id: Some(None),
                                claimed_attempt_id: Some(None),
                                claimed_run_lease_generation: Some(None),
                                claim_owner: Some(None),
                                claim_expires_at: Some(None),
                                idle_expires_at: Some(bounded_idle_expiry),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    match outcome {
                        ConditionalUpdateOutcome::Updated(updated) => Ok(updated),
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            Err(OrmPublicError::new(OrmErrorCode::Conflict))
                        }
                    }
                })
            })
            .await
            .map_err(map_transaction)?;
        binding_view(&record)
    }

    pub(super) async fn settle_interrupted_turn_inner(
        &self,
        lease: &AiRunLease,
        settlement: crate::AiRunInterruptSettlement,
    ) -> Result<AiProviderSessionBindingView, AiError> {
        // The caller's settlement is necessary, never sufficient: every
        // condition below is re-proven from committed rows inside the
        // transaction that keeps the binding.
        if !settlement.retains_thread() {
            return Err(AiError::Conflict);
        }
        let (current, observed_session, scope) = self.load_owned_active_context(lease).await?;
        self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let idle_expires_at = now
            .checked_add(self.limits.idle_ttl())
            .ok_or(AiError::PersistenceFailed)?;
        let lease = lease.clone();
        let record = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let _run = load_and_validate_interrupted_run(tx, &lease).await?;
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&lease.session_id().0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if session != observed_session {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let input = tx
                        .find_by_id::<AiMessageRecord>(&lease.input_message_id())
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    if input.session_id != session.id
                        || input.message_role != "user"
                        || input.completion_state != "complete"
                        || input.sequence <= 0
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    if !run_persisted_no_output(tx, lease.run_id()).await? {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let binding = load_single_session_binding(tx, session.id).await?;
                    validate_binding_record(&binding)?;
                    if binding.owner_principal_kind != session.owner_principal_kind
                        || binding.owner_subject != session.owner_subject
                        || record_scope_from_binding(&binding) != scope
                        || binding.state != AiProviderSessionState::Claimed.as_str()
                        || binding.claimed_run_id != Some(lease.run_id().0)
                        || binding.claimed_attempt_id != Some(lease.attempt_id())
                        || binding.claimed_run_lease_generation != Some(lease.lease_generation())
                        || binding.claim_owner.as_deref() != Some(lease.worker_id())
                        || binding
                            .claim_expires_at
                            .is_none_or(|expiry| expiry <= now.unix_timestamp())
                        || binding.through_message_sequence.checked_add(1) != Some(input.sequence)
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let transcript_fingerprint =
                        crate::provider_session::interrupted_turn_transcript_fingerprint(
                            &binding.transcript_fingerprint,
                            AiSessionId(binding.session_id),
                            lease.run_id(),
                            input.id,
                            input.sequence,
                        );
                    let bounded_idle_expiry = idle_expires_at
                        .unix_timestamp()
                        .min(binding.absolute_expires_at)
                        .min(binding.provider_expires_at.unwrap_or(i64::MAX));
                    if bounded_idle_expiry <= now.unix_timestamp() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            binding.row_version,
                            AiProviderSessionBindingRecordWhereInput::default(),
                            UpdateAiProviderSessionBindingRecordInput {
                                through_message_sequence: Some(input.sequence),
                                transcript_fingerprint: Some(transcript_fingerprint),
                                last_run_id: Some(Some(lease.run_id().0)),
                                state: Some(AiProviderSessionState::Active.as_str().to_owned()),
                                claimed_run_id: Some(None),
                                claimed_attempt_id: Some(None),
                                claimed_run_lease_generation: Some(None),
                                claim_owner: Some(None),
                                claim_expires_at: Some(None),
                                idle_expires_at: Some(bounded_idle_expiry),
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
                        "ai.provider_session.interrupt_settled",
                        binding.id,
                        "provider_session_interrupt_settled",
                        lease.run_id().0,
                        now,
                    )
                    .await?;
                    Ok(updated)
                })
            })
            .await
            .map_err(map_transaction)?;
        binding_view(&record)
    }

    pub(super) async fn release_unused_claim_inner(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
        reason: crate::AiProviderUnusedSessionReason,
    ) -> Result<AiProviderSessionBindingView, AiError> {
        // The adapter's statement is necessary, never sufficient: whatever
        // the database can show about the refused turn is checked again in
        // the transaction that keeps the binding.
        let (current, _, scope) = self.load_owned_active_context(lease).await?;
        self.protection_policy(current.principal(), &scope).await?;
        let (owner_kind, owner_subject) = principal_identity(current.principal());
        let owner_subject = owner_subject.to_owned();
        // Owners who are refused at the same moment conflict with each other.
        // Every attempt reads the clock and all rows again, and a release that
        // was committed after all denies the next attempt.
        let record = retry_transaction(DEFAULT_TRANSACTION_RETRIES, || {
            let now = canonical_second(self.clock.now());
            let (lease, claim) = (lease.clone(), claim.clone());
            let (owner_kind, owner_subject) = (owner_kind.clone(), owner_subject.clone());
            let scope = scope.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let run = load_and_validate_active_lease(tx, &lease, now).await?;
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&lease.session_id().0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let input = tx
                            .find_by_id::<AiMessageRecord>(&lease.input_message_id())
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let binding = load_single_session_binding(tx, session.id).await?;
                        validate_active_claim(&binding, &claim, &lease, now)?;
                        if run.state != AiRunState::Running.as_str()
                            || run.latest_checkpoint_id.is_some()
                            || lease.latest_checkpoint_id().is_some()
                            || session.state != "active"
                            || session.deleted_at.is_some()
                            || session.owner_principal_kind != owner_kind
                            || session.owner_subject != owner_subject
                            || record_scope(&session) != scope
                            || binding.owner_principal_kind != session.owner_principal_kind
                            || binding.owner_subject != session.owner_subject
                            || record_scope_from_binding(&binding) != scope
                            || input.session_id != session.id
                            || input.message_role != "user"
                            || input.completion_state != "complete"
                            || input.sequence != session.message_head
                            || binding.through_message_sequence.checked_add(1)
                                != Some(input.sequence)
                            || binding.idle_expires_at <= now.unix_timestamp()
                            || binding.absolute_expires_at <= now.unix_timestamp()
                            || binding
                                .provider_expires_at
                                .is_some_and(|expiry| expiry <= now.unix_timestamp())
                            || !run_persisted_no_output(tx, lease.run_id()).await?
                            || visible_provider_reservation_open(tx, lease.run_id().0).await?
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let outcome = tx
                            .compare_and_swap::<AiProviderSessionBindingRecord>(
                                &binding.id,
                                binding.row_version,
                                AiProviderSessionBindingRecordWhereInput::default(),
                                UpdateAiProviderSessionBindingRecordInput {
                                    state: Some(AiProviderSessionState::Active.as_str().to_owned()),
                                    claimed_run_id: Some(None),
                                    claimed_attempt_id: Some(None),
                                    claimed_run_lease_generation: Some(None),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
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
                            "ai.provider_session.claim_released",
                            binding.id,
                            reason.as_str(),
                            lease.run_id().0,
                            now,
                        )
                        .await?;
                        Ok(updated)
                    })
                })
        })
        .await
        .map_err(map_transaction)?;
        binding_view(&record)
    }
}

async fn load_and_validate_completed_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
) -> Result<AiRunRecord, OrmPublicError> {
    let run = tx
        .find_by_id::<AiRunRecord>(&lease.run_id().0)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    crate::orm_runs::require_current_lease_epoch(tx, &run, lease).await?;
    let stored_reference: PrincipalReference =
        serde_json::from_value(run.principal_reference.clone())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if lease.state() != AiRunState::Running
        || run.session_id != lease.session_id().0
        || run.input_message_id != lease.input_message_id()
        || stored_reference != *lease.principal_reference()
        || run.attempt_id != Some(lease.attempt_id())
        || run.lease_generation != lease.lease_generation()
        || run.retry_count != i64::from(lease.retry_count())
        || run.latest_checkpoint_id != lease.latest_checkpoint_id()
        || run.state != AiRunState::Completed.as_str()
        || run.lease_owner.is_some()
        || run.lease_expires_at.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(run)
}

/// Loads the run behind an interrupted turn and proves it recorded nothing
/// for that turn.
///
/// Owner cancellation is what makes an interrupt observable, so the run row
/// is already `Cancelled` with its lease released while the caller's lease
/// snapshot still reads `Running`. The absent checkpoint is the durable
/// proof that no provider turn, adopted wait, or assistant output of this
/// run was persisted.
async fn load_and_validate_interrupted_run(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
) -> Result<AiRunRecord, OrmPublicError> {
    let run = tx
        .find_by_id::<AiRunRecord>(&lease.run_id().0)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    crate::orm_runs::require_current_lease_epoch(tx, &run, lease).await?;
    let stored_reference: PrincipalReference =
        serde_json::from_value(run.principal_reference.clone())
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if lease.state() != AiRunState::Running
        || run.session_id != lease.session_id().0
        || run.input_message_id != lease.input_message_id()
        || stored_reference != *lease.principal_reference()
        || run.attempt_id != Some(lease.attempt_id())
        || run.lease_generation != lease.lease_generation()
        || run.retry_count != i64::from(lease.retry_count())
        || run.state != AiRunState::Cancelled.as_str()
        || run.latest_checkpoint_id.is_some()
        || lease.latest_checkpoint_id().is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(run)
}

/// Returns whether one run committed no assistant message and no tool call.
///
/// Both are read inside the settling transaction, so a concurrent writer
/// cannot slip persisted output past the check.
async fn run_persisted_no_output(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run_id: AiRunId,
) -> Result<bool, OrmPublicError> {
    let messages = tx
        .query::<AiMessageRecord>()
        .filter(AiMessageRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run_id.0),
                ..Default::default()
            }),
            message_role: Some(StringFilter {
                eq: Some("assistant".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if !messages.is_empty() {
        return Ok(false);
    }
    let tool_calls = tx
        .query::<AiToolCallRecord>()
        .filter(AiToolCallRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(run_id.0),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    Ok(tool_calls.is_empty())
}
