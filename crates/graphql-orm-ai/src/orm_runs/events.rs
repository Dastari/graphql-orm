//! Fenced live-delta, provider-activity, UI-intent, proposal, and terminal run events.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext, TransactionMode};
use time::OffsetDateTime;
use uuid::Uuid;

use super::dependents::{
    abandon_native_approval_candidates, close_run_dependents,
    run_consequential_tool_dispatch_possible, run_produced_assistant_output,
    run_provider_dispatch_possible,
};
use super::fencing::{
    canonical_second, exact_state, final_output_checkpoint_hash, lease_from_record,
    load_and_validate_active_lease, persisted_state, require_current_lease_epoch,
    retry_transaction, valid_provider_kind, valid_provider_reference, valid_safe_code,
};
use super::prepared::{
    PreparedLiveDeltaEvent, PreparedProposal, PreparedProviderActivityEvent, PreparedUiIntentEvent,
};
use super::types::{AiRunLease, OrmAiRunService};
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persistence::*;
use crate::{
    AiBudgetAmounts, AiError, AiOrmBackend, AiRunFailure, AiRunRetryEvidence, AiRunState,
    AiRunTerminalEvent, AiScope, AiSessionWakeup, ProtectedContentEnvelope, classify_run_retry,
};

impl OrmAiRunService {
    pub(crate) async fn append_live_delta_event(
        &self,
        lease: &AiRunLease,
        event: PreparedLiveDeltaEvent,
    ) -> Result<(), AiError> {
        if event.event_type != "provider_live_delta"
            || !valid_provider_kind(&event.provider_kind)
            || !valid_provider_reference(&event.provider_model)
            || !valid_provider_reference(&event.correlation_id)
            || event.expected_owner_principal_kind.trim().is_empty()
            || event.expected_owner_subject.trim().is_empty()
            || event.expected_scope_kind.trim().is_empty()
            || event.expected_scope_id.trim().is_empty()
        {
            return Err(AiError::InvalidInput(
                "invalid protected live-delta event".to_owned(),
            ));
        }
        let now = canonical_second(self.clock.now());
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let event = event.clone();
            let lease = lease.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = tx
                            .find_by_id::<AiRunRecord>(&lease.run_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        require_current_lease_epoch(tx, &current, &lease).await?;
                        let stored_reference: PrincipalReference =
                            serde_json::from_value(current.principal_reference.clone())
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        if persisted_state(&current)? != AiRunState::Running
                            || current.session_id != lease.session_id.0
                            || current.input_message_id != lease.input_message_id
                            || stored_reference != lease.principal_reference
                            || current.attempt_id != Some(lease.attempt_id)
                            || current.lease_owner.as_deref() != Some(lease.worker_id.as_str())
                            || current.lease_generation != lease.lease_generation
                            || current
                                .lease_expires_at
                                .is_none_or(|expires_at| expires_at <= now.unix_timestamp())
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let reservation = tx
                            .find_by_id::<AiBudgetReservationRecord>(&event.budget_reservation_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if reservation.session_id != lease.session_id.0
                            || reservation.run_id != lease.run_id.0
                            || reservation.attempt_id != lease.attempt_id
                            || reservation.lease_generation != lease.lease_generation
                            || reservation.provider_kind != event.provider_kind
                            || reservation.provider_model != event.provider_model
                            || reservation.state != "uncertain"
                            || reservation.actual_runs.is_some()
                            || reservation.reconciled_at.is_none()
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
                            || session.owner_principal_kind != event.expected_owner_principal_kind
                            || session.owner_subject != event.expected_owner_subject
                            || session.scope_kind != event.expected_scope_kind
                            || session.scope_id != event.expected_scope_id
                            || session.tenant_id != event.expected_tenant_id
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let event_sequence = session
                            .stream_head
                            .checked_add(1)
                            .filter(|sequence| *sequence <= i64::from(i32::MAX))
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let update = tx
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
                        if !matches!(update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: event.id,
                            session_id: session.id,
                            sequence: event_sequence,
                            event_type: event.event_type,
                            run_id: Some(lease.run_id.0),
                            causation_id: Some(lease.input_message_id.to_string()),
                            correlation_id: event.correlation_id,
                            protected_payload: event.protected_payload,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: session.id,
                            sequence: event_sequence,
                        });
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    pub(crate) async fn append_provider_activity_event(
        &self,
        lease: &AiRunLease,
        event: PreparedProviderActivityEvent,
    ) -> Result<(), AiError> {
        if !valid_provider_kind(&event.provider_kind)
            || !valid_provider_reference(&event.provider_model)
            || !valid_provider_reference(&event.correlation_id)
            || event.expected_owner_principal_kind.trim().is_empty()
            || event.expected_owner_subject.trim().is_empty()
            || event.expected_scope_kind.trim().is_empty()
            || event.expected_scope_id.trim().is_empty()
        {
            return Err(AiError::InvalidInput(
                "invalid protected provider-activity event".to_owned(),
            ));
        }
        let now = canonical_second(self.clock.now());
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let event = event.clone();
            let lease = lease.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = tx
                            .find_by_id::<AiRunRecord>(&lease.run_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        require_current_lease_epoch(tx, &current, &lease).await?;
                        let stored_reference: PrincipalReference =
                            serde_json::from_value(current.principal_reference.clone())
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        if persisted_state(&current)? != AiRunState::Running
                            || current.session_id != lease.session_id.0
                            || current.input_message_id != lease.input_message_id
                            || stored_reference != lease.principal_reference
                            || current.attempt_id != Some(lease.attempt_id)
                            || current.lease_owner.as_deref() != Some(lease.worker_id.as_str())
                            || current.lease_generation != lease.lease_generation
                            || current
                                .lease_expires_at
                                .is_none_or(|expires_at| expires_at <= now.unix_timestamp())
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let reservation = tx
                            .find_by_id::<AiBudgetReservationRecord>(&event.budget_reservation_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if reservation.session_id != lease.session_id.0
                            || reservation.run_id != lease.run_id.0
                            || reservation.attempt_id != lease.attempt_id
                            || reservation.lease_generation != lease.lease_generation
                            || reservation.provider_kind != event.provider_kind
                            || reservation.provider_model != event.provider_model
                            || reservation.state != "uncertain"
                            || reservation.actual_runs.is_some()
                            || reservation.reconciled_at.is_none()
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
                            || session.owner_principal_kind != event.expected_owner_principal_kind
                            || session.owner_subject != event.expected_owner_subject
                            || session.scope_kind != event.expected_scope_kind
                            || session.scope_id != event.expected_scope_id
                            || session.tenant_id != event.expected_tenant_id
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let event_sequence = session
                            .stream_head
                            .checked_add(1)
                            .filter(|sequence| *sequence <= i64::from(i32::MAX))
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let update = tx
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
                        if !matches!(update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: event.id,
                            session_id: session.id,
                            sequence: event_sequence,
                            event_type: "provider_activity".to_owned(),
                            run_id: Some(lease.run_id.0),
                            causation_id: Some(lease.input_message_id.to_string()),
                            correlation_id: event.correlation_id,
                            protected_payload: event.protected_payload,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        append_inbox_event(
                            tx,
                            PreparedAiInboxEvent {
                                id: event.inbox_event_id,
                                principal_kind: event.expected_owner_principal_kind,
                                principal_subject: event.expected_owner_subject,
                                scope: AiScope {
                                    kind: event.expected_scope_kind,
                                    id: event.expected_scope_id,
                                    tenant_id: event.expected_tenant_id,
                                },
                                session_id: session.id,
                                event_type: "provider_activity".to_owned(),
                                protected_payload: event.protected_inbox_payload,
                                created_at: now.unix_timestamp(),
                            },
                        )
                        .await?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: session.id,
                            sequence: event_sequence,
                        });
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    pub(crate) async fn append_ui_intent_event(
        &self,
        lease: &AiRunLease,
        event: PreparedUiIntentEvent,
    ) -> Result<(AiRunLease, i64), AiError> {
        if !valid_provider_kind(&event.provider_kind)
            || !valid_provider_reference(&event.provider_model)
            || event
                .provider_response_id
                .as_deref()
                .is_some_and(|value| !valid_provider_reference(value))
            || !valid_provider_reference(&event.correlation_id)
            || event.expected_owner_principal_kind.trim().is_empty()
            || event.expected_owner_subject.trim().is_empty()
            || event.expected_scope_kind.trim().is_empty()
            || event.expected_scope_id.trim().is_empty()
        {
            return Err(AiError::InvalidInput(
                "invalid protected UI intent event".to_owned(),
            ));
        }
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let event = event.clone();
            let lease = lease.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = tx
                            .find_by_id::<AiRunRecord>(&lease.run_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        require_current_lease_epoch(tx, &current, &lease).await?;
                        let stored_reference: PrincipalReference =
                            serde_json::from_value(current.principal_reference.clone())
                                .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        if persisted_state(&current)? != AiRunState::Running
                            || current.session_id != lease.session_id.0
                            || current.input_message_id != lease.input_message_id
                            || stored_reference != lease.principal_reference
                            || current.attempt_id != Some(lease.attempt_id)
                            || current.lease_owner.as_deref() != Some(lease.worker_id.as_str())
                            || current.lease_generation != lease.lease_generation
                            || current.retry_count != i64::from(lease.retry_count)
                            || current.latest_checkpoint_id != lease.latest_checkpoint_id
                            || current
                                .lease_expires_at
                                .is_none_or(|expiry| expiry <= now.unix_timestamp())
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }

                        let checkpoint_id = current
                            .latest_checkpoint_id
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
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
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                        if checkpoint.run_id != lease.run_id.0
                            || checkpoint.attempt_id != lease.attempt_id
                            || checkpoint.lease_generation != lease.lease_generation
                            || checkpoint.checkpoint_kind != "assistant_output_persisted"
                            || checkpoint.provider_response_id != event.provider_response_id
                            || checkpoint.budget_reservation_id != Some(event.budget_reservation_id)
                            || checkpoint.assistant_message_id != Some(checkpoint_id)
                            || checkpoint.protected_state.is_some()
                            || checkpoint.checkpoint_hash
                                != final_output_checkpoint_hash(
                                    lease.run_id,
                                    lease.attempt_id,
                                    lease.lease_generation,
                                    checkpoint_id,
                                    event.provider_response_id.as_deref(),
                                    event.budget_reservation_id,
                                )
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }

                        if let Some(existing) = tx
                            .find_by_id::<AiSessionEventRecord>(&event.id)
                            .await
                            .map_err(OrmPublicError::from)?
                        {
                            let inbox = tx
                                .find_by_id::<AiInboxEventRecord>(&event.inbox_event_id)
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                            if lease.row_version.checked_add(1) != Some(current.row_version)
                                || existing.session_id != lease.session_id.0
                                || existing.event_type != "ui_intent_suggested"
                                || existing.run_id != Some(lease.run_id.0)
                                || existing.correlation_id != event.correlation_id
                                || inbox.session_id != Some(lease.session_id.0)
                                || inbox.event_type != "ui_intent_suggested"
                                || inbox.principal_kind != event.expected_owner_principal_kind
                                || inbox.principal_subject != event.expected_owner_subject
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            return Ok((lease_from_record(&current)?, existing.sequence));
                        }
                        if current.row_version != lease.row_version {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }

                        let reservation = tx
                            .find_by_id::<AiBudgetReservationRecord>(&event.budget_reservation_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if reservation.scope_kind != event.expected_scope_kind
                            || reservation.scope_id != event.expected_scope_id
                            || reservation.tenant_id != event.expected_tenant_id
                            || reservation.principal_kind != event.expected_owner_principal_kind
                            || reservation.principal_subject != event.expected_owner_subject
                            || reservation.session_id != lease.session_id.0
                            || reservation.run_id != lease.run_id.0
                            || reservation.attempt_id != lease.attempt_id
                            || reservation.lease_generation != lease.lease_generation
                            || reservation.provider_kind != event.provider_kind
                            || reservation.provider_model != event.provider_model
                            || reservation.state != "committed"
                            || reservation.reconciled_at.is_none()
                            || !reservation_usage_matches(
                                &reservation,
                                event.usage,
                                event.cached_input_tokens,
                            )?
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
                            || session.owner_principal_kind != event.expected_owner_principal_kind
                            || session.owner_subject != event.expected_owner_subject
                            || session.scope_kind != event.expected_scope_kind
                            || session.scope_id != event.expected_scope_id
                            || session.tenant_id != event.expected_tenant_id
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let event_sequence = session
                            .stream_head
                            .checked_add(1)
                            .filter(|sequence| *sequence <= i64::from(i32::MAX))
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        if !matches!(
                            tx.compare_and_swap::<AiSessionRecord>(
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
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expiry = now
                            .checked_add(lease_ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let updated_run = match tx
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
                            .map_err(OrmPublicError::from)?
                        {
                            ConditionalUpdateOutcome::Updated(updated) => updated,
                            ConditionalUpdateOutcome::NotFound
                            | ConditionalUpdateOutcome::Conflict => {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        };
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: event.id,
                            session_id: session.id,
                            sequence: event_sequence,
                            event_type: "ui_intent_suggested".to_owned(),
                            run_id: Some(lease.run_id.0),
                            causation_id: Some(lease.input_message_id.to_string()),
                            correlation_id: event.correlation_id.clone(),
                            protected_payload: event.protected_payload,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: session.id,
                            sequence: event_sequence,
                        });
                        append_inbox_event(
                            tx,
                            PreparedAiInboxEvent {
                                id: event.inbox_event_id,
                                principal_kind: event.expected_owner_principal_kind,
                                principal_subject: event.expected_owner_subject.clone(),
                                scope: crate::AiScope {
                                    kind: event.expected_scope_kind,
                                    id: event.expected_scope_id,
                                    tenant_id: event.expected_tenant_id,
                                },
                                session_id: session.id,
                                event_type: "ui_intent_suggested".to_owned(),
                                protected_payload: event.protected_inbox_payload,
                                created_at: now.unix_timestamp(),
                            },
                        )
                        .await?;
                        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: reservation.principal_kind,
                            actor_subject: event.expected_owner_subject,
                            action: "ai.ui_intent.persist".to_owned(),
                            resource_kind: "ai_ui_intent".to_owned(),
                            resource_reference: event.id.to_string(),
                            outcome: "allowed".to_owned(),
                            reason_code: "validated_ui_intent_suggested".to_owned(),
                            correlation_id: event.correlation_id,
                            causation_id: Some(lease.input_message_id.to_string()),
                            policy_version: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        Ok((lease_from_record(&updated_run)?, event_sequence))
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    pub(crate) async fn append_proposal(
        &self,
        lease: &AiRunLease,
        proposal: PreparedProposal,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let proposal = proposal.clone();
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
                        if session.state != "active"
                            || session.deleted_at.is_some()
                            || session.owner_principal_kind
                                != proposal.expected_owner_principal_kind
                            || session.owner_subject != proposal.expected_owner_subject
                            || session.scope_kind != proposal.expected_scope_kind
                            || session.scope_id != proposal.expected_scope_id
                            || session.tenant_id != proposal.expected_tenant_id
                        {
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
                        tx.insert::<AiProposalRecord>(CreateAiProposalRecordInput {
                            id: proposal.id,
                            session_id: lease.session_id.0,
                            run_id: lease.run_id.0,
                            scope_kind: proposal.expected_scope_kind,
                            scope_id: proposal.expected_scope_id,
                            proposal_type: proposal.proposal_type,
                            schema_version: proposal.schema_version,
                            item_count: proposal.item_count,
                            protected_payload: Some(proposal.protected_payload),
                            source_references: Some(proposal.source_references),
                            payload_purged_at: None,
                            state: "pending_review".to_owned(),
                            created_by_subject: proposal.created_by_subject,
                            reviewed_by_subject: None,
                            applied_resource_ref: None,
                            application_audit_ref: None,
                            reviewed_at: None,
                            expires_at: proposal.expires_at,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                            id: proposal.event_id,
                            session_id: lease.session_id.0,
                            sequence: event_sequence,
                            event_type: "proposal_created".to_owned(),
                            run_id: Some(lease.run_id.0),
                            causation_id: Some(lease.input_message_id.to_string()),
                            correlation_id: proposal.correlation_id,
                            protected_payload: proposal.protected_event,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: lease.session_id.0,
                            sequence: event_sequence,
                        });
                        lease_from_record(&updated_run)
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}

/// Loads and validates the session a terminal run event is written to.
///
/// The outer error is operational (a read failed or was refused). The inner
/// error is a durable defect of the run's stored linkage: an unreadable
/// principal reference, a missing session, or a session that does not match
/// the run's owner, scope or tenant.
pub(super) async fn terminal_event_session(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
) -> Result<Result<AiSessionRecord, OrmPublicError>, OrmPublicError> {
    let Ok(principal_reference) =
        serde_json::from_value::<PrincipalReference>(run.principal_reference.clone())
    else {
        return Ok(Err(OrmPublicError::new(OrmErrorCode::InternalError)));
    };
    let expected_principal_kind = match &principal_reference.kind {
        agql_auth::PrincipalReferenceKind::UserSession => "user".to_owned(),
        agql_auth::PrincipalReferenceKind::ApiToken { principal_kind } => {
            format!("api_token:{principal_kind}")
        }
    };
    let Some(session) = tx
        .find_by_id::<AiSessionRecord>(&run.session_id)
        .await
        .map_err(OrmPublicError::from)?
    else {
        return Ok(Err(OrmPublicError::not_found()));
    };
    let valid_session_state = match session.state.as_str() {
        "active" | "archived" => session.deleted_at.is_none(),
        "deleting" => session.deleted_at.is_some(),
        _ => false,
    };
    if run.id.is_nil()
        || run.lease_generation <= 0
        || session.id != run.session_id
        || !valid_session_state
        || session.owner_principal_kind != expected_principal_kind
        || session.owner_subject != principal_reference.subject
        || session.scope_kind.trim().is_empty()
        || session.scope_id.trim().is_empty()
        || session.stream_head < 0
        || session.stream_head == i64::MAX
        || principal_reference
            .tenant_id
            .as_ref()
            .is_some_and(|tenant_id| session.tenant_id.as_ref() != Some(tenant_id))
    {
        return Ok(Err(OrmPublicError::new(OrmErrorCode::InternalError)));
    }
    Ok(Ok(session))
}

fn reservation_usage_matches(
    reservation: &AiBudgetReservationRecord,
    usage: AiBudgetAmounts,
    cached_input_tokens: u64,
) -> Result<bool, OrmPublicError> {
    let as_i64 = |value: u64| {
        i64::try_from(value).map_err(|_| OrmPublicError::new(OrmErrorCode::InvalidInput))
    };
    Ok(
        reservation.actual_input_tokens == Some(as_i64(usage.input_tokens)?)
            && reservation.actual_cached_input_tokens == Some(as_i64(cached_input_tokens)?)
            && reservation.actual_output_tokens == Some(as_i64(usage.output_tokens)?)
            && reservation.actual_tool_units == Some(as_i64(usage.tool_units)?)
            && reservation.actual_image_units == Some(as_i64(usage.image_units)?)
            && reservation.actual_cost_microunits == Some(as_i64(usage.cost_microunits)?)
            && reservation.actual_runs == Some(as_i64(usage.runs)?),
    )
}

const TERMINAL_EVENT_METADATA_FORMAT: &str = "graphql-orm-ai-run-terminal-event-v1";
pub(super) const TERMINAL_EVENT_METADATA_FORMAT_V2: &str = "graphql-orm-ai-run-terminal-event-v2";
pub(crate) const PROVIDER_SESSION_EVENT_METADATA_FORMAT: &str =
    "graphql-orm-ai-provider-session-event-v1";

/// Stable event type disclosing that a retained provider thread stopped being
/// usable, so the model's context was reset even though the durable transcript
/// is continuous.
pub(crate) const PROVIDER_SESSION_RESET_EVENT: &str = "provider_session_reset";
/// Stable event type disclosing that a new provider session binding replaced a
/// prior one for the same session.
pub(crate) const PROVIDER_SESSION_REBOUND_EVENT: &str = "provider_session_rebound";

/// Opens any content-free tagged event metadata without consulting a scope
/// content key.
///
/// Returns `Ok(None)` for an event whose payload is ordinary protected content,
/// which the caller must open through the configured protector.
pub(crate) fn open_metadata_only_event(
    event_type: &str,
    protected_payload: &serde_json::Value,
) -> Result<Option<serde_json::Value>, AiError> {
    if matches!(
        event_type,
        PROVIDER_SESSION_RESET_EVENT | PROVIDER_SESSION_REBOUND_EVENT
    ) {
        return open_provider_session_event_metadata(protected_payload);
    }
    open_terminal_event_metadata(event_type, protected_payload)
}

/// Opens the content-free provider-session lifecycle envelope.
///
/// The reason class is a server-owned safe code describing *why* a retained
/// thread was dropped. It never carries provider, prompt, tool, cursor, or
/// authorization content, so it needs no scope content key.
fn open_provider_session_event_metadata(
    protected_payload: &serde_json::Value,
) -> Result<Option<serde_json::Value>, AiError> {
    let Some(value) = protected_payload
        .as_object()
        .and_then(|envelope| envelope.get("value"))
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(None);
    };
    if value.get("format").and_then(serde_json::Value::as_str)
        != Some(PROVIDER_SESSION_EVENT_METADATA_FORMAT)
    {
        return Ok(None);
    }
    if protected_payload
        .get("protection")
        .and_then(serde_json::Value::as_str)
        != Some("database_managed")
        || protected_payload
            .as_object()
            .is_none_or(|object| object.len() != 2)
        || value.len() != 2
        || !value
            .get("reason")
            .and_then(serde_json::Value::as_str)
            .is_some_and(valid_safe_code)
    {
        return Err(AiError::PersistenceFailed);
    }
    Ok(Some(serde_json::Value::Object(value.clone())))
}

/// Builds the content-free provider-session lifecycle envelope.
pub(crate) fn provider_session_event_metadata(
    reason_code: &str,
) -> Result<serde_json::Value, OrmPublicError> {
    if !valid_safe_code(reason_code) {
        return Err(OrmPublicError::new(OrmErrorCode::InvalidInput));
    }
    serde_json::to_value(ProtectedContentEnvelope::DatabaseManaged {
        value: serde_json::json!({
            "format": PROVIDER_SESSION_EVENT_METADATA_FORMAT,
            "reason": reason_code,
        }),
    })
    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
}

/// Opens the deliberately content-free metadata envelope used by canonical
/// run terminal events without consulting a scope content key.
///
/// The run state and event type are already ordinary row metadata. The exact
/// tagged envelope adds no prompt, output, provider, tool, authorization, or
/// error content. All other event payloads continue through the configured
/// content-protection policy and protector.
pub(crate) fn open_terminal_event_metadata(
    event_type: &str,
    protected_payload: &serde_json::Value,
) -> Result<Option<serde_json::Value>, AiError> {
    let Some(value) = protected_payload
        .as_object()
        .and_then(|envelope| envelope.get("value"))
        .and_then(serde_json::Value::as_object)
    else {
        return Ok(None);
    };
    // Rows written before the failure record used the v1 shape and must stay
    // readable. Anything that is neither tagged shape falls through to the
    // configured content protector; anything that claims a tagged shape but
    // does not match it exactly fails closed.
    let expected_len = match value.get("format").and_then(serde_json::Value::as_str) {
        Some(TERMINAL_EVENT_METADATA_FORMAT) => 2,
        Some(TERMINAL_EVENT_METADATA_FORMAT_V2) => 3,
        _ => return Ok(None),
    };
    let terminal =
        AiRunTerminalEvent::from_event_type(event_type).ok_or(AiError::PersistenceFailed)?;
    if protected_payload
        .get("protection")
        .and_then(serde_json::Value::as_str)
        != Some("database_managed")
        || protected_payload
            .as_object()
            .is_none_or(|object| object.len() != 2)
        || value.len() != expected_len
        || value.get("state").and_then(serde_json::Value::as_str)
            != Some(terminal.run_state().as_str())
    {
        return Err(AiError::PersistenceFailed);
    }
    if expected_len == 3 && !valid_terminal_failure_record(value.get("failure")) {
        return Err(AiError::PersistenceFailed);
    }
    Ok(Some(serde_json::Value::Object(value.clone())))
}

/// Validates the bounded failure record without opening any protected content.
///
/// `null` is the successful-terminal case. Every other shape must be the exact
/// versioned record this crate writes.
fn valid_terminal_failure_record(failure: Option<&serde_json::Value>) -> bool {
    let Some(failure) = failure else {
        return false;
    };
    if failure.is_null() {
        return true;
    }
    let Some(record) = failure.as_object() else {
        return false;
    };
    record.len() == 5
        && record.get("version").and_then(serde_json::Value::as_u64)
            == Some(u64::from(crate::AI_RUN_FAILURE_VERSION))
        && record.get("ok") == Some(&serde_json::Value::Bool(false))
        && record
            .get("retryable")
            .is_some_and(serde_json::Value::is_boolean)
        && record
            .get("admission")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|admission| {
                matches!(
                    admission,
                    "allowed" | "refused_uncertain" | "refused_already_answered"
                )
            })
        && record
            .get("code")
            .is_some_and(|code| code.is_null() || code.as_str().is_some_and(valid_safe_code))
}

fn terminal_event_metadata(
    terminal: AiRunTerminalEvent,
    failure: Option<&AiRunFailure>,
) -> Result<serde_json::Value, OrmPublicError> {
    serde_json::to_value(ProtectedContentEnvelope::DatabaseManaged {
        value: serde_json::json!({
            "format": TERMINAL_EVENT_METADATA_FORMAT_V2,
            "state": terminal.run_state().as_str(),
            "failure": failure.map(AiRunFailure::to_json),
        }),
    })
    .map_err(|_| OrmPublicError::new(OrmErrorCode::InternalError))
}

/// Appends the canonical session and owner-inbox terminal event in the
/// caller's exact run-transition transaction.
pub(crate) async fn append_terminal_run_event(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    run: &AiRunRecord,
    final_state: AiRunState,
    outcome_code: Option<&str>,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    abandon_native_approval_candidates(tx, run.id, final_state, now.unix_timestamp()).await?;
    close_run_dependents(tx, run).await?;
    let terminal = AiRunTerminalEvent::from_run_state(final_state)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InvalidInput))?;
    let session = terminal_event_session(tx, run).await??;
    let sequence = session
        .stream_head
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
    if !matches!(
        tx.compare_and_swap::<AiSessionRecord>(
            &session.id,
            session.row_version,
            AiSessionRecordWhereInput::default(),
            UpdateAiSessionRecordInput {
                stream_head: Some(sequence),
                last_activity_at: Some(now.unix_timestamp()),
                ..Default::default()
            },
        )
        .await
        .map_err(OrmPublicError::from)?,
        ConditionalUpdateOutcome::Updated(_)
    ) {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    let scope = AiScope {
        kind: session.scope_kind.clone(),
        id: session.scope_id.clone(),
        tenant_id: session.tenant_id.clone(),
    };
    let event_id = Uuid::new_v4();
    let inbox_event_id = Uuid::new_v4();
    // Retry admission is decided from committed rows only. The caller supplies
    // the outcome code from the completion it is committing, because `run` is
    // the pre-transition record and its `error_code` is still the previous
    // attempt's value.
    let failure = match terminal {
        AiRunTerminalEvent::Completed => None,
        AiRunTerminalEvent::Failed
        | AiRunTerminalEvent::Cancelled
        | AiRunTerminalEvent::RecoveryRequired => {
            let evidence = AiRunRetryEvidence {
                terminal,
                produced_assistant_output: run_produced_assistant_output(
                    tx,
                    run.session_id,
                    run.id,
                )
                .await?,
                provider_dispatch_possible: run_provider_dispatch_possible(tx, run.id).await?,
                consequential_tool_dispatch_possible: run_consequential_tool_dispatch_possible(
                    tx, run.id,
                )
                .await?,
            };
            Some(AiRunFailure::new(
                classify_run_retry(evidence, outcome_code),
                outcome_code.map(str::to_owned),
            ))
        }
    };
    let protected_event = terminal_event_metadata(terminal, failure.as_ref())?;
    let protected_inbox_event = terminal_event_metadata(terminal, failure.as_ref())?;
    tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
        id: event_id,
        session_id: session.id,
        sequence,
        event_type: terminal.event_type().to_owned(),
        run_id: Some(run.id),
        causation_id: run.attempt_id.map(|attempt_id| attempt_id.to_string()),
        correlation_id: run.id.to_string(),
        protected_payload: protected_event,
    })
    .await
    .map_err(OrmPublicError::from)?;
    tx.queue_event(AiSessionWakeup {
        session_id: session.id,
        sequence,
    });
    append_inbox_event(
        tx,
        PreparedAiInboxEvent {
            id: inbox_event_id,
            principal_kind: session.owner_principal_kind.clone(),
            principal_subject: session.owner_subject.clone(),
            scope,
            session_id: session.id,
            event_type: terminal.event_type().to_owned(),
            protected_payload: protected_inbox_event,
            created_at: now.unix_timestamp(),
        },
    )
    .await?;
    crate::orm_support::heap_future(|| {
        crate::orm_session_triage::on_run_terminal(
            tx,
            &session,
            run.id,
            final_state,
            now.unix_timestamp(),
        )
    })
    .await?;
    Ok(())
}

pub(crate) async fn append_attempt_outcome(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    final_state: AiRunState,
    outcome_code: String,
    provider_response_id: Option<String>,
    now: OffsetDateTime,
) -> Result<(), OrmPublicError> {
    tx.insert::<AiRunAttemptOutcomeRecord>(CreateAiRunAttemptOutcomeRecordInput {
        attempt_id: lease.attempt_id,
        run_id: lease.run_id.0,
        lease_generation: lease.lease_generation,
        worker_id: lease.worker_id.clone(),
        final_state: final_state.as_str().to_owned(),
        outcome_code,
        provider_response_id,
        finished_at: now.unix_timestamp(),
    })
    .await
    .map_err(OrmPublicError::from)?;
    Ok(())
}
