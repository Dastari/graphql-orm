//! Shared validation, request/binding builders, hashing, and enum string mappers.

use agql_auth::PrincipalReferenceKind;
use sha2::{Digest, Sha256};
use uuid::Uuid;

use crate::persistence::AiSessionRecord;
use crate::sha256::valid_sha256;
use crate::{
    AiApprovalBinding, AiApprovalRule, AiCanonicalActionPreview, AiError, AiProviderCallResult,
    AiRunLease, AiScope, AiToolCallId, AiToolDescriptor, AiToolOperationDomain,
    AiToolOperationKind, AiToolRisk, ContentProtectionContext, DataClassification,
    GraphqlInvocationContext, ToolGraphqlRequest, ToolMaturity,
};

use super::application::OrmAiApplicationToolCallService;
use super::types::AiApplicationToolCallContext;

pub(super) fn validate_provider_binding(
    service: &OrmAiApplicationToolCallService,
    lease: &AiRunLease,
    result: &AiProviderCallResult,
    context: &AiApplicationToolCallContext,
) -> Result<(), AiError> {
    if !crate::orm_runtime_recovery::gate_admits_lease(service.runtime.start_gate(), lease)
        || result.session_id() != lease.session_id()
        || result.run_id() != lease.run_id()
        || result.attempt_id() != lease.attempt_id()
        || result.lease_generation() != lease.lease_generation()
        || (result.provider_response_id().is_none() && !result.uses_stateless_continuation())
        || context.provider_turn_index >= service.limits.maximum_provider_turns
        || context.tool_call_index >= service.limits.maximum_calls_per_turn
        || context.tool_call_index >= result.tool_calls().len()
    {
        return Err(AiError::Conflict);
    }
    Ok(())
}

pub(super) fn validate_approval_descriptor(
    descriptor: &AiToolDescriptor,
    fingerprint: &str,
) -> Result<(), AiError> {
    if descriptor.fingerprint == fingerprint
        && crate::runtime::is_automatic_application_mutation(descriptor)
    {
        Ok(())
    } else {
        validate_supervised_descriptor(descriptor, fingerprint)
    }
}

