//! Registered application tool, generated query capability, and compiled subscription execution.

use agql_auth::PrincipalReference;

use super::approval_binding::{
    approved_static_request_matches, effective_approval_requirement,
    is_automatic_application_mutation, is_supervised_one_shot_mutation,
};
use super::{AiRuntime, AiToolExecutionResult, AiToolPreauthorization};
use crate::{
    AiApprovalBinding, AiApprovalRule, AiError, AiRegisteredToolExecutionBinding,
    AiToolAuthorizationDecision, AiToolDescriptor, AiToolId, AiToolOperationDomain,
    AiToolOperationKind, ConsumedAiApproval, GraphqlInvocationContext, ToolExecutionError,
    ToolGraphqlRequest, ToolGraphqlResponse,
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

    pub(crate) async fn preauthorize_compiled_subscription(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<AiToolPreauthorization, AiError> {
        if !self.start_gate.is_ready()
            || !self
                .generated_graphql_target_policy
                .allows_subscription(descriptor)
            || descriptor.maturity > self.maximum_tool_maturity
            || descriptor.graphql_contract.as_ref() != Some(&request.contract)
        {
            return Err(AiError::Forbidden);
        }
        let (principal, authorization) = self
            .tool_bridge
            .preauthorize(principal_reference, descriptor, request)
            .await
            .map_err(|_| AiError::Forbidden)?;
        Ok(AiToolPreauthorization {
            principal,
            approval_requirement: effective_approval_requirement(descriptor, &authorization),
            tool_fingerprint: descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version,
            authorization_state_digest: authorization.authorization_state_digest,
        })
    }

    pub(crate) fn validate_compiled_subscription_event(
        &self,
        descriptor: &AiToolDescriptor,
        disclosure_schema: &crate::AiDisclosureSchema,
        response: ToolGraphqlResponse,
        authorization: &AiToolPreauthorization,
    ) -> Result<AiToolExecutionResult, AiError> {
        if !self
            .generated_graphql_target_policy
            .allows_subscription(descriptor)
            || descriptor.maturity > self.maximum_tool_maturity
            || authorization.tool_fingerprint != descriptor.fingerprint
            || response.error_codes.len() > 32
            || response.error_codes.iter().any(|code| {
                code.is_empty()
                    || code.len() > 100
                    || !code.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
            || response
                .application_audit_ref
                .as_ref()
                .is_some_and(|reference| {
                    reference.is_empty()
                        || reference.len() > 1_024
                        || !reference.bytes().all(|byte| byte.is_ascii_graphic())
                })
        {
            return Err(AiError::ToolExecutionFailed);
        }
        let response_bytes = serde_json::to_vec(&response.data)
            .map_err(|_| AiError::ToolExecutionFailed)?
            .len() as u64;
        if response_bytes > descriptor.maximum_result_bytes {
            return Err(AiError::ResultBudgetExceeded);
        }
        let mut disclosure = disclosure_schema
            .evaluate_graphql_with_record_limit(&response.data, descriptor.maximum_result_records)
            .map_err(Self::map_disclosure_error)?;
        if let Some(media) = &descriptor.result_media {
            disclosure.maximum_classification = disclosure
                .maximum_classification
                .max(media.classification());
        }
        Ok(AiToolExecutionResult {
            response,
            disclosure,
            tool_fingerprint: descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version.clone(),
            authorization_state_digest: authorization.authorization_state_digest.clone(),
        })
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

    pub(super) fn finish_tool_execution(
        &self,
        descriptor: &AiToolDescriptor,
        disclosure_schema: &crate::AiDisclosureSchema,
        response: ToolGraphqlResponse,
        authorization: AiToolAuthorizationDecision,
    ) -> Result<AiToolExecutionResult, AiError> {
        if response.error_codes.len() > 32
            || response.error_codes.iter().any(|code| {
                code.is_empty()
                    || code.len() > 100
                    || !code.bytes().all(|byte| {
                        byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_'
                    })
            })
            || response
                .application_audit_ref
                .as_ref()
                .is_some_and(|reference| {
                    reference.is_empty()
                        || reference.len() > 1_024
                        || !reference.bytes().all(|byte| byte.is_ascii_graphic())
                })
        {
            return Err(AiError::ToolExecutionFailed);
        }
        let response_bytes = serde_json::to_vec(&response.data)
            .map_err(|_| AiError::ToolExecutionFailed)?
            .len() as u64;
        if response_bytes > descriptor.maximum_result_bytes {
            return Err(AiError::ResultBudgetExceeded);
        }
        let mut disclosure = disclosure_schema
            .evaluate_graphql_with_record_limit(&response.data, descriptor.maximum_result_records)
            .map_err(Self::map_disclosure_error)?;
        if let Some(media) = &descriptor.result_media {
            disclosure.maximum_classification = disclosure
                .maximum_classification
                .max(media.classification());
        }
        Ok(AiToolExecutionResult {
            response,
            disclosure,
            tool_fingerprint: descriptor.fingerprint.clone(),
            policy_version: authorization.policy_version,
            authorization_state_digest: authorization.authorization_state_digest,
        })
    }

    fn map_disclosure_error(error: crate::AiDisclosureError) -> AiError {
        match error {
            crate::AiDisclosureError::ListLimitExceeded
            | crate::AiDisclosureError::RecordLimitExceeded => AiError::ResultBudgetExceeded,
            _ => AiError::ToolExecutionFailed,
        }
    }

    pub(super) fn map_tool_execution_error(error: ToolExecutionError) -> AiError {
        match error {
            ToolExecutionError::RejectedBeforeExecution(proof) => {
                AiError::ToolRejectedBeforeExecution(proof)
            }
            ToolExecutionError::Reauthorization => AiError::ReauthorizationFailed,
            ToolExecutionError::Authorization => AiError::Forbidden,
            ToolExecutionError::ResultBudgetExceeded => AiError::ResultBudgetExceeded,
            _ => AiError::ToolExecutionFailed,
        }
    }
}
