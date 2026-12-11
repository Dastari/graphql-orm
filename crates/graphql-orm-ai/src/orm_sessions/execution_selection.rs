//! Explicit session execution-selection pinning for legacy unbound sessions.

use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::json;
use uuid::Uuid;

use super::service::OrmAiSessionService;
use super::support::session_view;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_support::{content_context, map_transaction, record_scope};
use crate::persistence::{
    AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput,
    CreateAiSessionEventRecordInput, UpdateAiSessionRecordInput,
};
use crate::{AiError, AiSessionAction, AiSessionId, AiSessionView, AiSessionWakeup};

impl OrmAiSessionService {
    pub(super) async fn pin_execution_selection_impl(
        &self,
        principal: &AuthPrincipal,
        input: crate::PinAiSessionExecutionSelectionInput,
    ) -> Result<AiSessionView, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        let session = self
            .visible_session(
                principal,
                AiSessionId(input.session_id),
                AiSessionAction::Write,
            )
            .await?
            .ok_or(AiError::NotFound)?;
        if session.state != "active" {
            return Err(AiError::Conflict);
        }
        let resolver = self
            .execution_selection_resolver
            .as_ref()
            .ok_or(AiError::SessionExecutionUnavailable)?;
        let scope = record_scope(&session);
        let selection = crate::session_execution::resolve_exact(
            resolver.as_ref(),
            principal,
            &scope,
            Some(&input.execution_selection),
        )
        .await?;
        let encoded = selection.encode()?;
        if let Some(current) = &session.execution_selection {
            return if current == &encoded {
                session_view(&session)
            } else {
                Err(AiError::Conflict)
            };
        }
        let observed_binding =
            crate::orm_session_execution::legacy_binding(&self.database, session.id).await?;
        let observed_descriptor =
            crate::orm_session_execution::legacy_descriptor(&observed_binding)?;
        let descriptor = resolver
            .legacy_descriptor(
                principal,
                &scope,
                &selection,
                AiSessionId(session.id),
                &observed_descriptor,
            )
            .await?;
        if descriptor != observed_descriptor {
            return Err(AiError::SessionExecutionUnavailable);
        }
        let binding_version = observed_binding.row_version;
        let event_id = Uuid::new_v4();
        let inbox_id = Uuid::new_v4();
        let policy = self.protection_policy(principal, &scope).await?;
        let payload =
            json!({"sessionId":session.id,"selectionFingerprint":selection.fingerprint()});
        let protected_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &scope,
                ),
                payload.clone(),
            )
            .await?;
        let protected_inbox = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_inbox_events",
                    inbox_id,
                    "protected_payload",
                    &scope,
                ),
                payload,
            )
            .await?;
        let now = self.now_unix_seconds();
        let record = self
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = tx
                        .find_by_id::<AiSessionRecord>(&session.id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current.row_version != session.row_version
                        || current.execution_selection.is_some()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    if !crate::orm_session_execution::prove_legacy_selection(
                        tx,
                        &current,
                        &selection,
                        &descriptor,
                        binding_version,
                        now,
                    )
                    .await?
                    {
                        return Ok(None);
                    }
                    let sequence = current
                        .stream_head
                        .checked_add(1)
                        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                    let result = tx
                        .compare_and_swap::<AiSessionRecord>(
                            &current.id,
                            current.row_version,
                            AiSessionRecordWhereInput::default(),
                            UpdateAiSessionRecordInput {
                                execution_selection: Some(Some(encoded)),
                                stream_head: Some(sequence),
                                last_activity_at: Some(now),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let ConditionalUpdateOutcome::Updated(updated) = result else {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    };
                    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                        id: event_id,
                        session_id: current.id,
                        sequence,
                        event_type: "session_execution_pinned".to_owned(),
                        run_id: None,
                        causation_id: None,
                        correlation_id: event_id.to_string(),
                        protected_payload: protected_event,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    tx.queue_event(AiSessionWakeup {
                        session_id: current.id,
                        sequence,
                    });
                    append_inbox_event(
                        tx,
                        PreparedAiInboxEvent {
                            id: inbox_id,
                            principal_kind: current.owner_principal_kind,
                            principal_subject: current.owner_subject,
                            scope,
                            session_id: current.id,
                            event_type: "session_execution_pinned".to_owned(),
                            protected_payload: protected_inbox,
                            created_at: now,
                        },
                    )
                    .await?;
                    Ok(Some(updated))
                })
            })
            .await
            .map_err(map_transaction)?
            .ok_or(AiError::SessionExecutionUnavailable)?;
        session_view(&record)
    }
}
