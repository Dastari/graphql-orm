//! Transactional session/lease updates and tool-call record inserts.

use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, MutationContext};
use time::{Duration, OffsetDateTime};

use super::super::super::fencing::exact_state;
use super::super::super::prepared::PreparedToolCallStart;
use super::super::super::types::AiRunLease;
use super::types::{NativeBlockedCall, StartLifecycleStates, StartedEventContext};
use crate::orm_support::heap_future;
use crate::persistence::*;
use crate::{AiOrmBackend, AiRunState};

pub(super) async fn advance_session_and_renew_lease(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    current: AiRunRecord,
    session: &AiSessionRecord,
    now: OffsetDateTime,
    lease_ttl: Duration,
) -> Result<(AiRunRecord, i64), OrmPublicError> {
    let event_sequence = session
        .stream_head
        .checked_add(1)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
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
    let expiry = now
        .checked_add(lease_ttl)
        .ok_or_else(|| OrmPublicError::new(OrmErrorCode::InternalError))?;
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
        ConditionalUpdateOutcome::NotFound | ConditionalUpdateOutcome::Conflict => {
            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
        }
    };
    Ok((updated_run, event_sequence))
}

pub(super) struct StartedToolRecordWrite<'a> {
    pub(super) call: PreparedToolCallStart,
    pub(super) execution_provenance: Option<serde_json::Value>,
    pub(super) native: Option<(String, String, serde_json::Value)>,
    pub(super) blocked: Option<&'a NativeBlockedCall>,
    pub(super) states: StartLifecycleStates,
    pub(super) now_unix: i64,
}

pub(super) async fn insert_started_tool_records(
    tx: &mut MutationContext<'_, AiOrmBackend>,
    lease: &AiRunLease,
    write: StartedToolRecordWrite<'_>,
) -> Result<StartedEventContext, OrmPublicError> {
    let StartedToolRecordWrite {
        call,
        execution_provenance,
        native,
        blocked,
        states,
        now_unix,
    } = write;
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
            state: states.step_state.to_owned(),
            lease_generation: lease.lease_generation,
            started_at: Some(now_unix),
            finished_at: blocked.map(|_| now_unix),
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
            protected_result: blocked.map(|blocked| blocked.receipt.protected_receipt.clone()),
            protected_result_source: None,
            payload_purged_at: None,
            risk: call.risk,
            authorization_code: blocked.map(|_| "native_consequential_paused".to_owned()),
            authorization_policy_version: None,
            authorization_state_digest: None,
            disclosure_schema_fingerprint: blocked
                .map(|blocked| blocked.disclosure_schema_fingerprint.clone()),
            result_classification: blocked.map(|_| "internal".to_owned()),
            result_egress_decision_id: blocked.map(|blocked| blocked.receipt.egress_decision_id),
            result_egress_manifest_hash: blocked
                .map(|blocked| blocked.receipt.egress_manifest_hash.clone()),
            application_audit_ref: None,
            approval_id: None,
            idempotency_key: call.idempotency_key,
            correlation_id: Some(call.correlation_id.clone()),
            causation_id: Some(call.causation_id),
            delegation_reference: call.delegation_reference,
            lease_generation: lease.lease_generation,
            state: states.call_state.to_owned(),
            completed_at: blocked.map(|_| now_unix),
        })
    })
    .await
    .map_err(OrmPublicError::from)?;
    if let Some((binding_hash, preview_hash, protected_preparation)) = native {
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
    Ok(StartedEventContext {
        call_id: call.id,
        correlation_id: call.correlation_id,
        started_event: call.started_event,
        expected_owner_principal_kind: call.expected_owner_principal_kind,
        expected_owner_subject: call.expected_owner_subject,
        expected_scope_kind: call.expected_scope_kind,
        expected_scope_id: call.expected_scope_id,
        expected_tenant_id: call.expected_tenant_id,
    })
}
