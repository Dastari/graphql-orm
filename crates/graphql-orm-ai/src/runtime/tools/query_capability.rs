//! Generated GraphQL query capability execution and preauthorization.

use agql_auth::PrincipalReference;

use super::super::{AiRuntime, AiToolExecutionResult};
use crate::{
    AiApprovalRule, AiError, AiToolId, AiToolOperationDomain, AiToolOperationKind,
    GraphqlInvocationContext, ToolGraphqlRequest,
};

impl AiRuntime {
    /// Compiles and executes one registered automatic GraphQL query plan.
    ///
    /// The plan is closed and typed by the registered semantic capability.
    /// Compilation produces the exact server-authored document, variables,
    /// projection, disclosure contract, and fingerprints before the ordinary
    /// bridge rehydrates the principal and invokes current host policy. Merely
    /// registering the capability never makes this method succeed.
    ///
    /// # Errors
    ///
    /// Fails closed when readiness, capability/plan validation, target/schema
    /// binding, current host policy, ordinary resolver authorization, output
    /// limits, or disclosure evaluation fails.
    pub async fn execute_query_capability(
        &self,
        principal_reference: &PrincipalReference,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        plan: serde_json::Value,
        invocation: GraphqlInvocationContext,
    ) -> Result<AiToolExecutionResult, AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let compiled = self.tool_catalog.compile_query_capability(
            capability_id,
            capability_fingerprint,
            plan,
        )?;
        let (descriptor, disclosure_schema, variables) = compiled.into_parts();
        if !self
            .generated_graphql_target_policy
            .allows_query(&descriptor)
            || descriptor.maturity > self.maximum_tool_maturity
            || descriptor.operation_kind != AiToolOperationKind::Query
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.approval != AiApprovalRule::None
            || !descriptor.idempotent
        {
            return Err(AiError::Forbidden);
        }
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation,
        };
        let (response, authorization) = self
            .tool_bridge
            .execute_generated_query(
                principal_reference,
                capability_id,
                capability_fingerprint,
                &descriptor,
                request,
            )
            .await
            .map_err(Self::map_tool_execution_error)?;
        self.finish_tool_execution(&descriptor, &disclosure_schema, response, authorization)
    }

    pub(crate) async fn preauthorize_query_capability(
        &self,
        principal_reference: &PrincipalReference,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        plan: serde_json::Value,
        invocation: GraphqlInvocationContext,
    ) -> Result<(), AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let compiled = self.tool_catalog.compile_query_capability(
            capability_id,
            capability_fingerprint,
            plan,
        )?;
        let (descriptor, _, variables) = compiled.into_parts();
        if !self
            .generated_graphql_target_policy
            .allows_query(&descriptor)
            || descriptor.maturity > self.maximum_tool_maturity
            || descriptor.operation_kind != AiToolOperationKind::Query
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.approval != AiApprovalRule::None
            || !descriptor.idempotent
        {
            return Err(AiError::Forbidden);
        }
        let contract = descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?;
        let request = ToolGraphqlRequest {
            document: descriptor.document.clone(),
            operation_name: contract.operation_name.clone(),
            contract,
            variables,
            invocation,
        };
        let (_, authorization) = self
            .tool_bridge
            .preauthorize(principal_reference, &descriptor, &request)
            .await
            .map_err(Self::map_tool_execution_error)?;
        if authorization.approval_requirement() != AiApprovalRule::None {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }
}
