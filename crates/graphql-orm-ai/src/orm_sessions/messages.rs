use agql_auth::AuthPrincipal;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::json;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use super::service::OrmAiSessionService;
use crate::message_preview::canonical_message_preview;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{content_context, map_transaction, principal_identity, record_scope};
use crate::persisted_state::{AttachmentQuarantineState, AttachmentScanState};
use crate::persistence::{
    AiAttachmentRecord, AiMessageBlockRecord, AiMessageRecord, AiMessageRecordWhereInput,
    AiRunRecord, AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput,
    AiSessionTitleWorkRecord, CreateAiMessageBlockRecordInput, CreateAiMessageRecordInput,
    CreateAiRunRecordInput, CreateAiSessionEventRecordInput, CreateAiSessionTitleWorkRecordInput,
    UpdateAiAttachmentRecordInput, UpdateAiSessionRecordInput,
};
use crate::{
    AiError, AiSessionAction, AiSessionId, AiSessionWakeup, SendAiMessageInput,
    SendAiMessagePayload,
};

impl OrmAiSessionService {
    pub(super) async fn send_message_impl(
        &self,
        principal: &AuthPrincipal,
        input: SendAiMessageInput,
    ) -> Result<SendAiMessagePayload, AiError> {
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
        let session_id = input.session_id;
        let client_message_id = input.client_message_id;
        let attachments = deduplicated_attachments;
        let now = self.now_unix_seconds();

        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let existing = tx
                        .query::<AiMessageRecord>()
                        .filter(AiMessageRecordWhereInput {
                            session_id: Some(UuidFilter {
                                eq: Some(session_id),
                                ..Default::default()
                            }),
                            client_message_id: Some(UuidFilter {
                                eq: Some(client_message_id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(1)
                        .fetch_one()
                        .await
                        .map_err(OrmPublicError::from)?;
                    if let Some(existing) = existing {
                        if existing.content_hash.as_deref() != Some(content_hash.as_str()) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let Some(run_id) = existing.run_id else {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        };
                        // The stored message is unchanged. The notices are
                        // the caller's current ones: a notice describes what a
                        // reference resolves to now, and nothing resolved is
                        // stored to replay.
                        return Ok(SendAiMessagePayload {
                            message_id: existing.id,
                            run_id,
                            reference_notices,
                        });
                    }

                    let current = tx
                        .find_by_id::<AiSessionRecord>(&session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current.owner_principal_kind != principal_kind
                        || current.owner_subject != principal_subject
                    {
                        return Err(OrmPublicError::not_found());
                    }
                    if current.state != "active"
                        || current.execution_selection != execution_selection
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    for attachment_id in &attachments {
                        let attachment = tx
                            .find_by_id::<AiAttachmentRecord>(attachment_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if attachment.owner_principal_kind != principal_kind
                            || attachment.owner_subject != principal_subject
                            || attachment.session_id != session_id
                            || attachment.deleted_at.is_some()
                            || attachment.quarantine_state
                                != AttachmentQuarantineState::Released.as_str()
                            || AttachmentScanState::from_persisted(&attachment.scan_state)
                                != Some(AttachmentScanState::Clean)
                        {
                            return Err(OrmPublicError::not_found());
                        }
                    }

                    let message_sequence = current.message_head.saturating_add(1);
                    let event_sequence = current.stream_head.saturating_add(1);
                    let outcome = tx
                        .compare_and_swap::<AiSessionRecord>(
                            &current.id,
                            current.row_version,
                            AiSessionRecordWhereInput::default(),
                            UpdateAiSessionRecordInput {
                                message_head: Some(message_sequence),
                                stream_head: Some(event_sequence),
                                last_activity_at: Some(now),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }

                    tx.insert::<AiMessageRecord>(CreateAiMessageRecordInput {
                        id: message_id,
                        session_id,
                        sequence: message_sequence,
                        message_role: "user".to_owned(),
                        author_principal_kind: Some(principal_kind.clone()),
                        author_subject: Some(principal_subject.clone()),
                        client_message_id: Some(client_message_id),
                        content_hash: Some(content_hash),
                        run_id: Some(run_id),
                        provider_kind: None,
                        provider_model: None,
                        protected_preview: Some(protected_preview),
                        block_count: i64::try_from(reference_blocks.len())
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?
                            .saturating_add(1),
                        completion_state: "complete".to_owned(),
                        finalized_at: Some(now),
                        content_purged_at: None,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    tx.insert::<AiMessageBlockRecord>(CreateAiMessageBlockRecordInput {
                        id: block_id,
                        message_id,
                        block_index: 0,
                        block_kind: "text".to_owned(),
                        protected_content,
                        byte_count,
                        line_count,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    for (position, (id, protected_content, byte_count)) in
                        reference_blocks.into_iter().enumerate()
                    {
                        let block_index = i64::try_from(position)
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?
                            .saturating_add(1);
                        tx.insert::<AiMessageBlockRecord>(CreateAiMessageBlockRecordInput {
                            id,
                            message_id,
                            block_index,
                            block_kind: crate::AI_ENTITY_REFERENCE_BLOCK_KIND.to_owned(),
                            protected_content,
                            byte_count,
                            line_count: 1,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                    }
                    tx.insert::<AiRunRecord>(CreateAiRunRecordInput {
                        recovery_epoch_id: None,
                        execution_selection: current.execution_selection.clone(),
                        id: run_id,
                        session_id,
                        input_message_id: message_id,
                        principal_reference: principal_reference.clone(),
                        state: "queued".to_owned(),
                        attempt_id: None,
                        lease_owner: None,
                        lease_generation: 0,
                        lease_expires_at: None,
                        lease_heartbeat_at: None,
                        retry_count: 0,
                        next_attempt_at: Some(now),
                        error_code: None,
                        latest_checkpoint_id: None,
                        cancellation_request_id: None,
                        cancellation_requested_at: None,
                        recovery_examined_at: 0,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    if current.message_head == 0 {
                        tx.insert::<AiSessionTitleWorkRecord>(
                            CreateAiSessionTitleWorkRecordInput {
                                id: session_id,
                                session_id,
                                input_message_id: message_id,
                                principal_reference,
                                expected_title_revision: current.title_revision,
                                state: "queued".to_owned(),
                                lease_owner: None,
                                lease_generation: 0,
                                lease_expires_at: None,
                                retry_count: 0,
                                next_attempt_at: Some(now),
                                error_code: None,
                                result_title_hash: None,
                                completed_at: None,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    }
                    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                        id: event_id,
                        session_id,
                        sequence: event_sequence,
                        event_type: "message_queued".to_owned(),
                        run_id: Some(run_id),
                        causation_id: Some(client_message_id.to_string()),
                        correlation_id: client_message_id.to_string(),
                        protected_payload: protected_event,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    tx.queue_event(AiSessionWakeup {
                        session_id,
                        sequence: event_sequence,
                    });
                    append_inbox_event(
                        tx,
                        PreparedAiInboxEvent {
                            id: inbox_event_id,
                            principal_kind: principal_kind.clone(),
                            principal_subject: principal_subject.clone(),
                            scope,
                            session_id,
                            event_type: "message_queued".to_owned(),
                            protected_payload: protected_inbox_event,
                            created_at: now,
                        },
                    )
                    .await?;
                    crate::orm_support::heap_future(|| {
                        crate::orm_session_triage::on_user_input_queued(tx, &current, now)
                    })
                    .await?;
                    for attachment_id in attachments {
                        let updated = tx
                            .update_by_id::<AiAttachmentRecord>(
                                &attachment_id,
                                UpdateAiAttachmentRecordInput {
                                    message_id: Some(Some(message_id)),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if updated.is_none() {
                            return Err(OrmPublicError::not_found());
                        }
                    }
                    Ok(SendAiMessagePayload {
                        message_id,
                        run_id,
                        reference_notices,
                    })
                })
            })
            .await
            .map_err(map_transaction)
    }
}

fn bounded_prefix(value: &str, maximum_bytes: usize) -> &str {
    if value.len() <= maximum_bytes {
        return value;
    }
    let mut end = maximum_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    &value[..end]
}

fn message_content_hash(
    text: &str,
    attachment_ids: &[Uuid],
    references: &[crate::AiEntityReferenceInput],
) -> String {
    let mut hash = Sha256::new();
    hash.update(b"graphql-orm-ai/message/v1\0");
    hash.update((text.len() as u64).to_be_bytes());
    hash.update(text.as_bytes());
    for id in attachment_ids {
        hash.update(id.as_bytes());
    }
    // A message without references keeps its original hash, so stored
    // idempotency records stay valid. References bind in submission order.
    if !references.is_empty() {
        hash.update(b"\0graphql-orm-ai/message-references/v1\0");
        hash.update((references.len() as u64).to_be_bytes());
        for reference in references {
            for part in [&reference.kind, &reference.id] {
                hash.update((part.len() as u64).to_be_bytes());
                hash.update(part.as_bytes());
            }
        }
    }
    hex::encode(hash.finalize())
}
