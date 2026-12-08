//! Approval-wait reconciliation entrypoint and transactional terminal commit.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{
    ConditionalUpdateOutcome, MutationContext, TransactionError, TransactionMode,
};
use time::OffsetDateTime;
use uuid::Uuid;

use super::cancellation::{CancellationContext, apply_wait_cancellation};
use super::support::ReconciledWaitOutcome;
use crate::orm_runs::events::{append_attempt_outcome, append_terminal_run_event};
use crate::orm_runs::fencing::{
    canonical_second, exact_state, lease_from_record, persisted_state, valid_safe_code,
    validate_worker_id,
};
use crate::orm_runs::prepared::{PreparedApprovalWaitOutcome, PreparedApprovalWaitReconciliation};
use crate::orm_runs::types::{AiRunLease, OrmAiRunService};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiAuditEventRecord, AiRunRecord, AiSessionEventRecord, AiSessionRecord,
    AiSessionRecordWhereInput, CreateAiAuditEventRecordInput, CreateAiSessionEventRecordInput,
    UpdateAiRunRecordInput, UpdateAiSessionRecordInput,
};
use crate::{AiError, AiOrmBackend, AiRunState, AiSessionWakeup};

impl OrmAiRunService {
    pub(crate) async fn reconcile_approval_wait(
        &self,
        reconciliation: PreparedApprovalWaitReconciliation,
    ) -> Result<(), AiError> {
        validate_worker_id(&reconciliation.worker_id)?;
        if !valid_safe_code(&reconciliation.outcome_code)
            || reconciliation
                .policy_version
                .as_deref()
                .is_some_and(|value| {
                    value.trim().is_empty()
                        || value.len() > 1_024
                        || value.chars().any(char::is_control)
                })
        {
            return Err(AiError::InvalidInput(
                "invalid approval-wait reconciliation".to_owned(),
            ));
        }
        let now = canonical_second(self.clock.now());
        for retry in 0..=self.limits.maximum_transaction_retries {
            match self
                .reconcile_approval_wait_once(reconciliation.clone(), now)
                .await
            {
                Ok(()) => return Ok(()),
                Err(TransactionError::Retryable(_))
                    if retry < self.limits.maximum_transaction_retries =>
                {
                    tokio::task::yield_now().await;
                }
                Err(error) => return Err(map_transaction(error)),
            }
        }
        Err(AiError::PersistenceFailed)
    }

    #[allow(
        clippy::result_large_err,
        reason = "approval wait reconciliation preserves the ORM failure for replay of the full fenced operation"
    )]
    async fn reconcile_approval_wait_once(
        &self,
        reconciliation: PreparedApprovalWaitReconciliation,
        now: OffsetDateTime,
    ) -> Result<(), TransactionError> {
        let database = self.database.clone();
        database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let terminal_outcome_code = reconciliation.outcome_code.clone();
                    let current = tx
                        .find_by_id::<AiRunRecord>(&reconciliation.expected_run.id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if current != reconciliation.expected_run
                        || persisted_state(&current)? != AiRunState::WaitingApproval
                        || current.lease_generation <= 0
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let parked_wait = current.attempt_id.is_none()
                        && current.lease_owner.is_none()
                        && current.lease_expires_at.is_none()
                        && current.lease_heartbeat_at.is_none()
                        && current.error_code.as_deref() == Some("approval_wait_parked")
                        && current.latest_checkpoint_id.is_some();
                    let active_wait = current.attempt_id.is_some()
                        && current
                            .lease_owner
                            .as_deref()
                            .is_some_and(|owner| validate_worker_id(owner).is_ok())
                        && current.lease_expires_at.is_some()
                        && current.lease_heartbeat_at.is_some()
                        && current.error_code.is_none();
                    if !parked_wait && !active_wait {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let lease = active_wait
                        .then(|| lease_from_record(&current))
                        .transpose()?;
                    let session = tx
                        .find_by_id::<AiSessionRecord>(&current.session_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    if session.owner_principal_kind != reconciliation.expected_owner_principal_kind
                        || session.owner_subject != reconciliation.expected_owner_subject
                        || session.scope_kind != reconciliation.expected_scope_kind
                        || session.scope_id != reconciliation.expected_scope_id
                        || session.tenant_id != reconciliation.expected_tenant_id
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }

                    let resolved = match reconciliation.outcome {
                        PreparedApprovalWaitOutcome::Cancelled(cancellation) => {
                            let ctx = CancellationContext {
                                run: &current,
                                session: &session,
                                expected_owner_principal_kind: &reconciliation
                                    .expected_owner_principal_kind,
                                expected_owner_subject: &reconciliation.expected_owner_subject,
                                expected_scope_kind: &reconciliation.expected_scope_kind,
                                expected_scope_id: &reconciliation.expected_scope_id,
                                expected_tenant_id: &reconciliation.expected_tenant_id,
                                outcome_code: &reconciliation.outcome_code,
                                parked_wait,
                                active_wait,
                                now,
                            };
                            apply_wait_cancellation(tx, &ctx, *cancellation).await?
                        }
                        PreparedApprovalWaitOutcome::RecoveryRequired {
                            approval_id,
                            tool_call_id,
                        } => {
                            // Every open approval of the run closes in the terminal
                            // event below, including any this reconciliation could not
                            // identify.
                            ReconciledWaitOutcome {
                                final_state: AiRunState::RecoveryRequired,
                                approval_id,
                                tool_call_id,
                                provider_response_id: None,
                                audit_outcome: "recovery_required",
                            }
                        }
                    };

                    commit_reconciled_wait(
                        tx,
                        &current,
                        &session,
                        lease.as_ref(),
                        resolved,
                        reconciliation.protected_event,
                        reconciliation.event_id,
                        reconciliation.worker_id,
                        reconciliation.outcome_code,
                        terminal_outcome_code,
                        reconciliation.policy_version,
                        now,
                    )
                    .await
                })
            })
            .await
    }
}

