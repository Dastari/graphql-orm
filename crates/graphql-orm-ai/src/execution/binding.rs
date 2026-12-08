use crate::sha256::valid_sha256;
use crate::{
    AiToolAuthorizationDecision, AiToolDescriptor, AiToolId, AiToolOperationKind,
    GraphqlOperationContract, ToolExecutionError,
};

#[cfg(doc)]
use super::AuthenticatedToolBridge;
use super::{AiToolExecutionProvenance, ToolGraphqlRequest};

/// Crate-authored identity of the exact registered tool contract reaching an
/// authenticated GraphQL execution boundary.
///
/// This value is constructed only after the caller has selected the exact
/// registered descriptor. Generated-query bindings additionally require the
/// runtime's successful capability compilation and target-policy admission.
/// It is not user authority, resolver authority, or a substitute for the
/// current-principal policy decision performed by [`AuthenticatedToolBridge`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AiRegisteredToolExecutionBinding {
    kind: AiRegisteredToolExecutionKind,
    tool_id: AiToolId,
    tool_fingerprint: String,
    operation_kind: AiToolOperationKind,
    generated_capability_fingerprint: Option<String>,
    operation_contract: GraphqlOperationContract,
    provenance: Option<AiToolExecutionProvenance>,
}

/// Closed origin of a crate-authored registered tool execution binding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiRegisteredToolExecutionKind {
    /// Exact static descriptor admitted through ordinary host tool policy.
    StaticOperation,
    /// Exact generated query capability admitted by active target policy.
    GeneratedQuery,
    /// Exact generated mutation capability. Remote delegated execution admits
    /// it only when the host explicitly enables registered mutations.
    GeneratedMutation,
}

impl AiRegisteredToolExecutionBinding {
    /// Attests a trusted refusal before admission, dispatch or any application effect.
    ///
    /// The execution owner must first establish those facts for this exact
    /// request, including any earlier attempt under its idempotency key. Remote
    /// hosts must authenticate the owner's evidence; arbitrary GraphQL errors,
    /// HTTP status, missing rows and timeouts are not evidence. The runtime
    /// independently binds adoption to this contract, full request and durable
    /// provenance. This assertion grants no execution or disclosure authority.
    ///
    /// # Errors
    /// Returns a safe error when the request differs from this registered binding.
    pub fn reject_before_execution(
        &self,
        request: &ToolGraphqlRequest,
        reason: crate::ToolPreExecutionRejectionReason,
    ) -> Result<crate::ToolPreExecutionRejection, ToolExecutionError> {
        if !self.matches_request(request) {
            return Err(ToolExecutionError::StaleContract);
        }
        crate::execution_rejection::attest(
            self.tool_fingerprint(),
            self.provenance(),
            request,
            reason,
        )
    }

    pub(super) fn with_current_authorization(
        mut self,
        decision: &AiToolAuthorizationDecision,
    ) -> Self {
        if let Some(provenance) = self.provenance.as_mut() {
            provenance.set_current_authorization(decision);
        }
        self
    }

    /// Returns whether the execution came from the static descriptor path or
    /// the generated-query capability path.
    pub const fn kind(&self) -> AiRegisteredToolExecutionKind {
        self.kind
    }

    /// Returns the exact registered static tool or generated capability ID.
    pub const fn tool_id(&self) -> &AiToolId {
        &self.tool_id
    }

    /// Returns the exact compiled descriptor fingerprint used for current host
    /// policy and ordinary resolver execution.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }

    /// Returns the exact GraphQL operation kind.
    pub const fn operation_kind(&self) -> AiToolOperationKind {
        self.operation_kind
    }

    /// Returns the provider-visible registered generated-query capability
    /// fingerprint, or `None` for a static descriptor.
    pub fn generated_capability_fingerprint(&self) -> Option<&str> {
        self.generated_capability_fingerprint.as_deref()
    }

    /// Trusted durable lifecycle provenance, when execution originated there.
    pub fn provenance(&self) -> Option<&AiToolExecutionProvenance> {
        self.provenance.as_ref()
    }

