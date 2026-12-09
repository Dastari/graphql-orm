//! `OrmAiRunService` entrypoints and transaction orchestration for tool-call starts.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::TransactionMode;

use super::super::super::fencing::{
    canonical_second, lease_from_record, load_and_validate_active_lease, persisted_state,
    retry_transaction,
};
use super::super::super::prepared::PreparedToolCallStart;
use super::super::super::types::{AiRunLease, OrmAiRunService};
use super::events::append_started_tool_call_events;
use super::records::{
    StartedToolRecordWrite, advance_session_and_renew_lease, insert_started_tool_records,
};
use super::types::{NativeBlockedCall, StartLifecycleStates};
use super::validation::{
    session_matches_tool_start, validate_and_serialize_provenance,
    validate_native_budget_reservation, validate_pending_native_candidates,
};
use crate::orm_support::{heap_future, map_transaction};
use crate::persistence::*;
use crate::{AiError, AiRunState};

impl OrmAiRunService {
    pub(crate) async fn begin_tool_call(
        &self,
        lease: &AiRunLease,
        call: PreparedToolCallStart,
    ) -> Result<AiRunLease, AiError> {
        self.begin_tool_call_inner(lease, call, None, None).await
    }

    pub(in super::super) async fn begin_tool_call_inner(
        &self,
        lease: &AiRunLease,
        call: PreparedToolCallStart,
        native: Option<(String, String, serde_json::Value)>,
        blocked: Option<NativeBlockedCall>,
    ) -> Result<AiRunLease, AiError> {
        let execution_provenance = validate_and_serialize_provenance(lease, &call)?;
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        heap_future(|| {
            retry_transaction(self.limits.maximum_transaction_retries, || {
                let blocked = blocked.clone();
                let call = call.clone();
                let execution_provenance = execution_provenance.clone();
                let lease = lease.clone();
                let native = native.clone();
                self.database
                    .transaction(TransactionMode::StateMachine, move |tx| {
                        Box::pin(async move {
                            let current =
                                heap_future(|| load_and_validate_active_lease(tx, &lease, now))
                                    .await?;
                            if persisted_state(&current)? != AiRunState::Running {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            let session = heap_future(|| {
                                tx.find_by_id::<AiSessionRecord>(&lease.session_id.0)
                            })
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                            if !session_matches_tool_start(&session, &call) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            if call.risk != "read_only" {
                                heap_future(|| {
                                    validate_pending_native_candidates(
                                        tx,
                                        &lease,
                                        &call,
                                        blocked.as_ref(),
                                    )
                                })
                                .await?;
                            }
                            if native.is_some() || blocked.is_some() {
                                heap_future(|| {
                                    validate_native_budget_reservation(
                                        tx, &lease, &current, &session, &call,
                                    )
                                })
                                .await?;
                            }
                            let states =
                                StartLifecycleStates::resolve(native.is_some(), blocked.is_some());
                            let (updated_run, event_sequence) = if call.started_event.is_some() {
                                let (updated_run, event_sequence) = heap_future(|| {
                                    advance_session_and_renew_lease(
                                        tx, current, &session, now, lease_ttl,
                                    )
                                })
                                .await?;
                                (updated_run, Some(event_sequence))
                            } else {
                                (current, None)
                            };
                            let mut event_context = heap_future(|| {
                                insert_started_tool_records(
                                    tx,
                                    &lease,
                                    StartedToolRecordWrite {
                                        call,
                                        execution_provenance,
                                        native,
                                        blocked: blocked.as_ref(),
                                        states,
                                        now_unix: now.unix_timestamp(),
                                    },
                                )
                            })
                            .await?;
                            if let (Some(event), Some(event_sequence)) =
                                (event_context.started_event.take(), event_sequence)
                            {
                                heap_future(|| {
                                    append_started_tool_call_events(
                                        tx,
                                        &lease,
                                        event,
                                        event_context,
                                        event_sequence,
                                        states.lifecycle_kind,
                                        now.unix_timestamp(),
                                    )
                                })
                                .await?;
                            }
                            lease_from_record(&updated_run)
                        })
                    })
            })
        })
        .await
        .map_err(map_transaction)
    }
}
