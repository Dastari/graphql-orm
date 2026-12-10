//! Approved one-shot application mutation execution.

use agql_auth::PrincipalReference;

use super::super::approval_binding::{
    approved_static_request_matches, is_automatic_application_mutation,
    is_supervised_one_shot_mutation,
};
use super::super::{AiRuntime, AiToolExecutionResult};
use crate::{
    AiApprovalBinding, AiApprovalRule, AiError, AiRegisteredToolExecutionBinding, AiToolId,
    ConsumedAiApproval, ToolGraphqlRequest,
};

impl AiRuntime {
    /// Executes one exact application mutation after atomic consumption of its
    /// complete one-shot approval envelope. An originally automatic descriptor
    /// is accepted only while fresh host policy still requires one-shot approval.
    ///
    /// The bridge rehydrates and authorizes again, compares the newly computed
    /// policy version and authorization-state digest before invoking the
    /// resolver, then applies the same bounded static disclosure validation as
    /// an ordinary tool result. Approval never substitutes for the resolver's
    /// normal row/field/domain authorization.
    ///
    /// # Errors
    ///
    /// Fails closed for a stale consumption/binding, a non-supervised or
    /// non-one-shot descriptor, changed current policy/authorization state,
    /// resolver ambiguity, output-limit violations, or static disclosure
    /// failure.
    pub async fn execute_approved_tool(
        &self,
        principal_reference: &PrincipalReference,
        tool_id: &AiToolId,
        request: ToolGraphqlRequest,
        approval: &ConsumedAiApproval,
        binding: &AiApprovalBinding,
    ) -> Result<AiToolExecutionResult, AiError> {
        self.execute_approved_tool_with_provenance(
            principal_reference,
            tool_id,
            request,
            approval,
            binding,
            None,
        )
        .await
    }

    pub(crate) async fn execute_approved_tool_with_provenance(
        &self,
        principal_reference: &PrincipalReference,
        tool_id: &AiToolId,
        request: ToolGraphqlRequest,
        approval: &ConsumedAiApproval,
        binding: &AiApprovalBinding,
        provenance: Option<crate::AiToolExecutionProvenance>,
    ) -> Result<AiToolExecutionResult, AiError> {
        if !self.start_gate.is_ready()
            || approval.binding_hash() != binding.stable_hash()
            || approval.approval_id().0.is_nil()
        {
            return Err(AiError::Forbidden);
        }
        let (descriptor, disclosure_schema) = self.tool_catalog.validate_execution_request(
            tool_id,
            &request,
            self.maximum_tool_maturity,
        )?;
        let escalated_automatic = is_automatic_application_mutation(descriptor);
        if !(is_supervised_one_shot_mutation(descriptor) || escalated_automatic)
            || descriptor.fingerprint != binding.tool_fingerprint
            || descriptor.graphql_contract.as_ref() != Some(&binding.operation)
            || !approved_static_request_matches(principal_reference, &request, binding)
        {
            return Err(AiError::Forbidden);
        }
        let mut registered =
            AiRegisteredToolExecutionBinding::static_operation(descriptor, &request)
                .map_err(Self::map_tool_execution_error)?;
        if let Some(provenance) = provenance {
            let provenance = provenance
                .with_consumed_approval(approval, binding)
                .map_err(Self::map_tool_execution_error)?;
            registered = registered
                .with_provenance(provenance, &request)
                .map_err(Self::map_tool_execution_error)?;
        }
        approval.claim_execution()?;
        let (response, authorization) = self
            .tool_bridge
            .execute_registered_bound_requiring(
                principal_reference,
                descriptor,
                request,
                registered,
                &binding.policy_version,
                &binding.authorization_state_digest,
                escalated_automatic.then_some(AiApprovalRule::OneShot),
                None,
            )
            .await
            .map_err(Self::map_tool_execution_error)?;
        self.finish_tool_execution(descriptor, disclosure_schema, response, authorization)
    }
}
