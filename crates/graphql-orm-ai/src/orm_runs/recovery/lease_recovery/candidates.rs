//! Active expired-lease state filter and bounded candidate page scanning.

use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::{Int64Filter, StringFilter};
use graphql_orm::graphql::orm::{OrderDirection, TransactionMode};
use uuid::Uuid;

use super::super::super::fencing::retry_transaction;
use super::super::super::types::AiRunServiceLimits;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::{AiRunRecord, AiRunRecordOrderByInput, AiRunRecordWhereInput};
use crate::{AiError, AiOrmBackend, AiRunState};

/// Active states whose expired lease the recovery pass reconciles.
const EXPIRED_LEASE_RECOVERY_STATES: [AiRunState; 4] = [
    AiRunState::Leased,
    AiRunState::Running,
    AiRunState::WaitingTool,
    AiRunState::WaitingReauth,
];

/// Returns whether a persisted run state is eligible for expired-lease
/// recovery.
pub(super) fn is_expired_lease_recovery_state(state: &str) -> bool {
    EXPIRED_LEASE_RECOVERY_STATES
        .iter()
        .any(|candidate| candidate.as_str() == state)
}

/// Scans one bounded page of expired or missing-expiry active lease candidates.
pub(super) async fn scan_expired_lease_candidates(
    database: &Database<AiOrmBackend>,
    limits: AiRunServiceLimits,
    cutoff: i64,
    missing_expiry: bool,
) -> Result<Vec<(Uuid, i64, String)>, AiError> {
    let scan = limits.maximum_candidate_scan;
    retry_transaction(limits.maximum_transaction_retries, || {
        database.transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                let filter = AiRunRecordWhereInput {
                    state: Some(expired_lease_states()),
                    lease_expires_at: Some(if missing_expiry {
                        Int64Filter {
                            is_null: Some(true),
                            ..Default::default()
                        }
                    } else {
                        Int64Filter {
                            lte: Some(cutoff),
                            ..Default::default()
                        }
                    }),
                    ..Default::default()
                };
                let rows = tx
                    .query::<AiRunRecord>()
                    .filter(filter)
                    .order_by(AiRunRecordOrderByInput {
                        recovery_examined_at: Some(OrderDirection::Asc),
                        ..Default::default()
                    })
                    .internal_limit(scan as i64)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)?;
                Ok(rows
                    .into_iter()
                    .map(|run| (run.id, run.row_version, run.state))
                    .collect::<Vec<_>>())
            })
        })
    })
    .await
    .map_err(map_transaction)
}

fn expired_lease_states() -> StringFilter {
    StringFilter {
        in_list: Some(
            EXPIRED_LEASE_RECOVERY_STATES
                .iter()
                .map(|state| state.as_str().to_owned())
                .collect(),
        ),
        ..Default::default()
    }
}
