//! Rebind and budget-denial rebind authorization for native static-offering resets.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;
use time::{Duration, OffsetDateTime};

use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::validation::{
    ai_error_to_orm, descriptor_from_record, record_scope_from_binding, validate_binding_record,
};
use super::validation::validate_static_reset_graph;
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::{
    AiError, AiProviderSessionCleanupClaim, AiProviderSessionRebindAuthorization,
    AiProviderSessionState, AiRunLease,
    provider_session::MAXIMUM_PROVIDER_SESSION_REBIND_AUTHORIZATION_TTL,
};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn authorize_static_offering_rebind_inner(
        &self,
        lease: &AiRunLease,
        cleanup: &AiProviderSessionCleanupClaim,
        request: &crate::AiProviderStaticOfferingResetRequest,
    ) -> Result<AiProviderSessionRebindAuthorization, AiError> {
        let (current, session, scope) =
            crate::orm_support::heap_future(|| self.load_owned_active_context(lease)).await?;
        crate::orm_support::heap_future(|| self.protection_policy(current.principal(), &scope))
            .await?;
        let now = canonical_second(self.clock.now());
        let expires_at = now
            .checked_add(MAXIMUM_PROVIDER_SESSION_REBIND_AUTHORIZATION_TTL)
            .map(|expiry| expiry.min(lease.lease_expires_at()))
            .filter(|expiry| *expiry > now)
            .ok_or(AiError::Conflict)?;
        let lease = lease.clone();
        let cleanup = cleanup.clone();
        let request = request.clone();
        crate::orm_support::heap_future(|| {
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        validate_static_reset_graph(tx, &lease, &request, now).await?;
                        let record = crate::orm_support::heap_future(|| {
                            tx.find_by_id::<AiProviderSessionBindingRecord>(&cleanup.binding_id)
                        })
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                        validate_binding_record(&record)?;
                        if record.session_id != session.id
                            || record_scope_from_binding(&record) != scope
                            || record.state != AiProviderSessionState::Deleted.as_str()
                            || record.protected_cursor.is_some()
                            || record.last_run_id != Some(lease.run_id().0)
                            || record.cleanup_generation != cleanup.cleanup_generation
                            || record.cleanup_reason_code.as_deref()
                                != Some(if request.definitely_unstarted_budget_denial {
                                    "native_static_offering_budget_denied"
                                } else {
                                    "native_static_offering_reset"
                                })
                            || descriptor_from_record(&record).map_err(ai_error_to_orm)?
                                != *request.planned.descriptor()
                            || record.transcript_fingerprint
                                != request.planned.transcript_fingerprint()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let provider_absence_observed_at = record
                            .provider_absence_observed_at
                            .and_then(|value| OffsetDateTime::from_unix_timestamp(value).ok())
                            .filter(|observed| {
                                *observed <= now && *observed >= now - Duration::hours(1)
                            })
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        Ok(AiProviderSessionRebindAuthorization {
                            binding_id: record.id,
                            session_id: lease.session_id(),
                            run_id: lease.run_id(),
                            attempt_id: lease.attempt_id(),
                            run_lease_generation: lease.lease_generation(),
                            binding_row_version: record.row_version,
                            binding_claim_generation: record.claim_generation,
                            cleanup_generation: record.cleanup_generation,
                            provider_absence_observed_at,
                            expires_at,
                            principal_reference: lease.principal_reference().clone(),
                            scope,
                            descriptor: request.planned.descriptor().clone(),
                            transcript_fingerprint: request
                                .planned
                                .transcript_fingerprint()
                                .to_owned(),
                            static_offering_reset: Some(request),
                        })
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    pub(in crate::orm_provider_session) async fn authorize_static_offering_budget_rebind_inner(
        &self,
        lease: &AiRunLease,
        request: &crate::AiProviderStaticOfferingResetRequest,
    ) -> Result<(AiProviderSessionRebindAuthorization, String), AiError> {
        if !request.definitely_unstarted_budget_denial {
            return Err(AiError::Conflict);
        }
        let (_, session, _) =
            crate::orm_support::heap_future(|| self.load_owned_active_context(lease)).await?;
        let records = crate::orm_support::heap_future(|| {
            AiProviderSessionBindingRecord::query(self.database.pool())
                .filter(AiProviderSessionBindingRecordWhereInput {
                    session_id: Some(UuidFilter {
                        eq: Some(session.id),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .limit(2)
                .fetch_all()
        })
        .await
        .map_err(|_| AiError::PersistenceFailed)?;
        let [record] = records.as_slice() else {
            return Err(AiError::Conflict);
        };
        if record.state != AiProviderSessionState::Deleted.as_str()
            || record.cleanup_reason_code.as_deref() != Some("native_static_offering_budget_denied")
            || !crate::valid_sha256(&record.cursor_fingerprint)
        {
            return Err(AiError::Conflict);
        }
        // The tombstone retains the exact old cursor fingerprint and cleanup generation.
        // It has no opened bytes; confirmed absence and current original graph are checked
        // again transactionally by the dedicated authorization method below.
        let cleanup = AiProviderSessionCleanupClaim {
            binding_id: record.id,
            session_id: lease.session_id(),
            scope: record_scope_from_binding(record),
            descriptor: request.planned.descriptor().clone(),
            cleanup_worker_id: lease.worker_id().to_owned(),
            cleanup_generation: record.cleanup_generation,
            cleanup_expires_at: lease.lease_expires_at(),
            row_version: record.row_version,
        };
        let authorization = crate::orm_support::heap_future(|| {
            self.authorize_static_offering_rebind_inner(lease, &cleanup, request)
        })
        .await?;
        Ok((authorization, record.cursor_fingerprint.clone()))
    }
}
