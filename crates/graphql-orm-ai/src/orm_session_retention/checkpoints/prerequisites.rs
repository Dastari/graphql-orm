use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, UuidFilter};
use graphql_orm::graphql::orm::RetentionContext;
use uuid::Uuid;

use super::super::support::bounded_retention_rows;
use super::super::validation::{
    proposal_state_is_terminal, run_state_is_retention_closed, validate_proposal,
    validate_proposal_item,
};
use super::context::DeletingCheckpointLimits;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiAttachmentRecord, AiAttachmentRecordWhereInput, AiContextCheckpointRecord,
    AiContextCheckpointRecordWhereInput, AiMessageRecord, AiMessageRecordWhereInput,
    AiProposalItemRecord, AiProposalItemRecordWhereInput, AiProposalRecord,
    AiProposalRecordWhereInput, AiRunRecord, AiRunRecordWhereInput, AiSessionEventRecord,
    AiSessionEventRecordWhereInput, AiSessionRecord,
};
use crate::{AiOrmBackend, AiRunState};

pub(super) async fn verify_session_content_purged(
    maintenance: &mut RetentionContext<'_, AiOrmBackend>,
    session_id: Uuid,
    session: &AiSessionRecord,
    now: i64,
    limits: &DeletingCheckpointLimits,
) -> Result<bool, OrmPublicError> {
    let remaining_events = maintenance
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
    let remaining_context = maintenance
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
    let maximum_proposals = usize::try_from(limits.proposal_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let remaining_proposals = bounded_retention_rows!(
        maintenance,
        AiProposalRecord,
        AiProposalRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_proposals,
        limits.retention_query_page_size
    );
    if remaining_proposals.overflowed {
        return Ok(false);
    }
    let maximum_proposal_items = usize::try_from(limits.proposal_item_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let mut proposal_item_count = 0usize;
    for proposal in remaining_proposals.rows {
        validate_proposal(&proposal, session)?;
        if proposal.payload_purged_at.is_none()
            || proposal.protected_payload.is_some()
            || proposal.source_references.is_some()
            || !proposal_state_is_terminal(&proposal, now)
        {
            return Ok(false);
        }
        let proposal_runs = maintenance
            .query::<AiRunRecord>()
            .filter(AiRunRecordWhereInput {
                id: Some(UuidFilter {
                    eq: Some(proposal.run_id),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .internal_limit(2)
            .fetch_all()
            .await
            .map_err(OrmPublicError::from)?;
        if proposal_runs.len() != 1 {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        let proposal_run = &proposal_runs[0];
        if proposal_run.session_id != session_id
            || !AiRunState::from_persisted(&proposal_run.state)
                .is_some_and(run_state_is_retention_closed)
        {
            return Ok(false);
        }
        let remaining_items = maximum_proposal_items
            .checked_sub(proposal_item_count)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let mut items = bounded_retention_rows!(
            maintenance,
            AiProposalItemRecord,
            AiProposalItemRecordWhereInput {
                proposal_id: Some(UuidFilter {
                    eq: Some(proposal.id),
                    ..Default::default()
                }),
                ..Default::default()
            },
            remaining_items,
            limits.retention_query_page_size
        );
        if items.overflowed {
            return Ok(false);
        }
        let expected_items = usize::try_from(proposal.item_count)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        if items.rows.len() > expected_items
            || (!items.rows.is_empty() && items.rows.len() != expected_items)
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        items.rows.sort_by_key(|item| (item.item_index, item.id));
        proposal_item_count = proposal_item_count
            .checked_add(items.rows.len())
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        for (index, item) in items.rows.iter().enumerate() {
            validate_proposal_item(item, proposal.id, index)?;
            if item.protected_suggested_value.is_some()
                || item.protected_rationale.is_some()
                || item.source_references.is_some()
                || item.protected_review_value.is_some()
            {
                return Ok(false);
            }
        }
    }
    let remaining_message_content = maintenance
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
    let remaining_attachments = maintenance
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
    if !remaining_events.is_empty()
        || !remaining_context.is_empty()
        || !remaining_message_content.is_empty()
        || !remaining_attachments.is_empty()
    {
        return Ok(false);
    }
    Ok(true)
}
