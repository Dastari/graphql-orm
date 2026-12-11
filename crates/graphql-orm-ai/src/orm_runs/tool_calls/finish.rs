//! Fenced tool-call completion.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_runs::fencing::persisted_state;
use crate::orm_runs::{
    AiRunLease, OrmAiRunService, PreparedToolCallFinish, canonical_second, exact_state,
    lease_from_record, load_and_validate_active_lease, retry_transaction,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiRunRecord, AiRunStepRecord, AiRunStepRecordWhereInput, AiSessionEventRecord, AiSessionRecord,
    AiSessionRecordWhereInput, AiToolCallRecord, AiToolCallRecordWhereInput,
    CreateAiSessionEventRecordInput, UpdateAiRunRecordInput, UpdateAiRunStepRecordInput,
    UpdateAiSessionRecordInput, UpdateAiToolCallRecordInput,
};
use crate::{AiError, AiRunState, AiScope, AiSessionWakeup};

impl OrmAiRunService {
    pub(crate) async fn finish_tool_call(
        &self,
        lease: &AiRunLease,
        finish: PreparedToolCallFinish,
    ) -> Result<AiRunLease, AiError> {
        self.finish_tool_call_inner(lease, finish, None).await
    }

    pub(crate) async fn finish_tool_call_with_source(
        &self,
        lease: &AiRunLease,
        finish: PreparedToolCallFinish,
        protected_source: Option<serde_json::Value>,
    ) -> Result<AiRunLease, AiError> {
        self.finish_tool_call_inner(lease, finish, protected_source)
            .await
    }

    async fn finish_tool_call_inner(
        &self,
        lease: &AiRunLease,
        finish: PreparedToolCallFinish,
        retained_source: Option<serde_json::Value>,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let finish = finish.clone();
            let lease = lease.clone();
            let retained_source = retained_source.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = load_and_validate_active_lease(tx, &lease, now).await?;
                        if persisted_state(&current)? != AiRunState::Running {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&lease.session_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if !session_matches_tool_finish(&session, &finish) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&finish.id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if call.run_id != lease.run_id.0
                            || call.lease_generation != lease.lease_generation
                            || call.provider_call_key != finish.expected_provider_call_key
                            || call.tool_fingerprint != finish.expected_tool_fingerprint
                            || match &retained_source {
                                Some(source) => {
                                    call.state != "source_retained"
                                        || call.protected_result.as_ref()
                                            != Some(&finish.protected_result)
                                        || call.protected_result_source.as_ref() != Some(source)
                                }
                                None => {
                                    call.state != "executing"
                                        || call.protected_result.is_some()
                                        || call.protected_result_source.is_some()
                                }
                            }
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let step = tx
                            .find_by_id::<AiRunStepRecord>(&finish.id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if step.run_id != lease.run_id.0
                            || step.lease_generation != lease.lease_generation
                            || step.state != "running"
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let call_update = tx
                            .compare_and_swap::<AiToolCallRecord>(
                                &call.id,
                                call.row_version,
                                AiToolCallRecordWhereInput::default(),
                                UpdateAiToolCallRecordInput {
                                    protected_result: Some(Some(finish.protected_result)),
                                    authorization_code: Some(Some(
                                        finish.authorization_code.clone(),
                                    )),
                                    authorization_policy_version: Some(
                                        finish.authorization_policy_version,
                                    ),
                                    authorization_state_digest: Some(
                                        finish.authorization_state_digest,
                                    ),
                                    disclosure_schema_fingerprint: Some(Some(
                                        finish.disclosure_schema_fingerprint,
                                    )),
                                    result_classification: Some(Some(finish.result_classification)),
                                    result_egress_decision_id: Some(
                                        finish.result_egress_decision_id,
                                    ),
                                    result_egress_manifest_hash: Some(
                                        finish.result_egress_manifest_hash,
                                    ),
                                    application_audit_ref: Some(finish.application_audit_ref),
                                    state: Some(finish.state.clone()),
                                    completed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(call_update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let step_update = tx
                            .compare_and_swap::<AiRunStepRecord>(
                                &step.id,
                                step.row_version,
                                AiRunStepRecordWhereInput::default(),
                                UpdateAiRunStepRecordInput {
                                    state: Some(finish.state.clone()),
                                    finished_at: Some(Some(now.unix_timestamp())),
                                    error_code: (finish.state != "completed")
                                        .then_some(Some(finish.authorization_code)),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !matches!(step_update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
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
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: finish.event_id,
                            session_id: lease.session_id.0,
                            sequence: event_sequence,
                            event_type: "application_tool_completed".to_owned(),
                            run_id: Some(lease.run_id.0),
                            causation_id: Some(finish.id.to_string()),
                            correlation_id: finish.correlation_id.clone(),
                            protected_payload: finish.protected_event,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        append_inbox_event(
                            tx,
                            PreparedAiInboxEvent {
                                id: finish.inbox_event_id,
                                principal_kind: finish.expected_owner_principal_kind.clone(),
                                principal_subject: finish.expected_owner_subject.clone(),
                                scope: AiScope {
                                    kind: finish.expected_scope_kind.clone(),
                                    id: finish.expected_scope_id.clone(),
                                    tenant_id: finish.expected_tenant_id.clone(),
                                },
                                session_id: lease.session_id.0,
                                event_type: "application_tool_completed".to_owned(),
                                protected_payload: finish.protected_inbox_event,
                                created_at: now.unix_timestamp(),
                            },
                        )
                        .await?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: lease.session_id.0,
                            sequence: event_sequence,
                        });
                        let expiry = now
                            .checked_add(lease_ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let run_update = tx
                            .compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state(AiRunState::Running.as_str()),
                                UpdateAiRunRecordInput {
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        match run_update {
                            ConditionalUpdateOutcome::Updated(updated) => {
                                lease_from_record(&updated)
                            }
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                Err(OrmPublicError::new(OrmErrorCode::Conflict))
                            }
                        }
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}

fn session_matches_tool_finish(session: &AiSessionRecord, finish: &PreparedToolCallFinish) -> bool {
    session.state == "active"
        && session.deleted_at.is_none()
        && session.owner_principal_kind == finish.expected_owner_principal_kind
        && session.owner_subject == finish.expected_owner_subject
        && session.scope_kind == finish.expected_scope_kind
        && session.scope_id == finish.expected_scope_id
        && session.tenant_id == finish.expected_tenant_id
}
