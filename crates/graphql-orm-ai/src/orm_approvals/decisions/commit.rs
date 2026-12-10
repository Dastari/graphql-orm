use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::super::service::OrmAiApprovalService;
use super::prepare::PreparedDecisionTransition;
use crate::orm_runs::retry_transaction;
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiApprovalRecord, AiApprovalRecordWhereInput, AiRunRecord, AiSessionEventRecord,
    AiSessionRecord, AiSessionRecordWhereInput, AiToolCallRecord, CreateAiSessionEventRecordInput,
    UpdateAiApprovalRecordInput, UpdateAiSessionRecordInput,
};
use crate::{AiError, AiSessionWakeup};

impl OrmAiApprovalService {
    pub(super) async fn commit_decision_transition(
        &self,
        prepared: PreparedDecisionTransition,
    ) -> Result<AiApprovalRecord, AiError> {
        let PreparedDecisionTransition {
            id,
            expected_version,
            expected_states,
            next_state,
            now,
            event_id,
            actor_subject,
            protected_event,
            record_decision,
            event_type,
        } = prepared;
        retry_transaction(crate::orm_runs::DEFAULT_TRANSACTION_RETRIES, || {
            let actor_subject = actor_subject.clone();
            let protected_event = protected_event.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = tx
                            .find_by_id::<AiApprovalRecord>(&id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        // An approval is decided for one waiting run. Once the
                        // run has left its wait no decision can take effect, so
                        // every decision is refused with a stable code rather
                        // than committing a change nothing will act on.
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&current.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let run = tx
                            .find_by_id::<AiRunRecord>(&call.run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        if call.approval_id != Some(current.id)
                            || run.session_id != current.session_id
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if run.state != crate::AiRunState::WaitingApproval.as_str() {
                            return Err(OrmPublicError::with_message(
                                OrmErrorCode::InvalidInput,
                                crate::AI_APPROVAL_RUN_NOT_WAITING,
                            ));
                        }
                        // Checked after the run state, so a closure that wins
                        // a serialization race against this decision is still
                        // reported with the stable refusal on retry.
                        if current.row_version != expected_version
                            || !expected_states.contains(&current.state.as_str())
                            || current.expires_at <= now.unix_timestamp()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&current.session_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let event_sequence = session
                            .stream_head
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let session_update = tx
                            .compare_and_swap::<AiSessionRecord>(
                                &session.id,
                                session.row_version,
                                AiSessionRecordWhereInput::default(),
                                UpdateAiSessionRecordInput {
                                    stream_head: Some(event_sequence),
                                    last_activity_at: Some(now.unix_timestamp()),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(session_update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let approval_update = tx
                            .compare_and_swap::<AiApprovalRecord>(
                                &current.id,
                                current.row_version,
                                AiApprovalRecordWhereInput::default(),
                                UpdateAiApprovalRecordInput {
                                    state: Some(next_state.to_owned()),
                                    approver_subject: record_decision
                                        .then_some(Some(actor_subject.clone())),
                                    decided_at: record_decision
                                        .then_some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        let updated = match approval_update {
                            ConditionalUpdateOutcome::Updated(updated) => updated,
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        };
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: event_id,
                            session_id: session.id,
                            sequence: event_sequence,
                            event_type: event_type.to_owned(),
                            run_id: None,
                            causation_id: Some(id.to_string()),
                            correlation_id: id.to_string(),
                            protected_payload: protected_event,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: session.id,
                            sequence: event_sequence,
                        });
                        Ok(updated)
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
