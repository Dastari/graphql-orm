use serde_json::json;

use super::super::service::OrmAiSubscriptionWaitService;
use super::super::support::{ProtectedProviderResult, map_source, valid_provider_snapshot};
use super::adopt::{OpenedWaitAdoption, ValidatedWaitAdoption};
use crate::orm_tools::canonical_json_hash;
use crate::{
    AiError, AiReplayableSubscriptionEvent, AiRunLease, AiToolCallId, AiToolId,
    AiToolResultEgressRoute, GraphqlInvocationContext, ToolGraphqlRequest,
};

impl OrmAiSubscriptionWaitService {
    pub(super) async fn validate_adoption(
        &self,
        lease: &AiRunLease,
        opened: OpenedWaitAdoption,
    ) -> Result<ValidatedWaitAdoption, AiError> {
        let OpenedWaitAdoption {
            adoption,
            waiter,
            principal_reference,
            scope,
            request_payload,
            outcome,
        } = opened;
        let provider: ProtectedProviderResult =
            serde_json::from_value(request_payload.provider_result.clone())
                .map_err(|_| AiError::PersistenceFailed)?;
        let provider_tool = provider.tool_calls.first().ok_or(AiError::Conflict)?;
        let tool_id = AiToolId::parse(provider_tool.tool_id.clone())?;
        let provider_definition = self
            .runtime
            .tool_catalog()
            .subscription_capability_model_definition(
                &tool_id,
                provider_tool.provider_name.clone(),
            )?;
        let compiled = self
            .runtime
            .tool_catalog()
            .compile_subscription_capability(
                &tool_id,
                &request_payload.capability_fingerprint,
                provider_tool.arguments.clone(),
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
            || provider_definition.provider_name != provider_tool.provider_name
            || provider_definition.fingerprint != provider_tool.tool_fingerprint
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
        if !route.matches_manifest(
            &outcome.egress_manifest,
            lease,
            &scope,
            provider.provider_kind.as_str(),
            &provider.provider_model,
        ) {
            return Err(AiError::Conflict);
        }
        let decision = self
            .runtime
            .authorize_egress(&principal_reference, &outcome.egress_manifest)
            .await?;
        self.egress_audit
            .record(&outcome.egress_manifest, &decision)
            .await?;
        decision.authorize(&outcome.egress_manifest)?;
        let continuation = crate::AiAgentContinuation::from_subscription_result(
            outcome.pending_continuation,
            provider.reasoning_effort,
            outcome.provider_call_id,
            outcome.tool_id,
            outcome.output,
            outcome.egress_manifest,
            outcome.replay_tool_transfers,
        )?;
        Ok(ValidatedWaitAdoption {
            adoption,
            provider_turns: outcome.provider_turns,
            total_tool_calls: outcome.total_tool_calls,
            scope,
            continuation,
            rule_fingerprint: request_payload.rule_fingerprint,
            rule_usage: request_payload.rule_usage,
        })
    }
}
