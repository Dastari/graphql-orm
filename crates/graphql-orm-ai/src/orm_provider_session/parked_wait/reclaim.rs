//! Confirmed parked-wait reclaim after approval consumption or subscription adoption.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext, TransactionMode};
use time::OffsetDateTime;

use super::super::audit::append_audit;
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::validation::{
    ai_error_to_orm, claim_from_record, record_scope_from_binding, validate_binding_record,
};
use super::validation::persisted_wait_identity;
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, load_and_validate_active_lease};
use crate::orm_support::{map_transaction, record_scope};
use crate::persistence::{
    AiApprovalRecord, AiRunRecord, AiSessionRecord, AiSubscriptionWaitAdoptionRecord,
    AiSubscriptionWaitAdoptionRecordWhereInput, AiSubscriptionWaiterRecord, AiToolCallRecord,
};
use crate::{
    AiError, AiProviderSessionClaim, AiProviderSessionState, AiProviderSessionWaitKind, AiRunLease,
    AiRunState,
};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn reclaim_after_wait_inner(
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
