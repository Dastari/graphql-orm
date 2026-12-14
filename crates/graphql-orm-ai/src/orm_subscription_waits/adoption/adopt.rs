//! Adoption of one queued outcome into the resumed run.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::errors::OrmPublicError;
use serde_json::json;
use uuid::Uuid;

use super::claim::adoption_is_available;
use crate::orm_runs::missing_row_failure;
use crate::orm_subscription_waits::protected::{
    ProtectedProviderResult, ProtectedWaitOutcome, ProtectedWaitRequest,
};
use crate::orm_subscription_waits::service::OrmAiSubscriptionWaitService;
use crate::orm_subscription_waits::support::{map_source, valid_provider_snapshot};
use crate::orm_support::{content_context, map_orm, record_scope};
use crate::orm_tools::{canonical_json_hash, row_records_parts, valid_provider_identity};
use crate::persistence::{
    AiRunCheckpointRecord, AiSessionRecord, AiSubscriptionWaitAdoptionRecord,
    AiSubscriptionWaiterRecord, AiToolCallRecord,
};
use crate::{
    AiError, AiReplayableSubscriptionEvent, AiRunLease, AiToolCallId, AiToolResultEgressRoute,
    GraphqlInvocationContext, ToolGraphqlRequest,
};

impl OrmAiSubscriptionWaitService {
    /// Reopens the queued outcome of a wait under current authority and takes it
    /// for this attempt.
    ///
    /// `PersistenceFailed` and `RuntimeNotReady` decided nothing, see
    /// [`crate::run_state::is_operational_failure`]. A row that a policy may be
    /// hiding is one of them.
    pub(in crate::orm_subscription_waits) async fn adopt_wait(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        match Box::pin(self.adopt_visible_wait(lease, checkpoint_id)).await {
            Ok(adopted) => Ok(adopted),
            Err(error) => Err(missing_row_failure(self.database(), error).await),
        }
    }

