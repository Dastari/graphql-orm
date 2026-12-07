//! Fenced tool-call lifecycle, native approval preparation, and receipt persistence.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::{StringFilter, UuidFilter};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext, TransactionMode};

use super::fencing::{
    canonical_second, exact_state, lease_from_record, load_and_validate_active_lease,
    persisted_state, retry_transaction, valid_digest,
};
use super::prepared::{PreparedToolCallFinish, PreparedToolCallStart};
use super::types::{AiRunLease, OrmAiRunService};
use crate::orm_inbox::{PreparedAiInboxEvent, append_inbox_event};
use crate::orm_native_approvals::{
    AiPreparedNativeApproval, PreparedNativeApprovalCandidate, PreparedNativeApprovalReceipt,
    PreparedNativeBlockedReceipt,
};
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_support::{heap_future, map_transaction};
use crate::persistence::*;
use crate::{AiError, AiOrmBackend, AiRunState, AiScope, AiSessionWakeup, AiToolCallId};

#[derive(Clone)]
struct NativeBlockedCall {
    candidate_id: AiToolCallId,
    receipt: PreparedNativeApprovalReceipt,
    disclosure_schema_fingerprint: String,
}

impl OrmAiRunService {
    pub(crate) async fn begin_tool_call(
        &self,
        lease: &AiRunLease,
        call: PreparedToolCallStart,
    ) -> Result<AiRunLease, AiError> {
        self.begin_tool_call_inner(lease, call, None, None).await
    }

    pub(crate) async fn prepare_native_approval(
        &self,
        lease: &AiRunLease,
        mut call: PreparedToolCallStart,
        candidate: PreparedNativeApprovalCandidate,
    ) -> Result<AiPreparedNativeApproval, AiError> {
        if !candidate.valid() || call.risk == "read_only" || call.started_event.is_some() {
            return Err(AiError::InvalidInput(
                "invalid native approval preparation".to_owned(),
            ));
        }
        let tool_call_id = AiToolCallId(call.id);
        let provider_call_id = call.provider_call_id.clone();
        let PreparedNativeApprovalCandidate {
            binding_hash,
            preview_hash,
            protected_preparation,
            prepared_event,
        } = candidate;
        call.started_event = Some(prepared_event);
        let lease = heap_future(|| {
            self.begin_tool_call_inner(
                lease,
                call,
                Some((binding_hash, preview_hash, protected_preparation)),
                None,
            )
        })
        .await?;
        Ok(AiPreparedNativeApproval {
            tool_call_id,
            provider_call_id,
            lease,
        })
    }

    pub(crate) async fn persist_blocked_native_call(
        &self,
        lease: &AiRunLease,
        mut call: PreparedToolCallStart,
        blocked: PreparedNativeBlockedReceipt,
    ) -> Result<AiRunLease, AiError> {
        if call.risk == "read_only"
            || call.started_event.is_some()
            || blocked.candidate_id.0 == call.id
            || !valid_digest(&blocked.disclosure_schema_fingerprint)
            || blocked.receipt.egress_decision_id.is_nil()
            || !valid_digest(&blocked.receipt.receipt_hash)
            || !valid_digest(&blocked.receipt.egress_manifest_hash)
            || !blocked.receipt.protected_receipt.is_object()
            || serde_json::to_vec(&blocked.receipt.protected_receipt)
                .map_or(true, |bytes| bytes.len() > 256 * 1024)
        {
            return Err(AiError::Conflict);
        }
        call.started_event = Some(blocked.event);
        heap_future(|| {
            self.begin_tool_call_inner(
                lease,
                call,
                None,
                Some(NativeBlockedCall {
                    candidate_id: blocked.candidate_id,
                    receipt: blocked.receipt,
                    disclosure_schema_fingerprint: blocked.disclosure_schema_fingerprint,
                }),
            )
        })
        .await
    }

