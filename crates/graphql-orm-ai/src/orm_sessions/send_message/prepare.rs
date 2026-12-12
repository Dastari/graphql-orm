//! Pre-transaction validation, content protection, and admission for message submission.

use agql_auth::AuthPrincipal;
use serde_json::json;
use uuid::Uuid;

use super::super::service::OrmAiSessionService;
use super::super::support::{bounded_prefix, message_content_hash};
use crate::message_preview::canonical_message_preview;
use crate::orm_support::{content_context, principal_identity, record_scope};
use crate::{AiError, AiScope, AiSessionAction, AiSessionId, SendAiMessageInput};

pub(super) struct PreparedMessageSubmission {
    pub(super) session_id: Uuid,
    pub(super) client_message_id: Uuid,
    pub(super) content_hash: String,
    pub(super) execution_selection: Option<String>,
    pub(super) principal_kind: String,
    pub(super) principal_subject: String,
    pub(super) scope: AiScope,
    pub(super) attachments: Vec<Uuid>,
    pub(super) message_id: Uuid,
    pub(super) block_id: Uuid,
    pub(super) run_id: Uuid,
    pub(super) event_id: Uuid,
    pub(super) inbox_event_id: Uuid,
    pub(super) protected_preview: serde_json::Value,
    pub(super) protected_content: serde_json::Value,
    pub(super) protected_event: serde_json::Value,
    pub(super) protected_inbox_event: serde_json::Value,
    pub(super) reference_blocks: Vec<(Uuid, serde_json::Value, i64)>,
    pub(super) reference_notices: Vec<crate::AiEntityReferenceNotice>,
    pub(super) principal_reference: serde_json::Value,
    pub(super) byte_count: i64,
    pub(super) line_count: i64,
    pub(super) now: i64,
}

