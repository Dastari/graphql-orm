//! Eligible queued and retry-scheduled run candidate loading.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::orm::{OrderDirection, TransactionError, TransactionMode};
use time::OffsetDateTime;

use super::super::types::OrmAiRunService;
use crate::AiRunState;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::persistence::*;

impl OrmAiRunService {
    #[allow(
        clippy::result_large_err,
        reason = "candidate selection feeds the original ORM failure to run claim retry classification"
    )]
    pub(in crate::orm_runs) async fn load_claim_candidates(
        &self,
        now: OffsetDateTime,
    ) -> Result<Vec<AiRunRecord>, TransactionError> {
        let limits = self.limits;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                    // Select only eligible rows, oldest first, in SQL so rows
                    // not yet due cannot fill the bounded window.
                    #[cfg(not(feature = "_mssql"))]
                    let mut candidates = tx
                        .query::<AiRunRecord>()
                        .filter(AiRunRecordWhereInput {
                            state: Some(claimable_states()),
                            or: Some(vec![
                                AiRunRecordWhereInput {
                                    next_attempt_at: Some(Int64Filter {
                                        is_null: Some(true),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                                AiRunRecordWhereInput {
                                    next_attempt_at: Some(Int64Filter {
                                        lte: Some(now.unix_timestamp()),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                },
                            ]),
                            ..Default::default()
                        })
                        .order_by(AiRunRecordOrderByInput {
                            recovery_examined_at: Some(OrderDirection::Asc),
                            created_at: Some(OrderDirection::Asc),
                        })
                        .internal_limit(limits.maximum_candidate_scan as i64)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    #[cfg(feature = "_mssql")]
                    let mut candidates = {
                        // Preserve SQL Server's distinct NULL / <= index-seek shapes on
                        // `idx_graphql_orm_ai_runs_claim_candidates` while still combining
                        // `queued` and `retry_scheduled` via `state IN (...)`.
                        let mut rows = Vec::new();
                        for eligible in [
                            Int64Filter {
                                is_null: Some(true),
                                ..Default::default()
                            },
                            Int64Filter {
                                lte: Some(now.unix_timestamp()),
                                ..Default::default()
                            },
                        ] {
                            let mut part = tx
                                .query::<AiRunRecord>()
                                .filter(AiRunRecordWhereInput {
                                    state: Some(claimable_states()),
                                    next_attempt_at: Some(eligible),
                                    ..Default::default()
                                })
                                .order_by(AiRunRecordOrderByInput {
                                    recovery_examined_at: Some(OrderDirection::Asc),
                                    created_at: Some(OrderDirection::Asc),
                                })
                                .internal_limit(limits.maximum_candidate_scan as i64)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            rows.append(&mut part);
                        }
                        rows
                    };
                    candidates.retain(|run| {
                        run.next_attempt_at
                            .is_none_or(|eligible_at| eligible_at <= now.unix_timestamp())
                    });
                    candidates
                        .sort_by_key(|run| (run.recovery_examined_at, run.created_at, run.id));
                    candidates.dedup_by_key(|run| run.id);
                    candidates.truncate(limits.maximum_candidate_scan);
                    Ok(candidates)
                })
            })
            .await
    }
}

fn claimable_states() -> StringFilter {
    StringFilter {
        in_list: Some(vec![
            AiRunState::Queued.as_str().to_owned(),
            AiRunState::RetryScheduled.as_str().to_owned(),
        ]),
        ..Default::default()
    }
}
