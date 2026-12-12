//! Session creation, archive, restore, and soft-deletion mutations.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::json;
use uuid::Uuid;

use super::service::OrmAiSessionService;
use super::support::{is_owner, normalize_title, session_view, validate_scope};
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_support::{
    content_context, map_orm, map_transaction, principal_identity, record_scope,
};
use crate::persistence::{
    AiSessionParticipantRecord, AiSessionRecord, AiSessionRecordWhereInput,
    CreateAiSessionParticipantRecordInput, CreateAiSessionRecordInput, UpdateAiSessionRecordInput,
};
use crate::{
    AiError, AiScope, AiSessionAction, AiSessionId, AiSessionTitleActor, AiSessionView,
    CreateAiSessionInput,
};

impl OrmAiSessionService {
    pub(super) async fn create_session_impl(
        &self,
        principal: &AuthPrincipal,
        input: CreateAiSessionInput,
    ) -> Result<AiSessionView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        let scope: AiScope = input.scope.into();
        validate_scope(&scope)?;
        self.require_scope(principal, &scope, AiSessionAction::Create)
            .await?;
        let execution_selection = match &self.execution_selection_resolver {
            Some(resolver) => Some(
                crate::session_execution::resolve_exact(
                    resolver.as_ref(),
                    principal,
                    &scope,
                    input.execution_selection.as_ref(),
                )
                .await?
                .encode()?,
            ),
            None if input.execution_selection.is_some() => {
                return Err(AiError::SessionExecutionUnavailable);
            }
            None => None,
        };
        let (title, title_source) = match input.title {
            Some(title) => (
                normalize_title(title, self.limits.maximum_title_bytes)?,
                AiSessionTitleActor::User.as_str().to_owned(),
            ),
            None => ("New chat".to_owned(), "default".to_owned()),
        };
        let session_id = Uuid::new_v4();
        let participant_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let (owner_principal_kind, owner_subject) = principal_identity(principal);
        let owner_subject = owner_subject.to_owned();
        let now = self.now_unix_seconds();
        let protection_policy = self.protection_policy(principal, &scope).await?;
        let protected_inbox_event = self
            .protect_value(
                &protection_policy,
                content_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &scope,
                ),
                json!({"sessionId": session_id, "state": "active"}),
            )
            .await?;
        let scope_for_insert = scope.clone();
        let session = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let session = tx
                        .insert::<AiSessionRecord>(CreateAiSessionRecordInput {
                            execution_selection,
                            id: session_id,
                            owner_principal_kind: owner_principal_kind.clone(),
                            owner_subject: owner_subject.clone(),
                            tenant_id: scope_for_insert.tenant_id.clone(),
                            scope_kind: scope_for_insert.kind.clone(),
                            scope_id: scope_for_insert.id.clone(),
                            title,
                            title_revision: 0,
                            title_source,
                            state: "active".to_owned(),
                            stream_head: 0,
                            message_head: 0,
                            last_activity_at: now,
                            archived_at: None,
                            deleted_at: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    tx.insert::<AiSessionParticipantRecord>(
                        CreateAiSessionParticipantRecordInput {
                            id: participant_id,
                            session_id,
                            principal_kind: owner_principal_kind.clone(),
                            principal_subject: owner_subject.clone(),
                            participant_role: "owner".to_owned(),
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                    append_inbox_event(
                        tx,
                        PreparedAiInboxEvent {
                            id: inbox_event_id,
                            principal_kind: owner_principal_kind,
                            principal_subject: owner_subject,
                            scope: scope_for_insert,
                            session_id,
                            event_type: "session_created".to_owned(),
                            protected_payload: protected_inbox_event,
                            created_at: now,
                        },
                    )
                    .await?;
                    Ok(session)
                })
            })
            .await
            .map_err(map_transaction)?;
        session_view(&session)
    }

    pub(super) async fn archive_session_impl(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<AiSessionView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        self.transition_session(principal, session_id, "active", "archived", true)
            .await
    }

    pub(super) async fn restore_session_impl(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<AiSessionView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        self.transition_session(principal, session_id, "archived", "active", false)
            .await
    }

    pub(super) async fn delete_session_impl(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
    ) -> Result<bool, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        self.require_session_policy(principal, session_id, AiSessionAction::Delete)
            .await?;
        let existing = AiSessionRecord::find_by_id(&self.database, &session_id.0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if !is_owner(principal, &existing) {
            return Err(AiError::NotFound);
        }
        if matches!(existing.state.as_str(), "deleting" | "deleted") {
            return Ok(true);
        }
        let scope = record_scope(&existing);
        self.require_scope(principal, &scope, AiSessionAction::Delete)
            .await?;
        let policy = self.protection_policy(principal, &scope).await?;
        let inbox_event_id = Uuid::new_v4();
        let protected_inbox_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &scope,
                ),
                json!({"sessionId": session_id.0, "state": "deleting"}),
            )
            .await?;
        let expected_kind = principal_identity(principal).0;
        let expected_subject = principal.subject().to_owned();
        let now = self.now_unix_seconds();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&session_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if session.owner_principal_kind != expected_kind
                        || session.owner_subject != expected_subject
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    if matches!(session.state.as_str(), "deleting" | "deleted") {
                        return Ok(true);
                    }
                    let outcome = tx
                        .compare_and_swap::<AiSessionRecord>(
                            &session.id,
                            session.row_version,
                            AiSessionRecordWhereInput::default(),
                            UpdateAiSessionRecordInput {
                                state: Some("deleting".to_owned()),
                                deleted_at: Some(Some(now)),
                                last_activity_at: Some(now),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    match outcome {
                        ConditionalUpdateOutcome::Updated(_) => {
                            append_inbox_event(
                                tx,
                                PreparedAiInboxEvent {
                                    id: inbox_event_id,
                                    principal_kind: expected_kind,
                                    principal_subject: expected_subject,
                                    scope,
                                    session_id: session_id.0,
                                    event_type: "session_deleting".to_owned(),
                                    protected_payload: protected_inbox_event,
                                    created_at: now,
                                },
                            )
                            .await?;
                            Ok(true)
                        }
                        ConditionalUpdateOutcome::NotFound => Err(OrmPublicError::not_found()),
                        ConditionalUpdateOutcome::Conflict => {
                            Err(OrmPublicError::new(OrmErrorCode::Conflict))
                        }
                    }
                })
            })
            .await
            .map_err(map_transaction)
    }

    async fn transition_session(
        &self,
        principal: &AuthPrincipal,
        session_id: AiSessionId,
        expected_state: &'static str,
        next_state: &'static str,
        archive: bool,
    ) -> Result<AiSessionView, AiError> {
        self.require_session_policy(principal, session_id, AiSessionAction::Archive)
            .await?;
        let visible = self
            .visible_session(principal, session_id, AiSessionAction::Archive)
            .await?
            .ok_or(AiError::NotFound)?;
        let scope = record_scope(&visible);
        let policy = self.protection_policy(principal, &scope).await?;
        let inbox_event_id = Uuid::new_v4();
        let protected_inbox_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_event_id,
                    "protected_payload",
                    &scope,
                ),
                json!({"sessionId": session_id.0, "state": next_state}),
            )
            .await?;
        let inbox_event_type = if archive {
            "session_archived"
        } else {
            "session_restored"
        };
        let (expected_kind, expected_subject) = principal_identity(principal);
        let expected_subject = expected_subject.to_owned();
        let now = self.now_unix_seconds();
        let record = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = tx
                        .find_by_id::<AiSessionRecord>(&session_id.0)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current.owner_principal_kind != expected_kind
                        || current.owner_subject != expected_subject
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    if current.state != expected_state {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let outcome = tx
                        .compare_and_swap::<AiSessionRecord>(
                            &current.id,
                            current.row_version,
                            AiSessionRecordWhereInput::default(),
                            UpdateAiSessionRecordInput {
                                state: Some(next_state.to_owned()),
                                archived_at: Some(archive.then_some(now)),
                                last_activity_at: Some(now),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    match outcome {
                        ConditionalUpdateOutcome::Updated(record) => {
                            if archive {
                                crate::orm_support::heap_future(|| {
                                    crate::orm_session_triage::on_session_archived(tx, &record, now)
                                })
                                .await?;
                            }
                            append_inbox_event(
                                tx,
                                PreparedAiInboxEvent {
                                    id: inbox_event_id,
                                    principal_kind: expected_kind,
                                    principal_subject: expected_subject,
                                    scope,
                                    session_id: session_id.0,
                                    event_type: inbox_event_type.to_owned(),
                                    protected_payload: protected_inbox_event,
                                    created_at: now,
                                },
                            )
                            .await?;
                            Ok(record)
                        }
                        ConditionalUpdateOutcome::NotFound => Err(OrmPublicError::not_found()),
                        ConditionalUpdateOutcome::Conflict => {
                            Err(OrmPublicError::new(OrmErrorCode::Conflict))
                        }
                    }
                })
            })
            .await
            .map_err(map_transaction)?;
        session_view(&record)
    }
}
