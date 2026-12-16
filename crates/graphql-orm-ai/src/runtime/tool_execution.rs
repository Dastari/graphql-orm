//! Static application tool authorization, execution, and shared result validation.

use agql_auth::PrincipalReference;

use crate::{
    AiApprovalBinding, AiApprovalRule, AiError, AiRegisteredToolExecutionBinding,
    AiToolAuthorizationDecision, AiToolDescriptor, AiToolId, AiToolOperationDomain,
    AiToolOperationKind, ConsumedAiApproval, ToolExecutionError, ToolGraphqlRequest,
    ToolGraphqlResponse, ToolMaturity,
};

use super::types::{AiRuntime, AiToolExecutionResult, AiToolPreauthorization};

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
    /// maturity are stale, current-principal resolution reports an outage
    /// ([`AiError::ToolAuthorityUnavailable`]) or refusal
    /// ([`AiError::ReauthorizationFailed`]), current tool policy denies,
    /// resolver execution fails, output limits are exceeded, or static
    /// disclosure validation fails.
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
    /// stale or above the deployment maturity cap, arguments are invalid,
    /// current-principal resolution reports an outage
    /// ([`AiError::ToolAuthorityUnavailable`]) or refusal
    /// ([`AiError::ReauthorizationFailed`]), or current host tool policy
    /// denies the request.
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
    /// non-one-shot descriptor, current-principal outage
    /// ([`AiError::ToolAuthorityUnavailable`]) or refusal
    /// ([`AiError::ReauthorizationFailed`]), changed current policy/authorization
    /// state, resolver ambiguity, output-limit violations, or static disclosure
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

    pub(super) fn map_disclosure_error(error: crate::AiDisclosureError) -> AiError {
        match error {
            crate::AiDisclosureError::ListLimitExceeded
            | crate::AiDisclosureError::RecordLimitExceeded => AiError::ResultBudgetExceeded,
            _ => AiError::ToolExecutionFailed,
        }
    }

    pub(crate) fn map_tool_execution_error(error: ToolExecutionError) -> AiError {
        match error {
            ToolExecutionError::RejectedBeforeExecution(proof) => {
                AiError::ToolRejectedBeforeExecution(proof)
            }
            ToolExecutionError::Reauthorization => AiError::ReauthorizationFailed,
            ToolExecutionError::Authorization => AiError::Forbidden,
            // No answer is an outage, not a refusal. The bridge already turned
            // a post-transport claim for a mutation into an uncertain failure.
            ToolExecutionError::AuthorityUnavailable => AiError::ToolAuthorityUnavailable,
            ToolExecutionError::ResultBudgetExceeded => AiError::ResultBudgetExceeded,
            _ => AiError::ToolExecutionFailed,
        }
    }
}

pub(super) fn effective_approval_requirement(
    descriptor: &AiToolDescriptor,
    authorization: &AiToolAuthorizationDecision,
) -> AiApprovalRule {
    if descriptor.approval == AiApprovalRule::None {
        authorization.approval_requirement()
    } else {
        descriptor.approval
    }
}

pub(super) fn approved_static_request_matches(
    principal_reference: &PrincipalReference,
    request: &ToolGraphqlRequest,
    binding: &AiApprovalBinding,
) -> bool {
    approved_request_binding_matches(principal_reference, request, binding)
        && crate::tools::canonical_json_digest(&request.variables) == binding.argument_hash
}

pub(super) fn approved_request_binding_matches(
    principal_reference: &PrincipalReference,
    request: &ToolGraphqlRequest,
    binding: &AiApprovalBinding,
) -> bool {
    request.invocation.tool_call_id == binding.tool_call_id
        && request.invocation.scope == binding.scope
        && request.invocation.delegation_reference == binding.delegation_reference
        && principal_reference.actor_subject == binding.delegated_actor_subject
        && AiApprovalBinding::principal_fingerprint(principal_reference)
            == binding.principal_reference_fingerprint
}

pub(crate) fn is_automatic_application_mutation(descriptor: &AiToolDescriptor) -> bool {
    descriptor.operation_kind == AiToolOperationKind::Mutation
        && descriptor.operation_domain == AiToolOperationDomain::Application
        && descriptor.maturity == ToolMaturity::AutonomousWrite
        && descriptor.approval == AiApprovalRule::None
        && matches!(
            descriptor.risk,
            crate::AiToolRisk::LowRiskWrite | crate::AiToolRisk::NonIdempotentWrite
        )
}

fn is_supervised_one_shot_mutation(descriptor: &AiToolDescriptor) -> bool {
    descriptor.operation_kind == crate::AiToolOperationKind::Mutation
        && descriptor.operation_domain == crate::AiToolOperationDomain::Application
        && descriptor.maturity == ToolMaturity::SupervisedWrite
        && descriptor.approval == AiApprovalRule::OneShot
        && matches!(
            descriptor.risk,
            crate::AiToolRisk::LowRiskWrite
                | crate::AiToolRisk::NonIdempotentWrite
                | crate::AiToolRisk::HighImpact
        )
}

#[cfg(test)]
mod authority_unavailable_tests {
    use super::*;

    #[test]
    fn authority_outage_maps_to_a_retryable_error_never_a_denial() {
        let error = AiRuntime::map_tool_execution_error(ToolExecutionError::AuthorityUnavailable);
        assert!(matches!(error, AiError::ToolAuthorityUnavailable));
        assert!(!matches!(
            error,
            AiError::Forbidden | AiError::ToolExecutionFailed
        ));
        let code = crate::classify_safe_application_tool_error(&error)
            .expect("an authority outage is model-visible");
        assert_eq!(
            code,
            crate::AiApplicationToolFailureCode::TemporarilyUnavailable
        );
        assert!(code.retryable());
        assert_ne!(
            Some(code),
            crate::classify_safe_application_tool_error(&AiError::Forbidden)
        );
        assert_ne!(
            Some(code),
            crate::classify_safe_application_tool_error(&AiError::ToolExecutionFailed)
        );
        // A completed refusal is unchanged.
        assert!(matches!(
            AiRuntime::map_tool_execution_error(ToolExecutionError::Authorization),
            AiError::Forbidden
        ));
    }
}
