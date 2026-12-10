//! Entrypoint orchestrating metadata-only native checkpoint expiry validation.

use std::collections::HashMap;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::RetentionContext;
use uuid::Uuid;

use super::super::validation::run_state_is_retention_closed;
use super::binding::verify_session_bindings;
use super::cohort::{ToolCohortValidation, verify_tool_cohort};
use super::group::{OUTCOME, SOURCE, group, hash};
use super::lifecycle::verify_candidate_lifecycle;
use super::records::{load_committed_budget, load_verified_candidate};
use crate::persistence::{
    AiApprovalRecord, AiRunCheckpointRetentionProjection, AiRunRecord, AiToolCallRecord,
};
use crate::{AiOrmBackend, AiRunState};

/// Never opens raw source/results. The immutable checkpoint metadata and already
/// tombstoned call/candidate/approval graph are the retention authority.
pub(in crate::orm_session_retention) async fn validate(
    tx: &mut RetentionContext<'_, AiOrmBackend>,
    checkpoint: &AiRunCheckpointRetentionProjection,
    run: &AiRunRecord,
    session_id: Uuid,
    raw_cutoff: i64,
    calls: &[AiToolCallRecord],
    approvals: &HashMap<Uuid, &AiApprovalRecord>,
) -> Result<bool, OrmPublicError> {
    if run.state == "recovery_required"
        || !run_state_is_retention_closed(
            AiRunState::from_persisted(&run.state)
                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?,
        )
    {
        return Ok(false);
    }
    let rows = group(tx, checkpoint).await?;
    let Some(source) = rows.iter().find(|row| row.checkpoint_kind == SOURCE) else {
        return Ok(false);
    };
    let outcome = rows.iter().find(|row| row.checkpoint_kind == OUTCOME);
    if rows.iter().any(|row| {
        row.id.is_nil()
            || row.attempt_id.is_nil()
            || row.run_id != run.id
            || row.lease_generation <= 0
            || row.lease_generation > run.lease_generation
            || row.assistant_message_id.is_some()
            || !hash(&row.checkpoint_hash)
            || row.created_at > raw_cutoff
            || run.latest_checkpoint_id == Some(row.id)
            || row.provider_response_id != source.provider_response_id
    }) || source.provider_response_id.as_ref().is_none_or(|id| {
        id.trim().is_empty() || id.len() > 1_024 || id.chars().any(char::is_control)
    }) {
        return Ok(false);
    }
    let Some(budget_id) = source.budget_reservation_id else {
        return Ok(false);
    };
    let Some(budget) = load_committed_budget(tx, budget_id, session_id, run.id, source).await?
    else {
        return Ok(false);
    };
    let Some(candidate) = load_verified_candidate(tx, run.id, budget_id, source, calls).await?
    else {
        return Ok(false);
    };
    let approval = candidate
        .final_approval_id
        .and_then(|id| approvals.get(&id).copied());
    if !verify_candidate_lifecycle(tx, source, outcome, &candidate, approval, calls, session_id)
        .await?
    {
        return Ok(false);
    }
    if !verify_tool_cohort(
        tx,
        &ToolCohortValidation {
            run_id: run.id,
            budget_id,
            budget: &budget,
            source,
            candidate: &candidate,
            session_id,
            raw_cutoff,
            calls,
            approvals,
        },
    )
    .await?
    {
        return Ok(false);
    }
    verify_session_bindings(tx, session_id, run, &rows, source, &candidate, approval).await
}
