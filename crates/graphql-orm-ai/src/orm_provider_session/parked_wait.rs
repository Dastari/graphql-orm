//! Parked approval/subscription wait lifecycle, confirmation, reconciliation, and reclaim.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext, TransactionMode};
use time::OffsetDateTime;

use super::audit::{append_audit, append_provider_session_disclosure};
use super::cleanup::cleanup_required_update;
use super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::service::OrmAiProviderSessionService;
use super::validation::{
    ai_error_to_orm, claim_from_record, descriptor_from_record, record_scope_from_binding,
    validate_active_claim, validate_binding_record, validate_reason_code,
};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, load_and_validate_active_lease};
use crate::orm_support::{map_orm, map_transaction, record_scope};
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiNativeApprovalCandidateRecord, AiNativeApprovalCandidateRecordWhereInput,
    AiRunCheckpointRecord, AiRunCheckpointRecordWhereInput, AiRunRecord, AiSessionRecord,
    AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaitAdoptionRecordWhereInput,
    AiSubscriptionWaiterRecord, AiToolCallRecord,
};
use crate::{
    AiError, AiProviderSessionClaim, AiProviderSessionParkedWait, AiProviderSessionState,
    AiProviderSessionWaitIdentity, AiProviderSessionWaitKind, AiProviderSessionWaitParkRequest,
    AiRunId, AiRunLease, AiRunState, AiSessionId,
};

