use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use serde_json::{Value, json};
use uuid::Uuid;

use super::processing::OpenedWait;
use super::service::OrmAiSubscriptionWaitService;
use super::support::{
    enforce_size, run_step_row_version_only, tool_call_exact_state, validate_claimed_waiter,
    waiter_exact_state,
};
use super::types::AiSubscriptionWaitClaim;
use crate::orm_read_bounds::InternalReadBound as _;
use crate::orm_runs::{
    append_terminal_run_event, canonical_second, coordinator_checkpoint_hash, exact_state,
    retry_transaction,
};
use crate::orm_support::{content_context, map_transaction};
use crate::orm_tools::canonical_json_hash;
use crate::persistence::{
    AiAuditEventRecord, AiRunCheckpointRecord, AiRunRecord, AiRunStepRecord,
    AiSubscriptionWaitAdoptionRecord, AiSubscriptionWaitAdoptionRecordWhereInput,
    AiSubscriptionWaiterRecord, AiToolCallRecord, CreateAiAuditEventRecordInput,
    CreateAiRunCheckpointRecordInput, CreateAiSubscriptionWaitAdoptionRecordInput,
    UpdateAiRunRecordInput, UpdateAiRunStepRecordInput, UpdateAiSubscriptionWaiterRecordInput,
    UpdateAiToolCallRecordInput,
};
use crate::{
    AiDataSourceRef, AiError, AiReplayableSubscriptionEvent, AiRunState, AiScope, AiSessionId,
    AiSourceTrust, DataClassification,
};

#[derive(Clone)]
struct PreparedWaitAdoption {
    id: Uuid,
    outcome_kind: String,
    source_event_fingerprint: Option<String>,
    cursor_fingerprint: String,
    protected_cursor: Value,
    events_examined: i64,
    outcome_fingerprint: String,
    protected_outcome: Value,
    checkpoint_fingerprint: String,
    protected_checkpoint: Value,
}