impl OrmAiSessionService {
    pub(super) async fn prepare_message_submission(
        &self,
        principal: &AuthPrincipal,
        input: SendAiMessageInput,
    ) -> Result<PreparedMessageSubmission, AiError> {
        crate::principal_projection::refuse_delegated_request(principal)?;
        if input.text.trim().is_empty()
            || input.text.len() > self.limits.maximum_message_bytes
            || input.attachment_ids.len() > self.limits.maximum_attachments
        {
            return Err(AiError::InvalidInput(
                "message exceeds configured limits".to_owned(),
            ));
        }
        let mut deduplicated_attachments = input.attachment_ids.clone();
        deduplicated_attachments.sort_unstable();
        deduplicated_attachments.dedup();
        if deduplicated_attachments.len() != input.attachment_ids.len() {
            return Err(AiError::InvalidInput("duplicate attachment ID".to_owned()));
        }
        match &self.entity_references {
            Some(registry) => registry.validate(&input.references)?,
            None if input.references.is_empty() => {}
            None => {
                return Err(AiError::InvalidInput(
                    "entity references are not enabled".to_owned(),
                ));
            }
        }
        self.require_session_policy(
            principal,
            AiSessionId(input.session_id),
            AiSessionAction::Write,
        )
        .await?;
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
        let scope = record_scope(&session);
        let execution_selection = session.execution_selection.clone();
        match (
            &self.execution_selection_resolver,
            execution_selection.as_deref(),
        ) {
            (Some(selection_policy_resolver), Some(encoded)) => {
                let selection = crate::AiSessionExecutionSelection::decode(encoded)?;
                if selection_policy_resolver
                    .resolve(principal, &scope, Some(&selection.as_input()))
                    .await?
                    != selection
                {
                    return Err(AiError::SessionExecutionUnavailable);
                }
            }
            (Some(_), None) => return Err(AiError::SessionExecutionUnbound),
            (None, Some(_)) => return Err(AiError::SessionExecutionUnavailable),
            (None, None) => {}
        }

        let policy = self.protection_policy(principal, &scope).await?;
        let message_id = Uuid::new_v4();
        let block_id = Uuid::new_v4();
        let run_id = Uuid::new_v4();
        let event_id = Uuid::new_v4();
        let inbox_event_id = Uuid::new_v4();
        let content_hash =
            message_content_hash(&input.text, &deduplicated_attachments, &input.references);
        // Resolved only now: the sender is an established writer of this
        // session, and the hook runs as that sender. The answer is used for
        // the notices alone. Nothing it returned is stored: every later use
        // resolves the handle again for whoever is acting then.
        let reference_notices = match &self.entity_references {
            Some(registry) if !input.references.is_empty() => registry
                .resolve_outcomes(principal, &scope, &input.references)
                .await
                .iter()
                .zip(&input.references)
                .enumerate()
                .filter_map(|(position, (outcome, reference))| {
                    Some(crate::AiEntityReferenceNotice {
                        reference_index: i32::try_from(position).ok()?,
                        kind: reference.kind.clone(),
                        id: reference.id.clone(),
                        code: outcome.notice_code()?,
                    })
                })
                .collect(),
            _ => Vec::new(),
        };
        let mut reference_blocks = Vec::with_capacity(input.references.len());
        for reference in &input.references {
            let reference_block_id = Uuid::new_v4();
            let handle = crate::entity_references::stored_handle_content(reference);
            let handle_bytes = serde_json::to_vec(&handle)
                .map_err(|_| AiError::PersistenceFailed)?
                .len();
            let protected = self
                .protect_value(
                    &policy,
                    content_context(
                        "graphql_orm_ai_message_blocks",
                        reference_block_id,
                        "protected_content",
                        &scope,
                    ),
                    handle,
                )
                .await?;
            reference_blocks.push((
                reference_block_id,
                protected,
                i64::try_from(handle_bytes).map_err(|_| AiError::PersistenceFailed)?,
            ));
        }
        let preview = bounded_prefix(&input.text, self.limits.maximum_preview_bytes);
        let protected_preview = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_messages",
                    message_id,
                    "protected_preview",
                    &scope,
                ),
                canonical_message_preview(preview),
            )
            .await?;
        let protected_content = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_message_blocks",
                    block_id,
                    "protected_content",
                    &scope,
                ),
                json!({"text": input.text}),
            )
            .await?;
        let protected_event = self
            .protect_value(
                &policy,
                content_context(
                    "graphql_orm_ai_session_events",
                    event_id,
                    "protected_payload",
                    &scope,
                ),
                json!({"messageId": message_id, "runId": run_id}),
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
                json!({"sessionId": input.session_id, "messageId": message_id, "runId": run_id}),
            )
            .await?;
        let admitted = crate::principal_projection::request_admission_reference(
            self.principal_projection.as_deref(),
            principal,
        )?;
        let reference = match &self.run_authorization {
            Some(authorization) => {
                authorization
                    .issue(principal, &admitted, input.session_id, run_id)
                    .await?
            }
            None => admitted,
        };
        if let Some(admission) = &self.submission_admission {
            admission.admit(&reference).await?;
        }
        let principal_reference =
            serde_json::to_value(reference).map_err(|_| AiError::PersistenceFailed)?;
        let (principal_kind, principal_subject) = principal_identity(principal);
        let principal_subject = principal_subject.to_owned();
        let line_count = input.text.lines().count().max(1) as i64;
        let byte_count = input.text.len() as i64;
        let now = self.now_unix_seconds();

        Ok(PreparedMessageSubmission {
            session_id: input.session_id,
            client_message_id: input.client_message_id,
            content_hash,
            execution_selection,
            principal_kind,
            principal_subject,
            scope,
            attachments: deduplicated_attachments,
            message_id,
            block_id,
            run_id,
            event_id,
            inbox_event_id,
            protected_preview,
            protected_content,
            protected_event,
            protected_inbox_event,
            reference_blocks,
            reference_notices,
            principal_reference,
            byte_count,
            line_count,
            now,
        })
    }
}