    async fn adopt_visible_wait(
        &self,
        lease: &AiRunLease,
        checkpoint_id: Uuid,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        let checkpoint = AiRunCheckpointRecord::find_by_id(self.custody_database(), &checkpoint_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if checkpoint.checkpoint_kind != "subscription_wait_adopted" {
            return Ok(None);
        }
        let adoption =
            AiSubscriptionWaitAdoptionRecord::find_by_id(self.custody_database(), &checkpoint_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let waiter =
            AiSubscriptionWaiterRecord::find_by_id(self.custody_database(), &adoption.waiter_id)
                .await
                .map_err(|error| map_orm(OrmPublicError::from(error)))?
                .ok_or(AiError::NotFound)?;
        let session = AiSessionRecord::find_by_id(self.custody_database(), &lease.session_id().0)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if lease.latest_checkpoint_id() != Some(checkpoint_id)
            || waiter.state != "adopted"
            || waiter.run_id != lease.run_id().0
            || waiter.session_id != lease.session_id().0
            || adoption.waiter_id != waiter.id
            || adoption.run_id != waiter.run_id
            || adoption.tool_call_id != waiter.tool_call_id
            || !adoption_is_available(&adoption, lease)
            || adoption.checkpoint_fingerprint != checkpoint.checkpoint_hash
            || checkpoint.run_id != waiter.run_id
            || checkpoint.attempt_id != waiter.source_attempt_id
            || checkpoint.lease_generation != waiter.source_lease_generation
            || checkpoint.protected_state.is_none()
            || adoption.protected_outcome.is_none()
        {
            return Err(AiError::Conflict);
        }
        let principal_reference: PrincipalReference =
            serde_json::from_value(waiter.principal_reference.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        if &principal_reference != lease.principal_reference()
            || canonical_json_hash(&waiter.principal_reference)?
                != waiter.principal_reference_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let principal = self
            .runtime
            .resolve_durable_principal(&principal_reference)
            .await?;
        self.ensure_fresh(&principal, &principal_reference)?;
        let scope = record_scope(&session);
        self.authorize_session(&principal, &session, lease, &scope)
            .await?;
        let policy = self.current_protection_policy(&principal, &scope).await?;
        let request_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_waiters",
                    waiter.id,
                    "protected_request",
                    &scope,
                ),
                waiter
                    .protected_request
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        let request_payload: ProtectedWaitRequest =
            serde_json::from_value(request_value).map_err(|_| AiError::PersistenceFailed)?;
        let outcome_value = self
            .open(
                &policy,
                content_context(
                    "graphql_orm_ai_subscription_wait_adoptions",
                    adoption.id,
                    "protected_outcome",
                    &scope,
                ),
                adoption
                    .protected_outcome
                    .as_ref()
                    .ok_or(AiError::PersistenceFailed)?,
            )
            .await?;
        if canonical_json_hash(&outcome_value)? != adoption.outcome_fingerprint {
            return Err(AiError::Conflict);
        }
        let mut outcome: ProtectedWaitOutcome =
            serde_json::from_value(outcome_value).map_err(|_| AiError::PersistenceFailed)?;
        let provider: ProtectedProviderResult =
            serde_json::from_value(request_payload.provider_result.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        let (subscription_id, subscription_plan) =
            Self::stored_subscription_call(&request_payload, provider_tool)?;
        // Resumption re-proves the exact resolved subscription: a removed or
        // replaced capability is stale and nothing is delivered.
        self.current_subscription_capability(
            &subscription_id,
            &request_payload.capability_fingerprint,
        )?;
        self.readmit_stored_broker_call(
            request_payload.resolved_call.as_ref(),
            &principal_reference,
            &waiter,
        )
        .await?;
        let direct_definition_matches = if request_payload.resolved_call.is_none() {
            let provider_definition = self
                .runtime
                .tool_catalog()
                .subscription_capability_model_definition(
                    &subscription_id,
                    provider_tool.provider_name.clone(),
                )?;
            provider_definition.provider_name == provider_tool.provider_name
                && provider_definition.fingerprint == provider_tool.tool_fingerprint
        } else {
            true
        };
        let compiled = self
            .runtime
            .tool_catalog()
            .compile_subscription_capability(
                &subscription_id,
                &request_payload.capability_fingerprint,
                subscription_plan,
            )?;
        let (
            descriptor,
            disclosure_schema,
            variables,
            condition,
            _,
            maximum_events,
            capability_fingerprint,
            plan_fingerprint,
        ) = compiled.into_parts();
        if outcome.format_version != 1
            || outcome.waiter_id.0 != waiter.id
            || outcome.outcome_kind != adoption.outcome_kind
            || outcome.source_event_fingerprint != adoption.source_event_fingerprint
            || outcome.egress_decision_id.0.is_nil()
            || outcome.provider_call_id != provider_tool.call_id
            || outcome.tool_id != provider_tool.tool_id
            || outcome.provider_turns != request_payload.provider_turns
            || outcome.total_tool_calls != request_payload.total_tool_calls
            || !valid_provider_snapshot(&provider, &outcome.pending_continuation)
            || !direct_definition_matches
            || descriptor != request_payload.descriptor
            || disclosure_schema != request_payload.disclosure_schema
            || variables != request_payload.variables
            || condition != request_payload.condition
            || i64::from(maximum_events) != waiter.maximum_events
            || capability_fingerprint != waiter.capability_fingerprint
            || plan_fingerprint != waiter.plan_fingerprint
            || descriptor.fingerprint != waiter.compiled_descriptor_fingerprint
        {
            return Err(AiError::Conflict);
        }
        // The durable tool-call row still records both identities: the
        // provider-facing call the result answers and the resolved
        // subscription it observed.
        let call = AiToolCallRecord::find_by_id(self.custody_database(), &waiter.tool_call_id)
            .await
            .map_err(|error| map_orm(OrmPublicError::from(error)))?
            .ok_or(AiError::NotFound)?;
        if !valid_provider_identity(&call)
            || !row_records_parts(
                &call,
                &provider_tool.call_id,
                &provider_tool.tool_id,
                &provider_tool.tool_fingerprint,
                &provider_tool.arguments,
            )?
            || request_payload.resolved_call.is_some() != call.provider_tool_id.is_some()
            || call.tool_id != subscription_id.as_str()
            || call.tool_fingerprint != waiter.capability_fingerprint
        {
            return Err(AiError::Conflict);
        }
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Conflict)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation: GraphqlInvocationContext {
                run_id: lease.run_id(),
                tool_call_id: AiToolCallId(waiter.tool_call_id),
                scope: scope.clone(),
                correlation_id: request_payload.correlation_id,
                causation_id: provider.budget_reservation_id.to_string(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        let preauthorization = self
            .runtime
            .preauthorize_compiled_subscription(&principal_reference, &descriptor, &request)
            .await?;
        self.ensure_fresh(preauthorization.principal(), &principal_reference)?;
        self.authorize_rules(
            preauthorization.principal(),
            &scope,
            &request_payload.rule_fingerprint,
            request_payload.rule_usage,
            &capability_fingerprint,
        )
        .await?;
        let resolved = self.sources.resolve_compiled(&descriptor)?;
        if resolved.descriptor.source_id() != waiter.source_id
            || resolved.descriptor.fingerprint() != waiter.source_registration_fingerprint
        {
            return Err(AiError::Conflict);
        }
        if let Some(event_value) = outcome.source_event {
            let event = AiReplayableSubscriptionEvent::from_checkpoint_value(event_value)
                .map_err(map_source)?;
            let event_response = resolved
                .source
                .authorize_event(preauthorization.principal(), &request, &event)
                .await
                .map_err(map_source)?;
            let validated = self.runtime.validate_compiled_subscription_event(
                &descriptor,
                &disclosure_schema,
                event_response,
                &preauthorization,
            )?;
            let expected_event_fingerprint = canonical_json_hash(&json!({
                "eventId": event.event_id(),
                "positionFingerprint": event.position().fingerprint(),
                "output": validated.model_output(),
            }))?;
            if (outcome.outcome_kind == "matched" && validated.model_output() != outcome.output)
                || !matches!(outcome.outcome_kind.as_str(), "matched" | "event_limit")
                || outcome.source_event_fingerprint.as_deref()
                    != Some(expected_event_fingerprint.as_str())
            {
                return Err(AiError::Conflict);
            }
        } else if outcome.source_event_fingerprint.is_some() || outcome.outcome_kind == "matched" {
            return Err(AiError::Conflict);
        }
        let route =
            AiToolResultEgressRoute::from_checkpoint_value(request_payload.result_egress_route)?;
        if outcome.egress_manifest.maximum_classification() < descriptor.maximum_classification
            || !route.matches_manifest(
                &outcome.egress_manifest,
                lease,
                &scope,
                provider.provider_kind.as_str(),
                &provider.provider_model,
            )
        {
            return Err(AiError::Conflict);
        }
        // A queued outcome written by an older version may quote only the
        // output. Reauthorize the full result at adoption before dispatch.
        outcome.egress_manifest.estimated_bytes =
            outcome
                .egress_manifest
                .estimated_bytes
                .max(crate::provider::tool_result_egress_bytes(
                    &outcome.provider_call_id,
                    &outcome.tool_id,
                    &outcome.output,
                ));
        let decision = self
            .runtime
            .authorize_egress(&principal_reference, &outcome.egress_manifest)
            .await?;
        self.egress_audit
            .record(&outcome.egress_manifest, &decision)
            .await?;
        if decision.authorize(&outcome.egress_manifest).is_err() {
            self.close_adoption_egress_denied(lease, &waiter, &adoption)
                .await?;
            return Err(AiError::EgressDenied);
        }
        let continuation = crate::AiAgentContinuation::from_subscription_result(
            outcome.pending_continuation,
            provider.reasoning_effort,
            outcome.provider_call_id,
            outcome.tool_id,
            outcome.output,
            outcome.egress_manifest,
            outcome.replay_tool_transfers,
        )?;
        self.claim_adoption(lease, &adoption).await?;
        Ok(Some(crate::AiAdoptedReadOnlyToolBatch::new(
            adoption.id,
            outcome.provider_turns,
            outcome.total_tool_calls,
            scope,
            continuation,
            request_payload.rule_fingerprint,
            request_payload.rule_usage,
        )))
    }
}
