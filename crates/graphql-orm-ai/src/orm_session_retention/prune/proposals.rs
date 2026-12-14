use std::collections::HashSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};

use super::super::support::bounded_retention_rows;
use super::super::validation::{
    proposal_state_is_terminal, run_state_is_retention_closed, validate_proposal,
    validate_proposal_item,
};
use super::context::{PruneLimits, load_runs_by_id};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{
    AiProposalItemRecord, AiProposalItemRecordWhereInput, AiProposalRecord,
    AiProposalRecordWhereInput, AiSessionRecord, UpdateAiProposalItemRecordInput,
    UpdateAiProposalRecordInput,
};
use crate::{AiOrmBackend, AiRunState};

#[derive(Default)]
pub(super) struct ProposalPurgeOutcome {
    pub(super) purged: usize,
    pub(super) blocked: bool,
}

pub(super) async fn purge_session_proposals(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    session: &AiSessionRecord,
    limits: &PruneLimits,
    now: i64,
    filtering_excluded: bool,
) -> Result<ProposalPurgeOutcome, OrmPublicError> {
    let mut outcome = ProposalPurgeOutcome::default();
    let maximum_proposals = usize::try_from(limits.proposal_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let proposals = bounded_retention_rows!(
        tx,
        AiProposalRecord,
        AiProposalRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session.id),
                ..Default::default()
            }),
            ..Default::default()
        },
        maximum_proposals,
        limits.retention_query_page_size
    );
    if proposals.overflowed {
        outcome.blocked = true;
        return Ok(outcome);
    }
    if !filtering_excluded {
        if !proposals.rows.is_empty() {
            outcome.blocked = true;
        }
        return Ok(outcome);
    }
    let maximum_items = usize::try_from(limits.proposal_item_limit)
        .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
    let mut proposal_groups = Vec::with_capacity(proposals.rows.len());
    let mut item_count = 0usize;
    for proposal in proposals.rows {
        validate_proposal(&proposal, session)?;
        let remaining_items = maximum_items
            .checked_sub(item_count)
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        let mut items = bounded_retention_rows!(
            tx,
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
            outcome.blocked = true;
            break;
        }
        let expected_items = usize::try_from(proposal.item_count)
            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
        if items.rows.len() > expected_items
            || (!items.rows.is_empty() && items.rows.len() != expected_items)
        {
            return Err(OrmPublicError::new(OrmErrorCode::InternalError));
        }
        items.rows.sort_by_key(|item| (item.item_index, item.id));
        item_count = item_count
            .checked_add(items.rows.len())
            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
        for (index, item) in items.rows.iter().enumerate() {
            validate_proposal_item(item, proposal.id, index)?;
        }
        proposal_groups.push((proposal, items.rows));
    }
    if !outcome.blocked {
        let proposal_run_ids = proposal_groups
            .iter()
            .map(|(proposal, _)| proposal.run_id)
            .collect::<HashSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let proposal_runs_by_id = load_runs_by_id(tx, &proposal_run_ids).await?;
        for (proposal, _items) in &proposal_groups {
            let Some(run) = proposal_runs_by_id.get(&proposal.run_id) else {
                return Err(OrmPublicError::new(OrmErrorCode::InternalError));
            };
            let run_state = AiRunState::from_persisted(&run.state)
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
            if run.session_id != session.id || !run_state_is_retention_closed(run_state) {
                outcome.blocked = true;
                break;
            }
            if proposal.payload_purged_at.is_some() {
                if proposal.protected_payload.is_some()
                    || proposal.source_references.is_some()
                    || !proposal_state_is_terminal(proposal, now)
                {
                    return Err(OrmPublicError::new(OrmErrorCode::InternalError));
                }
                continue;
            }
            if proposal.protected_payload.is_none()
                || proposal.source_references.is_none()
                || !proposal_state_is_terminal(proposal, now)
            {
                outcome.blocked = true;
                break;
            }
        }
    }
    if !outcome.blocked {
        for (proposal, items) in proposal_groups {
            if proposal.payload_purged_at.is_some() {
                // Repair a proposal marked purged by an earlier filtered pass
                // while one or more item rows remained unpurged.
                let mut repaired = false;
                for item in items {
                    if !proposal_item_has_protected_content(&item) {
                        continue;
                    }
                    purge_proposal_item(tx, proposal.id, &item).await?;
                    repaired = true;
                }
                if repaired {
                    outcome.purged += 1;
                }
                continue;
            }
            for item in items {
                purge_proposal_item(tx, proposal.id, &item).await?;
            }
            let updated = tx
                .compare_and_swap::<AiProposalRecord>(
                    &proposal.id,
                    proposal.row_version,
                    AiProposalRecordWhereInput {
                        session_id: Some(UuidFilter {
                            eq: Some(session.id),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    UpdateAiProposalRecordInput {
                        protected_payload: Some(None),
                        source_references: Some(None),
                        payload_purged_at: Some(Some(now)),
                        state: (proposal.state == "pending_review").then(|| "expired".to_owned()),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
            if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
            }
            outcome.purged += 1;
        }
    }
    Ok(outcome)
}

fn proposal_item_has_protected_content(item: &AiProposalItemRecord) -> bool {
    item.protected_suggested_value.is_some()
        || item.protected_rationale.is_some()
        || item.source_references.is_some()
        || item.protected_review_value.is_some()
}

async fn purge_proposal_item(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    proposal_id: uuid::Uuid,
    item: &AiProposalItemRecord,
) -> Result<(), OrmPublicError> {
    let updated = tx
        .compare_and_swap::<AiProposalItemRecord>(
            &item.id,
            item.row_version,
            AiProposalItemRecordWhereInput {
                proposal_id: Some(UuidFilter {
                    eq: Some(proposal_id),
                    ..Default::default()
                }),
                ..Default::default()
            },
            UpdateAiProposalItemRecordInput {
                protected_suggested_value: Some(None),
                protected_rationale: Some(None),
                source_references: Some(None),
                protected_review_value: Some(None),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(())
}
