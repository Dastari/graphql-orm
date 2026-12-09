//! Brokered static read-tool descriptor validation and preauthorized execution.

use crate::{
    AiApprovalRule, AiError, AiProviderCallResult, AiRunLease, AiSourceTrust, AiToolCallId,
    AiToolId, AiToolOperationDomain, AiToolOperationKind, AiToolRisk, DataClassification,
    GraphqlInvocationContext, ToolGraphqlRequest, ToolMaturity,
};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::broker_support::{BrokerCallFailure, BrokerCallOutput};
use super::super::support::provider_call_key;
use super::super::types::AiApplicationToolCallContext;

impl OrmAiApplicationToolCallService {
    /// Resolves the registered descriptor of one brokered static tool.
    ///
    /// The descriptor must still carry the exact fingerprint the broker
    /// loaded, and must be an approval-free, read-only, idempotent
    /// application query without result media and below `Restricted`. Those
    /// are the tools whose ordinary read path needs neither a retained
    /// disclosure source nor a media resolver, so the broker path applies the
    /// same controls as offering the tool directly.
    pub(super) fn brokered_static_descriptor(
        &self,
        tool_id: &AiToolId,
        expected_fingerprint: &str,
    ) -> Result<&crate::AiToolDescriptor, AiError> {
        let descriptor = self
            .runtime
            .tool_catalog()
            .descriptor(tool_id)
            .ok_or(AiError::Forbidden)?;
        if descriptor.fingerprint != expected_fingerprint
            || descriptor.operation_kind != AiToolOperationKind::Query
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.maturity != ToolMaturity::ReadOnly
            || descriptor.risk != AiToolRisk::ReadOnly
            || descriptor.approval != AiApprovalRule::None
            || !descriptor.idempotent
            || descriptor.result_media.is_some()
            || descriptor.maximum_classification >= DataClassification::Restricted
        {
            return Err(AiError::Forbidden);
        }
        Ok(descriptor)
    }

    /// Executes one reviewed static read tool reached through the fixed
    /// broker, with the same registration, argument-schema, current tool
    /// policy, resolver and static disclosure checks as a direct call.
    pub(super) async fn run_brokered_static_tool(
        &self,
        lease: &AiRunLease,
        context: &AiApplicationToolCallContext,
        tool_call_id: AiToolCallId,
        provider_result: &AiProviderCallResult,
        execution: crate::AiCapabilityExecution,
    ) -> Result<BrokerCallOutput, BrokerCallFailure> {
        let provider_call = provider_result
            .tool_calls()
            .get(context.tool_call_index)
            .ok_or(AiError::Conflict)?;
        let descriptor = self
            .brokered_static_descriptor(
                execution.capability_id(),
                execution.capability_fingerprint(),
            )?
            .clone();
        let disclosure_fingerprint = self
            .runtime
            .tool_catalog()
            .disclosure_schema(&descriptor.id)
            .map(|schema| schema.fingerprint.clone())
            .ok_or(AiError::Forbidden)?;
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables: execution.into_plan(),
            invocation: GraphqlInvocationContext {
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
            },
        };
        // Validates the arguments against the registered schema and applies
        // current host tool policy before the resolver is reached.
        let authorization = self
            .runtime
            .preauthorize_tool(lease.principal_reference(), &descriptor.id, &request)
            .await?;
        if authorization.approval_requirement() != AiApprovalRule::None {
            return Err(AiError::Forbidden.into());
        }
        let result =
            tokio::time::timeout(self.limits.maximum_execution_time.unsigned_abs(), async {
                self.runtime
                    .execute_tool(lease.principal_reference(), &descriptor.id, request)
                    .await
            })
            .await
            .unwrap_or(Err(AiError::ToolExecutionFailed))?;
        if result.disclosure().maximum_classification >= DataClassification::Restricted {
            // Runtime classification can only tighten the static result. A
            // result this sensitive needs the retained-source path, which the
            // broker does not have.
            return Err(AiError::Forbidden.into());
        }
        Ok(BrokerCallOutput {
            output: result.model_output(),
            classification: result.disclosure().maximum_classification,
            source_trust: AiSourceTrust::ResolverResult,
            disclosure_fingerprint,
            policy_version: Some(result.policy_version().to_owned()),
            authorization_state_digest: Some(result.authorization_state_digest().to_owned()),
            application_audit_ref: result.response().application_audit_ref.clone(),
        })
    }
}
