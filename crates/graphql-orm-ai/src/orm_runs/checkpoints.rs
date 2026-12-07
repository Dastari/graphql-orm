//! Fenced provider output, retained-response, context-compaction, and coordinator checkpoints.

use std::collections::BTreeSet;

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{IntFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use uuid::Uuid;

use super::fencing::{
    canonical_second, coordinator_checkpoint_hash, exact_state, lease_from_record,
    load_and_validate_active_lease, persisted_state, retry_transaction,
};
use super::native_checkpoints;
use super::prepared::{
    PreparedContextCheckpoint, PreparedCoordinatorCheckpoint, PreparedNativeCheckpointBinding,
    PreparedProviderOutput,
};
use super::types::{AiRunLease, OrmAiRunService};
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::*;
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

    pub(crate) async fn append_context_checkpoint(
        &self,
        lease: &AiRunLease,
        checkpoint: PreparedContextCheckpoint,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let checkpoint = checkpoint.clone();
            let lease = lease.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = load_and_validate_active_lease(tx, &lease, now).await?;
                        if persisted_state(&current)? != AiRunState::Running
                            || checkpoint.id.is_nil()
                            || checkpoint.through_sequence <= 0
                            || checkpoint.source_hash.len() != 64
                            || !checkpoint
                                .source_hash
                                .bytes()
                                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
                            || checkpoint.token_estimate <= 0
                            || checkpoint.sources.is_empty()
                            || !(1..=5_000).contains(&checkpoint.maximum_checkpoints_per_session)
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
                            || session.message_head < checkpoint.through_sequence
                            || session.owner_principal_kind
                                != checkpoint.expected_owner_principal_kind
                            || session.owner_subject != checkpoint.expected_owner_subject
                            || session.scope_kind != checkpoint.expected_scope_kind
                            || session.scope_id != checkpoint.expected_scope_id
                            || session.tenant_id != checkpoint.expected_tenant_id
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }

                        let selection = crate::orm_context_compaction::validate_compaction_route(
                            &session,
                            &checkpoint.selection.provider_kind(),
                            checkpoint.selection.model(),
                        )
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        if selection != checkpoint.selection
                            || current.execution_selection != session.execution_selection
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }

                        let checkpoint_limit = i64::try_from(
                            checkpoint.maximum_checkpoints_per_session.saturating_add(1),
                        )
                        .map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))?;
                        let existing = tx
                            .query::<AiContextCheckpointRecord>()
                            .filter(AiContextCheckpointRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(checkpoint_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if existing.len() > checkpoint.maximum_checkpoints_per_session {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let current_parent = existing
                            .iter()
                            .find(|candidate| candidate.invalidated_at.is_none());
                        if current_parent != checkpoint.expected_parent.as_ref()
                            || current_parent.is_some_and(|parent| {
                                parent.through_sequence >= checkpoint.through_sequence
                            })
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }

                        let expected_start = current_parent
                            .map_or(1, |parent| parent.through_sequence.saturating_add(1));
                        let expected_source_count = checkpoint
                            .through_sequence
                            .checked_sub(expected_start)
                            .and_then(|value| value.checked_add(1))
                            .and_then(|value| usize::try_from(value).ok())
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        if checkpoint.sources.len() != expected_source_count {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let start = i32::try_from(expected_start)
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let through = i32::try_from(checkpoint.through_sequence)
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let message_limit = i64::try_from(expected_source_count.saturating_add(1))
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        let messages = tx
                            .query::<AiMessageRecord>()
                            .filter(AiMessageRecordWhereInput {
                                session_id: Some(UuidFilter {
                                    eq: Some(session.id),
                                    ..Default::default()
                                }),
                                sequence: Some(IntFilter {
                                    gte: Some(start),
                                    lte: Some(through),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .default_order()
                            .internal_limit(message_limit)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if messages.len() != expected_source_count {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        for (offset, (message, expected)) in
                            messages.iter().zip(&checkpoint.sources).enumerate()
                        {
                            let sequence = expected_start
                                .checked_add(
                                    i64::try_from(offset)
                                        .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?,
                                )
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                            if message != &expected.message
                                || message.sequence != sequence
                                || message.content_purged_at.is_some()
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            let block_limit =
                                i64::try_from(expected.blocks.len().saturating_add(1))
                                    .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                            let blocks = tx
                                .query::<AiMessageBlockRecord>()
                                .filter(AiMessageBlockRecordWhereInput {
                                    message_id: Some(UuidFilter {
                                        eq: Some(message.id),
                                        ..Default::default()
                                    }),
                                    ..Default::default()
                                })
                                .default_order()
                                .internal_limit(block_limit)
                                .fetch_all()
                                .await
                                .map_err(OrmPublicError::from)?;
                            if blocks != expected.blocks {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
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
                        tx.insert::<AiContextCheckpointRecord>(
                            CreateAiContextCheckpointRecordInput {
                                id: checkpoint.id,
                                session_id: session.id,
                                through_sequence: checkpoint.through_sequence,
                                source_hash: checkpoint.source_hash,
                                token_estimate: checkpoint.token_estimate,
                                provider_kind: checkpoint
                                    .selection
                                    .provider_kind()
                                    .as_str()
                                    .to_owned(),
                                provider_model: checkpoint.selection.model().to_owned(),
                                protected_summary: checkpoint.protected_summary,
                                invalidated_at: None,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        lease_from_record(&updated_run)
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    pub(crate) async fn append_coordinator_checkpoint(
        &self,
        lease: &AiRunLease,
        checkpoint: PreparedCoordinatorCheckpoint,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let checkpoint = checkpoint.clone();
            let lease = lease.clone();
 self.database.transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let current = load_and_validate_active_lease(tx, &lease, now).await?;
                    let valid_kind = match checkpoint.checkpoint_kind.as_str() {
                        "provider_turn_persisted" => checkpoint.completed_tools.is_empty(),
                        native_checkpoints::COMPLETED_KIND => {
                            !checkpoint.completed_tools.is_empty()
                                && matches!(
                                    checkpoint.native_binding,
                                    Some(PreparedNativeCheckpointBinding::Completed { .. })
                                )
                        }
                        "tool_batch_persisted" => !checkpoint.completed_tools.is_empty(),
                        "supervised_tool_batch_persisted" => checkpoint.completed_tools.len() == 1,
                        native_checkpoints::SOURCE_KIND => matches!(
                            checkpoint.native_binding,
                            Some(PreparedNativeCheckpointBinding::Source { .. })
                        ),
                        native_checkpoints::OUTCOME_KIND => {
                            checkpoint.completed_tools.len() == 1
                                && matches!(
                                    checkpoint.native_binding,
                                    Some(PreparedNativeCheckpointBinding::Outcome { .. })
                                )
                        }
                        _ => false,
                    };
                    if (checkpoint.native_binding.is_some()
                        && !matches!(
                            checkpoint.checkpoint_kind.as_str(),
                            native_checkpoints::SOURCE_KIND
                                | native_checkpoints::OUTCOME_KIND
                                | native_checkpoints::COMPLETED_KIND
                        ))
                        || persisted_state(&current)? != AiRunState::Running
                        || !valid_kind
                        || checkpoint.provider_kind.trim().is_empty()
                        || checkpoint.provider_model.trim().is_empty()
                        || checkpoint.checkpoint_hash.len() != 64
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    let reservation = tx
                        .find_by_id::<AiBudgetReservationRecord>(&checkpoint.budget_reservation_id)
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                    let native_outcome =
                        checkpoint.checkpoint_kind == native_checkpoints::OUTCOME_KIND;
                    if let Some(binding) = &checkpoint.native_binding {
                        let expected_ids = checkpoint
                            .completed_tools
                            .iter()
                            .map(|tool| tool.id)
                            .collect::<BTreeSet<_>>();
                        if expected_ids.len() != checkpoint.completed_tools.len()
                            || coordinator_checkpoint_hash(
                                lease.run_id,
                                lease.attempt_id,
                                lease.lease_generation,
                                checkpoint.id,
                                &checkpoint.checkpoint_kind,
                                &checkpoint.provider_kind,
                                &checkpoint.provider_model,
                                checkpoint.provider_response_id.as_deref(),
                                checkpoint.budget_reservation_id,
                                &checkpoint.protected_state,
                            )
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?
                                != checkpoint.checkpoint_hash
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        match binding {
                            PreparedNativeCheckpointBinding::Completed { tool_versions } => {
                                if tool_versions.len() != checkpoint.completed_tools.len()
                                    || tool_versions
                                        .iter()
                                        .map(|(id, _, _)| *id)
                                        .collect::<BTreeSet<_>>()
                                        != expected_ids
                                {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                                for (index, ((id, call_version, step_version), expected)) in
                                    tool_versions
                                        .iter()
                                        .zip(&checkpoint.completed_tools)
                                        .enumerate()
                                {
                                    let call = tx
                                        .find_by_id::<AiToolCallRecord>(id)
                                        .await
                                        .map_err(OrmPublicError::from)?
                                        .ok_or_else(OrmPublicError::not_found)?;
                                    let step = tx
                                        .find_by_id::<AiRunStepRecord>(id)
                                        .await
                                        .map_err(OrmPublicError::from)?
                                        .ok_or_else(OrmPublicError::not_found)?;
                                    if *id != expected.id
                                        || call.row_version != *call_version
                                        || step.row_version != *step_version
                                        || call.tool_call_index
                                            != i64::try_from(index).map_err(|_| {
                                                OrmPublicError::new(OrmErrorCode::Conflict)
                                            })?
                                    {
                                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                    }
                                }
                            }
                            PreparedNativeCheckpointBinding::Source {
                                candidate_id,
                                pending_call_index,
                                callback_count,
                            } => {
                                let candidate =
                                    native_checkpoints::candidate(tx, *candidate_id).await?;
                                let ordinary = native_checkpoints::cohort(
                                    tx,
                                    native_checkpoints::NativeTurn {
                                        run_id: lease.run_id.0,
                                        attempt_id: lease.attempt_id,
                                        generation: lease.lease_generation,
                                        response_id: checkpoint
                                            .provider_response_id
                                            .as_deref()
                                            .ok_or_else(|| {
                                                OrmPublicError::new(OrmErrorCode::Conflict)
                                            })?,
                                        budget: &reservation,
                                    },
                                    &candidate,
                                    native_checkpoints::PendingPhase::Prepared,
                                    Some((*pending_call_index, *callback_count)),
                                )
                                .await?;
                                if ordinary != expected_ids {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                            }
                            PreparedNativeCheckpointBinding::Outcome {
                                candidate_id,
                                source_checkpoint_id,
                                pending_call_index,
                                callback_count,
                            } => {
                                if expected_ids != BTreeSet::from([*candidate_id]) {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                                native_checkpoints::outcome(
                                    tx,
                                    lease.run_id.0,
                                    lease.session_id.0,
                                    lease.lease_generation,
                                    &reservation,
                                    checkpoint.provider_response_id.as_deref(),
                                    *candidate_id,
                                    Some(*source_checkpoint_id),
                                    Some((*pending_call_index, *callback_count)),
                                )
                                .await?;
                            }
                        }
                    }
                    if reservation.session_id != lease.session_id.0
                        || reservation.run_id != lease.run_id.0
                        || (!native_outcome
                            && (reservation.attempt_id != lease.attempt_id
                                || reservation.lease_generation != lease.lease_generation))
                        || reservation.provider_kind != checkpoint.provider_kind
                        || reservation.provider_model != checkpoint.provider_model
                        || reservation.state != "committed"
                        || reservation.actual_runs != Some(1)
                        || reservation.reconciled_at.is_none()
                    {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    for expected in &checkpoint.completed_tools {
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&expected.id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let step = tx
                            .find_by_id::<AiRunStepRecord>(&expected.id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let authorization_matches = match checkpoint.checkpoint_kind.as_str() {
                            "tool_batch_persisted" => {
                                call.risk == "read_only" && call.approval_id.is_none()
                            }
                            native_checkpoints::COMPLETED_KIND => {
                                matches!(
                                    call.risk.as_str(),
                                    "read_only" | "low_risk_write" | "non_idempotent_write"
                                ) && call.approval_id.is_none()
                                    && (call.state != "execution_failed"
                                        || call.risk == "read_only"
                                        || crate::orm_tools::native_preflight_failure_code(&call).is_some()
                                        || (call.authorization_code.as_deref().and_then(crate::ToolPreExecutionRejectionReason::from_failure_code).is_some()
                                            && call.result_classification.as_deref() == Some("public")))
                            }
                            native_checkpoints::SOURCE_KIND => {
                                matches!(
                                    call.risk.as_str(),
                                    "read_only" | "low_risk_write" | "non_idempotent_write"
                                ) && call.approval_id.is_none()
                            }
                            "supervised_tool_batch_persisted"
                            | native_checkpoints::OUTCOME_KIND => {
                                let Some(approval_id) = call.approval_id else {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                };
                                let approval = tx
                                    .find_by_id::<AiApprovalRecord>(&approval_id)
                                    .await
                                    .map_err(OrmPublicError::from)?
                                    .ok_or_else(OrmPublicError::not_found)?;
                                matches!(
                                    call.risk.as_str(),
                                    "low_risk_write" | "non_idempotent_write" | "high_impact"
                                ) && approval.tool_call_id == call.id
                                    && approval.session_id == lease.session_id.0
                                    && approval.state == "consumed"
                                    && approval.maximum_uses == 1
                                    && approval.consumed_uses == 1
                                    && approval.consumed_at.is_some()
                                    && approval.argument_hash == call.argument_hash
                                    && approval.tool_fingerprint == call.tool_fingerprint
                                    && call.authorization_policy_version.as_deref()
                                        == Some(approval.policy_version.as_str())
                                    && call.authorization_state_digest.as_deref()
                                        == Some(approval.authorization_state_digest.as_str())
                            }
                            _ => false,
                        };
                        if call.run_id != lease.run_id.0
                            || call.lease_generation != lease.lease_generation
                            || call.provider_call_id != expected.provider_call_id
                            || call.tool_id != expected.tool_id
                            || call.provider_kind.as_deref()
                                != Some(checkpoint.provider_kind.as_str())
                            || call.provider_model.as_deref()
                                != Some(checkpoint.provider_model.as_str())
                            || call.provider_response_id != checkpoint.provider_response_id
                            || call.budget_reservation_id != Some(checkpoint.budget_reservation_id)
                            || !matches!(call.state.as_str(), "completed" | "execution_failed")
                            || call.protected_result.is_none()
                            || call.result_egress_decision_id.is_none()
                            || call.result_egress_manifest_hash.as_deref()
                                != Some(expected.result_egress_manifest_hash.as_str())
                            || call.completed_at.is_none()
                            || step.run_id != lease.run_id.0
                            || step.lease_generation != lease.lease_generation
                            || step.state != call.state
                            || step.finished_at.is_none()
                            || !authorization_matches
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    }
                    if matches!(
                        checkpoint.checkpoint_kind.as_str(),
                        "tool_batch_persisted"
                            | "supervised_tool_batch_persisted"
                            | native_checkpoints::COMPLETED_KIND
                    ) {
                        let expected_ids = checkpoint
                            .completed_tools
                            .iter()
                            .map(|tool| tool.id)
                            .collect::<BTreeSet<_>>();
                        let calls = tx
                            .query::<AiToolCallRecord>()
                            .filter(AiToolCallRecordWhereInput {
                                run_id: Some(UuidFilter {
                                    eq: Some(lease.run_id.0),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(4_097)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if checkpoint.checkpoint_kind == native_checkpoints::COMPLETED_KIND
                            && calls.len() >= 4_097
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let actual_ids = calls
                            .iter()
                            .filter(|call| {
                                if checkpoint.checkpoint_kind == native_checkpoints::COMPLETED_KIND
                                {
                                    return call.budget_reservation_id
                                        == Some(checkpoint.budget_reservation_id);
                                }
                                call.lease_generation == lease.lease_generation
                                    && call.provider_response_id.as_deref()
                                        == checkpoint.provider_response_id.as_deref()
                                    && call.budget_reservation_id
                                        == Some(checkpoint.budget_reservation_id)
                            })
                            .map(|call| call.id)
                            .collect::<BTreeSet<_>>();
                        if actual_ids != expected_ids {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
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
                                latest_checkpoint_id: Some(Some(checkpoint.id)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                    let updated_run = match run_update {
                        ConditionalUpdateOutcome::Updated(updated) => updated,
                        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                    };
                    if let (Some(profile), Some(response_id)) = (
                        checkpoint.retained_response_profile.as_deref(),
                        checkpoint.provider_response_id.as_deref(),
                    ) {
                        crate::orm_session_retention::record_retained_provider_response(
                            tx,
                            lease.session_id.0,
                            &checkpoint.provider_kind,
                            profile,
                            response_id,
                            now.unix_timestamp(),
                        )
                        .await?;
                    }
                    tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                        id: checkpoint.id,
                        run_id: lease.run_id.0,
                        attempt_id: lease.attempt_id,
                        lease_generation: lease.lease_generation,
                        checkpoint_kind: checkpoint.checkpoint_kind,
                        provider_response_id: checkpoint.provider_response_id,
                        budget_reservation_id: Some(checkpoint.budget_reservation_id),
                        assistant_message_id: None,
                        protected_state: Some(checkpoint.protected_state),
                        checkpoint_hash: checkpoint.checkpoint_hash,
                    })
                    .await
                    .map_err(OrmPublicError::from)?;
                    lease_from_record(&updated_run)
                })
            })
})
.await
            .map_err(map_transaction)
    }

    pub(crate) async fn consume_adoption_checkpoint(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
        expected_kind: &'static str,
    ) -> Result<AiRunLease, AiError> {
        if !matches!(
            expected_kind,
            "tool_batch_persisted"
                | "supervised_tool_batch_persisted"
                | native_checkpoints::OUTCOME_KIND
        ) {
            return Err(AiError::Conflict);
        }
        let clock = self.clock.clone();
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let clock = clock.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current =
                            load_and_validate_active_lease(tx, &lease, clock.now()).await?;
                        if persisted_state(&current)? != AiRunState::Running
                            || current.cancellation_request_id.is_some()
                            || current.latest_checkpoint_id != Some(checkpoint_id)
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let checkpoint = tx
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
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if checkpoint.run_id != current.id
                            || checkpoint.checkpoint_kind != expected_kind
                            || checkpoint.budget_reservation_id.is_none()
                            || checkpoint.assistant_message_id.is_some()
                            || checkpoint.protected_state.is_none()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let now = canonical_second(clock.now());
                        if current
                            .lease_expires_at
                            .is_none_or(|expires| expires <= now.unix_timestamp())
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expiry = now
                            .checked_add(lease_ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let update = tx
                            .compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state(AiRunState::Running.as_str()),
                                UpdateAiRunRecordInput {
                                    latest_checkpoint_id: Some(None),
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?;
                        match update {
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
