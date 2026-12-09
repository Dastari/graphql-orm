//! Provider-session cleanup cursor opening and absence-proof completion.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::Duration;

use super::super::audit::append_cleanup_completion_audit;
use super::super::record::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use super::super::service::OrmAiProviderSessionService;
use super::super::validation::validate_cleanup_claim;
use crate::orm_runs::canonical_second;
use crate::orm_support::{map_orm, map_transaction};
use crate::{
    AiContentProtectionPolicy, AiError, AiProviderSessionAbsenceProof,
    AiProviderSessionCleanupClaim, AiProviderSessionDeletionRequest, AiProviderSessionState,
};

impl OrmAiProviderSessionService {
    pub(in crate::orm_provider_session) async fn open_for_cleanup_inner(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        policy: &AiContentProtectionPolicy,
    ) -> Result<AiProviderSessionDeletionRequest, AiError> {
        let now = canonical_second(self.clock.now());
        let record = AiProviderSessionBindingRecord::find_by_id(&self.database, &claim.binding_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        validate_cleanup_claim(&record, claim, now).map_err(map_orm)?;
        let cursor = self.open_cursor(&record, policy).await?;
        Ok(AiProviderSessionDeletionRequest::new(claim.clone(), cursor))
    }

    pub(in crate::orm_provider_session) async fn complete_cleanup_inner(
        &self,
        claim: &AiProviderSessionCleanupClaim,
        proof: AiProviderSessionAbsenceProof,
    ) -> Result<(), AiError> {
        let now = canonical_second(self.clock.now());
        let observed_at = canonical_second(proof.observed_at());
        if proof.binding_id() != claim.binding_id
            || observed_at > now
            || observed_at < now - Duration::hours(1)
        {
            return Err(AiError::InvalidInput(
                "invalid provider-session absence proof".to_owned(),
            ));
        }
        let claim = claim.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let record = tx
                        .find_by_id::<AiProviderSessionBindingRecord>(&claim.binding_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    validate_cleanup_claim(&record, &claim, now)?;
                    if proof.cursor_fingerprint() != record.cursor_fingerprint {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiProviderSessionBindingRecord>(
                            &record.id,
                            record.row_version,
                            AiProviderSessionBindingRecordWhereInput {
                                state: Some(StringFilter {
                                    eq: Some(
                                        AiProviderSessionState::CleanupInProgress
                                            .as_str()
                                            .to_owned(),
                                    ),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            },
                            UpdateAiProviderSessionBindingRecordInput {
                                protected_cursor: Some(None),
                                state: Some(AiProviderSessionState::Deleted.as_str().to_owned()),
                                claimed_run_id: Some(None),
                                claimed_attempt_id: Some(None),
                                claimed_run_lease_generation: Some(None),
                                claim_owner: Some(None),
                                claim_expires_at: Some(None),
                                cleanup_owner: Some(None),
                                cleanup_lease_expires_at: Some(None),
                                cleanup_next_attempt_at: Some(None),
                                provider_absence_observed_at: Some(Some(
                                    observed_at.unix_timestamp(),
                                )),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    append_cleanup_completion_audit(tx, &record, observed_at).await
                })
            })
            .await
            .map_err(map_transaction)
    }
}
