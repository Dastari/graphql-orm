//! Registered static application tool execution and preauthorization.

use agql_auth::PrincipalReference;

use super::super::approval_binding::{
    effective_approval_requirement, is_automatic_application_mutation,
};
use super::super::{AiRuntime, AiToolExecutionResult, AiToolPreauthorization};
use crate::{
    AiApprovalRule, AiError, AiRegisteredToolExecutionBinding, AiToolId, AiToolOperationKind,
    ToolGraphqlRequest,
};

impl AiRuntime {
    /// Executes an exact registered application tool through fresh host tool
    /// policy and the canonical current-principal request-context path.
    ///
    /// The returned result has passed the tool's static disclosure schema, but
    /// still requires a separate egress decision before external disclosure.
    ///
    /// # Errors
    ///
    /// Fails closed when the runtime is not ready, registration/arguments/
    /// maturity are stale, current tool policy denies, resolver execution
    /// fails, output limits are exceeded, or static disclosure validation
    /// fails.
    ///
    /// A mutation without approval must be explicitly classified as an automatic
    /// application write. Approval `None` alone never permits a mutation whose
    /// maturity or risk contradicts that classification.
    pub async fn execute_tool(
        &self,
        principal_reference: &PrincipalReference,
        tool_id: &AiToolId,
        request: ToolGraphqlRequest,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.execute_tool_with_provenance(principal_reference, tool_id, request, None)
            .await
    }

    pub(crate) async fn execute_tool_with_provenance(
        &self,
        principal_reference: &PrincipalReference,
        tool_id: &AiToolId,
        request: ToolGraphqlRequest,
        provenance: Option<crate::AiToolExecutionProvenance>,
    ) -> Result<AiToolExecutionResult, AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let (descriptor, disclosure_schema) = self.tool_catalog.validate_execution_request(
            tool_id,
            &request,
            self.maximum_tool_maturity,
        )?;
        if descriptor.approval != AiApprovalRule::None
            || (descriptor.operation_kind == AiToolOperationKind::Mutation
                && !is_automatic_application_mutation(descriptor))
        {
            return Err(AiError::Forbidden);
        }
        let mut registered =
            AiRegisteredToolExecutionBinding::static_operation(descriptor, &request)
                .map_err(Self::map_tool_execution_error)?;
        if let Some(provenance) = provenance {
            registered = registered
                .with_provenance(provenance, &request)
                .map_err(Self::map_tool_execution_error)?;
        }
        let (response, authorization) = self
            .tool_bridge
            .execute_with_binding(principal_reference, descriptor, request, registered)
            .await
            .map_err(Self::map_tool_execution_error)?;
        self.finish_tool_execution(descriptor, disclosure_schema, response, authorization)
    }

    /// Rehydrates and evaluates current host tool policy for an exact
    /// registered request without invoking its resolver.
    ///
    /// The returned proof is suitable for canonical approval binding only. It
    /// does not replace ordinary resolver authorization or one-shot approval.
    ///
    /// # Errors
    ///
    /// Fails closed when the runtime is not ready, the descriptor/request is
    /// stale or above the deployment maturity cap, arguments are invalid, or
    /// current host tool policy denies the request.
    pub async fn preauthorize_tool(
        &self,
        principal_reference: &PrincipalReference,
        tool_id: &AiToolId,
        request: &ToolGraphqlRequest,
    ) -> Result<AiToolPreauthorization, AiError> {
        if !self.start_gate.is_ready() {
            return Err(AiError::RuntimeNotReady);
        }
        let (descriptor, _) = self.tool_catalog.validate_execution_request(
            tool_id,
            request,
            self.maximum_tool_maturity,
        )?;
        let (principal, authorization) = self
            .tool_bridge
            .preauthorize(principal_reference, descriptor, request)
            .await
            .map_err(Self::map_tool_execution_error)?;
        Ok(AiToolPreauthorization {
            principal,
            approval_requirement: effective_approval_requirement(descriptor, &authorization),
            tool_fingerprint: descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version,
            authorization_state_digest: authorization.authorization_state_digest,
        })
    }
}
