//! Fenced tool-call admission.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};

use super::native_approvals::load_native_candidate;
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_native_approvals::PreparedNativeApprovalReceipt;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::fencing::persisted_state;
use crate::orm_runs::{
    AiRunLease, CONSEQUENTIAL_CALL_STARTED, OrmAiRunService, PreparedToolCallStart,
    canonical_second, exact_state, is_consequential_risk, lease_from_record,
    load_and_validate_active_lease, retry_transaction,
};
use crate::orm_support::{heap_future, map_transaction};
use crate::persistence::{
    AiBudgetReservationRecord, AiNativeApprovalCandidateRecord,
    AiNativeApprovalCandidateRecordWhereInput, AiRunRecord, AiRunStepRecord, AiSessionEventRecord,
    AiSessionRecord, AiSessionRecordWhereInput, AiToolCallRecord,
    CreateAiNativeApprovalCandidateRecordInput, CreateAiRunStepRecordInput,
    CreateAiSessionEventRecordInput, CreateAiToolCallRecordInput, UpdateAiRunRecordInput,
    UpdateAiSessionRecordInput,
};
use crate::{AiError, AiRunState, AiScope, AiSessionWakeup, AiToolCallId};

impl OrmAiRunService {
    pub(crate) async fn begin_tool_call(
        &self,
        lease: &AiRunLease,
        call: PreparedToolCallStart,
    ) -> Result<AiRunLease, AiError> {
        self.begin_tool_call_inner(lease, call, None, None).await
    }

