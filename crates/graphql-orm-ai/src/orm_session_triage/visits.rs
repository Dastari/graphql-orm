use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::service::OrmAiSessionTriageService;
use super::views::{build_visit_view, visit_record_id};
use crate::orm_support::{map_transaction, principal_identity};
use crate::persistence::{
    AiSessionRecord, AiSessionVisitRecord, AiSessionVisitRecordWhereInput,
    CreateAiSessionVisitRecordInput, UpdateAiSessionVisitRecordInput,
};
use crate::{
    AiError, AiSessionAction, AiSessionId, AiSessionVisitView, MarkAiSessionUnreadInput,
    MarkAiSessionVisitedInput,
};

impl OrmAiSessionTriageService {
    pub(super) async fn mark_session_visited_impl(
        &self,
        principal: &AuthPrincipal,
        input: MarkAiSessionVisitedInput,
    ) -> Result<AiSessionVisitView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if input.session_id.is_nil() {
            return Err(AiError::InvalidInput("invalid session ID".to_owned()));
        }
        let now = self.now_unix();
        if let Some(visited_at) = input.visited_at {
            let max_allowed = now.saturating_add(self.limits.maximum_visit_future_skew_seconds());
            if visited_at < 0 || visited_at > max_allowed {
                return Err(AiError::InvalidInput(
                    "invalid session visit timestamp".to_owned(),
                ));
            }
        }
        let session = self
            .visible_session(
                principal,
                AiSessionId(input.session_id),
                AiSessionAction::Read,
            )
            .await?
            .ok_or(AiError::NotFound)?;
        let (principal_kind, principal_subject) = principal_identity(principal);
        let principal_subject = principal_subject.to_owned();
        let visit_id = visit_record_id(session.id, &principal_kind, &principal_subject);
        let requested_visited_at = input.visited_at;
        let (current_session, saved) = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current_session = tx
                        .find_by_id::<AiSessionRecord>(&session.id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current_session.owner_principal_kind != principal_kind
                        || current_session.owner_subject != principal_subject
                        || current_session.deleted_at.is_some()
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    let (effective_visited_at, visited_stream_head) = match requested_visited_at {
                        Some(ts) => {
                            let stream_head = (ts >= current_session.last_activity_at)
                                .then_some(current_session.stream_head);
                            (ts, stream_head)
                        }
                        None => (
                            now.max(current_session.last_activity_at),
                            Some(current_session.stream_head),
                        ),
                    };
                    let existing = tx
                        .find_by_id::<AiSessionVisitRecord>(&visit_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let saved = match existing {
                        Some(record) => {
                            if record.session_id != current_session.id
                                || record.principal_kind != principal_kind
                                || record.principal_subject != principal_subject
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            let updated = tx
                                .compare_and_swap::<AiSessionVisitRecord>(
                                    &record.id,
                                    record.row_version,
                                    AiSessionVisitRecordWhereInput::default(),
                                    UpdateAiSessionVisitRecordInput {
                                        last_visited_at: Some(Some(effective_visited_at)),
                                        last_visited_stream_head: Some(visited_stream_head),
                                        marked_unread_at: Some(None),
                                        last_updated_at: Some(now),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            let ConditionalUpdateOutcome::Updated(saved) = updated else {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            };
                            saved
                        }
                        None => tx
                            .insert::<AiSessionVisitRecord>(CreateAiSessionVisitRecordInput {
                                id: visit_id,
                                session_id: current_session.id,
                                principal_kind,
                                principal_subject,
                                last_visited_at: Some(effective_visited_at),
                                last_visited_stream_head: visited_stream_head,
                                marked_unread_at: None,
                                last_updated_at: now,
                            })
                            .await
                            .map_err(OrmPublicError::from)?,
                    };
                    Ok((current_session, saved))
                })
            })
            .await
            .map_err(map_transaction)?;
        Ok(build_visit_view(&current_session, &saved))
    }

    pub(super) async fn mark_session_unread_impl(
        &self,
        principal: &AuthPrincipal,
        input: MarkAiSessionUnreadInput,
    ) -> Result<AiSessionVisitView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if input.session_id.is_nil() {
            return Err(AiError::InvalidInput("invalid session ID".to_owned()));
        }
        let session = self
            .visible_session(
                principal,
                AiSessionId(input.session_id),
                AiSessionAction::Read,
            )
            .await?
            .ok_or(AiError::NotFound)?;
        let (principal_kind, principal_subject) = principal_identity(principal);
        let principal_subject = principal_subject.to_owned();
        let visit_id = visit_record_id(session.id, &principal_kind, &principal_subject);
        let now = self.now_unix();
        let (current_session, saved) = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current_session = tx
                        .find_by_id::<AiSessionRecord>(&session.id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current_session.owner_principal_kind != principal_kind
                        || current_session.owner_subject != principal_subject
                        || current_session.deleted_at.is_some()
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    let existing = tx
                        .find_by_id::<AiSessionVisitRecord>(&visit_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let saved = match existing {
                        Some(record) => {
                            if record.session_id != current_session.id
                                || record.principal_kind != principal_kind
                                || record.principal_subject != principal_subject
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                            }
                            let updated = tx
                                .compare_and_swap::<AiSessionVisitRecord>(
                                    &record.id,
                                    record.row_version,
                                    AiSessionVisitRecordWhereInput::default(),
                                    UpdateAiSessionVisitRecordInput {
                                        marked_unread_at: Some(Some(now)),
                                        last_updated_at: Some(now),
                                        ..Default::default()
                                    },
                                )
                                .await
                                .map_err(OrmPublicError::from)?;
                            let ConditionalUpdateOutcome::Updated(saved) = updated else {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            };
                            saved
                        }
                        None => tx
                            .insert::<AiSessionVisitRecord>(CreateAiSessionVisitRecordInput {
                                id: visit_id,
                                session_id: current_session.id,
                                principal_kind,
                                principal_subject,
                                last_visited_at: None,
                                last_visited_stream_head: None,
                                marked_unread_at: Some(now),
                                last_updated_at: now,
                            })
                            .await
                            .map_err(OrmPublicError::from)?,
                    };
                    Ok((current_session, saved))
                })
            })
            .await
            .map_err(map_transaction)?;
        Ok(build_visit_view(&current_session, &saved))
    }
}