pub(super) fn validate_supervised_descriptor(
    descriptor: &AiToolDescriptor,
    expected_fingerprint: &str,
) -> Result<(), AiError> {
    if descriptor.fingerprint != expected_fingerprint
        || descriptor.operation_kind != AiToolOperationKind::Mutation
        || descriptor.operation_domain != AiToolOperationDomain::Application
        || descriptor.maturity != ToolMaturity::SupervisedWrite
        || descriptor.approval != AiApprovalRule::OneShot
        || !matches!(
            descriptor.risk,
            AiToolRisk::LowRiskWrite | AiToolRisk::NonIdempotentWrite | AiToolRisk::HighImpact
        )
    {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

pub(super) fn build_tool_request(
    lease: &AiRunLease,
    tool_call_id: AiToolCallId,
    descriptor: &AiToolDescriptor,
    variables: serde_json::Value,
    context: &AiApplicationToolCallContext,
    idempotency_key: Option<String>,
) -> Result<ToolGraphqlRequest, AiError> {
    let contract = descriptor
        .graphql_contract
        .clone()
        .ok_or(AiError::Forbidden)?;
    Ok(ToolGraphqlRequest {
        document: descriptor.document.clone(),
        operation_name: contract.operation_name.clone(),
        contract,
        variables,
        invocation: GraphqlInvocationContext {
            run_id: lease.run_id(),
            tool_call_id,
            scope: context.scope.clone(),
            correlation_id: context.correlation_id.clone(),
            causation_id: context.causation_id.clone(),
            delegation_reference: context.delegation_reference.clone(),
            idempotency_key,
        },
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_approval_binding(
    lease: &AiRunLease,
    tool_call_id: AiToolCallId,
    descriptor: &AiToolDescriptor,
    binding_fingerprint: &str,
    argument_hash: &str,
    scope: &AiScope,
    delegation_reference: Option<String>,
    preauthorization: &crate::AiToolPreauthorization,
    preview: &AiCanonicalActionPreview,
) -> Result<AiApprovalBinding, AiError> {
    if preauthorization.tool_fingerprint() != descriptor.fingerprint
        || !valid_sha256(binding_fingerprint)
    {
        return Err(AiError::Conflict);
    }
    let binding = AiApprovalBinding {
        tool_call_id,
        session_id: lease.session_id(),
        scope: scope.clone(),
        tool_fingerprint: binding_fingerprint.to_owned(),
        argument_hash: argument_hash.to_owned(),
        operation: descriptor
            .graphql_contract
            .clone()
            .ok_or(AiError::Forbidden)?,
        principal_reference_fingerprint: AiApprovalBinding::principal_fingerprint(
            lease.principal_reference(),
        ),
        delegated_actor_subject: lease.principal_reference().actor_subject.clone(),
        delegation_reference,
        policy_version: preauthorization.policy_version().to_owned(),
        authorization_state_digest: preauthorization.authorization_state_digest().to_owned(),
        resources: preview.targets.clone(),
        preview_hash: preview.stable_hash(),
    };
    binding.validate(preview)?;
    Ok(binding)
}

pub(super) fn validate_session_binding(
    session: &AiSessionRecord,
    lease: &AiRunLease,
    scope: &AiScope,
) -> Result<(), AiError> {
    let expected_kind = match &lease.principal_reference().kind {
        PrincipalReferenceKind::UserSession => "user".to_owned(),
        PrincipalReferenceKind::ApiToken { principal_kind } => {
            format!("api_token:{principal_kind}")
        }
    };
    if session.id != lease.session_id().0
        || session.state != "active"
        || session.deleted_at.is_some()
        || session.owner_principal_kind != expected_kind
        || session.owner_subject != lease.principal_reference().subject
        || session.scope_kind != scope.kind
        || session.scope_id != scope.id
        || session.tenant_id != scope.tenant_id
        || lease
            .principal_reference()
            .tenant_id
            .as_ref()
            .is_some_and(|tenant_id| scope.tenant_id.as_ref() != Some(tenant_id))
    {
        return Err(AiError::Forbidden);
    }
    Ok(())
}

pub(super) fn protection_context(
    entity: &str,
    row_id: Uuid,
    field: &str,
    scope: &AiScope,
) -> ContentProtectionContext {
    ContentProtectionContext {
        entity: entity.to_owned(),
        row_id: row_id.to_string(),
        field: field.to_owned(),
        scope: scope.clone(),
    }
}

pub(crate) fn provider_call_key(lease: &AiRunLease, provider_call_id: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(lease.run_id().0.as_bytes());
    hasher.update([0]);
    hasher.update(provider_call_id.as_bytes());
    hex::encode(hasher.finalize())
}

pub(crate) fn canonical_json_hash(value: &serde_json::Value) -> Result<String, AiError> {
    Ok(graphql_orm_ai_tool_profiles::canonical_json_hash(value))
}

pub(super) fn valid_audit_reference(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= 1_024
        && value.bytes().all(|byte| !byte.is_ascii_control())
}

pub(super) fn safe_failure_disclosure_fingerprint() -> String {
    hex::encode(Sha256::digest(
        b"graphql-orm-ai/application-tool-safe-failure/v1",
    ))
}

pub(super) const fn classification_value(value: DataClassification) -> &'static str {
    match value {
        DataClassification::Public => "public",
        DataClassification::Internal => "internal",
        DataClassification::Confidential => "confidential",
        DataClassification::Restricted => "restricted",
        DataClassification::Secret => "secret",
    }
}

pub(super) const fn risk_value(value: AiToolRisk) -> &'static str {
    match value {
        AiToolRisk::ReadOnly => "read_only",
        AiToolRisk::Proposal => "proposal",
        AiToolRisk::LowRiskWrite => "low_risk_write",
        AiToolRisk::NonIdempotentWrite => "non_idempotent_write",
        AiToolRisk::HighImpact => "high_impact",
        AiToolRisk::Secret => "secret",
    }
}
