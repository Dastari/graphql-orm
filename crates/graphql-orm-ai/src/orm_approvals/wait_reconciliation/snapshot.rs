use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::graphql::pagination::KeysetConnectionInput;

use super::super::wait_linkage::ApprovalWaitSnapshot;
use super::OrmAiApprovalWaitReconciliationService;
use crate::AiError;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{map_orm, map_transaction};
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiNativeApprovalCandidateRecord,
    AiRunAttemptOutcomeRecord, AiRunAttemptOutcomeRecordWhereInput, AiRunCheckpointRecord,
    AiRunCheckpointRecordWhereInput, AiRunRecord, AiRunRecordWhereInput, AiRunStepRecord,
    AiSessionRecord, AiToolCallRecord, AiToolCallRecordWhereInput,
};

impl OrmAiApprovalWaitReconciliationService {
    pub(super) async fn load_candidates(&self) -> Result<Vec<AiRunRecord>, AiError> {
        let after = self
            .scan_cursor
            .lock()
            .map_err(|_| AiError::PersistenceFailed)?
            .clone();
        // Deployment-validated internal bounds must not inherit a client page
        // ceiling. Only this read's cloned handle changes; the host keeps its cap.
        let database = self.database.clone().with_pagination_config(
            graphql_orm::graphql::orm::PaginationConfig::explicit_only(
                self.limits.maximum_candidate_scan as i64,
            ),
        );
        let page = AiRunRecord::keyset_connection_page(
            &database,
            AiRunRecordWhereInput {
                state: Some(StringFilter {
                    eq: Some(crate::AiRunState::WaitingApproval.as_str().to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            KeysetConnectionInput {
                after,
                first: Some(self.limits.maximum_candidate_scan as i64),
                ..Default::default()
            },
        )
        .await
        .map_err(map_orm)?;
        // Paging is read-only: valid waits and live lease fences must never be stamped.
        *self
            .scan_cursor
            .lock()
            .map_err(|_| AiError::PersistenceFailed)? = if page.page_info.has_next_page {
            page.page_info.end_cursor
        } else {
            None
        };
        Ok(page.edges.into_iter().map(|edge| edge.node).collect())
    }

    pub(super) async fn load_snapshot(
        &self,
        run: AiRunRecord,
    ) -> Result<ApprovalWaitSnapshot, AiError> {
        self.database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&run.session_id)
                        .await
                        .map_err(OrmPublicError::from)?;
                    let calls = tx
                        .query::<AiToolCallRecord>()
                        .filter(AiToolCallRecordWhereInput {
                            run_id: Some(UuidFilter {
                                eq: Some(run.id),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .internal_limit(4_097)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let waiting_calls = calls
                        .iter()
                        .filter(|call| {
                            call.lease_generation == run.lease_generation
                                && call.state == ToolCallState::WaitingApproval.as_str()
                        })
                        .collect::<Vec<_>>();
                    let call = (waiting_calls.len() == 1).then(|| waiting_calls[0].clone());
                    let native_candidate = match call.as_ref() {
                        Some(call) => tx
                            .find_by_id::<AiNativeApprovalCandidateRecord>(&call.id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    let step = match call.as_ref() {
                        Some(call) => tx
                            .find_by_id::<AiRunStepRecord>(&call.id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    let approval = match call.as_ref().and_then(|call| call.approval_id) {
                        Some(approval_id) => tx
                            .find_by_id::<AiApprovalRecord>(&approval_id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    let latest_checkpoint = match run.latest_checkpoint_id {
                        Some(checkpoint_id) => tx
                            .query::<AiRunCheckpointRecord>()
                            .filter(AiRunCheckpointRecordWhereInput {
                                id: Some(UuidFilter {
                                    eq: Some(checkpoint_id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_one()
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    let (checkpoint, parked_checkpoint, attempt_outcome) = match latest_checkpoint {
                        Some(latest) if latest.checkpoint_kind == "approval_wait_parked" => {
                            let candidates = tx
                                .query::<AiRunCheckpointRecord>()
                                .filter(AiRunCheckpointRecordWhereInput {
                                    run_id: Some(UuidFilter {
                                        eq: Some(run.id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(4_097)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            let bounded_sources = candidates.len() < 4_097;
                            let source = candidates
                                .into_iter()
                                .filter(|candidate| {
                                    bounded_sources
                                        && match native_candidate.as_ref() {
                                            Some(native) => candidate.checkpoint_kind
                                                == crate::orm_runs::native_checkpoints::SOURCE_KIND
                                                && native.settled_checkpoint_id
                                                    == Some(candidate.id),
                                            None => {
                                                candidate.checkpoint_kind
                                                    == "provider_turn_persisted"
                                            }
                                        }
                                        && candidate.attempt_id == latest.attempt_id
                                        && candidate.lease_generation == latest.lease_generation
                                        && candidate.provider_response_id
                                            == latest.provider_response_id
                                        && candidate.budget_reservation_id
                                            == latest.budget_reservation_id
                                })
                                .collect::<Vec<_>>();
                            let source = (source.len() == 1).then(|| source[0].clone());
                            let outcome = tx
                                .query::<AiRunAttemptOutcomeRecord>()
                                .filter(AiRunAttemptOutcomeRecordWhereInput {
                                    attempt_id: Some(UuidFilter {
                                        eq: Some(latest.attempt_id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .internal_limit(1)
                                .fetch_one()
                                .await
                                .map_err(OrmPublicError::from)?;
                            (source, Some(latest), outcome)
                        }
                        Some(latest) => (Some(latest), None, None),
                        None => (None, None, None),
                    };
                    let reservation = match checkpoint
                        .as_ref()
                        .and_then(|checkpoint| checkpoint.budget_reservation_id)
                    {
                        Some(reservation_id) => tx
                            .find_by_id::<AiBudgetReservationRecord>(&reservation_id)
                            .await
                            .map_err(OrmPublicError::from)?,
                        None => None,
                    };
                    let native_linkage_valid =
                        match (&native_candidate, &checkpoint, &reservation, &approval) {
                            (
                                Some(candidate),
                                Some(checkpoint),
                                Some(reservation),
                                Some(approval),
                            ) => {
                                match crate::orm_runs::native_checkpoints::waiting(
                                    tx,
                                    candidate,
                                    checkpoint,
                                    reservation,
                                    approval,
                                )
                                .await
                                .map_err(OrmPublicError::from)
                                {
                                    Ok(()) => true,
                                    Err(error)
                                        if matches!(
                                            error.code,
                                            OrmErrorCode::Conflict | OrmErrorCode::NotFound
                                        ) =>
                                    {
                                        false
                                    }
                                    Err(error) => return Err(error),
                                }
                            }
                            _ => false,
                        };
                    Ok(ApprovalWaitSnapshot {
                        run,
                        session,
                        calls,
                        call,
                        step,
                        approval,
                        checkpoint,
                        parked_checkpoint,
                        attempt_outcome,
                        reservation,
                        native_candidate,
                        native_linkage_valid,
                    })
                })
            })
            .await
            .map_err(map_transaction)
    }
}
