//! Retained provider responses and protected provider-output checkpoints.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_runs::fencing::persisted_state;
use crate::orm_runs::{
    AiRunLease, OrmAiRunService, PreparedProviderOutput, canonical_second, exact_state,
    lease_from_record, load_and_validate_active_lease, retry_transaction,
};
use crate::orm_support::map_transaction;
use crate::persistence::{
    AiMessageBlockRecord, AiMessageRecord, AiRunCheckpointRecord, AiRunRecord,
    AiSessionEventRecord, AiSessionRecord, AiSessionRecordWhereInput,
    CreateAiMessageBlockRecordInput, CreateAiMessageRecordInput, CreateAiRunCheckpointRecordInput,
    CreateAiSessionEventRecordInput, UpdateAiRunRecordInput, UpdateAiSessionRecordInput,
};
use crate::{AiError, AiRunState, AiSessionWakeup};

impl OrmAiRunService {
    /// Records a response the provider retains in the stored-response ledger
    /// as soon as the turn returns.
    ///
    /// The response exists at the provider whatever happens to the turn next
    /// (a rule or budget refusal, cancellation, lease loss or a failed write),
    /// so this needs no live lease: it checks only that the result belongs to
    /// the lease's run and session, and that the run belongs to that session.
    /// Recording is idempotent.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] when the result's run or session
    /// differs from the lease's, so one run's response is never filed under
    /// another session and deleted with it.
    pub(crate) async fn record_retained_provider_response(
        &self,
        lease: &AiRunLease,
        result: &crate::AiProviderCallResult,
    ) -> Result<(), AiError> {
        if result.run_id() != lease.run_id || result.session_id() != lease.session_id {
            return Err(AiError::InvalidInput(
                "provider result does not belong to the lease's run".to_owned(),
            ));
        }
        let (Some(profile), Some(response_id)) = (
            result.retained_response_profile(),
            result.provider_response_id().map(str::to_owned),
        ) else {
            return Ok(());
        };
        let provider_kind = result.provider_kind().as_str().to_owned();
        let run_id = lease.run_id.0;
        let session_id = lease.session_id.0;
        let now = canonical_second(self.clock.now()).unix_timestamp();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let profile = profile.clone();
            let response_id = response_id.clone();
            let provider_kind = provider_kind.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let run = tx
                            .find_by_id::<AiRunRecord>(&run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.session_id != session_id {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        crate::orm_session_retention::record_retained_provider_response(
                            tx,
                            session_id,
                            &provider_kind,
                            &profile,
                            &response_id,
                            now,
                        )
                        .await
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    pub(crate) async fn append_provider_output(
        &self,
        lease: &AiRunLease,
        output: PreparedProviderOutput,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let output = output.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = load_and_validate_active_lease(tx, &lease, now).await?;
                        if persisted_state(&current)? != AiRunState::Running
                            || output.blocks.is_empty()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let session = tx
                            .find_by_id::<AiSessionRecord>(&lease.session_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if session.state != "active"
                            || session.deleted_at.is_some()
                            || session.owner_principal_kind != output.expected_owner_principal_kind
                            || session.owner_subject != output.expected_owner_subject
                            || session.scope_kind != output.expected_scope_kind
                            || session.scope_id != output.expected_scope_id
                            || session.tenant_id != output.expected_tenant_id
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let message_sequence = session
                            .message_head
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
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
                                    message_head: Some(message_sequence),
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
                                    latest_checkpoint_id: Some(Some(output.message_id)),
                                    // Retry and cancellation read the answer
                                    // from the run row, which no handle that
                                    // may see the run can miss.
                                    assistant_output_generation: Some(Some(lease.lease_generation)),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        let updated_run = match run_update {
                            ConditionalUpdateOutcome::Updated(updated) => updated,
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        };
                        tx.insert::<AiMessageRecord>(CreateAiMessageRecordInput {
                            id: output.message_id,
                            session_id: lease.session_id.0,
                            sequence: message_sequence,
                            message_role: "assistant".to_owned(),
                            author_principal_kind: None,
                            author_subject: None,
                            client_message_id: None,
                            content_hash: None,
                            run_id: Some(lease.run_id.0),
                            provider_kind: Some(output.provider_kind.clone()),
                            provider_model: Some(output.provider_model),
                            protected_preview: Some(output.protected_preview),
                            block_count: i64::try_from(output.blocks.len())
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?,
                            completion_state: "complete".to_owned(),
                            finalized_at: Some(now.unix_timestamp()),
                            content_purged_at: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        if let (Some(profile), Some(response_id)) = (
                            output.retained_response_profile.as_deref(),
                            output.provider_response_id.as_deref(),
                        ) {
                            crate::orm_session_retention::record_retained_provider_response(
                                tx,
                                lease.session_id.0,
                                &output.provider_kind,
                                profile,
                                response_id,
                                now.unix_timestamp(),
                            )
                            .await?;
                        }
                        tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                            id: output.message_id,
                            run_id: lease.run_id.0,
                            attempt_id: lease.attempt_id,
                            lease_generation: lease.lease_generation,
                            checkpoint_kind: "assistant_output_persisted".to_owned(),
                            provider_response_id: output.provider_response_id,
                            budget_reservation_id: Some(output.budget_reservation_id),
                            assistant_message_id: Some(output.message_id),
                            protected_state: None,
                            checkpoint_hash: output.checkpoint_hash,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        for (block_index, block) in output.blocks.into_iter().enumerate() {
                            tx.insert::<AiMessageBlockRecord>(CreateAiMessageBlockRecordInput {
                                id: block.id,
                                message_id: output.message_id,
                                block_index: i64::try_from(block_index)
                                    .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?,
                                block_kind: block.kind,
                                protected_content: block.protected_content,
                                byte_count: block.byte_count,
                                line_count: block.line_count,
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                        }
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: output.event_id,
                            session_id: lease.session_id.0,
                            sequence: event_sequence,
                            event_type: "assistant_message_completed".to_owned(),
                            run_id: Some(lease.run_id.0),
                            causation_id: Some(lease.input_message_id.to_string()),
                            correlation_id: output.correlation_id,
                            protected_payload: output.protected_event,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: lease.session_id.0,
                            sequence: event_sequence,
                        });
                        append_inbox_event(
                            tx,
                            PreparedAiInboxEvent {
                                id: output.inbox_event_id,
                                principal_kind: output.expected_owner_principal_kind,
                                principal_subject: output.expected_owner_subject,
                                scope: crate::AiScope {
                                    kind: output.expected_scope_kind,
                                    id: output.expected_scope_id,
                                    tenant_id: output.expected_tenant_id,
                                },
                                session_id: lease.session_id.0,
                                event_type: "assistant_message_completed".to_owned(),
                                protected_payload: output.protected_inbox_event,
                                created_at: now.unix_timestamp(),
                            },
                        )
                        .await?;
                        lease_from_record(&updated_run)
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
