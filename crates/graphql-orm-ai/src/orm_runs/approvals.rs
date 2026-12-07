//! Fenced approval creation, native-approval parking, and one-shot approval consumption.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::events::append_attempt_outcome;
use super::fencing::{
    canonical_second, coordinator_checkpoint_hash, exact_state, lease_from_record,
    load_and_validate_active_lease, persisted_state, retry_transaction, valid_digest,
};
use super::prepared::{PreparedApprovalConsumption, PreparedApprovalRequest};
use super::tool_calls::load_native_candidate;
use super::types::{AiRunLease, OrmAiRunService};
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::map_transaction;
use crate::persisted_state::ToolCallState;
use crate::persistence::*;
use crate::{AiError, AiRunState, AiScope, AiSessionWakeup, AiToolCallId};

impl OrmAiRunService {
    pub(crate) async fn request_approval(
        &self,
        lease: &AiRunLease,
        approval: PreparedApprovalRequest,
    ) -> Result<AiRunLease, AiError> {
        self.request_approval_inner(lease, approval, None).await
    }

    pub(crate) async fn request_prepared_native_approval(
        &self,
        lease: &AiRunLease,
        approval: PreparedApprovalRequest,
        candidate_id: AiToolCallId,
    ) -> Result<AiRunLease, AiError> {
        if approval.parked_provider_wait.is_none() {
            return Err(AiError::Conflict);
        }
        crate::orm_support::heap_future(|| {
            self.request_approval_inner(lease, approval, Some(candidate_id))
        })
        .await
    }

