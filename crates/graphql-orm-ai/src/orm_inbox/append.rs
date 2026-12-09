//! Atomic principal-inbox event append and deterministic stream identity.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use serde_json::Value;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::orm_configuration::scope_key;
use crate::persistence::{
    AiInboxEventRecord, AiInboxStreamRecord, AiInboxStreamRecordWhereInput,
    CreateAiInboxEventRecordInput, CreateAiInboxStreamRecordInput, UpdateAiInboxStreamRecordInput,
};
use crate::{AiInboxWakeup, AiOrmBackend, AiScope};

/// Protected inbox event prepared before an atomic application-state commit.
pub(crate) struct PreparedAiInboxEvent {
    pub id: Uuid,
    pub principal_kind: String,
    pub principal_subject: String,
    pub scope: AiScope,
    pub session_id: Uuid,
    pub event_type: String,
    pub protected_payload: Value,
    pub created_at: i64,
}

/// Appends one event and advances its principal stream in the caller's exact
/// ORM transaction.
pub(crate) async fn append_inbox_event(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    event: PreparedAiInboxEvent,
) -> Result<i64, OrmPublicError> {
    if !valid_event_type(&event.event_type)
        || event.principal_kind.trim().is_empty()
        || event.principal_kind.len() > 128
        || event.principal_subject.trim().is_empty()
        || event.principal_subject.len() > 512
    {
        return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
    }
    let stream_id = inbox_stream_id(&event.principal_kind, &event.principal_subject);
    let stream = match tx
        .find_by_id::<AiInboxStreamRecord>(&stream_id)
        .await
        .map_err(OrmPublicError::from)?
    {
        Some(stream) => stream,
        None => tx
            .insert::<AiInboxStreamRecord>(CreateAiInboxStreamRecordInput {
                id: stream_id,
                principal_kind: event.principal_kind.clone(),
                principal_subject: event.principal_subject.clone(),
                stream_head: 0,
                minimum_retained_sequence: 1,
                last_event_at: event.created_at,
            })
            .await
            .map_err(OrmPublicError::from)?,
    };
    if stream.principal_kind != event.principal_kind
        || stream.principal_subject != event.principal_subject
        || stream.stream_head < 0
        || stream.minimum_retained_sequence < 1
        || stream.minimum_retained_sequence > stream.stream_head.saturating_add(1)
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let sequence = stream
        .stream_head
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let updated = tx
        .compare_and_swap::<AiInboxStreamRecord>(
            &stream.id,
            stream.row_version,
            AiInboxStreamRecordWhereInput {
                principal_kind: Some(StringFilter {
                    eq: Some(event.principal_kind.clone()),
                    ..Default::default()
                }),
                principal_subject: Some(StringFilter {
                    eq: Some(event.principal_subject.clone()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiInboxStreamRecordInput {
                stream_head: Some(sequence),
                last_event_at: Some(event.created_at),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    tx.insert::<AiInboxEventRecord>(CreateAiInboxEventRecordInput {
        id: event.id,
        principal_kind: event.principal_kind.clone(),
        principal_subject: event.principal_subject.clone(),
        scope_key: scope_key(&event.scope),
        scope_kind: event.scope.kind,
        scope_id: event.scope.id,
        tenant_id: event.scope.tenant_id,
        sequence,
        session_id: Some(event.session_id),
        event_type: event.event_type,
        protected_payload: Some(event.protected_payload),
        payload_purged_at: None,
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.queue_event(AiInboxWakeup {
        principal_kind: event.principal_kind,
        principal_subject: event.principal_subject,
        sequence,
    });
    Ok(sequence)
}

pub(crate) fn inbox_stream_id(principal_kind: &str, principal_subject: &str) -> Uuid {
    let mut hash = Sha256::new();
    hash.update(b"graphql-orm-ai/inbox-stream/v1\0");
    hash.update(principal_kind.as_bytes());
    hash.update(b"\0");
    hash.update(principal_subject.as_bytes());
    let digest = hash.finalize();
    let mut bytes = [0_u8; 16];
    bytes.copy_from_slice(&digest[..16]);
    bytes[6] = (bytes[6] & 0x0f) | 0x80;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    Uuid::from_bytes(bytes)
}

fn valid_event_type(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
}
