//! Approval-binding matching and mutation classification predicates.

use agql_auth::PrincipalReference;
use graphql_orm::graphql::orm::AiMutationExecutionPolicy;

use super::AiPreparedGraphqlMutation;
use crate::{
    AiApprovalBinding, AiApprovalRule, AiToolAuthorizationDecision, AiToolDescriptor,
    AiToolOperationDomain, AiToolOperationKind, ConsumedAiApproval, ToolGraphqlRequest,
    ToolMaturity,
};

pub(super) fn approved_prepared_mutation_matches(
    principal_reference: &PrincipalReference,
    prepared: &AiPreparedGraphqlMutation,
    approval: &ConsumedAiApproval,
    binding: &AiApprovalBinding,
) -> bool {
    approved_request_binding_matches(principal_reference, &prepared.request, binding)
        && prepared.argument_hash() == binding.argument_hash
        && prepared.execution_policy == AiMutationExecutionPolicy::ApprovalRequired
        && approval.binding_hash() == binding.stable_hash()
        && !approval.approval_id().0.is_nil()
        && prepared.capability_fingerprint == binding.tool_fingerprint
        && prepared.descriptor.graphql_contract.as_ref() == Some(&binding.operation)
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

fn approved_request_binding_matches(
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

pub(super) fn is_supervised_one_shot_mutation(descriptor: &AiToolDescriptor) -> bool {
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