    pub(super) async fn begin_tool_call_inner(
        &self,
        lease: &AiRunLease,
        call: PreparedToolCallStart,
        native: Option<(String, String, serde_json::Value)>,
        blocked: Option<NativeBlockedCall>,
    ) -> Result<AiRunLease, AiError> {
        if call.execution_provenance.is_some() && call.native_preflight_refusal.is_some() {
            return Err(AiError::Conflict);
        }
        if call
            .execution_provenance
            .as_ref()
            .is_some_and(|provenance| {
                provenance.session_id() != lease.session_id()
                    || provenance.run_id() != lease.run_id()
                    || provenance.tool_call_id().0 != call.id
                    || provenance.attempt_id() != lease.attempt_id()
                    || provenance.lease_generation() != lease.lease_generation()
                    || provenance.provider_kind().as_str() != call.provider_kind
                    || provenance.provider_model() != call.provider_model
                    || provenance.provider_call_id() != call.provider_call_id
                    || provenance.provider_response_id() != call.provider_response_id.as_deref()
                    || provenance.budget_reservation_id().0 != call.budget_reservation_id
                    || provenance.tool_fingerprint() != call.tool_fingerprint
                    || provenance.argument_hash() != call.argument_hash
                    || provenance.approval_id().is_some()
            })
        {
            return Err(AiError::Conflict);
        }
        let execution_provenance = call
            .execution_provenance
            .as_ref()
            .map(serde_json::to_value)
            .transpose()
            .map_err(|_| AiError::PersistenceFailed)?
            .or_else(|| {
                call.native_preflight_refusal
                    .as_ref()
                    .map(|refusal| refusal.to_json())
            });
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
                            if is_consequential_risk(&call.risk) {
                                let pending = heap_future(|| {
                                    tx.query::<AiNativeApprovalCandidateRecord>()
                                        .filter(AiNativeApprovalCandidateRecordWhereInput {
                                            run_id: Some(UuidFilter {
                                                eq: Some(lease.run_id.0),
                                                ..Default::default()
                                            }),
                                            state: Some(StringFilter {
                                                eq: Some("prepared".to_owned()),
                                                ..Default::default()
                                            }),
                                            ..Default::default()
                                        })
                                        .internal_limit(2)
                                        .fetch_all()
                                })
                                .await
                                .map_err(OrmPublicError::from)?;
                                if let Some(blocked) = &blocked {
                                    if pending.len() != 1 || pending[0].id != blocked.candidate_id.0
                                    {
                                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                    }
                                    let candidate = heap_future(|| {
                                        load_native_candidate(tx, &lease, blocked.candidate_id)
                                    })
                                    .await?;
                                    if candidate.budget_reservation_id != call.budget_reservation_id
                                        || candidate.protected_control_receipt.is_none()
                                    {
                                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                    }
                                } else if !pending.is_empty() {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                            }
                            if native.is_some() || blocked.is_some() {
                                let budget = heap_future(|| {
                                    tx.find_by_id::<AiBudgetReservationRecord>(
                                        &call.budget_reservation_id,
                                    )
                                })
                                .await
                                .map_err(OrmPublicError::from)?
                                .ok_or_else(OrmPublicError::not_found)?;
                                if budget.state != "uncertain"
                                    || budget.run_id != current.id
                                    || budget.session_id != session.id
                                    || budget.attempt_id != lease.attempt_id
                                    || budget.lease_generation != lease.lease_generation
                                    || budget.principal_kind != session.owner_principal_kind
                                    || budget.principal_subject != lease.principal_reference.subject
                                    || budget.provider_kind != call.provider_kind
                                    || budget.provider_model != call.provider_model
                                    || budget.scope_kind != session.scope_kind
                                    || budget.scope_id != session.scope_id
                                    || budget.tenant_id != session.tenant_id
                                {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                            }
                            let lifecycle_kind = if blocked.is_some() {
                                "native_tool_control"
                            } else if native.is_some() {
                                "native_approval_prepared"
                            } else {
                                "application_tool_started"
                            };
                            let call_state = if blocked.is_some() {
                                "control_blocked"
                            } else if native.is_some() {
                                "approval_prepared"
                            } else {
                                "executing"
                            };
                            let step_state = if blocked.is_some() {
                                "control_blocked"
                            } else if native.is_some() {
                                "approval_prepared"
                            } else {
                                "running"
                            };
                            // Once this commits, the call may take effect at
                            // any moment, so the run says so from here on. A
                            // call that is staged, prepared or blocked is
                            // recorded when its approval is consumed, and a
                            // refused one never runs.
                            let effect_free_generation = (is_consequential_risk(&call.risk)
                                && !call.awaits_approval
                                && native.is_none()
                                && blocked.is_none()
                                && call.native_preflight_refusal.is_none()
                                && current.effect_free_generation
                                    != Some(CONSEQUENTIAL_CALL_STARTED))
                            .then_some(Some(CONSEQUENTIAL_CALL_STARTED));
                            let (updated_run, event_sequence) = if call.started_event.is_some() {
                                let event_sequence =
                                    session.stream_head.checked_add(1).ok_or_else(|| {
                                        OrmPublicError::new(OrmErrorCode::InternalError)
                                    })?;
                                if !matches!(
                                    heap_future(|| tx.compare_and_swap::<AiSessionRecord>(
                                        &session.id,
                                        session.row_version,
                                        AiSessionRecordWhereInput::default(),
                                        UpdateAiSessionRecordInput {
                                            stream_head: Some(event_sequence),
                                            last_activity_at: Some(now.unix_timestamp()),
                                            ..Default::default()
                                        },
                                    ))
                                    .await
                                    .map_err(OrmPublicError::from)?,
                                    ConditionalUpdateOutcome::Updated(_)
                                ) {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                }
                                let expiry = now.checked_add(lease_ttl).ok_or_else(|| {
                                    OrmPublicError::new(OrmErrorCode::InternalError)
                                })?;
                                let updated_run = match heap_future(|| {
                                    tx.compare_and_swap::<AiRunRecord>(
                                        &current.id,
                                        current.row_version,
                                        exact_state(AiRunState::Running.as_str()),
                                        UpdateAiRunRecordInput {
                                            lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                            lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                            effect_free_generation,
                                            ..Default::default()
                                        },
                                    )
                                })
                                .await
                                .map_err(OrmPublicError::from)?
                                {
                                    ConditionalUpdateOutcome::Updated(updated) => updated,
                                    ConditionalUpdateOutcome::NotFound
                                    | ConditionalUpdateOutcome::Conflict => {
                                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                    }
                                };
                                (updated_run, Some(event_sequence))
                            } else if effect_free_generation.is_some() {
                                let ConditionalUpdateOutcome::Updated(updated_run) =
                                    heap_future(|| {
                                        tx.compare_and_swap::<AiRunRecord>(
                                            &current.id,
                                            current.row_version,
                                            exact_state(AiRunState::Running.as_str()),
                                            UpdateAiRunRecordInput {
                                                effect_free_generation,
                                                ..Default::default()
                                            },
                                        )
                                    })
                                    .await
                                    .map_err(OrmPublicError::from)?
                                else {
                                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                                };
                                (updated_run, None)
                            } else {
                                (current, None)
                            };
                            let step_index = call
                                .provider_turn_index
                                .checked_mul(64)
                                .and_then(|value| value.checked_add(call.tool_call_index))
                                .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InvalidInput))?;
                            heap_future(|| {
                                tx.insert::<AiRunStepRecord>(CreateAiRunStepRecordInput {
                                    id: call.id,
                                    run_id: lease.run_id.0,
                                    step_index,
                                    step_kind: "application_tool".to_owned(),
                                    state: step_state.to_owned(),
                                    lease_generation: lease.lease_generation,
                                    started_at: Some(now.unix_timestamp()),
                                    finished_at: blocked.as_ref().map(|_| now.unix_timestamp()),
                                    error_code: None,
                                })
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            heap_future(|| {
                                tx.insert::<AiToolCallRecord>(CreateAiToolCallRecordInput {
                                    id: call.id,
                                    run_id: lease.run_id.0,
                                    provider_call_key: call.provider_call_key,
                                    provider_call_id: call.provider_call_id,
                                    provider_kind: Some(call.provider_kind),
                                    provider_model: Some(call.provider_model),
                                    provider_response_id: call.provider_response_id,
                                    budget_reservation_id: Some(call.budget_reservation_id),
                                    provider_turn_index: call.provider_turn_index,
                                    tool_call_index: call.tool_call_index,
                                    tool_id: call.tool_id,
                                    tool_fingerprint: call.tool_fingerprint,
                                    provider_tool_id: call.provider_tool_id,
                                    provider_tool_fingerprint: call.provider_tool_fingerprint,
                                    execution_provenance,
                                    protected_arguments: Some(call.protected_arguments),
                                    argument_hash: call.argument_hash,
                                    protected_result: blocked
                                        .as_ref()
                                        .map(|blocked| blocked.receipt.protected_receipt.clone()),
                                    protected_result_source: None,
                                    payload_purged_at: None,
                                    risk: call.risk,
                                    authorization_code: blocked
                                        .as_ref()
                                        .map(|_| "native_consequential_paused".to_owned()),
                                    authorization_policy_version: None,
                                    authorization_state_digest: None,
                                    disclosure_schema_fingerprint: blocked.as_ref().map(
                                        |blocked| blocked.disclosure_schema_fingerprint.clone(),
                                    ),
                                    result_classification: blocked
                                        .as_ref()
                                        .map(|_| "internal".to_owned()),
                                    result_egress_decision_id: blocked
                                        .as_ref()
                                        .map(|blocked| blocked.receipt.egress_decision_id),
                                    result_egress_manifest_hash: blocked.as_ref().map(|blocked| {
                                        blocked.receipt.egress_manifest_hash.clone()
                                    }),
                                    application_audit_ref: None,
                                    approval_id: None,
                                    idempotency_key: call.idempotency_key,
                                    correlation_id: Some(call.correlation_id.clone()),
                                    causation_id: Some(call.causation_id),
                                    delegation_reference: call.delegation_reference,
                                    lease_generation: lease.lease_generation,
                                    state: call_state.to_owned(),
                                    completed_at: blocked.as_ref().map(|_| now.unix_timestamp()),
                                })
                            })
                            .await
                            .map_err(OrmPublicError::from)?;
                            if let Some((binding_hash, preview_hash, protected_preparation)) =
                                native
                            {
                                heap_future(|| {
                                    tx.insert::<AiNativeApprovalCandidateRecord>(
                                        CreateAiNativeApprovalCandidateRecordInput {
                                            id: call.id,
                                            run_id: lease.run_id.0,
                                            attempt_id: lease.attempt_id,
                                            lease_generation: lease.lease_generation,
                                            budget_reservation_id: call.budget_reservation_id,
                                            binding_hash,
                                            preview_hash,
                                            protected_preparation: Some(protected_preparation),
                                            protected_control_receipt: None,
                                            control_receipt_hash: None,
                                            control_egress_decision_id: None,
                                            control_egress_manifest_hash: None,
                                            state: "prepared".to_owned(),
                                            final_approval_id: None,
                                            settled_checkpoint_id: None,
                                            payload_purged_at: None,
                                            finalized_at: None,
                                        },
                                    )
                                })
                                .await
                                .map_err(OrmPublicError::from)?;
                            }
                            if let (Some(event), Some(event_sequence)) =
                                (call.started_event, event_sequence)
                            {
                                heap_future(|| {
                                    tx.insert::<AiSessionEventRecord>(
                                        CreateAiSessionEventRecordInput {
                                            id: event.event_id,
                                            session_id: lease.session_id.0,
                                            sequence: event_sequence,
                                            event_type: lifecycle_kind.to_owned(),
                                            run_id: Some(lease.run_id.0),
                                            causation_id: Some(call.id.to_string()),
                                            correlation_id: call.correlation_id.clone(),
                                            protected_payload: event.protected_event,
                                        },
                                    )
                                })
                                .await
                                .map_err(OrmPublicError::from)?;
                                append_inbox_event(
                                    tx,
                                    PreparedAiInboxEvent {
                                        id: event.inbox_event_id,
                                        principal_kind: call.expected_owner_principal_kind,
                                        principal_subject: call.expected_owner_subject,
                                        scope: AiScope {
                                            kind: call.expected_scope_kind,
                                            id: call.expected_scope_id,
                                            tenant_id: call.expected_tenant_id,
                                        },
                                        session_id: lease.session_id.0,
                                        event_type: lifecycle_kind.to_owned(),
                                        protected_payload: event.protected_inbox_event,
                                        created_at: now.unix_timestamp(),
                                    },
                                )
                                .await?;
                                tx.queue_event(AiSessionWakeup {
                                    session_id: lease.session_id.0,
                                    sequence: event_sequence,
                                });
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

#[derive(Clone)]
pub(super) struct NativeBlockedCall {
    pub(super) candidate_id: AiToolCallId,
    pub(super) receipt: PreparedNativeApprovalReceipt,
    pub(super) disclosure_schema_fingerprint: String,
}

fn session_matches_tool_start(session: &AiSessionRecord, call: &PreparedToolCallStart) -> bool {
    session.state == "active"
        && session.deleted_at.is_none()
        && session.owner_principal_kind == call.expected_owner_principal_kind
        && session.owner_subject == call.expected_owner_subject
        && session.scope_kind == call.expected_scope_kind
        && session.scope_id == call.expected_scope_id
        && session.tenant_id == call.expected_tenant_id
}
