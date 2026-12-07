use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use super::service::OrmAiSessionRetentionService;
use super::support::ProviderSessionCleanupOutcome;
use crate::orm_provider_session::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
    UpdateAiProviderSessionBindingRecordInput,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::{AiAuditEventRecord, AiSessionRecord, CreateAiAuditEventRecordInput};
use crate::{AiError, AiOrmBackend, AiProviderSessionState};

impl OrmAiSessionRetentionService {
    pub(super) async fn request_provider_session_cleanup(
        &self,
        session_id: Uuid,
        now: i64,
    ) -> Result<ProviderSessionCleanupOutcome, AiError> {
        let result = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if session.state != "deleting" {
                        return Ok(ProviderSessionCleanupOutcome::Absent);
                    }
                    let records = tx
                        .query::<AiProviderSessionBindingRecord>()
                        .filter(AiProviderSessionBindingRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(2)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if records.is_empty() {
                        return Ok(ProviderSessionCleanupOutcome::Absent);
                    }
                    if records.len() != 1 {
                        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                    }
                    let record = &records[0];
                    match AiProviderSessionState::from_persisted(&record.state) {
                        Some(
                            AiProviderSessionState::Active
                            | AiProviderSessionState::Claimed
                            | AiProviderSessionState::ParkedWait,
                        ) => {
                            let outcome = tx
                                .compare_and_swap::<AiProviderSessionBindingRecord>(
                                    &record.id,
                                    record.row_version,
                                    AiProviderSessionBindingRecordWhereInput {
                                        state: Some(StringFilter {
                                            eq: Some(record.state.clone()),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    },
                                    UpdateAiProviderSessionBindingRecordInput {
                                        state: Some(
                                            AiProviderSessionState::CleanupRequired
                                                .as_str()
                                                .to_owned(),
                                        ),
                                        // A claimed or parked cursor belongs to
                                        // that run; the same run must not be
                                        // offered a fresh rebind afterwards.
                                        last_run_id: Some(
                                            record.claimed_run_id.or(record.last_run_id),
                                        ),
                                        claimed_run_id: Some(None),
                                        claimed_attempt_id: Some(None),
                                        claimed_run_lease_generation: Some(None),
                                        claim_owner: Some(None),
                                        claim_expires_at: Some(None),
                                        cleanup_owner: Some(None),
                                        cleanup_lease_expires_at: Some(None),
                                        cleanup_next_attempt_at: Some(Some(now)),
                                        cleanup_reason_code: Some(Some(
                                            "owning_session_deleting".to_owned(),
                                        )),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                                actor_principal_kind: "system".to_owned(),
                                actor_subject: "session-retention".to_owned(),
                                action: "require_provider_session_cleanup".to_owned(),
                                resource_kind: "ai_provider_session".to_owned(),
                                resource_reference: record.id.to_string(),
                                outcome: "allowed".to_owned(),
                                reason_code: "owning_session_deleting".to_owned(),
                                correlation_id: Uuid::new_v4().to_string(),
                                causation_id: Some(session_id.to_string()),
                                policy_version: None,
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            Ok(ProviderSessionCleanupOutcome::Requested)
                        }
                        Some(AiProviderSessionState::Deleted)
                            if record.protected_cursor.is_none()
                                && record
                                    .provider_absence_observed_at
                                    .is_some_and(|observed_at| observed_at > 0)
                                && crate::valid_sha256(&record.cursor_fingerprint)
                                && record.claimed_run_id.is_none()
                                && record.claimed_attempt_id.is_none()
                                && record.claimed_run_lease_generation.is_none()
                                && record.claim_owner.is_none()
                                && record.claim_expires_at.is_none()
                                && record.cleanup_owner.is_none()
                                && record.cleanup_lease_expires_at.is_none() =>
                        {
                            if !tx
                                .delete_by_id::<AiProviderSessionBindingRecord>(&record.id)
                                .await
                                .map_err(OrmPublicError::from)?
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            Ok(ProviderSessionCleanupOutcome::Absent)
                        }
                        // An unknown state cannot be proved safe to delete;
                        // keep this session blocked without failing the pass.
                        _ => Ok(ProviderSessionCleanupOutcome::Blocked),
                    }
                })
            })
            .await;
        match result {
            Ok(outcome) => Ok(outcome),
            Err(error) if error.public_error().code == OrmErrorCode::Conflict => {
                Ok(ProviderSessionCleanupOutcome::Blocked)
            }
            Err(error) => Err(map_transaction(error)),
        }
    }
}

/// Moves an idle retained provider-side thread to exact-reference cleanup
/// because retention purged content it still holds.
pub(super) async fn retire_purged_provider_session(
    tx: &mut graphql_orm::graphql::orm::MutationContext<'_, AiOrmBackend>,
    binding: &AiProviderSessionBindingRecord,
    now: i64,
) -> Result<(), OrmPublicError> {
    const REASON: &str = "provider_session_content_purged";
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
                state: Some(AiProviderSessionState::CleanupRequired.as_str().to_owned()),
                cleanup_owner: Some(None),
                cleanup_lease_expires_at: Some(None),
                cleanup_next_attempt_at: Some(Some(now)),
                cleanup_reason_code: Some(Some(REASON.to_owned())),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "system".to_owned(),
        actor_subject: "session-retention".to_owned(),
        action: "require_provider_session_cleanup".to_owned(),
        resource_kind: "ai_provider_session".to_owned(),
        resource_reference: binding.id.to_string(),
        outcome: "allowed".to_owned(),
        reason_code: REASON.to_owned(),
        correlation_id: Uuid::new_v4().to_string(),
        causation_id: Some(binding.session_id.to_string()),
        policy_version: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
