use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use uuid::Uuid;

use super::super::support::delete_ids_exact;
use super::context::{PruneLimits, SessionPruneTarget, validate_context_checkpoint_row};
use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiContextCheckpointRecord, AiContextCheckpointRecordWhereInput, AiInboxEventRecord,
    AiInboxEventRecordWhereInput, AiSessionEventRecord, AiSessionEventRecordWhereInput,
    UpdateAiInboxEventRecordInput,
};

pub(super) struct CollectedEventsAndContext {
    pub(super) event_ids: Vec<Uuid>,
    pub(super) live_delta_events_deleted: usize,
    pub(super) deleting_session_events_deleted: usize,
    pub(super) inbox_events: Vec<AiInboxEventRecord>,
    pub(super) deleting_session_inbox_payloads_purged: usize,
    pub(super) context_checkpoint_ids: Vec<Uuid>,
    pub(super) deleting_session_context_checkpoints_deleted: usize,
}

pub(super) async fn collect_events_and_context(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    target: &SessionPruneTarget,
    limits: &PruneLimits,
    now: i64,
) -> Result<CollectedEventsAndContext, OrmPublicError> {
    let session = &target.session;
    let deletion_cutoff_reached = target.deletion_cutoff_reached;
    let delta_cutoff = now
        .checked_sub(target.policy.delta_retention_seconds)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let event_rows = tx
        .query::<AiSessionEventRecord>()
        .filter(AiSessionEventRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            event_type: (!deletion_cutoff_reached).then(|| StringFilter {
                in_list: Some(vec![
                    "provider_live_delta".to_owned(),
                    "provider_activity".to_owned(),
                ]),
                ..Default::default()
            }),
            ..Default::default()
        })
        .default_order()
        .internal_limit(limits.event_limit)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    let mut previous_event_sequence = None;
    let mut event_ids = Vec::new();
    for row in event_rows {
        if row.session_id != session.id
            || (!deletion_cutoff_reached
                && !matches!(
                    row.event_type.as_str(),
                    "provider_live_delta" | "provider_activity"
                ))
            || row.sequence <= 0
            || row.sequence > session.stream_head
            || previous_event_sequence.is_some_and(|value| row.sequence <= value)
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        previous_event_sequence = Some(row.sequence);
        if deletion_cutoff_reached || row.created_at <= delta_cutoff {
            event_ids.push(row.id);
        }
    }
    let deleting_session_events_deleted = if deletion_cutoff_reached {
        event_ids.len()
    } else {
        0
    };
    let live_delta_events_deleted = if deletion_cutoff_reached {
        0
    } else {
        event_ids.len()
    };

    let inbox_event_rows = if deletion_cutoff_reached {
        tx.query::<AiInboxEventRecord>()
            .filter(AiInboxEventRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session.id),
                    ..Default::default()
                }),
                payload_purged_at: Some(IntFilter {
                    is_null: Some(true),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .default_order()
            .internal_limit(limits.inbox_event_limit)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?
    } else {
        Vec::new()
    };
    let mut inbox_events = Vec::with_capacity(inbox_event_rows.len());
    let mut previous_inbox_sequence = None;
    for event in inbox_event_rows {
        if event.id.is_nil()
            || event.session_id != Some(session.id)
            || event.principal_kind != session.owner_principal_kind
            || event.principal_subject != session.owner_subject
            || event.scope_key != target.exact_scope_key
            || event.scope_kind != session.scope_kind
            || event.scope_id != session.scope_id
            || event.tenant_id != session.tenant_id
            || event.sequence <= 0
            || event.protected_payload.is_none()
            || event.payload_purged_at.is_some()
            || previous_inbox_sequence.is_some_and(|sequence| event.sequence <= sequence)
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        previous_inbox_sequence = Some(event.sequence);
        inbox_events.push(event);
    }
    let deleting_session_inbox_payloads_purged = inbox_events.len();

    let context_checkpoint_rows = if deletion_cutoff_reached {
        tx.query::<AiContextCheckpointRecord>()
            .filter(AiContextCheckpointRecordWhereInput {
                session_id: Some(UuidFilter {
                    eq: Some(session.id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .default_order()
            .internal_limit(limits.context_checkpoint_limit)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?
    } else {
        Vec::new()
    };
    let mut context_checkpoint_ids = Vec::new();
    for checkpoint in context_checkpoint_rows {
        validate_context_checkpoint_row(&checkpoint, session)?;
        context_checkpoint_ids.push(checkpoint.id);
    }
    let deleting_session_context_checkpoints_deleted = context_checkpoint_ids.len();

    Ok(CollectedEventsAndContext {
        event_ids,
        live_delta_events_deleted,
        deleting_session_events_deleted,
        inbox_events,
        deleting_session_inbox_payloads_purged,
        context_checkpoint_ids,
        deleting_session_context_checkpoints_deleted,
    })
}

pub(super) async fn apply_events_and_context(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session_id: Uuid,
    collected: &CollectedEventsAndContext,
    now: i64,
) -> Result<(), OrmPublicError> {
    delete_ids_exact::<AiSessionEventRecord>(tx, &collected.event_ids).await?;
    for event in &collected.inbox_events {
        let outcome = tx
            .compare_and_swap::<AiInboxEventRecord>(
                &event.id,
                event.row_version,
                AiInboxEventRecordWhereInput {
                    session_id: Some(UuidFilter {
                        eq: Some(session_id),
                        ..Default::default()
                    }),
                    payload_purged_at: Some(IntFilter {
                        is_null: Some(true),
                        ..Default::default()
                    }),
                    ..Default::default()
                },
                UpdateAiInboxEventRecordInput {
                    protected_payload: Some(None),
                    payload_purged_at: Some(Some(now)),
                    ..Default::default()
                },
            )
            .await
            .map_err(OrmPublicError::from)?;
        if !matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    }
    delete_ids_exact::<AiContextCheckpointRecord>(tx, &collected.context_checkpoint_ids).await?;
    Ok(())
}
