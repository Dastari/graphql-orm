//! Capability-broker operation routing (`discover`, `describe`, `describe_type`, `execute`).

use crate::{
    AiError, AiProviderCallResult, AiRunLease, AiSourceTrust, AiToolCallId,
    GraphqlInvocationContext,
};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::broker_support::{
    BrokerCallFailure, BrokerCallOutput, broker_disclosure_fingerprint,
};
use super::super::support::provider_call_key;
use super::super::types::AiApplicationToolCallContext;

impl OrmAiApplicationToolCallService {
    pub(super) async fn run_capability_broker(
        &self,
        lease: &AiRunLease,
        context: &AiApplicationToolCallContext,
        tool_call_id: AiToolCallId,
        provider_result: &AiProviderCallResult,
        delivery: &crate::AiCapabilityDeliveryTurn,
        operation: crate::AiCapabilityBrokerOperation,
    ) -> Result<BrokerCallOutput, BrokerCallFailure> {
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let arguments = provider_call.arguments();
        let run = crate::AiCapabilityRunBinding::from_lease(
            lease,
            provider_result.provider_kind().clone(),
            delivery.session_binding(),
        );
        let broker = delivery.broker();
        let session = delivery.session();
        match operation {
            crate::AiCapabilityBrokerOperation::Discover => {
                let output = if delivery.mode() == crate::AiCapabilityDeliveryMode::ClientDeferred {
                    broker
                        .dispatch_client_deferred_discover(
                            lease.principal_reference(),
                            &run,
                            session,
                            arguments,
                        )
                        .await?
                } else {
                    broker
                        .dispatch_discover(lease.principal_reference(), &run, session, arguments)
                        .await?
                };
                BrokerCallOutput::metadata(output, broker_disclosure_fingerprint(operation))
                    .map_err(Into::into)
            }
            crate::AiCapabilityBrokerOperation::Describe => {
                let description = broker
                    .dispatch_describe(lease.principal_reference(), &run, session, arguments)
                    .await?;
                let maximum_bytes = session.limits().maximum_describe_bytes;
                let mut summaries = Vec::with_capacity(description.operations().len());
                for operation in description.operations() {
                    let (signature, inline_schema) =
                        self.operation_signature(operation, session.uses_inline_describe_schema())?;
                    let mut summary = signature.summary();
                    if let (Some(object), Some(schema)) = (summary.as_object_mut(), inline_schema) {
                        object.insert("planSchema".to_owned(), schema);
                    }
                    summaries.push(summary);
                }
                let description =
                    description.with_operation_signatures(summaries, maximum_bytes)?;
                BrokerCallOutput::metadata(
                    description.into_model_result(),
                    broker_disclosure_fingerprint(operation),
                )
                .map_err(Into::into)
            }
            crate::AiCapabilityBrokerOperation::DescribeType => {
                let request = broker
                    .dispatch_describe_type(lease.principal_reference(), &run, session, arguments)
                    .await?;
                let (signature, _) = self.operation_signature(request.operation(), false)?;
                let page = request.render(&signature)?;
                let maximum_bytes = session.limits().maximum_describe_bytes as usize;
                if serde_json::to_vec(&page).map_or(true, |encoded| encoded.len() > maximum_bytes) {
                    return Err(AiError::InvalidInput(
                        "broker capability type page exceeds its bound; request a smaller limit"
                            .to_owned(),
                    )
                    .into());
                }
                BrokerCallOutput::metadata(page, broker_disclosure_fingerprint(operation))
                    .map_err(Into::into)
            }
            crate::AiCapabilityBrokerOperation::Execute => {
                let execution = broker
                    .authorize_broker_execution(
                        lease.principal_reference(),
                        &run,
                        session,
                        arguments,
                    )
                    .await?;
                if execution.capability_kind() == crate::AiCapabilityKind::ReviewedStatic {
                    return self
                        .run_brokered_static_tool(
                            lease,
                            context,
                            tool_call_id,
                            provider_result,
                            execution,
                        )
                        .await;
                }
                let definition = self
                    .runtime
                    .tool_catalog()
                    .query_capability_model_definition(
                        execution.capability_id(),
                        crate::capability_provider_alias(execution.capability_id()),
                    )?;
                if definition.fingerprint != execution.capability_fingerprint() {
                    return Err(AiError::Forbidden.into());
                }
                let compiled = self
                    .runtime
                    .tool_catalog()
                    .compile_query_capability(
                        execution.capability_id(),
                        execution.capability_fingerprint(),
                        execution.plan().clone(),
                    )
                    .map_err(|error| {
                        BrokerCallFailure::query_plan(
                            error,
                            &definition.parameters,
                            execution.plan(),
                        )
                    })?;
                let (_, disclosure, _) = compiled.into_parts();
                let disclosure_fingerprint = disclosure.fingerprint.clone();
                let invocation = GraphqlInvocationContext {
                    run_id: lease.run_id(),
                    tool_call_id,
                    scope: context.scope.clone(),
                    correlation_id: context.correlation_id.clone(),
                    causation_id: context.causation_id.clone(),
                    delegation_reference: context.delegation_reference.clone(),
                    idempotency_key: Some(format!(
                        "ai-tool:{}",
                        provider_call_key(lease, provider_call.call_id())
                    )),
                };
                let capability_id = execution.capability_id().clone();
                let capability_fingerprint = execution.capability_fingerprint().to_owned();
                let plan = execution.into_plan();
                let result = tokio::time::timeout(
                    self.limits.maximum_execution_time.unsigned_abs(),
                    async {
                        self.runtime
                            .execute_query_capability(
                                lease.principal_reference(),
                                &capability_id,
                                &capability_fingerprint,
                                plan,
                                invocation,
                            )
                            .await
                    },
                )
                .await
                .unwrap_or(Err(AiError::ToolExecutionFailed))?;
                Ok(BrokerCallOutput {
                    output: result.model_output(),
                    classification: result.disclosure().maximum_classification,
                    source_trust: AiSourceTrust::ResolverResult,
                    disclosure_fingerprint,
                    policy_version: Some(result.policy_version().to_owned()),
                    authorization_state_digest: Some(
                        result.authorization_state_digest().to_owned(),
                    ),
                    application_audit_ref: result.response().application_audit_ref.clone(),
                })
            }
        }
    }
}
