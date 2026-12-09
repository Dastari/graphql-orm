use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{IntFilter, UuidFilter};
use graphql_orm::graphql::orm::MutationContext;
use uuid::Uuid;

use super::super::stored_responses;
use crate::AiOrmBackend;
use crate::orm_provider_session::{
    AiProviderSessionBindingRecord, AiProviderSessionBindingRecordWhereInput,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, AiContextCheckpointRecord,
    AiContextCheckpointRecordWhereInput, AiInboxEventRecord, AiInboxEventRecordWhereInput,
    AiMessageRecord, AiMessageRecordWhereInput, AiSessionEventRecord,
    AiSessionEventRecordWhereInput, AiSubscriptionWaiterRecord,
    AiSubscriptionWaiterRecordWhereInput,
};

pub(super) async fn verify_content_dependencies_exhausted(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
) -> Result<bool, OrmPublicError> {
    let remaining_provider_sessions = tx
        .query::<AiProviderSessionBindingRecord>()
        .filter(AiProviderSessionBindingRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if !remaining_provider_sessions.is_empty() {
        return Ok(false);
    }
    // Every retained provider response must have been handed
    // to the stored-response ledger's deletion first.
    if stored_responses::session_has_retained_responses(tx, session_id).await? {
        return Ok(false);
    }

    let remaining_events = tx
        .query::<AiSessionEventRecord>()
        .filter(AiSessionEventRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let remaining_inbox = tx
        .query::<AiInboxEventRecord>()
        .filter(AiInboxEventRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            payload_purged_at: Some(IntFilter {
                is_null: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let remaining_context = tx
        .query::<AiContextCheckpointRecord>()
        .filter(AiContextCheckpointRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let remaining_message_content = tx
        .query::<AiMessageRecord>()
        .filter(AiMessageRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            content_purged_at: Some(IntFilter {
                is_null: Some(true),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let remaining_attachments = tx
        .query::<AiAttachmentRecord>()
        .filter(AiAttachmentRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let remaining_subscription_waiters = tx
        .query::<AiSubscriptionWaiterRecord>()
        .filter(AiSubscriptionWaiterRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(1)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    if !remaining_events.is_empty()
        || !remaining_inbox.is_empty()
        || !remaining_context.is_empty()
        || !remaining_message_content.is_empty()
        || !remaining_attachments.is_empty()
        || !remaining_subscription_waiters.is_empty()
    {
        return Ok(false);
    }

    Ok(true)
}
