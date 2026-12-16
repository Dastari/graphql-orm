//! Provider-session run inspection and disposition evaluation.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::OffsetDateTime;

use super::super::audit::{append_audit, append_provider_session_disclosure};
use super::super::cleanup::{cleanup_required_update, is_pre_dispatch_rebind_cleanup_reason};
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::static_offering::validate_static_reset_graph;
use super::super::validation::{
    ai_error_to_orm, binding_view, claim_from_record, descriptor_from_record,
    record_scope_from_binding, validate_binding_record,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, load_and_validate_active_lease};
use crate::orm_support::{map_orm, map_transaction, principal_identity, record_scope};
use crate::persistence::{AiMessageRecord, AiSessionRecord};
use crate::{
    AiError, AiProviderSessionBindingView, AiProviderSessionRebindAuthorization,
    AiProviderSessionRunDisposition, AiProviderSessionState, AiProviderSessionTurnPlan, AiRunLease,
    AiRunState, AiSessionId, provider_session::MAXIMUM_PROVIDER_SESSION_REBIND_AUTHORIZATION_TTL,
};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn inspect_for_run_inner(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiProviderSessionBindingView>, AiError> {
        let (current, session, scope) = self.load_owned_active_context(lease).await?;
        self.protection_policy(current.principal(), &scope).await?;
        let records = AiProviderSessionBindingRecord::query(self.database.pool())
            .filter(AiProviderSessionBindingRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session.id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .limit(2)
            .fetch_all()
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?;
        if records.len() > 1 {
            return Err(AiError::PersistenceFailed);
        }
        let Some(record) = records.first() else {
            return Ok(None);
        };
        let (owner_kind, owner_subject) = principal_identity(current.principal());
        if record.owner_principal_kind != owner_kind
            || record.owner_subject != owner_subject
            || record_scope_from_binding(record) != scope
        {
            return Err(AiError::Conflict);
        }
        binding_view(record).map(Some)
    }

    pub(in crate::orm_provider_session) async fn disposition_for_run_inner(
        &self,
        lease: &AiRunLease,
        planned: &AiProviderSessionTurnPlan,
    ) -> Result<AiProviderSessionRunDisposition, AiError> {
        let (current, observed_session, scope) = self.load_owned_active_context(lease).await?;
        self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let authorization_expires_at = now
            .checked_add(MAXIMUM_PROVIDER_SESSION_REBIND_AUTHORIZATION_TTL)
            .map(|expiry| expiry.min(lease.lease_expires_at()))
            .filter(|expiry| *expiry > now)
            .ok_or(AiError::Conflict)?;
        let expected_owner = principal_identity(current.principal());
        let expected_owner_kind = expected_owner.0;
        let expected_owner_subject = expected_owner.1.to_owned();
        let lease = lease.clone();
        let claim_principal_reference = lease.principal_reference().clone();
        let planned = planned.clone();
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
                    if session != observed_session
                        || session.state != "active"
                        || session.deleted_at.is_some()
                        || session.owner_principal_kind != expected_owner_kind
                        || session.owner_subject != expected_owner_subject
                        || record_scope(&session) != scope
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    if let Some((evidence, offering)) = &planned.native_context {
                        validate_static_reset_graph(
                            tx,
                            &lease,
                            &crate::AiProviderStaticOfferingResetRequest {
                                evidence: evidence.clone(),
                                planned: planned.clone(),
                                desired_offering_fingerprint: offering.clone(),
                                definitely_unstarted_budget_denial: false,
                            },
                            now,
                        )
                        .await?;
                    }
                    let input = tx
                        .find_by_id::<AiMessageRecord>(&lease.input_message_id())
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    if input.session_id != session.id
                        || input.message_role != "user"
                        || input.completion_state != "complete"
                        || if planned.native_context.is_some() {
                            input.run_id != Some(lease.run_id().0)
                                || input.content_purged_at.is_some()
                                || input.sequence > session.message_head
                        } else {
                            input.sequence != session.message_head
                        }
                        || input.sequence <= 0
                    {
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
                    if records.len() > 1 {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    let Some(binding) = records.first() else {
                        return Ok(AiProviderSessionRunDisposition::New);
                    };
                    validate_binding_record(binding)?;
                    if binding.owner_principal_kind != session.owner_principal_kind
                        || binding.owner_subject != session.owner_subject
                        || record_scope_from_binding(binding) != scope
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let state = AiProviderSessionState::from_persisted(&binding.state)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                    if state == AiProviderSessionState::Claimed
                        && binding.claimed_run_id == Some(lease.run_id().0)
                        && binding.claimed_attempt_id == Some(lease.attempt_id())
                        && binding.claimed_run_lease_generation == Some(lease.lease_generation())
                        && descriptor_from_record(binding).map_err(ai_error_to_orm)?
                            == *planned.descriptor()
                        && binding.transcript_fingerprint == planned.transcript_fingerprint()
                        && binding
                            .claim_expires_at
                            .is_some_and(|expiry| expiry > now.unix_timestamp())
                    {
                        return claim_from_record(binding, &claim_principal_reference)
                            .map(Box::new)
                            .map(AiProviderSessionRunDisposition::Reclaimed)
                            .map_err(ai_error_to_orm);
                    }
                    if state == AiProviderSessionState::Active
                        && descriptor_from_record(binding).map_err(ai_error_to_orm)?
                            == *planned.descriptor()
                        && binding.transcript_fingerprint == planned.transcript_fingerprint()
                        && binding.through_message_sequence.checked_add(1) == Some(input.sequence)
                        && binding.idle_expires_at > now.unix_timestamp()
                        && binding.absolute_expires_at > now.unix_timestamp()
                        && binding
                            .provider_expires_at
                            .is_none_or(|expiry| expiry > now.unix_timestamp())
                    {
                        return binding_view(binding)
                            .map(Box::new)
                            .map(AiProviderSessionRunDisposition::Resume)
                            .map_err(ai_error_to_orm);
                    }
                    if state == AiProviderSessionState::Active {
                        // An active cursor that cannot resume the exact
                        // server-authored descriptor/transcript must not
                        // strand the durable application session. Fence it
                        // into deletion before returning to the caller;
                        // only exact provider-absence proof may authorize a
                        // fresh binding generation.
                        let descriptor_matches = descriptor_from_record(binding)
                            .map_err(ai_error_to_orm)?
                            == *planned.descriptor();
                        let reason_code = if !descriptor_matches {
                            "provider_session_descriptor_changed"
                        } else if binding.transcript_fingerprint != planned.transcript_fingerprint()
                            || binding.through_message_sequence.checked_add(1)
                                != Some(input.sequence)
                        {
                            "provider_session_transcript_changed"
                        } else {
                            "provider_session_expired"
                        }
                        .to_owned();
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
                        .await?;
                        return Ok(AiProviderSessionRunDisposition::Unavailable(
                            AiProviderSessionState::CleanupRequired,
                        ));
                    }
                    if state == AiProviderSessionState::Deleted
                        && (binding.last_run_id != Some(lease.run_id().0)
                            || binding
                                .cleanup_reason_code
                                .as_deref()
                                .is_some_and(is_pre_dispatch_rebind_cleanup_reason)
                                && !crate::orm_runs::visible_provider_reservation_open(
                                    tx,
                                    lease.run_id().0,
                                )
                                .await?)
                    {
                        // Exact provider absence severs the old cursor from
                        // the next generation. The tombstone's historical
                        // descriptor must therefore not strand the durable
                        // application session after a reviewed provider,
                        // registration, policy, or capability change. The
                        // current server-authored descriptor is instead
                        // bound into this short-lived run authorization and
                        // atomically persisted with the fresh empty cursor.
                        let provider_absence_observed_at = binding
                            .provider_absence_observed_at
                            .and_then(|value| OffsetDateTime::from_unix_timestamp(value).ok())
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        return Ok(AiProviderSessionRunDisposition::RebindAllowed(Box::new(
                            AiProviderSessionRebindAuthorization {
                                binding_id: binding.id,
                                session_id: AiSessionId(binding.session_id),
                                run_id: lease.run_id(),
                                attempt_id: lease.attempt_id(),
                                run_lease_generation: lease.lease_generation(),
                                binding_row_version: binding.row_version,
                                binding_claim_generation: binding.claim_generation,
                                cleanup_generation: binding.cleanup_generation,
                                provider_absence_observed_at,
                                expires_at: authorization_expires_at,
                                principal_reference: lease.principal_reference().clone(),
                                scope: scope.clone(),
                                descriptor: planned.descriptor().clone(),
                                transcript_fingerprint: planned.transcript_fingerprint().to_owned(),
                                static_offering_reset: None,
                            },
                        )));
                    }
                    Ok(AiProviderSessionRunDisposition::Unavailable(state))
                })
            })
            .await
            .map_err(map_transaction)
    }
}
