//! Absence-authorized and static-offering-reset provider-session rebinding.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::OffsetDateTime;

use super::super::audit::{append_audit, append_provider_session_disclosure};
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::static_offering::validate_static_reset_graph;
use super::super::validation::{
    ai_error_to_orm, claim_from_record, record_scope_from_binding, validate_binding_record,
};
use crate::orm_runs::{canonical_second, load_and_validate_active_lease};
use crate::orm_support::{map_transaction, principal_identity, record_scope};
use crate::persistence::{AiMessageRecord, AiSessionRecord};
use crate::{
    AiError, AiProviderSessionBindRequest, AiProviderSessionClaim,
    AiProviderSessionRebindAuthorization, AiProviderSessionState, AiRunLease, AiRunState,
    ai_scope_key, provider_kind_value,
};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn rebind_for_run_inner(
        &self,
        lease: &AiRunLease,
        authorization: AiProviderSessionRebindAuthorization,
        request: AiProviderSessionBindRequest,
    ) -> Result<AiProviderSessionClaim, AiError> {
        let (current, observed_session, scope) = self.load_owned_active_context(lease).await?;
        let policy = self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let (
            descriptor,
            cursor,
            transcript_fingerprint,
            provider_expires_at,
            installed_offering_fingerprint,
        ) = request.into_parts();
        if authorization.session_id != lease.session_id()
            || authorization.run_id != lease.run_id()
            || authorization.attempt_id != lease.attempt_id()
            || authorization.run_lease_generation != lease.lease_generation()
            || authorization.principal_reference != *lease.principal_reference()
            || authorization.scope != scope
            || authorization.descriptor != descriptor
            || authorization.transcript_fingerprint != transcript_fingerprint
            || authorization.expires_at <= now
            || authorization.provider_absence_observed_at > now
            || provider_expires_at.is_some_and(|expiry| expiry <= now)
        {
            return Err(AiError::Conflict);
        }
        if let Some(reset) = &authorization.static_offering_reset
            && installed_offering_fingerprint.as_deref() != Some(reset.offering_fingerprint())
        {
            return Err(AiError::Conflict);
        }
        let expected_owner = principal_identity(current.principal());
        let expected_owner_kind = expected_owner.0;
        let expected_owner_subject = expected_owner.1.to_owned();
        let (protected_cursor, cursor_kind, cursor_fingerprint) = self
            .protect_cursor(
                authorization.binding_id,
                lease.session_id(),
                &expected_owner_kind,
                &expected_owner_subject,
                &scope,
                &policy,
                &descriptor,
                cursor,
            )
            .await?;
        let absolute_expires_at = now
            .checked_add(self.limits.absolute_lifetime())
            .ok_or(AiError::PersistenceFailed)?;
        let idle_expires_at = now
            .checked_add(self.limits.idle_ttl())
            .ok_or(AiError::PersistenceFailed)?;
        let claim_expires_at = now
            .checked_add(self.limits.claim_lease_ttl())
            .map(|expiry| expiry.min(lease.lease_expires_at()))
            .filter(|expiry| *expiry > now)
            .ok_or(AiError::Conflict)?;
        let principal_reference = serde_json::to_value(lease.principal_reference())
            .map_err(|_| AiError::PersistenceFailed)?;
        let descriptor_for_update = descriptor.clone();
        let scope_for_update = scope.clone();
        let lease = lease.clone();
        let claim_principal_reference = lease.principal_reference().clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current_run = load_and_validate_active_lease(tx, &lease, now).await?;
                    if current_run.state != AiRunState::Running.as_str() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    if let Some(reset) = &authorization.static_offering_reset {
                        validate_static_reset_graph(tx, &lease, reset, now).await?;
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
                        || record_scope(&session) != scope_for_update
                    {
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
                        || if authorization.static_offering_reset.is_some() {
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
                    let binding = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&authorization.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_binding_record(&binding)?;
                    let absence_observed_at =
                        authorization.provider_absence_observed_at.unix_timestamp();
                    if binding.session_id != session.id
                        || binding.owner_principal_kind != expected_owner_kind
                        || binding.owner_subject != expected_owner_subject
                        || record_scope_from_binding(&binding) != scope_for_update
                        || binding.state != AiProviderSessionState::Deleted.as_str()
                        || binding.protected_cursor.is_some()
                        || binding.provider_absence_observed_at != Some(absence_observed_at)
                        || binding.row_version != authorization.binding_row_version
                        || binding.claim_generation != authorization.binding_claim_generation
                        || binding.cleanup_generation != authorization.cleanup_generation
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let claim_generation = binding
                        .claim_generation
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &binding.id,
                            authorization.binding_row_version,
                            AiProviderSessionBindingRecordWhereInput {
                                state: Some(StringFilter {
                                    eq: Some(AiProviderSessionState::Deleted.as_str().to_owned()),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiProviderSessionBindingRecordInput {
                                owner_principal_kind: Some(expected_owner_kind.clone()),
                                owner_subject: Some(expected_owner_subject.clone()),
                                principal_reference: Some(principal_reference),
                                scope_key: Some(ai_scope_key(&scope_for_update)),
                                scope_kind: Some(scope_for_update.kind.clone()),
                                scope_id: Some(scope_for_update.id.clone()),
                                tenant_id: Some(scope_for_update.tenant_id.clone()),
                                provider_kind: Some(
                                    provider_kind_value(descriptor_for_update.provider_kind())
                                        .map_err(ai_error_to_orm)?,
                                ),
                                provider_profile_id: Some(
                                    descriptor_for_update.provider_profile_id().to_owned(),
                                ),
                                provider_model: Some(
                                    descriptor_for_update.provider_model().to_owned(),
                                ),
                                registration_fingerprint: Some(
                                    descriptor_for_update.registration_fingerprint().to_owned(),
                                ),
                                protocol_version: Some(
                                    descriptor_for_update.protocol_version().to_owned(),
                                ),
                                policy_fingerprint: Some(
                                    descriptor_for_update.policy_fingerprint().to_owned(),
                                ),
                                cursor_kind: Some(cursor_kind),
                                cursor_fingerprint: Some(cursor_fingerprint),
                                installed_offering_fingerprint: Some(
                                    installed_offering_fingerprint,
                                ),
                                protected_cursor: Some(Some(protected_cursor)),
                                through_message_sequence: Some(input.sequence - 1),
                                transcript_fingerprint: Some(transcript_fingerprint),
                                last_run_id: Some(None),
                                last_assistant_message_id: Some(None),
                                state: Some(AiProviderSessionState::Claimed.as_str().to_owned()),
                                claimed_run_id: Some(Some(lease.run_id().0)),
                                claimed_attempt_id: Some(Some(lease.attempt_id())),
                                claimed_run_lease_generation: Some(Some(lease.lease_generation())),
                                claim_owner: Some(Some(lease.worker_id().to_owned())),
                                claim_generation: Some(claim_generation),
                                claim_expires_at: Some(Some(claim_expires_at.unix_timestamp())),
                                parked_wait_kind: Some(None),
                                parked_wait_id: Some(None),
                                parked_source_checkpoint_id: Some(None),
                                parked_source_checkpoint_fingerprint: Some(None),
                                parked_checkpoint_id: Some(None),
                                parked_checkpoint_fingerprint: Some(None),
                                parked_continuation_fingerprint: Some(None),
                                parked_confirmed_at: Some(None),
                                parked_expires_at: Some(None),
                                parked_reclaimed_at: Some(None),
                                provider_expires_at: Some(
                                    provider_expires_at.map(OffsetDateTime::unix_timestamp),
                                ),
                                idle_expires_at: Some(idle_expires_at.unix_timestamp()),
                                absolute_expires_at: Some(absolute_expires_at.unix_timestamp()),
                                cleanup_owner: Some(None),
                                cleanup_lease_expires_at: Some(None),
                                cleanup_retry_count: Some(0),
                                cleanup_next_attempt_at: Some(None),
                                cleanup_reason_code: Some(None),
                                provider_absence_observed_at: Some(None),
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
                        "ai.provider_session.rebound",
                        updated.id,
                        "provider_session_absence_rebound",
                        lease.run_id().0,
                        now,
                    )
                    .await?;
                    // A rebind replaces the provider's thread even though
                    // the durable transcript is continuous. Disclose it so
                    // the host can tell the user the model's context was
                    // reset rather than silently continuing.
                    append_provider_session_disclosure(
                        tx,
                        crate::orm_runs::PROVIDER_SESSION_REBOUND_EVENT,
                        updated.session_id,
                        updated.id,
                        "provider_session_absence_rebound",
                        Some(lease.run_id().0),
                        now,
                    )
                    .await?;
                    claim_from_record(&updated, &claim_principal_reference).map_err(ai_error_to_orm)
                })
            })
            .await
            .map_err(map_transaction)
    }
}