impl OrmAiProviderSessionService {
    pub(super) async fn park_for_wait_inner(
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

    pub(super) async fn confirm_parked_wait_inner(
        &self,
        parked: &AiProviderSessionParkedWait,
    ) -> Result<(), AiError> {
        let observed =
            AiProviderSessionBindingRecord::find_by_id(&self.database, &parked.binding_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let principal_reference: PrincipalReference =
            serde_json::from_value(observed.principal_reference.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        let current = self.resolve_current(&principal_reference).await?;
        let session = AiSessionRecord::find_by_id(&self.database, &observed.session_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        let scope = self
            .authorize_session(current.principal(), &session)
            .await?;
        self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let parked = parked.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let binding = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&parked.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_parked_proof(&binding, &parked)?;
                    let durable_session = tx
                        .find_by_id::<AiSessionRecord>(&binding.session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if durable_session != session
                        || record_scope_from_binding(&binding) != scope
                        || binding.owner_principal_kind != durable_session.owner_principal_kind
                        || binding.owner_subject != durable_session.owner_subject
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let run = tx
                        .find_by_id::<AiRunRecord>(&parked.source_run_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let source_checkpoint = tx
                        .query::<AiRunCheckpointRecord>()
                        .filter(AiRunCheckpointRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(parked.source_checkpoint_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_one()
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_native_wait_source(tx, &source_checkpoint, parked.wait, true).await?;
                    if source_checkpoint.run_id != run.id
                        || source_checkpoint.attempt_id != parked.source_attempt_id
                        || source_checkpoint.lease_generation != parked.source_run_lease_generation
                        || !matches!(
                            source_checkpoint.checkpoint_kind.as_str(),
                            "provider_turn_persisted" | "native_approval_provider_turn_persisted"
                        )
                        || source_checkpoint.checkpoint_hash != parked.source_checkpoint_fingerprint
                        || run.lease_owner.is_some()
                        || run.lease_expires_at.is_some()
                        || run.lease_heartbeat_at.is_some()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let parked_checkpoint_id = run
                        .latest_checkpoint_id
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let parked_checkpoint = tx
                        .query::<AiRunCheckpointRecord>()
                        .filter(AiRunCheckpointRecordWhereInput {
                            id: Some(UuidFilter {
                                eq: Some(parked_checkpoint_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_one()
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let wait_expires_at = validate_wait_confirmation(
                        tx,
                        &binding,
                        &run,
                        &source_checkpoint,
                        &parked_checkpoint,
                        parked.wait,
                        now,
                    )
                    .await?;
                    if binding.parked_confirmed_at.is_some() {
                        if binding.parked_checkpoint_id != Some(parked_checkpoint.id)
                            || binding.parked_checkpoint_fingerprint.as_deref()
                                != Some(parked_checkpoint.checkpoint_hash.as_str())
                            || binding.parked_expires_at != Some(wait_expires_at)
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        return Ok(());
                    }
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
                            UpdateAiProviderSessionBindingRecordInput {
                                parked_checkpoint_id: Some(Some(parked_checkpoint.id)),
                                parked_checkpoint_fingerprint: Some(Some(
                                    parked_checkpoint.checkpoint_hash,
                                )),
                                parked_confirmed_at: Some(Some(now.unix_timestamp())),
                                parked_expires_at: Some(Some(wait_expires_at)),
                                claim_owner: Some(None),
                                claim_expires_at: Some(None),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_audit(
                        tx,
                        "ai.provider_session.wait_confirmed",
                        binding.id,
                        "provider_session_wait_graph_confirmed",
                        run.id,
                        now,
                    )
                    .await
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(super) async fn require_parked_wait_cleanup_inner(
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

    pub(super) async fn require_wait_handoff_cleanup_inner(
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

    pub(super) async fn reclaim_after_wait_inner(
        &self,
        lease: &AiRunLease,
    ) -> Result<AiProviderSessionClaim, AiError> {
        let (current, observed_session, scope) = self.load_owned_active_context(lease).await?;
        self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let claim_expires_at = now
            .checked_add(self.limits.claim_lease_ttl())
            .map(|expiry| expiry.min(lease.lease_expires_at()))
            .filter(|expiry| *expiry > now)
            .ok_or(AiError::Conflict)?;
        let lease = lease.clone();
        let principal_reference = lease.principal_reference().clone();
        let serialized_principal_reference =
            serde_json::to_value(&principal_reference).map_err(|_| AiError::PersistenceFailed)?;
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
                    validate_confirmed_parked_record(binding, now)?;
                    if binding.session_id != session.id
                        || binding.claimed_run_id != Some(lease.run_id().0)
                        || binding.owner_principal_kind != session.owner_principal_kind
                        || binding.owner_subject != session.owner_subject
                        || record_scope_from_binding(binding) != scope
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    validate_wait_reclaim(tx, binding, &run, &lease, now).await?;
                    let claim_generation = binding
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
                                    eq: Some(
                                        AiProviderSessionState::ParkedWait.as_str().to_owned(),
                                    ),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiProviderSessionBindingRecordInput {
                                principal_reference: Some(serialized_principal_reference),
                                state: Some(AiProviderSessionState::Claimed.as_str().to_owned()),
                                claimed_attempt_id: Some(Some(lease.attempt_id())),
                                claimed_run_lease_generation: Some(Some(lease.lease_generation())),
                                claim_owner: Some(Some(lease.worker_id().to_owned())),
                                claim_generation: Some(claim_generation),
                                claim_expires_at: Some(Some(claim_expires_at.unix_timestamp())),
                                parked_reclaimed_at: Some(Some(now.unix_timestamp())),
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
                        "ai.provider_session.wait_reclaimed",
                        binding.id,
                        "provider_session_wait_adoption_reclaimed",
                        lease.run_id().0,
                        now,
                    )
                    .await?;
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
                    claim_from_record(&updated, &principal_reference).map_err(ai_error_to_orm)
                })
            })
            .await
            .map_err(map_transaction)
    }
}

async fn validate_native_wait_source(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    checkpoint: &AiRunCheckpointRecord,
    wait: AiProviderSessionWaitIdentity,
    finalized: bool,
) -> Result<(), OrmPublicError> {
    if checkpoint.checkpoint_kind != "native_approval_provider_turn_persisted" {
        return Ok(());
    }
    if wait.kind() != AiProviderSessionWaitKind::Approval {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let candidate = if finalized {
        let approval = tx
            .find_by_id::<AiApprovalRecord>(&wait.wait_id())
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?;
        tx.find_by_id::<AiNativeApprovalCandidateRecord>(&approval.tool_call_id)
            .await
            .map_err(OrmPublicError::from)?
            .ok_or_else(OrmPublicError::not_found)?
    } else {
        let mut candidates = tx
            .query::<AiNativeApprovalCandidateRecord>()
            .filter(AiNativeApprovalCandidateRecordWhereInput {
                run_id: Some(UuidFilter {
                    eq: Some(checkpoint.run_id),
                    ..Default::default()
                }),
                state: Some(StringFilter {
                    eq: Some("prepared".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(2)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if candidates.len() != 1 {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
        candidates.remove(0)
    };
    if candidate.run_id != checkpoint.run_id
        || candidate.attempt_id != checkpoint.attempt_id
        || candidate.lease_generation != checkpoint.lease_generation
        || Some(candidate.budget_reservation_id) != checkpoint.budget_reservation_id
        || candidate.protected_preparation.is_none()
        || candidate.protected_control_receipt.is_none()
        || candidate.control_egress_decision_id.is_none()
        || candidate
            .control_egress_manifest_hash
            .as_deref()
            .is_none_or(|hash| !crate::valid_sha256(hash))
        || candidate.payload_purged_at.is_some()
        || if finalized {
            candidate.state != "finalized"
                || candidate.final_approval_id != Some(wait.wait_id())
                || candidate.settled_checkpoint_id != Some(checkpoint.id)
        } else {
            candidate.state != "prepared"
                || candidate.final_approval_id.is_some()
                || candidate.settled_checkpoint_id.is_some()
        }
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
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

fn validate_parked_proof(
    record: &AiProviderSessionBindingRecord,
    parked: &AiProviderSessionParkedWait,
) -> Result<(), OrmPublicError> {
    validate_binding_record(record)?;
    if record.id != parked.binding_id
        || record.session_id != parked.session_id.0
        || record.state != AiProviderSessionState::ParkedWait.as_str()
        || record.claimed_run_id != Some(parked.source_run_id.0)
        || record.claimed_attempt_id != Some(parked.source_attempt_id)
        || record.claimed_run_lease_generation != Some(parked.source_run_lease_generation)
        || record.claim_generation != parked.source_binding_claim_generation
        || record.park_generation != parked.park_generation
        || persisted_wait_identity(record)? != parked.wait
        || record.parked_source_checkpoint_id != Some(parked.source_checkpoint_id)
        || record.parked_source_checkpoint_fingerprint.as_deref()
            != Some(parked.source_checkpoint_fingerprint.as_str())
        || record.parked_continuation_fingerprint.as_deref()
            != Some(parked.continuation_fingerprint.as_str())
        || (record.parked_confirmed_at.is_none()
            && record.row_version != parked.binding_row_version)
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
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

fn persisted_wait_identity(
    record: &AiProviderSessionBindingRecord,
) -> Result<AiProviderSessionWaitIdentity, OrmPublicError> {
    let kind = record
        .parked_wait_kind
        .as_deref()
        .and_then(AiProviderSessionWaitKind::from_persisted)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let wait_id = record
        .parked_wait_id
        .filter(|value| !value.is_nil())
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    AiProviderSessionWaitIdentity::from_parts(kind, wait_id).map_err(ai_error_to_orm)
}

async fn validate_wait_confirmation(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    binding: &AiProviderSessionBindingRecord,
    run: &AiRunRecord,
    source_checkpoint: &AiRunCheckpointRecord,
    parked_checkpoint: &AiRunCheckpointRecord,
    wait: AiProviderSessionWaitIdentity,
    now: OffsetDateTime,
) -> Result<i64, OrmPublicError> {
    if run.id
        != binding
            .claimed_run_id
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
        || run.session_id != binding.session_id
        || source_checkpoint.id
            != binding
                .parked_source_checkpoint_id
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
        || parked_checkpoint.id == source_checkpoint.id
        || parked_checkpoint.run_id != run.id
        || parked_checkpoint.provider_response_id != source_checkpoint.provider_response_id
        || parked_checkpoint.budget_reservation_id != source_checkpoint.budget_reservation_id
        || parked_checkpoint.protected_state.is_none()
        || !crate::valid_sha256(&parked_checkpoint.checkpoint_hash)
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    match wait.kind() {
        AiProviderSessionWaitKind::Approval => {
            let approval = tx
                .find_by_id::<AiApprovalRecord>(&wait.wait_id())
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            let call = tx
                .find_by_id::<AiToolCallRecord>(&approval.tool_call_id)
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            let outcome = tx
                .query::<crate::persistence::AiRunAttemptOutcomeRecord>()
                .filter(crate::persistence::AiRunAttemptOutcomeRecordWhereInput {
                    attempt_id: Some(UuidFilter {
                        eq: Some(source_checkpoint.attempt_id),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .internal_limit(1)
                .fetch_one()
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            if run.state != AiRunState::WaitingApproval.as_str()
                || run.attempt_id.is_some()
                || run.lease_owner.is_some()
                || run.lease_expires_at.is_some()
                || run.lease_heartbeat_at.is_some()
                || run.lease_generation != source_checkpoint.lease_generation
                || run.latest_checkpoint_id != Some(parked_checkpoint.id)
                || parked_checkpoint.checkpoint_kind != "approval_wait_parked"
                || parked_checkpoint.attempt_id != source_checkpoint.attempt_id
                || parked_checkpoint.lease_generation != source_checkpoint.lease_generation
                || approval.session_id != run.session_id
                || approval.tool_call_id != call.id
                || !matches!(approval.state.as_str(), "pending" | "approved")
                || approval.consumed_uses != 0
                || approval.consumed_at.is_some()
                || approval.expires_at <= now.unix_timestamp()
                || call.run_id != run.id
                || call.approval_id != Some(approval.id)
                || call.state != ToolCallState::WaitingApproval.as_str()
                || call.lease_generation != source_checkpoint.lease_generation
                || call.provider_response_id != source_checkpoint.provider_response_id
                || call.budget_reservation_id != source_checkpoint.budget_reservation_id
                || outcome.attempt_id != source_checkpoint.attempt_id
                || outcome.run_id != run.id
                || outcome.lease_generation != source_checkpoint.lease_generation
                || outcome.final_state != AiRunState::WaitingApproval.as_str()
                || outcome.outcome_code != "approval_wait_parked"
                || outcome.provider_response_id != source_checkpoint.provider_response_id
            {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            Ok(approval.expires_at)
        }
        AiProviderSessionWaitKind::Subscription => {
            let waiter = tx
                .find_by_id::<AiSubscriptionWaiterRecord>(&wait.wait_id())
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            let call = tx
                .find_by_id::<AiToolCallRecord>(&waiter.tool_call_id)
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            if run.state != AiRunState::WaitingSubscription.as_str()
                || run.attempt_id.is_some()
                || run.latest_checkpoint_id != Some(parked_checkpoint.id)
                || parked_checkpoint.checkpoint_kind != "subscription_wait_parked"
                || parked_checkpoint.attempt_id != waiter.source_attempt_id
                || parked_checkpoint.lease_generation != waiter.source_lease_generation
                || waiter.run_id != run.id
                || waiter.session_id != run.session_id
                || waiter.source_attempt_id != source_checkpoint.attempt_id
                || waiter.source_lease_generation != source_checkpoint.lease_generation
                || waiter.source_checkpoint_id != source_checkpoint.id
                || waiter.source_checkpoint_fingerprint != source_checkpoint.checkpoint_hash
                || waiter.parked_checkpoint_id != parked_checkpoint.id
                || waiter.parked_checkpoint_fingerprint != parked_checkpoint.checkpoint_hash
                || waiter.state != "waiting"
                || waiter.expires_at <= now.unix_timestamp()
                || call.id != waiter.tool_call_id
                || call.run_id != run.id
                || call.state != "waiting_subscription"
                || call.completed_at.is_some()
            {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            Ok(waiter.expires_at)
        }
    }
}

pub(super) async fn reconcile_parked_confirmation(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    binding: &AiProviderSessionBindingRecord,
    now: OffsetDateTime,
) -> Result<bool, OrmPublicError> {
    let Some(run_id) = binding.claimed_run_id else {
        return Ok(false);
    };
    let Some(source_checkpoint_id) = binding.parked_source_checkpoint_id else {
        return Ok(false);
    };
    let Some(run) = tx
        .find_by_id::<AiRunRecord>(&run_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(false);
    };
    let Some(parked_checkpoint_id) = run.latest_checkpoint_id else {
        return Ok(false);
    };
    let source_checkpoint = tx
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
        .map_err(OrmPublicError::from)?;
    let parked_checkpoint = tx
        .query::<AiRunCheckpointRecord>()
        .filter(AiRunCheckpointRecordWhereInput {
            id: Some(UuidFilter {
                eq: Some(parked_checkpoint_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_one()
        .await
        .map_err(OrmPublicError::from)?;
    let (Some(source_checkpoint), Some(parked_checkpoint)) = (source_checkpoint, parked_checkpoint)
    else {
        return Ok(false);
    };
    let wait = persisted_wait_identity(binding)?;
    let Ok(wait_expires_at) = validate_wait_confirmation(
        tx,
        binding,
        &run,
        &source_checkpoint,
        &parked_checkpoint,
        wait,
        now,
    )
    .await
    else {
        return Ok(false);
    };
    let outcome = tx
        .compare_and_swap::<AiProviderSessionBindingRecord>(
            &binding.id,
            binding.row_version,
            AiProviderSessionBindingRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some(AiProviderSessionState::ParkedWait.as_str().to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiProviderSessionBindingRecordInput {
                parked_checkpoint_id: Some(Some(parked_checkpoint.id)),
                parked_checkpoint_fingerprint: Some(Some(parked_checkpoint.checkpoint_hash)),
                parked_confirmed_at: Some(Some(now.unix_timestamp())),
                parked_expires_at: Some(Some(wait_expires_at)),
                claim_owner: Some(None),
                claim_expires_at: Some(None),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    Ok(matches!(outcome, ConditionalUpdateOutcome::Updated(_)))
}

fn validate_confirmed_parked_record(
    record: &AiProviderSessionBindingRecord,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    validate_binding_record(record)?;
    if record.state != AiProviderSessionState::ParkedWait.as_str()
        || record.parked_confirmed_at.is_none()
        || record.parked_checkpoint_id.is_none()
        || record
            .parked_checkpoint_fingerprint
            .as_deref()
            .is_none_or(|value| !crate::valid_sha256(value))
        || record
            .parked_expires_at
            .is_none_or(|expiry| expiry <= now.unix_timestamp())
        || record.absolute_expires_at <= now.unix_timestamp()
        || record
            .provider_expires_at
            .is_some_and(|expiry| expiry <= now.unix_timestamp())
        || record.parked_reclaimed_at.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}

async fn validate_wait_reclaim(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    binding: &AiProviderSessionBindingRecord,
    run: &AiRunRecord,
    lease: &AiRunLease,
    _now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let wait = persisted_wait_identity(binding)?;
    if run.id
        != binding
            .claimed_run_id
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?
        || run.latest_checkpoint_id.is_some()
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    match wait.kind() {
        AiProviderSessionWaitKind::Approval => {
            let approval = tx
                .find_by_id::<AiApprovalRecord>(&wait.wait_id())
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            let call = tx
                .find_by_id::<AiToolCallRecord>(&approval.tool_call_id)
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            if approval.session_id != run.session_id
                || approval.state != "consumed"
                || approval.maximum_uses != 1
                || approval.consumed_uses != 1
                || approval.consumed_at.is_none()
                || call.run_id != run.id
                || call.state != "completed"
                || call.approval_id != Some(approval.id)
            {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
        }
        AiProviderSessionWaitKind::Subscription => {
            let waiter = tx
                .find_by_id::<AiSubscriptionWaiterRecord>(&wait.wait_id())
                .await
                .map_err(OrmPublicError::from)?
                .ok_or_else(OrmPublicError::not_found)?;
            let adoptions = tx
                .query::<AiSubscriptionWaitAdoptionRecord>()
                .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                    waiter_id: Some(UuidFilter {
                        eq: Some(waiter.id),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .internal_limit(2)
                .fetch_all()
                .await
                .map_err(OrmPublicError::from)?;
            let adoption = adoptions
                .first()
                .filter(|_| adoptions.len() == 1)
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
            if waiter.run_id != run.id
                || waiter.state != "adopted"
                || adoption.waiter_id != waiter.id
                || adoption.run_id != run.id
                || adoption.state != "consumed"
                || adoption.claimed_attempt_id != Some(lease.attempt_id())
                || adoption.claimed_lease_generation != Some(lease.lease_generation())
                || adoption.consumed_at.is_none()
            {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
        }
    }
    Ok(())
}