    pub(crate) fn with_provenance(
        mut self,
        provenance: AiToolExecutionProvenance,
        request: &ToolGraphqlRequest,
    ) -> Result<Self, ToolExecutionError> {
        if !provenance.matches_request(&self.tool_fingerprint, request) {
            return Err(ToolExecutionError::StaleContract);
        }
        self.provenance = Some(provenance);
        Ok(self)
    }

    pub(crate) fn matches_request(&self, request: &ToolGraphqlRequest) -> bool {
        self.provenance
            .as_ref()
            .is_none_or(|provenance| provenance.matches_request(&self.tool_fingerprint, request))
            && self.operation_contract == request.contract
            && request.operation_name == self.operation_contract.operation_name
            && crate::stable_graphql_document_hash(&request.document)
                == self.operation_contract.document_hash
    }

    pub(crate) fn static_operation(
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<Self, ToolExecutionError> {
        validate_descriptor_request_binding(descriptor, request)?;
        Ok(Self {
            kind: AiRegisteredToolExecutionKind::StaticOperation,
            tool_id: descriptor.id.clone(),
            tool_fingerprint: descriptor.fingerprint.clone(),
            operation_kind: descriptor.operation_kind,
            generated_capability_fingerprint: None,
            operation_contract: request.contract.clone(),
            provenance: None,
        })
    }

    pub(crate) fn generated_query(
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<Self, ToolExecutionError> {
        validate_descriptor_request_binding(descriptor, request)?;
        let semantic = request
            .contract
            .semantic_operation()
            .ok_or(ToolExecutionError::StaleContract)?;
        if descriptor.id != *capability_id
            || descriptor.operation_kind != AiToolOperationKind::Query
            || semantic.kind().graphql_orm_kind()
                != graphql_orm::graphql::orm::GraphqlOperationKind::Query
            || !valid_sha256(capability_fingerprint)
        {
            return Err(ToolExecutionError::StaleContract);
        }
        Ok(Self {
            kind: AiRegisteredToolExecutionKind::GeneratedQuery,
            tool_id: capability_id.clone(),
            tool_fingerprint: descriptor.fingerprint.clone(),
            operation_kind: AiToolOperationKind::Query,
            generated_capability_fingerprint: Some(capability_fingerprint.to_owned()),
            operation_contract: request.contract.clone(),
            provenance: None,
        })
    }

    pub(crate) fn generated_mutation(
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<Self, ToolExecutionError> {
        validate_descriptor_request_binding(descriptor, request)?;
        let semantic = request
            .contract
            .semantic_operation()
            .ok_or(ToolExecutionError::StaleContract)?;
        if descriptor.id != *capability_id
            || descriptor.operation_kind != AiToolOperationKind::Mutation
            || semantic.kind().graphql_orm_kind()
                != graphql_orm::graphql::orm::GraphqlOperationKind::Mutation
            || !valid_sha256(capability_fingerprint)
        {
            return Err(ToolExecutionError::StaleContract);
        }
        Ok(Self {
            kind: AiRegisteredToolExecutionKind::GeneratedMutation,
            tool_id: capability_id.clone(),
            tool_fingerprint: descriptor.fingerprint.clone(),
            operation_kind: AiToolOperationKind::Mutation,
            generated_capability_fingerprint: Some(capability_fingerprint.to_owned()),
            operation_contract: request.contract.clone(),
            provenance: None,
        })
    }
}

fn validate_descriptor_request_binding(
    descriptor: &AiToolDescriptor,
    request: &ToolGraphqlRequest,
) -> Result<(), ToolExecutionError> {
    if !descriptor.has_valid_fingerprint()
        || descriptor.operation_kind == AiToolOperationKind::Internal
        || descriptor.document != request.document
        || descriptor.graphql_contract.as_ref() != Some(&request.contract)
        || descriptor.result_projection != request.contract.result_projection_fingerprint
        || request.operation_name != request.contract.operation_name
    {
        return Err(ToolExecutionError::StaleContract);
    }
    Ok(())
}