#[allow(
    clippy::too_many_arguments,
    reason = "keeps the final transactional writes explicit inside the approval-wait reconciliation commit"
)]
async fn commit_reconciled_wait(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: &AiRunRecord,
    session: &AiSessionRecord,
    lease: Option<&AiRunLease>,
    resolved: ReconciledWaitOutcome,
    protected_event: Option<serde_json::Value>,
    event_id: Uuid,
    worker_id: String,
    outcome_code: String,
    terminal_outcome_code: String,
    policy_version: Option<String>,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    let ReconciledWaitOutcome {
        final_state,
        approval_id,
        tool_call_id,
        provider_response_id,
        audit_outcome,
    } = resolved;

    let reconciled_event = match protected_event {
        Some(protected_event) => {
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
            Some((event_sequence, protected_event))
        }
        None => None,
    };
    let run_update = tx
        .compare_and_swap::<AiRunRecord>(
            &current.id,
            current.row_version,
            exact_state(AiRunState::WaitingApproval.as_str()),
            UpdateAiRunRecordInput {
                recovery_examined_at: (current.recovery_examined_at != 0).then_some(0),
                state: Some(final_state.as_str().to_owned()),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                next_attempt_at: Some(None),
                error_code: Some(Some(outcome_code)),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?;
    if !matches!(run_update, ConditionalUpdateOutcome::Updated(_)) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    if let Some((event_sequence, protected_event)) = &reconciled_event {
        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
            id: event_id,
            session_id: session.id,
            sequence: *event_sequence,
            event_type: "approval_wait_reconciled".to_owned(),
            run_id: Some(current.id),
            causation_id: tool_call_id.or(approval_id).map(|id| id.to_string()),
            correlation_id: approval_id.unwrap_or(current.id).to_string(),
            protected_payload: protected_event.clone(),
        })
        .await
        .map_err(OrmPublicError::from)?;
    }
    tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
        actor_principal_kind: "ai_worker".to_owned(),
        actor_subject: worker_id,
        action: "ai.run.approval_wait_reconcile".to_owned(),
        resource_kind: "ai_run".to_owned(),
        resource_reference: current.id.to_string(),
        outcome: audit_outcome.to_owned(),
        reason_code: terminal_outcome_code.clone(),
        correlation_id: approval_id.unwrap_or(current.id).to_string(),
        causation_id: tool_call_id.map(|id| id.to_string()),
        policy_version,
    })
    .await
    .map_err(OrmPublicError::from)?;
    if let Some(lease) = lease {
        append_attempt_outcome(
            tx,
            lease,
            final_state,
            terminal_outcome_code.clone(),
            provider_response_id,
            now,
        )
        .await?;
    }
    append_terminal_run_event(
        tx,
        current,
        final_state,
        Some(terminal_outcome_code.as_str()),
        now,
    )
    .await?;
    if let Some((event_sequence, _)) = reconciled_event {
        tx.queue_event(AiSessionWakeup {
            session_id: session.id,
            sequence: event_sequence,
        });
    }
    Ok(())
}