    async fn request_approval_inner(
        &self,
        lease: &AiRunLease,
        approval: PreparedApprovalRequest,
        native_candidate_id: Option<AiToolCallId>,
    ) -> Result<AiRunLease, AiError> {
        let now = canonical_second(self.clock.now());
        let lease_ttl = self.limits.lease_ttl;
        let lease = lease.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let approval = approval.clone();
            let lease = lease.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = load_and_validate_active_lease(tx, &lease, now).await?;
                        if persisted_state(&current)? != AiRunState::Running
                            || approval.expires_at <= now.unix_timestamp()
                        {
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
                                != approval.expected_owner_principal_kind
                            || session.owner_subject != approval.expected_owner_subject
                            || session.scope_kind != approval.expected_scope_kind
                            || session.scope_id != approval.expected_scope_id
                            || session.tenant_id != approval.expected_tenant_id
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let call = crate::orm_support::heap_future(|| {
                            tx.find_by_id::<AiToolCallRecord>(&approval.tool_call_id)
                        })
                        .await
                        .map_err(OrmPublicError::from)?
                        .ok_or_else(OrmPublicError::not_found)?;
                        if call.run_id != lease.run_id.0
                            || call.lease_generation != lease.lease_generation
                            || call.state
                                != if native_candidate_id.is_some() {
                                    "approval_prepared"
                                } else {
                                    "executing"
                                }
                            || call.approval_id.is_some()
                            || call.argument_hash != approval.argument_hash
                            || call.tool_fingerprint != approval.tool_fingerprint
                            || call.risk == "read_only"
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let native_candidate = if let Some(id) = native_candidate_id {
                            if id.0 != call.id {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            let candidate = load_native_candidate(tx, &lease, id).await?;
                            let checkpoint_id = current
                                .latest_checkpoint_id
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::Conflict))?;
                            let checkpoint = crate::orm_support::heap_future(|| {
                                tx.query::<AiRunCheckpointRecord>()
                                    .filter(AiRunCheckpointRecordWhereInput {
                                        id: Some(UuidFilter {
                                            eq: Some(checkpoint_id),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    })
                                    .internal_limit(1)
                                    .fetch_one()
                            })
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                            let budget = crate::orm_support::heap_future(|| {
                                tx.find_by_id::<AiBudgetReservationRecord>(
                                    &candidate.budget_reservation_id,
                                )
                            })
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                            if candidate.binding_hash != approval.binding_hash
                                || candidate.preview_hash != approval.action_preview_hash
                                || candidate.protected_control_receipt.is_none()
                                || candidate
                                    .control_receipt_hash
                                    .as_deref()
                                    .is_none_or(|hash| !valid_digest(hash))
                                || candidate
                                    .control_egress_decision_id
                                    .is_none_or(|id| id.is_nil())
                                || candidate
                                    .control_egress_manifest_hash
                                    .as_deref()
                                    .is_none_or(|hash| !valid_digest(hash))
                                || checkpoint.run_id != current.id
                                || checkpoint.attempt_id != lease.attempt_id
                                || checkpoint.lease_generation != lease.lease_generation
                                || checkpoint.checkpoint_kind
                                    != "native_approval_provider_turn_persisted"
                                || checkpoint.budget_reservation_id
                                    != Some(candidate.budget_reservation_id)
                                || checkpoint.provider_response_id != call.provider_response_id
                                || checkpoint.protected_state.is_none()
                                || !valid_digest(&checkpoint.checkpoint_hash)
                                || budget.state != "committed"
                                || budget.run_id != current.id
                                || budget.session_id != session.id
                                || budget.attempt_id != lease.attempt_id
                                || budget.lease_generation != lease.lease_generation
                                || budget.principal_kind != session.owner_principal_kind
                                || budget.principal_subject != lease.principal_reference.subject
                                || Some(budget.provider_kind.as_str())
                                    != call.provider_kind.as_deref()
                                || Some(budget.provider_model.as_str())
                                    != call.provider_model.as_deref()
                                || budget.scope_kind != session.scope_kind
                                || budget.scope_id != session.scope_id
                                || budget.tenant_id != session.tenant_id
                                || budget.reconciled_at.is_none()
                                || budget.actual_runs != Some(1)
                                || [
                                    budget.actual_input_tokens,
                                    budget.actual_cached_input_tokens,
                                    budget.actual_output_tokens,
                                    budget.actual_tool_units,
                                    budget.actual_image_units,
                                    budget.actual_cost_microunits,
                                ]
                                .iter()
                                .any(|amount| amount.is_none_or(|value| value < 0))
                                || budget.actual_cached_input_tokens > budget.actual_input_tokens
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            Some((candidate, checkpoint_id))
                        } else {
                            None
                        };
                        let parked_provider_wait = if let Some(parked) =
                            approval.parked_provider_wait.clone()
                        {
                            let source = crate::orm_support::heap_future(|| {
                                tx.query::<AiRunCheckpointRecord>()
                                    .filter(AiRunCheckpointRecordWhereInput {
                                        id: Some(UuidFilter {
                                            eq: Some(parked.source_checkpoint_id),
                                            ..Default::default()
                                        }),
                                        ..Default::default()
                                    })
                                    .internal_limit(1)
                                    .fetch_one()
                            })
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                            let expected_hash = coordinator_checkpoint_hash(
                                lease.run_id,
                                lease.attempt_id,
                                lease.lease_generation,
                                parked.parked_checkpoint_id,
                                "approval_wait_parked",
                                &parked.provider_kind,
                                &parked.provider_model,
                                parked.provider_response_id.as_deref(),
                                parked.budget_reservation_id,
                                &parked.protected_parked_checkpoint,
                            )
                            .map_err(|_| OrmPublicError::new(OrmErrorCode::Conflict))?;
                            if current.latest_checkpoint_id != Some(source.id)
                                || source.id != parked.source_checkpoint_id
                                || source.run_id != current.id
                                || source.attempt_id != lease.attempt_id
                                || source.lease_generation != lease.lease_generation
                                || source.checkpoint_kind
                                    != if native_candidate_id.is_some() {
                                        "native_approval_provider_turn_persisted"
                                    } else {
                                        "provider_turn_persisted"
                                    }
                                || source.checkpoint_hash != parked.source_checkpoint_fingerprint
                                || source.provider_response_id != parked.provider_response_id
                                || source.budget_reservation_id
                                    != Some(parked.budget_reservation_id)
                                || call.provider_kind.as_deref()
                                    != Some(parked.provider_kind.as_str())
                                || call.provider_model.as_deref()
                                    != Some(parked.provider_model.as_str())
                                || call.provider_response_id != parked.provider_response_id
                                || call.budget_reservation_id != Some(parked.budget_reservation_id)
                                || expected_hash != parked.parked_checkpoint_fingerprint
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            Some((parked, source))
                        } else {
                            None
                        };
                        let event_sequence = session
                            .stream_head
                            .checked_add(1)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        let session_update = crate::orm_support::heap_future(|| {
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
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        if !matches!(session_update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if let Some((candidate, checkpoint_id)) = native_candidate {
                            let step = crate::orm_support::heap_future(|| {
                                tx.find_by_id::<AiRunStepRecord>(&candidate.id)
                            })
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                            if step.run_id != current.id
                                || step.lease_generation != lease.lease_generation
                                || step.state != "approval_prepared"
                                || step.finished_at.is_some()
                            {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            if !matches!(
                                crate::orm_support::heap_future(|| tx
                                    .compare_and_swap::<AiRunStepRecord>(
                                        &step.id,
                                        step.row_version,
                                        AiRunStepRecordWhereInput::default(),
                                        UpdateAiRunStepRecordInput {
                                            state: Some("running".to_owned()),
                                            ..Default::default()
                                        }
                                    ))
                                .await
                                .map_err(OrmPublicError::from)?,
                                ConditionalUpdateOutcome::Updated(_)
                            ) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                            if !matches!(
                                crate::orm_support::heap_future(|| tx
                                    .compare_and_swap::<AiNativeApprovalCandidateRecord>(
                                    &candidate.id,
                                    candidate.row_version,
                                    AiNativeApprovalCandidateRecordWhereInput::default(),
                                    UpdateAiNativeApprovalCandidateRecordInput {
                                        state: Some("finalized".to_owned()),
                                        final_approval_id: Some(Some(approval.id)),
                                        settled_checkpoint_id: Some(Some(checkpoint_id)),
                                        finalized_at: Some(Some(now.unix_timestamp())),
                                        ..Default::default()
                                    }
                                ))
                                .await
                                .map_err(OrmPublicError::from)?,
                                ConditionalUpdateOutcome::Updated(_)
                            ) {
                                return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                            }
                        }
                        let call_update = crate::orm_support::heap_future(|| {
                            tx.compare_and_swap::<AiToolCallRecord>(
                                &call.id,
                                call.row_version,
                                AiToolCallRecordWhereInput::default(),
                                UpdateAiToolCallRecordInput {
                                    approval_id: Some(Some(approval.id)),
                                    state: Some(ToolCallState::WaitingApproval.as_str().to_owned()),
                                    ..Default::default()
                                },
                            )
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        if !matches!(call_update, ConditionalUpdateOutcome::Updated(_)) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let has_parked_provider_wait = parked_provider_wait.is_some();
                        let run_update_input =
                            if let Some((parked, _)) = parked_provider_wait.as_ref() {
                                UpdateAiRunRecordInput {
                                    recovery_examined_at: (current.recovery_examined_at != 0)
                                        .then_some(0),
                                    state: Some(AiRunState::WaitingApproval.as_str().to_owned()),
                                    attempt_id: Some(None),
                                    lease_owner: Some(None),
                                    lease_expires_at: Some(None),
                                    lease_heartbeat_at: Some(None),
                                    next_attempt_at: Some(None),
                                    latest_checkpoint_id: Some(Some(parked.parked_checkpoint_id)),
                                    error_code: Some(Some("approval_wait_parked".to_owned())),
                                    ..Default::default()
                                }
                            } else {
                                let expiry = now.checked_add(lease_ttl).ok_or_else(|| {
                                    OrmPublicError::new(OrmErrorCode::InternalError)
                                })?;
                                UpdateAiRunRecordInput {
                                    recovery_examined_at: (current.recovery_examined_at != 0)
                                        .then_some(0),
                                    state: Some(AiRunState::WaitingApproval.as_str().to_owned()),
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                }
                            };
                        let run_update = crate::orm_support::heap_future(|| {
                            tx.compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state(AiRunState::Running.as_str()),
                                run_update_input,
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
                            tx.insert::<AiApprovalRecord>(CreateAiApprovalRecordInput {
                                id: approval.id,
                                tool_call_id: approval.tool_call_id,
                                session_id: lease.session_id.0,
                                principal_subject: approval.principal_subject,
                                principal_reference_fingerprint: approval
                                    .principal_reference_fingerprint,
                                delegated_actor_subject: approval.delegated_actor_subject,
                                delegation_reference: approval.delegation_reference,
                                argument_hash: approval.argument_hash,
                                tool_fingerprint: approval.tool_fingerprint,
                                binding_hash: approval.binding_hash,
                                execution_target_id: approval.execution_target_id,
                                target_schema_fingerprint: approval.target_schema_fingerprint,
                                operation_name: approval.operation_name,
                                operation_document_hash: approval.operation_document_hash,
                                result_projection_fingerprint: approval
                                    .result_projection_fingerprint,
                                disclosure_schema_fingerprint: approval
                                    .disclosure_schema_fingerprint,
                                policy_version: approval.policy_version,
                                authorization_state_digest: approval.authorization_state_digest,
                                protected_resource_bindings: Some(
                                    approval.protected_resource_bindings,
                                ),
                                protected_action_preview: Some(approval.protected_action_preview),
                                payload_purged_at: None,
                                action_preview_hash: approval.action_preview_hash,
                                state: "pending".to_owned(),
                                recent_mfa_required: approval.recent_mfa_required,
                                approver_subject: None,
                                expires_at: approval.expires_at,
                                decided_at: None,
                                maximum_uses: 1,
                                consumed_uses: 0,
                                consumed_at: None,
                            })
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        if let Some((parked, source)) = parked_provider_wait {
                            crate::orm_support::heap_future(|| {
                                tx.insert::<AiRunCheckpointRecord>(
                                    CreateAiRunCheckpointRecordInput {
                                        id: parked.parked_checkpoint_id,
                                        run_id: current.id,
                                        attempt_id: lease.attempt_id,
                                        lease_generation: lease.lease_generation,
                                        checkpoint_kind: "approval_wait_parked".to_owned(),
                                        provider_response_id: parked.provider_response_id.clone(),
                                        budget_reservation_id: Some(parked.budget_reservation_id),
                                        assistant_message_id: None,
                                        protected_state: Some(
                                            parked.protected_parked_checkpoint.clone(),
                                        ),
                                        checkpoint_hash: parked
                                            .parked_checkpoint_fingerprint
                                            .clone(),
                                    },
                                )
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            append_attempt_outcome(
                                tx,
                                &lease,
                                AiRunState::WaitingApproval,
                                "approval_wait_parked".to_owned(),
                                source.provider_response_id,
                                now,
                            )
                            .await?;
                        }
                        crate::orm_support::heap_future(|| {
                            tx.insert::<AiSessionEventRecord>(CreateAiSessionEventRecordInput {
                                id: approval.event_id,
                                session_id: session.id,
                                sequence: event_sequence,
                                event_type: "approval_requested".to_owned(),
                                run_id: Some(lease.run_id.0),
                                causation_id: Some(approval.tool_call_id.to_string()),
                                correlation_id: approval.correlation_id,
                                protected_payload: approval.protected_event,
                            })
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.queue_event(AiSessionWakeup {
                            session_id: session.id,
                            sequence: event_sequence,
                        });
                        crate::orm_support::heap_future(|| {
                            crate::orm_session_triage::on_pending_approval(
                                tx,
                                &session,
                                now.unix_timestamp(),
                            )
                        })
                        .await?;
                        if has_parked_provider_wait {
                            approval_wait_proof_from_record(&lease, &updated_run)
                        } else {
                            lease_from_record(&updated_run)
                        }
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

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

fn approval_wait_proof_from_record(
    source: &AiRunLease,
    record: &AiRunRecord,
) -> Result<AiRunLease, OrmPublicError> {
    if record.id != source.run_id.0
        || record.session_id != source.session_id.0
        || record.input_message_id != source.input_message_id
        || record.attempt_id.is_some()
        || record.lease_owner.is_some()
        || record.lease_expires_at.is_some()
        || record.lease_heartbeat_at.is_some()
        || record.state != AiRunState::WaitingApproval.as_str()
        || record.latest_checkpoint_id.is_none()
        || record.lease_generation != source.lease_generation
    {
        return Err(OrmPublicError::new(OrmErrorCode::InternalError));
    }
    let mut proof = source.clone();
    proof.row_version = record.row_version;
    proof.state = AiRunState::WaitingApproval;
    proof.latest_checkpoint_id = record.latest_checkpoint_id;
    Ok(proof)
}
