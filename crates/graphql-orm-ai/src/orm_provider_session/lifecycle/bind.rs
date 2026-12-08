//! Initial provider-session binding creation for an active run.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;
use time::OffsetDateTime;
use uuid::Uuid;

use super::super::audit::append_audit;
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    CreateAiProviderSessionBindingRecordInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::validation::{ai_error_to_orm, claim_from_record};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, load_and_validate_active_lease};
use crate::orm_support::{map_transaction, principal_identity, record_scope};
use crate::persistence::{AiMessageRecord, AiSessionRecord};
use crate::{
    AiError, AiProviderSessionBindRequest, AiProviderSessionClaim, AiProviderSessionState,
    AiRunLease, AiRunState, ai_scope_key, provider_kind_value,
};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn bind_for_run_inner(
        &self,
        lease: &AiRunLease,
        request: AiProviderSessionBindRequest,
    ) -> Result<AiProviderSessionClaim, AiError> {
        let (current, observed_session, scope) = self.load_owned_active_context(lease).await?;
        let policy = self.protection_policy(current.principal(), &scope).await?;
        let now = canonical_second(self.clock.now());
        let binding_id = Uuid::new_v4();
        let (
            descriptor,
            cursor,
            transcript_fingerprint,
            provider_expires_at,
            installed_offering_fingerprint,
        ) = request.into_parts();
        let absolute_expires_at = now
            .checked_add(self.limits.absolute_lifetime())
            .ok_or(AiError::PersistenceFailed)?;
        let idle_expires_at = now
            .checked_add(self.limits.idle_ttl())
            .ok_or(AiError::PersistenceFailed)?;
        if provider_expires_at.is_some_and(|expiry| expiry <= now) {
            return Err(AiError::InvalidInput(
                "invalid provider-session expiry".to_owned(),
            ));
        }
        let expected_owner = principal_identity(current.principal());
        let expected_owner_kind = expected_owner.0;
        let expected_owner_subject = expected_owner.1.to_owned();
        let (protected_cursor, cursor_kind, cursor_fingerprint) = self
            .protect_cursor(
                binding_id,
                lease.session_id(),
                &expected_owner_kind,
                &expected_owner_subject,
                &scope,
                &policy,
                &descriptor,
                cursor,
            )
            .await?;
        let claim_expires_at = now
            .checked_add(self.limits.claim_lease_ttl())
            .map(|expiry| expiry.min(lease.lease_expires_at()))
            .filter(|expiry| *expiry > now)
            .ok_or(AiError::Conflict)?;
        let principal_reference = serde_json::to_value(lease.principal_reference())
            .map_err(|_| AiError::PersistenceFailed)?;
        let principal_reference_for_insert = principal_reference.clone();
        let descriptor_for_insert = descriptor.clone();
        let lease = lease.clone();
        let claim_principal_reference = lease.principal_reference().clone();
        let scope_for_insert = scope.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current_run = load_and_validate_active_lease(tx, &lease, now).await?;
                    if current_run.state != AiRunState::Running.as_str() {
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
                        || record_scope(&session) != scope_for_insert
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
                        || input.sequence != session.message_head
                        || input.sequence <= 0
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let existing = tx
                        .query::<AiProviderSessionBindingRecord>()
                        .filter(AiProviderSessionBindingRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session.id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !existing.is_empty() {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let inserted = tx
                        .insert::<AiProviderSessionBindingRecord>(
                            CreateAiProviderSessionBindingRecordInput {
                                id: binding_id,
                                session_id: session.id,
                                owner_principal_kind: expected_owner_kind.clone(),
                                owner_subject: expected_owner_subject.clone(),
                                principal_reference: principal_reference_for_insert,
                                scope_key: ai_scope_key(&scope_for_insert),
                                scope_kind: scope_for_insert.kind.clone(),
                                scope_id: scope_for_insert.id.clone(),
                                tenant_id: scope_for_insert.tenant_id.clone(),
                                provider_kind: provider_kind_value(
                                    descriptor_for_insert.provider_kind(),
                                )
                                .map_err(ai_error_to_orm)?,
                                provider_profile_id: descriptor_for_insert
                                    .provider_profile_id()
                                    .to_owned(),
                                provider_model: descriptor_for_insert.provider_model().to_owned(),
                                registration_fingerprint: descriptor_for_insert
                                    .registration_fingerprint()
                                    .to_owned(),
                                protocol_version: descriptor_for_insert
                                    .protocol_version()
                                    .to_owned(),
                                policy_fingerprint: descriptor_for_insert
                                    .policy_fingerprint()
                                    .to_owned(),
                                cursor_kind,
                                cursor_fingerprint,
                                installed_offering_fingerprint,
                                protected_cursor: Some(protected_cursor),
                                through_message_sequence: input.sequence - 1,
                                transcript_fingerprint,
                                last_run_id: None,
                                last_assistant_message_id: None,
                                state: AiProviderSessionState::Claimed.as_str().to_owned(),
                                claimed_run_id: Some(lease.run_id().0),
                                claimed_attempt_id: Some(lease.attempt_id()),
                                claimed_run_lease_generation: Some(lease.lease_generation()),
                                claim_owner: Some(lease.worker_id().to_owned()),
                                claim_generation: 1,
                                claim_expires_at: Some(claim_expires_at.unix_timestamp()),
                                parked_wait_kind: None,
                                parked_wait_id: None,
                                park_generation: 0,
                                parked_source_checkpoint_id: None,
                                parked_source_checkpoint_fingerprint: None,
                                parked_checkpoint_id: None,
                                parked_checkpoint_fingerprint: None,
                                parked_continuation_fingerprint: None,
                                parked_confirmed_at: None,
                                parked_expires_at: None,
                                parked_reclaimed_at: None,
                                provider_expires_at: provider_expires_at
                                    .map(OffsetDateTime::unix_timestamp),
                                idle_expires_at: idle_expires_at.unix_timestamp(),
                                absolute_expires_at: absolute_expires_at.unix_timestamp(),
                                cleanup_owner: None,
                                cleanup_generation: 0,
                                cleanup_lease_expires_at: None,
                                cleanup_retry_count: 0,
                                cleanup_next_attempt_at: None,
                                cleanup_reason_code: None,
                                provider_absence_observed_at: None,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    append_audit(
                        tx,
                        "ai.provider_session.bound",
                        inserted.id,
                        "provider_session_bound_empty",
                        lease.run_id().0,
                        now,
                    )
                    .await?;
                    claim_from_record(&inserted, &claim_principal_reference)
                        .map_err(ai_error_to_orm)
                })
            })
            .await
            .map_err(map_transaction)
    }
}