    async fn begin_tool_call_inner(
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
                            if call.risk != "read_only" {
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

    pub(crate) async fn load_prepared_native_approval(
        &self,
        lease: &AiRunLease,
        id: AiToolCallId,
    ) -> Result<AiNativeApprovalCandidateRecord, AiError> {
        let now = canonical_second(self.clock.now());
        let lease = lease.clone();
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    let run = load_and_validate_active_lease(tx, &lease, now).await?;
                    if run.state != "running" {
                        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                    }
                    load_native_candidate(tx, &lease, id).await
                })
            })
            .await
            .map_err(map_transaction)
    }

    pub(crate) async fn persist_native_approval_receipt(
        &self,
        lease: &AiRunLease,
        id: AiToolCallId,
        receipt: PreparedNativeApprovalReceipt,
    ) -> Result<AiRunLease, AiError> {
        if receipt.egress_decision_id.is_nil()
            || !valid_digest(&receipt.receipt_hash)
            || !valid_digest(&receipt.egress_manifest_hash)
            || !receipt.protected_receipt.is_object()
            || serde_json::to_vec(&receipt.protected_receipt)
                .map_or(true, |bytes| bytes.len() > 256 * 1024)
        {
            return Err(AiError::InvalidInput(
                "invalid native control receipt".to_owned(),
            ));
        }
        let now = canonical_second(self.clock.now());
        let lease = lease.clone();
        let ttl = self.limits.lease_ttl;
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let lease = lease.clone();
            let receipt = receipt.clone();
            self.database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let current = load_and_validate_active_lease(tx, &lease, now).await?;
                        if current.state != "running" {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let candidate = load_native_candidate(tx, &lease, id).await?;
                        if let Some(hash) = candidate.control_receipt_hash {
                            if hash == receipt.receipt_hash
                                && candidate.control_egress_decision_id
                                    == Some(receipt.egress_decision_id)
                                && candidate.control_egress_manifest_hash.as_deref()
                                    == Some(receipt.egress_manifest_hash.as_str())
                                && candidate.protected_control_receipt.as_ref()
                                    == Some(&receipt.protected_receipt)
                            {
                                return lease_from_record(&current);
                            }
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if candidate.protected_control_receipt.is_some()
                            || candidate.control_egress_decision_id.is_some()
                            || candidate.control_egress_manifest_hash.is_some()
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiNativeApprovalCandidateRecord>(
                                &candidate.id,
                                candidate.row_version,
                                AiNativeApprovalCandidateRecordWhereInput::default(),
                                UpdateAiNativeApprovalCandidateRecordInput {
                                    protected_control_receipt: Some(Some(
                                        receipt.protected_receipt
                                    )),
                                    control_receipt_hash: Some(Some(receipt.receipt_hash)),
                                    control_egress_decision_id: Some(Some(
                                        receipt.egress_decision_id
                                    )),
                                    control_egress_manifest_hash: Some(Some(
                                        receipt.egress_manifest_hash
                                    )),
                                    ..Default::default()
                                }
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let expiry = now
                            .checked_add(ttl)
                            .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
                        match tx
                            .compare_and_swap::<AiRunRecord>(
                                &current.id,
                                current.row_version,
                                exact_state("running"),
                                UpdateAiRunRecordInput {
                                    lease_expires_at: Some(Some(expiry.unix_timestamp())),
                                    lease_heartbeat_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?
                        {
                            ConditionalUpdateOutcome::Updated(run) => lease_from_record(&run),
                            _ => Err(OrmPublicError::new(OrmErrorCode::Conflict)),
                        }
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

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

pub(super) async fn load_native_candidate(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    id: AiToolCallId,
) -> Result<AiNativeApprovalCandidateRecord, OrmPublicError> {
    let candidate = tx
        .find_by_id::<AiNativeApprovalCandidateRecord>(&id.0)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    let call = tx
        .find_by_id::<AiToolCallRecord>(&id.0)
        .await
        .map_err(OrmPublicError::from)?
        .ok_or_else(OrmPublicError::not_found)?;
    if candidate.run_id != lease.run_id.0
        || candidate.attempt_id != lease.attempt_id
        || candidate.lease_generation != lease.lease_generation
        || candidate.state != "prepared"
        || candidate.protected_preparation.is_none()
        || candidate.payload_purged_at.is_some()
        || candidate.final_approval_id.is_some()
        || candidate.settled_checkpoint_id.is_some()
        || candidate.finalized_at.is_some()
        || call.run_id != lease.run_id.0
        || call.lease_generation != lease.lease_generation
        || call.state != "approval_prepared"
        || call.approval_id.is_some()
        || call.protected_arguments.is_none()
        || call.payload_purged_at.is_some()
        || call.budget_reservation_id != Some(candidate.budget_reservation_id)
    {
        return Err(OrmPublicError::new(OrmErrorCode::Conflict));
    }
    Ok(candidate)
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

fn session_matches_tool_finish(session: &AiSessionRecord, finish: &PreparedToolCallFinish) -> bool {
    session.state == "active"
        && session.deleted_at.is_none()
        && session.owner_principal_kind == finish.expected_owner_principal_kind
        && session.owner_subject == finish.expected_owner_subject
        && session.scope_kind == finish.expected_scope_kind
        && session.scope_id == finish.expected_scope_id
        && session.tenant_id == finish.expected_tenant_id
}
