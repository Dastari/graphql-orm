//! Provider-session run inspection, disposition, binding, rebinding, claim, open, and heartbeat.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::OffsetDateTime;
use uuid::Uuid;

use super::audit::{append_audit, append_provider_session_disclosure};
use super::cleanup::{cleanup_required_update, is_pre_dispatch_rebind_cleanup_reason};
use super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    CreateAiProviderSessionBindingRecordInput, UpdateAiProviderSessionBindingRecordInput,
};
use super::service::OrmAiProviderSessionService;
use super::static_offering::validate_static_reset_graph;
use super::validation::{
    ai_error_to_orm, binding_view, claim_from_record, descriptor_from_record,
    record_scope_from_binding, validate_active_claim, validate_binding_record,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{canonical_second, load_and_validate_active_lease};
use crate::orm_support::{map_orm, map_transaction, principal_identity, record_scope};
use crate::persistence::{AiMessageRecord, AiSessionRecord};
use crate::{
    AiError, AiOpenedProviderSession, AiProviderSessionBindRequest, AiProviderSessionBindingView,
    AiProviderSessionClaim, AiProviderSessionDescriptor, AiProviderSessionRebindAuthorization,
    AiProviderSessionRunDisposition, AiProviderSessionState, AiProviderSessionTurnPlan, AiRunLease,
    AiRunState, AiSessionId, ai_scope_key, provider_kind_value,
    provider_session::MAXIMUM_PROVIDER_SESSION_REBIND_AUTHORIZATION_TTL,
};

impl OrmAiProviderSessionService {
    pub(super) async fn inspect_for_run_inner(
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

    pub(super) async fn disposition_for_run_inner(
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
                                && !crate::orm_runs::run_provider_dispatch_possible(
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

    pub(super) async fn bind_for_run_inner(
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

    pub(super) async fn rebind_for_run_inner(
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

    pub(super) async fn claim_for_run_inner(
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

    pub(super) async fn open_for_run_inner(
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

    pub(super) async fn heartbeat_inner(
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
