use agql_auth::ResolvedPrincipal;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use time::OffsetDateTime;

use crate::{
    AiRegisteredToolExecutionBinding, AiRunId, AiScope, AiToolCallId, GraphqlExecutionTarget,
    GraphqlExecutionTargetClass, GraphqlExecutionTargetId, ToolExecutionError, ToolGraphqlRequest,
};

use super::capability::AiRemoteGraphqlCapabilityBinding;
use super::policy::AiRemoteGraphqlOperationPolicy;
use super::validation::{canonical_json_hash, stable_text_hash, valid_reference};

/// Redacted exact authority request for one server-authored private GraphQL
/// operation.
///
/// This value contains no bearer credential, user token, role list, or scope
/// snapshot. It binds the freshly resolved actor to one logical target,
/// operation contract, canonical variable hash, scope, run/tool call, audit
/// chain, and expiry. It is an issuer request, not proof that a returned token
/// actually contains equivalent claims; the trusted deployment issuer and
/// transport remain responsible for that enforcement.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRemoteGraphqlDelegationRequest {
    capability_binding: AiRemoteGraphqlCapabilityBinding,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provenance: Option<crate::AiToolExecutionProvenance>,
    target_id: GraphqlExecutionTargetId,
    target_class: GraphqlExecutionTargetClass,
    audience: String,
    resource_type: String,
    resource_id: String,
    schema_fingerprint: String,
    operation_name: String,
    operation_document_hash: String,
    result_projection_fingerprint: String,
    disclosure_schema_fingerprint: String,
    argument_hash: String,
    principal_subject: String,
    actor_subject: Option<String>,
    scope: AiScope,
    run_id: AiRunId,
    tool_call_id: AiToolCallId,
    correlation_id: String,
    causation_id: String,
    delegation_reference: Option<String>,
    idempotency_key_hash: Option<String>,
    expires_at: OffsetDateTime,
}

impl AiRemoteGraphqlDelegationRequest {
    /// Attests an authenticated execution-owner refusal for this exact request.
    ///
    /// The trusted transport must independently verify the owner's no-admission,
    /// no-dispatch and no-effect evidence, including prior idempotent attempts.
    /// Arbitrary extensions, HTTP status, timeout or missing rows are insufficient.
    /// This helper checks correlation and hashes; it does not authenticate the
    /// remote evidence or bypass resolver, disclosure, approval or egress policy.
    ///
    /// # Errors
    /// Returns a safe error if any operation or invocation binding has changed.
    pub fn reject_before_execution(
        &self,
        request: &ToolGraphqlRequest,
        reason: crate::ToolPreExecutionRejectionReason,
    ) -> Result<crate::ToolPreExecutionRejection, ToolExecutionError> {
        if self.target_id != request.contract.target_id
            || self.schema_fingerprint != request.contract.schema_fingerprint
            || self.operation_name != request.operation_name
            || request.operation_name != request.contract.operation_name
            || self.operation_document_hash
                != crate::stable_graphql_document_hash(&request.document)
            || self.operation_document_hash != request.contract.document_hash
            || self.result_projection_fingerprint != request.contract.result_projection_fingerprint
            || self.disclosure_schema_fingerprint != request.contract.disclosure_schema_fingerprint
            || self.argument_hash != canonical_json_hash(&request.variables)?
            || self.scope != request.invocation.scope
            || self.run_id != request.invocation.run_id
            || self.tool_call_id != request.invocation.tool_call_id
            || self.correlation_id != request.invocation.correlation_id
            || self.causation_id != request.invocation.causation_id
            || self.delegation_reference != request.invocation.delegation_reference
            || self.idempotency_key_hash
                != request
                    .invocation
                    .idempotency_key
                    .as_deref()
                    .map(stable_text_hash)
        {
            return Err(ToolExecutionError::StaleContract);
        }
        crate::execution_rejection::attest(
            self.capability_binding.compiled_tool_fingerprint(),
            self.provenance(),
            request,
            reason,
        )
    }
    /// Crate-authored durable tool origin, absent for direct bridge calls.
    /// It does not grant authority or replace current issuer/resolver policy.
    pub fn provenance(&self) -> Option<&crate::AiToolExecutionProvenance> {
        self.provenance.as_ref()
    }

