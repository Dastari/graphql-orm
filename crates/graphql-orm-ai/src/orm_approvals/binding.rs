use agql_auth::AuthPrincipal;
use time::OffsetDateTime;

use crate::persistence::AiApprovalRecord;
use crate::{AiApprovalBinding, AiApprovalState, AiCanonicalActionPreview, AiError, AiScope};

pub(super) fn valid_safe_reference(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 1_024 && !value.chars().any(char::is_control)
}

pub(super) fn record_matches_binding(
    record: &AiApprovalRecord,
    binding: &AiApprovalBinding,
    preview: &AiCanonicalActionPreview,
) -> bool {
    record.tool_call_id == binding.tool_call_id.0
        && record.session_id == binding.session_id.0
        && record.principal_reference_fingerprint == binding.principal_reference_fingerprint
        && record.delegated_actor_subject == binding.delegated_actor_subject
        && record.delegation_reference == binding.delegation_reference
        && record.argument_hash == binding.argument_hash
        && record.tool_fingerprint == binding.tool_fingerprint
        && record.binding_hash == binding.stable_hash()
        && record.execution_target_id == binding.operation.target_id.as_str()
        && record.target_schema_fingerprint == binding.operation.schema_fingerprint
        && record.operation_name == binding.operation.operation_name
        && record.operation_document_hash == binding.operation.document_hash
        && record.result_projection_fingerprint == binding.operation.result_projection_fingerprint
        && record.disclosure_schema_fingerprint == binding.operation.disclosure_schema_fingerprint
        && record.policy_version == binding.policy_version
        && record.authorization_state_digest == binding.authorization_state_digest
        && record.action_preview_hash == preview.stable_hash()
        && record.action_preview_hash == binding.preview_hash
}

pub(super) fn canonical_resources(
    resources: &[crate::AiApprovalResourceBinding],
) -> Vec<crate::AiApprovalResourceBinding> {
    let mut resources = resources.to_vec();
    resources.sort();
    resources
}

pub(super) fn canonical_preview(preview: &AiCanonicalActionPreview) -> AiCanonicalActionPreview {
    let mut preview = preview.clone();
    preview.targets.sort();
    preview
}

pub(super) fn validate_binding_fields(binding: &AiApprovalBinding) -> Result<(), AiError> {
    let values = [
        binding.tool_fingerprint.as_str(),
        binding.argument_hash.as_str(),
        binding.operation.schema_fingerprint.as_str(),
        binding.operation.operation_name.as_str(),
        binding.operation.document_hash.as_str(),
        binding.operation.result_projection_fingerprint.as_str(),
        binding.operation.disclosure_schema_fingerprint.as_str(),
        binding.principal_reference_fingerprint.as_str(),
        binding.policy_version.as_str(),
        binding.authorization_state_digest.as_str(),
        binding.preview_hash.as_str(),
    ];
    if values
        .iter()
        .any(|value| value.is_empty() || value.len() > 1_024 || value.chars().any(char::is_control))
        || binding
            .delegation_reference
            .as_ref()
            .is_some_and(|value| value.is_empty() || value.len() > 1_024)
        || binding
            .delegated_actor_subject
            .as_ref()
            .is_some_and(|value| value.is_empty() || value.len() > 512)
        || !binding.operation.generated_operation_shape_is_valid()
    {
        return Err(AiError::InvalidConfiguration(
            "approval binding contains invalid fields".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn parse_state(state: &str) -> Result<AiApprovalState, AiError> {
    match state {
        "pending" => Ok(AiApprovalState::Pending),
        "approved" => Ok(AiApprovalState::Approved),
        "resume_claimed" => Ok(AiApprovalState::ResumeClaimed),
        "denied" => Ok(AiApprovalState::Denied),
        "expired" => Ok(AiApprovalState::Expired),
        "revoked" => Ok(AiApprovalState::Revoked),
        "consumed" => Ok(AiApprovalState::Consumed),
        _ => Err(AiError::PersistenceFailed),
    }
}

/// Crate-level tenant predicate for approval and proposal lookups and for every
/// summary projection.
///
/// A principal whose token carries a tenant claim may reach only records whose
/// session scope names that exact tenant, whatever the host access policy
/// decides. A principal without a tenant claim, such as an API token, is left
/// to the host policy alone. This is the same rule the pricing and usage
/// services apply to their scopes.
pub(crate) fn principal_tenant_permits(principal: &AuthPrincipal, scope: &AiScope) -> bool {
    principal
        .tenant_id()
        .is_none_or(|tenant_id| scope.tenant_id.as_deref() == Some(tenant_id))
}

pub(super) fn canonical_second(value: OffsetDateTime) -> OffsetDateTime {
    OffsetDateTime::from_unix_timestamp(value.unix_timestamp())
        .expect("an existing OffsetDateTime timestamp remains representable")
}

pub(crate) fn map_protection(error: crate::ContentProtectionError) -> AiError {
    crate::content_protection::map_orm_protection_error("approval", error)
}
