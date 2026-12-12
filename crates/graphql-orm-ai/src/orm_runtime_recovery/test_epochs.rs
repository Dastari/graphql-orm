use std::sync::Arc;

use graphql_orm::db::Database;
#[cfg(feature = "sqlite")]
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
#[cfg(feature = "sqlite")]
use graphql_orm::graphql::orm::TransactionMode;
#[cfg(feature = "sqlite")]
use uuid::Uuid;

#[cfg(feature = "sqlite")]
use super::ledger::{
    EPOCH_STATE_LIVE, EPOCH_STATE_RESTORE_CLOSED, PreparedEpoch, current_epoch, insert_epoch,
    next_sequence,
};
use super::service::OrmAiRuntimeRecoveryService;
#[cfg(feature = "sqlite")]
use crate::runtime::ai_schema_module_fingerprint;
use crate::{AiOrmBackend, AiRuntimeReadinessProof};

/// Records the first live epoch for a test store and returns its proof.
pub(crate) async fn open_test_epoch(database: &Database<AiOrmBackend>) -> AiRuntimeReadinessProof {
    OrmAiRuntimeRecoveryService::new(database.clone(), Arc::new(agql_auth::SystemClock))
        .readiness_proof()
        .await
        .expect("a test store should record its first live epoch")
}

/// Appends a non-live epoch to a test store without changing any other row.
#[cfg(feature = "sqlite")]
pub(crate) async fn close_test_epoch(database: &Database<AiOrmBackend>) {
    database
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                let sequence = match current_epoch(tx).await? {
                    Some(epoch) => next_sequence(epoch.epoch_sequence)?,
                    None => 1,
                };
                insert_epoch(
                    tx,
                    PreparedEpoch {
                        id: Uuid::new_v4(),
                        sequence,
                        module_fingerprint: ai_schema_module_fingerprint()
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?,
                        state: EPOCH_STATE_RESTORE_CLOSED,
                        fatal_issue_count: 0,
                        warning_count: 0,
                        action_counts: serde_json::json!({}),
                        operator_subject: None,
                        now: 1,
                    },
                )
                .await
            })
        })
        .await
        .expect("a closed test epoch should insert");
}

/// Appends a live successor epoch to a test store, as an in-place module
/// upgrade would, without changing any other row.
#[cfg(feature = "sqlite")]
pub(crate) async fn advance_test_epoch(database: &Database<AiOrmBackend>) {
    database
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                let current = current_epoch(tx)
                    .await?
                    .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                insert_epoch(
                    tx,
                    PreparedEpoch {
                        id: Uuid::new_v4(),
                        sequence: next_sequence(current.epoch_sequence)?,
                        module_fingerprint: current.module_fingerprint,
                        state: EPOCH_STATE_LIVE,
                        fatal_issue_count: 0,
                        warning_count: 0,
                        action_counts: serde_json::json!({}),
                        operator_subject: None,
                        now: 1,
                    },
                )
                .await
            })
        })
        .await
        .expect("a live successor test epoch should insert");
}