    /// Exact crate-authored static or generated capability identity.
    pub const fn capability_binding(&self) -> &AiRemoteGraphqlCapabilityBinding {
        &self.capability_binding
    }

    /// Logical deployment target. No URL is included.
    pub fn target_id(&self) -> &GraphqlExecutionTargetId {
        &self.target_id
    }

    /// Private routed/direct trust class requested from the issuer.
    pub const fn target_class(&self) -> GraphqlExecutionTargetClass {
        self.target_class
    }

    /// Required delegated credential audience.
    pub fn audience(&self) -> &str {
        &self.audience
    }

    /// Required resource type.
    pub fn resource_type(&self) -> &str {
        &self.resource_type
    }

    /// Required resource identifier.
    pub fn resource_id(&self) -> &str {
        &self.resource_id
    }

    /// Fresh resolved principal subject represented by the delegated call.
    pub fn principal_subject(&self) -> &str {
        &self.principal_subject
    }

    /// Original actor subject for on-behalf-of work, when present.
    pub fn actor_subject(&self) -> Option<&str> {
        self.actor_subject.as_deref()
    }

    /// Exact application scope of the invocation.
    pub const fn scope(&self) -> &AiScope {
        &self.scope
    }

    /// Exact registered operation name.
    pub fn operation_name(&self) -> &str {
        &self.operation_name
    }

    /// Exact server-authored operation document hash.
    pub fn operation_document_hash(&self) -> &str {
        &self.operation_document_hash
    }

    /// Exact reviewed target schema fingerprint.
    pub fn schema_fingerprint(&self) -> &str {
        &self.schema_fingerprint
    }

    /// Exact reviewed result-projection fingerprint.
    pub fn result_projection_fingerprint(&self) -> &str {
        &self.result_projection_fingerprint
    }

    /// Exact reviewed static disclosure-schema fingerprint.
    pub fn disclosure_schema_fingerprint(&self) -> &str {
        &self.disclosure_schema_fingerprint
    }

    /// Canonical hash of the exact operation variables.
    pub fn argument_hash(&self) -> &str {
        &self.argument_hash
    }

    /// Run causing the delegated invocation.
    pub const fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Tool call causing the delegated invocation.
    pub const fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// Correlation identifier propagated into ordinary application audit.
    pub fn correlation_id(&self) -> &str {
        &self.correlation_id
    }

    /// Causation identifier propagated into ordinary application audit.
    pub fn causation_id(&self) -> &str {
        &self.causation_id
    }

    /// Safe delegation/grant reference, when the invocation has one.
    pub fn delegation_reference(&self) -> Option<&str> {
        self.delegation_reference.as_deref()
    }

    /// Hash of the invocation idempotency key, when present.
    ///
    /// The original idempotency value is deliberately not disclosed to the
    /// issuer request or its serialized audit form.
    pub fn idempotency_key_hash(&self) -> Option<&str> {
        self.idempotency_key_hash.as_deref()
    }

    /// Exclusive delegated-authority expiry.
    pub const fn expires_at(&self) -> OffsetDateTime {
        self.expires_at
    }

    /// Stable redacted hash suitable for issuer/transport audit correlation.
    pub fn stable_hash(&self) -> String {
        let encoded = serde_json::to_vec(self)
            .expect("AiRemoteGraphqlDelegationRequest contains serializable values");
        hex::encode(Sha256::digest(encoded))
    }

