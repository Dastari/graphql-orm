//! Native checkpoint kind constants, grouping scan, and digest-format helper.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::RetentionContext;

use crate::AiOrmBackend;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::{AiRunCheckpointRecordWhereInput, AiRunCheckpointRetentionProjection};

pub(in crate::orm_session_retention) const SOURCE: &str = "native_approval_provider_turn_persisted";
pub(in crate::orm_session_retention) const OUTCOME: &str = "native_approved_outcome_persisted";

pub(in crate::orm_session_retention) fn is_native(kind: &str) -> bool {
    matches!(kind, SOURCE | OUTCOME)
}

pub(in crate::orm_session_retention) async fn group(
    tx: &mut RetentionContext<'_, AiOrmBackend>,
    checkpoint: &AiRunCheckpointRetentionProjection,
) -> Result<Vec<AiRunCheckpointRetentionProjection>, OrmPublicError> {
    let Some(budget) = checkpoint.budget_reservation_id else {
        return Ok(Vec::new());
    };
    let rows = tx
        .project::<AiRunCheckpointRetentionProjection>()
        .filter(AiRunCheckpointRecordWhereInput {
            run_id: Some(UuidFilter {
                eq: Some(checkpoint.run_id),
                ..Default::default()
            }),
            checkpoint_kind: Some(StringFilter {
                in_list: Some(vec![SOURCE.to_owned(), OUTCOME.to_owned()]),
                ..Default::default()
            }),
            ..Default::default()
        })
        .internal_limit(8_193)
        .fetch_all()
        .await
        .map_err(OrmPublicError::from)?;
    // Conservatively bound the metadata scan. Each prepared turn has one source
    // and at most one outcome; an overflow is never accepted as complete proof.
    if rows.len() >= 8_193 {
        return Ok(Vec::new());
    }
    let rows = rows
        .into_iter()
        .filter(|row| row.budget_reservation_id == Some(budget))
        .collect::<Vec<_>>();
    if !(1..=2).contains(&rows.len())
        || rows
            .iter()
            .filter(|row| row.checkpoint_kind == SOURCE)
            .count()
            != 1
        || rows
            .iter()
            .filter(|row| row.checkpoint_kind == OUTCOME)
            .count()
            > 1
        || !rows.iter().any(|row| row.id == checkpoint.id)
    {
        return Ok(Vec::new());
    }
    Ok(rows)
}

pub(super) fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}
