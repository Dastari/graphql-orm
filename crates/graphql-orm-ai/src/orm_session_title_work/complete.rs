use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::json;
use uuid::Uuid;

use super::records::validate_active_claim_record;
use super::service::OrmAiSessionTitleWorkService;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_runs::canonical_second;
use crate::orm_sessions::{normalize_title, session_title_hash, session_view};
use crate::orm_support::{content_context, map_transaction, principal_identity, record_scope};
use crate::persistence::{
    AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput, AiSessionTitleWorkRecord,
    AiSessionTitleWorkRecordWhereInput, CreateAiSessionEventRecordInput,
    UpdateAiSessionRecordInput, UpdateAiSessionTitleWorkRecordInput,
};
use crate::{
    AiError, AiSessionAction, AiSessionTitleActor, AiSessionTitleCommitOutcome,
    AiSessionTitleWorkClaim, AiSessionWakeup,
};

enum TitleCompletion {
    Applied(Box<AiSessionRecord>),
    Superseded,
}

impl OrmAiSessionTitleWorkService {
    pub(super) async fn complete_impl(
        &self,
        claim: &AiSessionTitleWorkClaim,
        title: String,
    ) -> Result<AiSessionTitleCommitOutcome, AiError> {
        let title = normalize_title(title, self.limits.maximum_title_bytes)?;
        let title_hash = session_title_hash(&title, AiSessionTitleActor::ReviewedTitleWorker);
        let resolved = self.resolve_current(&claim.principal_reference).await?;
        let observed = self
            .load_owned_session(
                resolved.principal(),
                claim.session_id,
                AiSessionAction::Write,
            )
            .await?;
        let scope = record_scope(&observed);
        let policy = self.protection_policy(resolved.principal(), &scope).await?;
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let next_revision = claim
            .expected_title_revision
            .checked_add(1)
            .ok_or(AiError::Conflict)?;
        let protected_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &scope,
                ),
                json!({
                    "sessionId": claim.session_id.0,
                    "title": title,
                    "titleRevision": next_revision,
                    "actor": AiSessionTitleActor::ReviewedTitleWorker.as_str(),
                }),
            )
            .await?;
        let protected_inbox_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &scope,
                ),
                json!({
                    "sessionId": claim.session_id.0,
                    "title": title,
                    "titleRevision": next_revision,
                    "actor": AiSessionTitleActor::ReviewedTitleWorker.as_str(),
                }),
            )
            .await?;
        let (principal_kind, principal_subject) = principal_identity(resolved.principal());
        let principal_subject = principal_subject.to_owned();
        let now = canonical_second(self.clock.now());
        let claim = claim.clone();
        let outcome = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let work = tx
                        .find_by_id::<AiSessionTitleWorkRecord>(&claim.work_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if work.state == "superseded" {
                        return Ok(TitleCompletion::Superseded);
                    }
                    if work.state == "completed" {
                        if work.result_title_hash.as_deref() != Some(title_hash.as_str()) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&claim.session_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if session.owner_principal_kind != principal_kind
                            || session.owner_subject != principal_subject
                        {
                            return Err(OrmPublicError::not_found());
                        }
                        return Ok(TitleCompletion::Applied(Box::new(session)));
                    }
                    validate_active_claim_record(&work, &claim, now)?;
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&claim.session_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if session.owner_principal_kind != principal_kind
                        || session.owner_subject != principal_subject
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    if session.deleted_at.is_some()
                        || !matches!(session.state.as_str(), "active" | "archived")
                        || record_scope(&session) != scope
                        || session.title_source != "default"
                        || session.title_revision != claim.expected_title_revision
                    {
                        let updated = tx
                            .compare_and_swap::<AiSessionTitleWorkRecord>(
                                &work.id,
                                work.row_version,
                                AiSessionTitleWorkRecordWhereInput::default(),
                                UpdateAiSessionTitleWorkRecordInput {
                                    state: Some("superseded".to_owned()),
                                    lease_owner: Some(None),
                                    lease_expires_at: Some(None),
                                    next_attempt_at: Some(None),
                                    completed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        return Ok(TitleCompletion::Superseded);
                    }
                    let event_sequence = session
                        .stream_head
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let updated_session = tx
                        .compare_and_swap::<AiSessionRecord>(
                            &session.id,
                            session.row_version,
                            AiSessionRecordWhereInput::default(),
                            UpdateAiSessionRecordInput {
                                title: Some(title.clone()),
                                title_revision: Some(next_revision),
                                title_source: Some(
                                    AiSessionTitleActor::ReviewedTitleWorker.as_str().to_owned(),
                                ),
                                stream_head: Some(event_sequence),
                                last_activity_at: Some(now.unix_timestamp()),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let ConditionalUpdateOutcome::Updated(updated_session) = updated_session else {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    };
                    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                        id: event_id,
                        session_id: claim.session_id.0,
                        sequence: event_sequence,
                        event_type: "session_title_changed".to_owned(),
                        run_id: None,
                        causation_id: Some(claim.work_id.to_string()),
                        correlation_id: claim.work_id.to_string(),
                        protected_payload: protected_event,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    append_inbox_event(
                        tx,
                        PreparedAiInboxEvent {
                            id: inbox_event_id,
                            principal_kind,
                            principal_subject,
                            scope,
                            session_id: claim.session_id.0,
                            event_type: "session_title_changed".to_owned(),
                            protected_payload: protected_inbox_event,
                            created_at: now.unix_timestamp(),
                        },
                    )
                    .await?;
                    tx.queue_event(AiSessionWakeup {
                        session_id: claim.session_id.0,
                        sequence: event_sequence,
                    });
                    let updated_work = tx
                        .compare_and_swap::<AiSessionTitleWorkRecord>(
                            &work.id,
                            work.row_version,
                            AiSessionTitleWorkRecordWhereInput::default(),
                            UpdateAiSessionTitleWorkRecordInput {
                                state: Some("completed".to_owned()),
                                lease_owner: Some(None),
                                lease_expires_at: Some(None),
                                next_attempt_at: Some(None),
                                result_title_hash: Some(Some(title_hash)),
                                completed_at: Some(Some(now.unix_timestamp())),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(updated_work, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    Ok(TitleCompletion::Applied(Box::new(updated_session)))
                })
            })
            .await
            .map_err(map_transaction)?;
        Ok(match outcome {
            TitleCompletion::Applied(session) => {
                AiSessionTitleCommitOutcome::Applied(session_view(&session)?)
            }
            TitleCompletion::Superseded => AiSessionTitleCommitOutcome::Superseded,
        })
    }
}