    pub(super) fn build(
        principal: &ResolvedPrincipal,
        target: &GraphqlExecutionTarget,
        registered: &AiRegisteredToolExecutionBinding,
        request: &ToolGraphqlRequest,
        expires_at: OffsetDateTime,
        policy: AiRemoteGraphqlOperationPolicy,
    ) -> Result<Self, ToolExecutionError> {
        target.validate()?;
        if !matches!(
            target.class,
            GraphqlExecutionTargetClass::PrivateRouted | GraphqlExecutionTargetClass::PrivateDirect
        ) || request.contract.target_id != target.id
            || request.contract.schema_fingerprint != target.schema_fingerprint
            || request.contract.document_hash != stable_text_hash(&request.document)
            || request.operation_name != request.contract.operation_name
            || crate::control_plane::document_invokes_control_plane(&request.document)
            || request.invocation.scope.kind.trim().is_empty()
            || request.invocation.scope.id.trim().is_empty()
            || !valid_reference(&request.invocation.correlation_id)
            || !valid_reference(&request.invocation.causation_id)
            || request
                .invocation
                .delegation_reference
                .as_deref()
                .is_some_and(|value| !valid_reference(value))
            || request
                .invocation
                .idempotency_key
                .as_deref()
                .is_some_and(|value| !valid_reference(value))
            || !valid_reference(principal.principal().subject())
            || principal
                .reference()
                .actor_subject
                .as_deref()
                .is_some_and(|value| !valid_reference(value))
        {
            return Err(ToolExecutionError::InvalidTarget);
        }
        let audience = target
            .audience
            .clone()
            .filter(|value| valid_reference(value))
            .ok_or(ToolExecutionError::InvalidTarget)?;
        let resource_type = target
            .resource_type
            .clone()
            .filter(|value| valid_reference(value))
            .ok_or(ToolExecutionError::InvalidTarget)?;
        let resource_id = target
            .resource_id
            .clone()
            .filter(|value| valid_reference(value))
            .ok_or(ToolExecutionError::InvalidTarget)?;
        let capability_binding =
            AiRemoteGraphqlCapabilityBinding::from_registered(registered, target, request, policy)?;
        Ok(Self {
            capability_binding,
            provenance: registered.provenance().cloned(),
            target_id: target.id.clone(),
            target_class: target.class,
            audience,
            resource_type,
            resource_id,
            schema_fingerprint: request.contract.schema_fingerprint.clone(),
            operation_name: request.contract.operation_name.clone(),
            operation_document_hash: request.contract.document_hash.clone(),
            result_projection_fingerprint: request.contract.result_projection_fingerprint.clone(),
            disclosure_schema_fingerprint: request.contract.disclosure_schema_fingerprint.clone(),
            argument_hash: canonical_json_hash(&request.variables)?,
            principal_subject: principal.principal().subject().to_owned(),
            actor_subject: principal.reference().actor_subject.clone(),
            scope: request.invocation.scope.clone(),
            run_id: request.invocation.run_id,
            tool_call_id: request.invocation.tool_call_id,
            correlation_id: request.invocation.correlation_id.clone(),
            causation_id: request.invocation.causation_id.clone(),
            delegation_reference: request.invocation.delegation_reference.clone(),
            idempotency_key_hash: request
                .invocation
                .idempotency_key
                .as_deref()
                .map(stable_text_hash),
            expires_at,
        })
    }

    pub(super) fn matches(
        &self,
        target: &GraphqlExecutionTarget,
        registered: &AiRegisteredToolExecutionBinding,
        request: &ToolGraphqlRequest,
        policy: AiRemoteGraphqlOperationPolicy,
    ) -> Result<bool, ToolExecutionError> {
        Ok(self.provenance.as_ref() == registered.provenance()
            && self.capability_binding
                == AiRemoteGraphqlCapabilityBinding::from_registered(
                    registered, target, request, policy,
                )?
            && self.target_id == target.id
            && self.target_class == target.class
            && target.audience.as_deref() == Some(self.audience.as_str())
            && target.resource_type.as_deref() == Some(self.resource_type.as_str())
            && target.resource_id.as_deref() == Some(self.resource_id.as_str())
            && self.schema_fingerprint == request.contract.schema_fingerprint
            && self.operation_name == request.contract.operation_name
            && self.operation_document_hash == request.contract.document_hash
            && self.result_projection_fingerprint == request.contract.result_projection_fingerprint
            && self.disclosure_schema_fingerprint == request.contract.disclosure_schema_fingerprint
            && self.argument_hash == canonical_json_hash(&request.variables)?
            && self.scope == request.invocation.scope
            && self.run_id == request.invocation.run_id
            && self.tool_call_id == request.invocation.tool_call_id
            && self.correlation_id == request.invocation.correlation_id
            && self.causation_id == request.invocation.causation_id
            && self.delegation_reference == request.invocation.delegation_reference
            && self.idempotency_key_hash
                == request
                    .invocation
                    .idempotency_key
                    .as_deref()
                    .map(stable_text_hash))
    }
}