impl OrmAiSubscriptionWaitService {
    pub(super) async fn release_claim(
        &self,
        claim: &AiSubscriptionWaitClaim,
    ) -> Result<(), AiError> {
        let now = canonical_second(self.clock.now());
        let claim = claim.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let claim = claim.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&claim.waiter_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        validate_claimed_waiter(&waiter, &claim, now)?;
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    state: Some("waiting".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    pub(super) async fn advance_cursor_and_release(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        event: &AiReplayableSubscriptionEvent,
    ) -> Result<(), AiError> {
        let principal = self
            .runtime
            .resolve_current_principal(&opened.principal_reference)
            .await?;
        self.ensure_fresh(&principal, &opened.principal_reference)?;
        let scope = AiScope {
            kind: opened.waiter.scope_kind.clone(),
            id: opened.waiter.scope_id.clone(),
            tenant_id: opened.waiter.tenant_id.clone(),
        };
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let cursor =
            serde_json::to_value(event.position()).map_err(|_| AiError::PersistenceFailed)?;
        let protected_cursor = self
            .protect(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    claim.waiter_id.0,
                    "protected_cursor",
                    &scope,
                ),
                cursor,
            )
            .await?;
        let cursor_fingerprint = event.position().fingerprint().to_owned();
        let events_examined = opened
            .waiter
            .events_examined
            .checked_add(1)
            .ok_or(AiError::PersistenceFailed)?;
        let now = canonical_second(self.clock.now());
        let claim = claim.clone();
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let claim = claim.clone();
            let cursor_fingerprint = cursor_fingerprint.clone();
            let protected_cursor = protected_cursor.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&claim.waiter_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        validate_claimed_waiter(&waiter, &claim, now)?;
                        if waiter.events_examined.checked_add(1) != Some(events_examined)
                            || events_examined >= waiter.maximum_events
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    cursor_fingerprint: Some(cursor_fingerprint),
                                    protected_cursor: Some(Some(protected_cursor)),
                                    events_examined: Some(events_examined),
                                    state: Some("waiting".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    pub(super) async fn queue_event_outcome(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        event: &AiReplayableSubscriptionEvent,
        validated: crate::AiToolExecutionResult,
    ) -> Result<(), AiError> {
        let output = validated.model_output();
        let event_fingerprint = canonical_json_hash(&json!({
            "eventId": event.event_id(),
            "positionFingerprint": event.position().fingerprint(),
            "output": output,
        }))?;
        let source = AiDataSourceRef {
            kind: "application_subscription_event".to_owned(),
            reference: format!("v1:{}:{event_fingerprint}", claim.waiter_id.0),
            classification: validated.disclosure().maximum_classification,
            trust: AiSourceTrust::ResolverResult,
        };
        self.queue_outcome(
            claim,
            opened,
            "matched",
            output,
            Some(event),
            Some(event_fingerprint),
            source,
        )
        .await
    }

    pub(super) async fn queue_limit_outcome(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        outcome_kind: &str,
        event: Option<&AiReplayableSubscriptionEvent>,
        validated_event: Option<&crate::AiToolExecutionResult>,
    ) -> Result<(), AiError> {
        let error_code = match outcome_kind {
            "timeout" => "AI_SUBSCRIPTION_WAIT_TIMEOUT",
            "event_limit" => "AI_SUBSCRIPTION_WAIT_EVENT_LIMIT",
            _ => return Err(AiError::Conflict),
        };
        let source = AiDataSourceRef {
            kind: "subscription_wait_outcome".to_owned(),
            reference: format!("v1:{}:{outcome_kind}", claim.waiter_id.0),
            classification: DataClassification::Public,
            trust: AiSourceTrust::TrustedRuntime,
        };
        let source_event_fingerprint = match (event, validated_event) {
            (Some(event), Some(validated)) => Some(canonical_json_hash(&json!({
                "eventId": event.event_id(),
                "positionFingerprint": event.position().fingerprint(),
                "output": validated.model_output(),
            }))?),
            (None, None) => None,
            _ => return Err(AiError::Conflict),
        };
        self.queue_outcome(
            claim,
            opened,
            outcome_kind,
            json!({"data": Value::Null, "errorCodes": [error_code]}),
            event,
            source_event_fingerprint,
            source,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn queue_outcome(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        outcome_kind: &str,
        output: Value,
        event: Option<&AiReplayableSubscriptionEvent>,
        source_event_fingerprint: Option<String>,
        source: AiDataSourceRef,
    ) -> Result<(), AiError> {
        enforce_size(&output, self.limits.maximum_event_bytes)?;
        let principal = self
            .runtime
            .resolve_current_principal(&opened.principal_reference)
            .await?;
        self.ensure_fresh(&principal, &opened.principal_reference)?;
        let preauthorization = self
            .runtime
            .preauthorize_compiled_subscription(
                &opened.principal_reference,
                &opened.descriptor,
                &opened.request,
            )
            .await?;
        self.ensure_fresh(preauthorization.principal(), &opened.principal_reference)?;
        let scope = AiScope {
            kind: opened.waiter.scope_kind.clone(),
            id: opened.waiter.scope_id.clone(),
            tenant_id: opened.waiter.tenant_id.clone(),
        };
        self.authorize_rules(
            preauthorization.principal(),
            &scope,
            &opened.rule_fingerprint,
            opened.rule_usage,
            &opened.waiter.capability_fingerprint,
        )
        .await?;
        let bytes = serde_json::to_vec(&output)
            .map_err(|_| AiError::PersistenceFailed)?
            .len();
        let manifest = opened.route.subscription_wait_manifest(
            scope.clone(),
            AiSessionId(opened.waiter.session_id),
            claim.run_id,
            opened.provider_kind.clone(),
            opened.provider_model.clone(),
            source,
            u64::try_from(bytes).map_err(|_| AiError::PersistenceFailed)?,
        );
        let decision = self
            .runtime
            .authorize_egress(&opened.principal_reference, &manifest)
            .await?;
        self.egress_audit.record(&manifest, &decision).await?;
        decision.authorize(&manifest)?;
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let position =
            event.map_or_else(|| opened.position.clone(), |event| event.position().clone());
        let cursor_fingerprint = position.fingerprint().to_owned();
        let protected_cursor = self
            .protect(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    claim.waiter_id.0,
                    "protected_cursor",
                    &scope,
                ),
                serde_json::to_value(&position).map_err(|_| AiError::PersistenceFailed)?,
            )
            .await?;
        let event_increment = if event.is_some() { 1 } else { 0 };
        let events_examined = opened
            .waiter
            .events_examined
            .checked_add(event_increment)
            .ok_or(AiError::PersistenceFailed)?;
        let id = Uuid::new_v4();
        let outcome_plaintext = json!({
            "formatVersion": 1,
            "waiterId": claim.waiter_id,
            "outcomeKind": outcome_kind,
            "sourceEventFingerprint": source_event_fingerprint,
            "sourceEvent": event.map(AiReplayableSubscriptionEvent::checkpoint_value),
            "output": output,
            "egressManifest": manifest,
            "egressDecisionId": decision.id,
            "pendingContinuation": opened.continuation,
            "replayToolTransfers": opened.replay_transfers,
            "providerCallId": opened.provider_call_id,
            "toolId": opened.tool_id,
            "providerTurns": opened.provider_turns,
            "totalToolCalls": opened.total_tool_calls,
        });
        let outcome_fingerprint = canonical_json_hash(&outcome_plaintext)?;
        let protected_outcome = self
            .protect(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_wait_adoptions",
                    id,
                    "protected_outcome",
                    &scope,
                ),
                outcome_plaintext,
            )
            .await?;
        let checkpoint_plaintext = json!({
            "formatVersion": 1,
            "kind": "subscription_wait_adopted",
            "waiterId": claim.waiter_id,
            "parkedCheckpointId": opened.waiter.parked_checkpoint_id,
            "parkedCheckpointFingerprint": opened.waiter.parked_checkpoint_fingerprint,
            "outcomeFingerprint": outcome_fingerprint,
            "cursorFingerprint": cursor_fingerprint,
        });
        let protected_checkpoint = self
            .protect(
                &policy,
                content_context(
                    "graphql_orm_ai_run_checkpoints",
                    id,
                    "protected_state",
                    &scope,
                ),
                checkpoint_plaintext,
            )
            .await?;
        let checkpoint_fingerprint = coordinator_checkpoint_hash(
            claim.run_id,
            opened.waiter.source_attempt_id,
            opened.waiter.source_lease_generation,
            id,
            "subscription_wait_adopted",
            &opened.provider_kind,
            &opened.provider_model,
            None,
            opened.budget_reservation_id,
            &protected_checkpoint,
        )?;
        self.persist_adoption(
            claim,
            PreparedWaitAdoption {
                id,
                outcome_kind: outcome_kind.to_owned(),
                source_event_fingerprint,
                cursor_fingerprint,
                protected_cursor,
                events_examined,
                outcome_fingerprint,
                protected_outcome,
                checkpoint_fingerprint,
                protected_checkpoint,
            },
        )
        .await
    }

    async fn persist_adoption(
        &self,
        claim: &AiSubscriptionWaitClaim,
        adoption: PreparedWaitAdoption,
    ) -> Result<(), AiError> {
        let claim = claim.clone();
        let now = canonical_second(self.clock.now());
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let adoption = adoption.clone();
            let claim = claim.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&claim.waiter_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        validate_claimed_waiter(&waiter, &claim, now)?;
                        let run = tx
                            .find_by_id::<AiRunRecord>(&waiter.run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&waiter.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.state != AiRunState::WaitingSubscription.as_str()
                            || run.attempt_id.is_some()
                            || run.lease_owner.is_some()
                            || run.latest_checkpoint_id != Some(waiter.parked_checkpoint_id)
                            || call.run_id != run.id
                            || call.state != "waiting_subscription"
                            || call.completed_at.is_some()
                            || adoption.events_examined > waiter.maximum_events
                            || adoption.events_examined
                                != waiter
                                    .events_examined
                                    .checked_add(if adoption.outcome_kind == "timeout" {
                                        0
                                    } else {
                                        1
                                    })
                                    .ok_or_else(|| {
                                        OrmPublicError::new(OrmErrorCode::InternalError)
                                    })?
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let existing = tx
                            .query::<AiSubscriptionWaitAdoptionRecord>()
                            .filter(AiSubscriptionWaitAdoptionRecordWhereInput {
                                waiter_id: Some(UuidFilter {
                                    eq: Some(waiter.id),
                                    ..Default::default()
                                }),
                                ..Default::default()
                            })
                            .internal_limit(1)
                            .fetch_all()
                            .await
                            .map_err(OrmPublicError::from)?;
                        if !existing.is_empty() {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    cursor_fingerprint: Some(adoption.cursor_fingerprint.clone()),
                                    protected_cursor: Some(Some(adoption.protected_cursor.clone())),
                                    events_examined: Some(adoption.events_examined),
                                    state: Some("adopted".to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        tx.insert::<AiSubscriptionWaitAdoptionRecord>(
                            CreateAiSubscriptionWaitAdoptionRecordInput {
                                id: adoption.id,
                                waiter_id: waiter.id,
                                run_id: run.id,
                                tool_call_id: waiter.tool_call_id,
                                outcome_kind: adoption.outcome_kind,
                                source_event_fingerprint: adoption.source_event_fingerprint,
                                cursor_fingerprint: adoption.cursor_fingerprint,
                                outcome_fingerprint: adoption.outcome_fingerprint,
                                checkpoint_fingerprint: adoption.checkpoint_fingerprint.clone(),
                                protected_outcome: Some(adoption.protected_outcome),
                                state: "queued".to_owned(),
                                queued_at: now.unix_timestamp(),
                                claimed_attempt_id: None,
                                claimed_lease_generation: None,
                                consumed_at: None,
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        tx.insert::<AiRunCheckpointRecord>(CreateAiRunCheckpointRecordInput {
                            id: adoption.id,
                            run_id: run.id,
                            attempt_id: waiter.source_attempt_id,
                            lease_generation: waiter.source_lease_generation,
                            checkpoint_kind: "subscription_wait_adopted".to_owned(),
                            provider_response_id: None,
                            budget_reservation_id: call.budget_reservation_id,
                            assistant_message_id: None,
                            protected_state: Some(adoption.protected_checkpoint),
                            checkpoint_hash: adoption.checkpoint_fingerprint,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        if !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    state: Some(AiRunState::Queued.as_str().to_owned()),
                                    next_attempt_at: Some(Some(now.unix_timestamp())),
                                    latest_checkpoint_id: Some(Some(adoption.id)),
                                    error_code: Some(Some("checkpoint_adoption_ready".to_owned())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        tx.insert::<AiAuditEventRecord>(CreateAiAuditEventRecordInput {
                            actor_principal_kind: waiter.owner_principal_kind,
                            actor_subject: waiter.owner_subject,
                            action: "ai.subscription_wait.adopt".to_owned(),
                            resource_kind: "ai_subscription_waiter".to_owned(),
                            resource_reference: waiter.id.to_string(),
                            outcome: "queued".to_owned(),
                            reason_code: "bounded_outcome_adopted".to_owned(),
                            correlation_id: call
                                .correlation_id
                                .unwrap_or_else(|| waiter.id.to_string()),
                            causation_id: Some(adoption.id.to_string()),
                            policy_version: None,
                        })
                        .await
                        .map_err(OrmPublicError::from)?;
                        Ok(())
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }

    pub(super) async fn close_claim(
        &self,
        claim: &AiSubscriptionWaitClaim,
        final_state: AiRunState,
        reason_code: &str,
    ) -> Result<(), AiError> {
        if !matches!(
            final_state,
            AiRunState::Failed | AiRunState::Cancelled | AiRunState::RecoveryRequired
        ) {
            return Err(AiError::Conflict);
        }
        let claim = claim.clone();
        let reason_code = reason_code.to_owned();
        let now = canonical_second(self.clock.now());
        retry_transaction(self.limits.maximum_transaction_retries, || {
            let claim = claim.clone();
            let reason_code = reason_code.clone();
            self.custody_database()
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        crate::orm_runtime_recovery::require_live_epoch(tx).await?;
                        let waiter = tx
                            .find_by_id::<AiSubscriptionWaiterRecord>(&claim.waiter_id.0)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        validate_claimed_waiter(&waiter, &claim, now)?;
                        let run = tx
                            .find_by_id::<AiRunRecord>(&waiter.run_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let call = tx
                            .find_by_id::<AiToolCallRecord>(&waiter.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        let step = tx
                            .find_by_id::<AiRunStepRecord>(&waiter.tool_call_id)
                            .await
                            .map_err(OrmPublicError::from)?
                            .ok_or_else(OrmPublicError::not_found)?;
                        if run.state != AiRunState::WaitingSubscription.as_str()
                            || !AiRunState::WaitingSubscription.can_transition_to(final_state)
                            || call.state != "waiting_subscription"
                            || step.state != "waiting_subscription"
                        {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        let waiter_state = match final_state {
                            AiRunState::Cancelled => "cancelled",
                            AiRunState::RecoveryRequired => "recovery_required",
                            _ => "failed",
                        };
                        if !matches!(
                            tx.compare_and_swap::<AiSubscriptionWaiterRecord>(
                                &waiter.id,
                                waiter.row_version,
                                waiter_exact_state(&waiter.state),
                                UpdateAiSubscriptionWaiterRecordInput {
                                    state: Some(waiter_state.to_owned()),
                                    claim_owner: Some(None),
                                    claim_expires_at: Some(None),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiToolCallRecord>(
                                &call.id,
                                call.row_version,
                                tool_call_exact_state(&call.state),
                                UpdateAiToolCallRecordInput {
                                    state: Some(waiter_state.to_owned()),
                                    authorization_code: Some(Some(reason_code.clone())),
                                    completed_at: Some(Some(now.unix_timestamp())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiRunStepRecord>(
                                &step.id,
                                step.row_version,
                                run_step_row_version_only(),
                                UpdateAiRunStepRecordInput {
                                    state: Some(waiter_state.to_owned()),
                                    finished_at: Some(Some(now.unix_timestamp())),
                                    error_code: Some(Some(reason_code.clone())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        if !matches!(
                            tx.compare_and_swap::<AiRunRecord>(
                                &run.id,
                                run.row_version,
                                exact_state(&run.state),
                                UpdateAiRunRecordInput {
                                    state: Some(final_state.as_str().to_owned()),
                                    next_attempt_at: Some(None),
                                    error_code: Some(Some(reason_code.clone())),
                                    ..Default::default()
                                },
                            )
                            .await
                            .map_err(OrmPublicError::from)?,
                            ConditionalUpdateOutcome::Updated(_)
                        ) {
                            return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                        }
                        append_terminal_run_event(tx, &run, final_state, Some(&reason_code), now)
                            .await
                    })
                })
        })
        .await
        .map_err(map_transaction)
    }
}
