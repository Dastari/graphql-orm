//! Timeout, refusal, event and limit outcomes queued for adoption.

use serde_json::{Value, json};
use uuid::Uuid;

use crate::orm_runs::coordinator_checkpoint_hash;
use crate::orm_subscription_waits::capability::capability_is_stale;
use crate::orm_subscription_waits::processing::OpenedWait;
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::enforce_size;
use crate::orm_subscription_waits::types::{
    AiSubscriptionWaitClaim, AiSubscriptionWaitWorkerOutcome,
};
use crate::orm_support::content_context;
use crate::orm_tools::canonical_json_hash;
use crate::{
    AiDataSourceRef, AiError, AiReplayableSubscriptionEvent, AiRunState, AiScope, AiSessionId,
    AiSourceTrust, DataClassification,
};

use super::persist::PreparedWaitAdoption;

/// Result error for queuing a subscription wait outcome, keeping an audited
/// egress denial distinct from audit-sink, persistence, or pre-decision errors
/// that happen to surface [`AiError::EgressDenied`].
pub(in crate::orm_subscription_waits) enum OutcomeQueueError {
    AuditedEgressDenied,
    Other(AiError),
}

impl From<AiError> for OutcomeQueueError {
    fn from(error: AiError) -> Self {
        Self::Other(error)
    }
}

/// Terminal close reason for a wait-worker refusal, or `None` when the error
/// must remain unhandled by `close_refused`.
///
/// Only audited egress decisions close as `subscription_egress_denied`, via
/// [`OutcomeQueueError::AuditedEgressDenied`]; an arbitrary
/// [`AiError::EgressDenied`] from an audit sink or pre-decision step is never
/// mapped here.
pub(in crate::orm_subscription_waits) fn refusal_close_reason(
    error: &AiError,
) -> Option<&'static str> {
    if capability_is_stale(error) {
        Some("capability_stale")
    } else if matches!(
        error,
        AiError::Forbidden | AiError::NotFound | AiError::ReauthorizationFailed
    ) {
        Some("subscription_authority_revoked")
    } else {
        None
    }
}

impl OrmAiSubscriptionWaitService {
    /// Queues the timeout outcome of one opened wait. A refusal from the
    /// delivery checks (a stale or replaced capability, revoked authority
    /// including broker policy, or an audited egress denial) closes the wait
    /// with its documented code instead of leaving the claim held until it
    /// expires.
    pub(in crate::orm_subscription_waits) async fn queue_timeout(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        match self
            .queue_limit_outcome(claim, opened, "timeout", None, None)
            .await
        {
            Ok(()) => Ok(AiSubscriptionWaitWorkerOutcome::Queued {
                waiter_id: claim.waiter_id,
                run_id: claim.run_id,
            }),
            Err(OutcomeQueueError::AuditedEgressDenied) => {
                self.close_claim(claim, AiRunState::Failed, "subscription_egress_denied")
                    .await?;
                Ok(AiSubscriptionWaitWorkerOutcome::Closed {
                    waiter_id: claim.waiter_id,
                    run_id: claim.run_id,
                })
            }
            Err(OutcomeQueueError::Other(error)) => self.close_refused(claim, error).await,
        }
    }

    /// Closes a claimed wait for a delivery refusal: `capability_stale` for a
    /// removed or replaced capability and `subscription_authority_revoked` for
    /// revoked authority. Audited egress denials are closed explicitly by the
    /// egress decision boundary; any other error is returned unchanged.
    pub(in crate::orm_subscription_waits) async fn close_refused(
        &self,
        claim: &AiSubscriptionWaitClaim,
        error: AiError,
    ) -> Result<AiSubscriptionWaitWorkerOutcome, AiError> {
        let Some(reason) = refusal_close_reason(&error) else {
            return Err(error);
        };
        self.close_claim(claim, AiRunState::Failed, reason).await?;
        Ok(AiSubscriptionWaitWorkerOutcome::Closed {
            waiter_id: claim.waiter_id,
            run_id: claim.run_id,
        })
    }

    pub(in crate::orm_subscription_waits) async fn queue_event_outcome(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        event: &AiReplayableSubscriptionEvent,
        validated: crate::AiToolExecutionResult,
    ) -> Result<(), OutcomeQueueError> {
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

    pub(in crate::orm_subscription_waits) async fn queue_limit_outcome(
        &self,
        claim: &AiSubscriptionWaitClaim,
        opened: &OpenedWait,
        outcome_kind: &str,
        event: Option<&AiReplayableSubscriptionEvent>,
        validated_event: Option<&crate::AiToolExecutionResult>,
    ) -> Result<(), OutcomeQueueError> {
        let error_code = match outcome_kind {
            "timeout" => "AI_SUBSCRIPTION_WAIT_TIMEOUT",
            "event_limit" => "AI_SUBSCRIPTION_WAIT_EVENT_LIMIT",
            _ => return Err(AiError::Conflict.into()),
        };
        let source = AiDataSourceRef {
            kind: "subscription_wait_outcome".to_owned(),
            reference: format!("v1:{}:{outcome_kind}", claim.waiter_id.0),
            classification: validated_event.map_or(DataClassification::Public, |event| {
                event.disclosure().maximum_classification
            }),
            trust: AiSourceTrust::TrustedRuntime,
        };
        let source_event_fingerprint = match (event, validated_event) {
            (Some(event), Some(validated)) => Some(canonical_json_hash(&json!({
                "eventId": event.event_id(),
                "positionFingerprint": event.position().fingerprint(),
                "output": validated.model_output(),
            }))?),
            (None, None) => None,
            _ => return Err(AiError::Conflict.into()),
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
        mut source: AiDataSourceRef,
    ) -> Result<(), OutcomeQueueError> {
        // Every outcome reveals information about the compiled wait, even
        // when it contains only a runtime error code and no selected data.
        source.classification = source
            .classification
            .max(opened.descriptor.maximum_classification);
        enforce_size(&output, self.limits.maximum_event_bytes)?;
        // Delivery re-proves the exact resolved subscription before any
        // outcome is protected or queued.
        self.current_subscription_capability(
            &opened.descriptor.id,
            &opened.waiter.capability_fingerprint,
        )?;
        self.readmit_stored_broker_call(
            opened.resolved_call.as_ref(),
            &opened.principal_reference,
            &opened.waiter,
        )
        .await?;
        let principal = self
            .runtime
            .resolve_durable_principal(&opened.principal_reference)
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
        let bytes = crate::provider::tool_result_egress_bytes(
            &opened.provider_call_id,
            &opened.tool_id,
            &output,
        );
        let manifest = opened.route.subscription_wait_manifest(
            scope.clone(),
            AiSessionId(opened.waiter.session_id),
            claim.run_id,
            opened.provider_kind.clone(),
            opened.provider_model.clone(),
            source,
            bytes,
        );
        let decision = self
            .runtime
            .authorize_durable_egress(&opened.principal_reference, &manifest)
            .await?;
        self.egress_audit.record(&manifest, &decision).await?;
        if decision.authorize(&manifest).is_err() {
            return Err(OutcomeQueueError::AuditedEgressDenied);
        }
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
        // The last checks before the durable write, after every audit,
        // protection and hashing step above: a broker or catalogue change
        // committed while those awaited still wins.
        self.current_subscription_capability(
            &opened.descriptor.id,
            &opened.waiter.capability_fingerprint,
        )?;
        self.readmit_stored_broker_call(
            opened.resolved_call.as_ref(),
            &opened.principal_reference,
            &opened.waiter,
        )
        .await?;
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
        .map_err(OutcomeQueueError::Other)
    }
}
