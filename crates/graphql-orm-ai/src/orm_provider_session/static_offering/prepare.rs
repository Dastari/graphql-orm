//! Cleanup preparation for dedicated native static-offering resets.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::audit::append_audit;
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::validation::{
    ai_error_to_orm, cleanup_claim_from_record, descriptor_from_record, record_scope_from_binding,
    validate_active_claim,
};
use super::validation::validate_static_reset_graph;
use crate::orm_runs::canonical_second;
use crate::orm_support::map_transaction;
use crate::{
    AiError, AiProviderSessionClaim, AiProviderSessionCleanupClaim,
    AiProviderSessionDeletionRequest, AiProviderSessionState, AiRunLease,
};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn prepare_static_offering_reset_inner(
        &self,
        lease: &AiRunLease,
        claim: &AiProviderSessionClaim,
        request: &crate::AiProviderStaticOfferingResetRequest,
    ) -> Result<
        (
            AiProviderSessionCleanupClaim,
            AiProviderSessionDeletionRequest,
        ),
        AiError,
    > {
        let (current, session, scope) =
            crate::orm_support::heap_future(|| self.load_owned_active_context(lease)).await?;
        let policy =
            crate::orm_support::heap_future(|| self.protection_policy(current.principal(), &scope))
                .await?;
        let now = canonical_second(self.clock.now());
        let expiry = now
            .checked_add(self.limits.cleanup_lease_ttl())
            .map(|expiry| expiry.min(lease.lease_expires_at()))
            .filter(|expiry| *expiry > now)
            .ok_or(AiError::Conflict)?;
        let lease = lease.clone();
        let claim = claim.clone();
        let request = request.clone();
        let record = crate::orm_support::heap_future(|| {
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        validate_static_reset_graph(tx, &lease, &request, now).await?;
                        let record = crate::orm_support::heap_future(|| {
                            tx.find_by_id::<AiProviderSessionBindingRecord>(&claim.binding_id)
                        })
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                        validate_active_claim(&record, &claim, &lease, now)?;
                        if record.session_id != session.id
                            || record_scope_from_binding(&record) != scope
                            || descriptor_from_record(&record).map_err(ai_error_to_orm)?
                                != *request.planned.descriptor()
                            || record.transcript_fingerprint
                                != request.planned.transcript_fingerprint()
                            || (!request.definitely_unstarted_budget_denial
                                && record.installed_offering_fingerprint.as_deref()
                                    == Some(request.offering_fingerprint()))
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let cleanup_generation = record
                            .cleanup_generation
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let outcome = crate::orm_support::heap_future(|| {
                            tx.compare_and_swap::<AiProviderSessionBindingRecord>(
                                &record.id,
                                record.row_version,
                                AiProviderSessionBindingRecordWhereInput::default(),
                                UpdateAiProviderSessionBindingRecordInput {
                                    state: Some(
                                        AiProviderSessionState::CleanupInProgress.as_str().into(),
                                    ),
                                    last_run_id: Some(Some(lease.run_id().0)),
                                    claimed_run_id: Some(None),
                                    claimed_attempt_id: Some(None),
                                    claimed_run_lease_generation: Some(None),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    cleanup_owner: Some(Some(lease.worker_id().to_owned())),
                                    cleanup_generation: Some(cleanup_generation),
                                    cleanup_lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    cleanup_reason_code: Some(Some(
                                        if request.definitely_unstarted_budget_denial {
                                            "native_static_offering_budget_denied"
                                        } else {
                                            "native_static_offering_reset"
                                        }
                                        .into(),
                                    )),
                                    cleanup_next_attempt_at: Some(None),
                                    ..Default::default()
                                },
                            )
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        let ConditionalUpdateOutcome::Updated(updated) = outcome else {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        };
                        append_audit(
                            tx,
                            "ai.provider_session.static_offering_cleanup",
                            updated.id,
                            "native_static_offering_reset",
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
        let cleanup = cleanup_claim_from_record(&record)?;
        let deletion =
            crate::orm_support::heap_future(|| self.open_for_cleanup_inner(&cleanup, &policy))
                .await?;
        Ok((cleanup, deletion))
    }
}
