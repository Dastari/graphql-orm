//! One-shot approval consumption.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_runs::fencing::persisted_state;
use crate::orm_runs::{
    AiRunLease, CONSEQUENTIAL_CALL_STARTED, OrmAiRunService, PreparedApprovalConsumption,
    canonical_second, exact_state, lease_from_record, load_and_validate_active_lease,
    retry_transaction,
};
use crate::orm_support::map_transaction;
use crate::persisted_state::ToolCallState;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiRunRecord, AiSessionEventRecord,
    AiSessionRecord, AiSessionRecordWhereInput, AiToolCallRecord, AiToolCallRecordWhereInput,
    CreateAiSessionEventRecordInput, UpdateAiApprovalRecordInput, UpdateAiRunRecordInput,
    UpdateAiSessionRecordInput, UpdateAiToolCallRecordInput,
};
use crate::{AiError, AiRunState, AiScope, AiSessionWakeup};

impl OrmAiRunService {
    pub(crate) async fn consume_approval(
        &self,
        lease: &AiRunLease,
        consumption: PreparedApprovalConsumption,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let consumption = consumption.clone();
            let lease = lease.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = load_and_validate_active_lease(tx, &lease, now).await?;
                        if !matches!(
                            persisted_state(&current)?,
                            AiRunState::WaitingApproval | AiRunState::WaitingTool
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let session = crate::orm_support::heap_future(|| {
                            tx.find_by_id::<AiSessionRecord>(&lease.session_id.0)
                        })
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                        if session.state != "active"
                            || session.deleted_at.is_some()
                            || session.owner_principal_kind
                                != consumption.expected_owner_principal_kind
                            || session.owner_subject != consumption.expected_owner_subject
                            || session.scope_kind != consumption.expected_scope_kind
                            || session.scope_id != consumption.expected_scope_id
                            || session.tenant_id != consumption.expected_tenant_id
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let call = crate::orm_support::heap_future(|| {
                            tx.find_by_id::<AiToolCallRecord>(&consumption.tool_call_id)
                        })
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                        if call.run_id != lease.run_id.0
                            || call.lease_generation != lease.lease_generation
                            || call.approval_id != Some(consumption.approval_id)
                            || call.state != ToolCallState::WaitingApproval.as_str()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let approval = crate::orm_support::heap_future(|| {
                            tx.find_by_id::<AiApprovalRecord>(&consumption.approval_id)
                        })
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                        if approval.tool_call_id != call.id
                            || approval.session_id != session.id
                            || approval.row_version != consumption.expected_approval_version
                            || !matches!(approval.state.as_str(), "approved" | "resume_claimed")
                            || approval.binding_hash != consumption.binding_hash
                            || approval.maximum_uses != 1
                            || approval.consumed_uses != 0
                            || approval.consumed_at.is_some()
                            || approval.decided_at.is_none()
                            || approval.expires_at <= now.unix_timestamp()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let approval_event_sequence = session
                            .stream_head
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let started_event_sequence = approval_event_sequence
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let session_update = crate::orm_support::heap_future(|| {
                            tx.compare_and_swap::<AiSessionRecord>(
                                &session.id,
                                session.row_version,
                                AiSessionRecordWhereInput::default(),
                                UpdateAiSessionRecordInput {
                                    stream_head: Some(started_event_sequence),
                                    last_activity_at: Some(now.unix_timestamp()),
                                    ..Default::default()
                                },
                            )
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        if !matches!(session_update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let approval_update = crate::orm_support::heap_future(|| {
                            tx.compare_and_swap::<AiApprovalRecord>(
                                &approval.id,
                                approval.row_version,
                                AiApprovalRecordWhereInput::default(),
                                UpdateAiApprovalRecordInput {
                                    state: Some("consumed".to_owned()),
                                    consumed_uses: Some(1),
                                    consumed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        if !matches!(approval_update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let call_update = crate::orm_support::heap_future(|| {
                            tx.compare_and_swap::<AiToolCallRecord>(
                                &call.id,
                                call.row_version,
                                AiToolCallRecordWhereInput::default(),
                                UpdateAiToolCallRecordInput {
                                    state: Some("executing".to_owned()),
                                    ..Default::default()
                                },
                            )
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        if !matches!(call_update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expiry = now
                            .checked_add(lease_ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let run_update = crate::orm_support::heap_future(|| {
                            tx.compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state(&current.state),
                                UpdateAiRunRecordInput {
                                    recovery_examined_at: (current.recovery_examined_at != 0)
                                        .then_some(0),
                                    state: Some(AiRunState::Running.as_str().to_owned()),
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    error_code: Some(None),
                                    // The approved call may take effect as
                                    // soon as this commits.
                                    effect_free_generation: Some(Some(CONSEQUENTIAL_CALL_STARTED)),
                                    ..Default::default()
                                },
                            )
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        let updated_run = match run_update {
                            ConditionalUpdateOutcome::Updated(updated) => updated,
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        };
                        crate::orm_support::heap_future(|| {
                            tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                                id: consumption.event_id,
                                session_id: session.id,
                                sequence: approval_event_sequence,
                                event_type: "approval_consumed".to_owned(),
                                run_id: Some(lease.run_id.0),
                                causation_id: Some(consumption.approval_id.to_string()),
                                correlation_id: consumption.correlation_id.clone(),
                                protected_payload: consumption.protected_event,
                            })
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        crate::orm_support::heap_future(|| {
                            tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                                id: consumption.started_event.event_id,
                                session_id: session.id,
                                sequence: started_event_sequence,
                                event_type: "application_tool_started".to_owned(),
                                run_id: Some(lease.run_id.0),
                                causation_id: Some(consumption.tool_call_id.to_string()),
                                correlation_id: consumption.correlation_id.clone(),
                                protected_payload: consumption.started_event.protected_event,
                            })
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        append_inbox_event(
                            tx,
                            PreparedAiInboxEvent {
                                id: consumption.started_event.inbox_event_id,
                                principal_kind: consumption.expected_owner_principal_kind,
                                principal_subject: consumption.expected_owner_subject,
                                scope: AiScope {
                                    kind: consumption.expected_scope_kind,
                                    id: consumption.expected_scope_id,
                                    tenant_id: consumption.expected_tenant_id,
                                },
                                session_id: session.id,
                                event_type: "application_tool_started".to_owned(),
                                protected_payload: consumption.started_event.protected_inbox_event,
                                created_at: now.unix_timestamp(),
                            },
                        )
                        .await?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: session.id,
                            sequence: approval_event_sequence,
                        });
                        tx.queue_event(AiSessionWakeup {
                            session_id: session.id,
                            sequence: started_event_sequence,
                        });
                        lease_from_record(&updated_run)
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
