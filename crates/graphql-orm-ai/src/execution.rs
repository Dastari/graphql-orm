//! Authenticated application GraphQL execution contracts.

use crate::AiError;
use crate::sha256::valid_sha256;
use std::any::Any;
use std::collections::BTreeMap;
use std::sync::Arc;

use agql_auth::{CurrentPrincipalResolver, PrincipalReference, ResolvedPrincipal};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::{
    AiApprovalRule, AiRunId, AiScope, AiToolAuthorizationDecision, AiToolAuthorizationPolicy,
    AiToolCallId, AiToolDescriptor, AiToolId, AiToolOperationKind, GraphqlExecutionTargetId,
    GraphqlOperationContract, ToolExecutionError,
};

/// Deployment trust/routing class for authenticated GraphQL execution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GraphqlExecutionTargetClass {
    /// Finished schema executing in the current process.
    Local,
    /// Private routed/composed GraphQL endpoint.
    PrivateRouted,
    /// Private direct service endpoint, disabled unless explicitly registered.
    PrivateDirect,
}

/// Non-secret deployment registration for one logical GraphQL destination.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphqlExecutionTarget {
    /// Stable logical ID used by server-owned tool descriptors.
    pub id: GraphqlExecutionTargetId,
    /// Local/routed/direct trust class.
    pub class: GraphqlExecutionTargetClass,
    /// Credential audience required for a remote target.
    pub audience: Option<String>,
    /// Resource type required for a remote target.
    pub resource_type: Option<String>,
    /// Resource identifier required for a remote target.
    pub resource_id: Option<String>,
    /// Exact compiled or registry schema fingerprint.
    pub schema_fingerprint: String,
}

impl GraphqlExecutionTarget {
    /// Validates a logical target without accepting or exposing a URL.
    ///
    /// # Errors
    ///
    /// Returns [`ToolExecutionError::InvalidTarget`] when a schema
    /// fingerprint is absent or a remote target lacks audience/resource
    /// binding.
    pub fn validate(&self) -> Result<(), ToolExecutionError> {
        if self.schema_fingerprint.trim().is_empty() {
            return Err(ToolExecutionError::InvalidTarget);
        }
        if self.class != GraphqlExecutionTargetClass::Local
            && (self.audience.as_deref().is_none_or(str::is_empty)
                || self.resource_type.as_deref().is_none_or(str::is_empty)
                || self.resource_id.as_deref().is_none_or(str::is_empty))
        {
            return Err(ToolExecutionError::InvalidTarget);
        }
        Ok(())
    }
}

/// Immutable deployment registry for logical GraphQL execution targets.
#[derive(Clone, Debug, Default)]
pub struct GraphqlExecutionTargetRegistry {
    targets: BTreeMap<GraphqlExecutionTargetId, GraphqlExecutionTarget>,
}

impl GraphqlExecutionTargetRegistry {
    /// Creates an empty registry. No target is implicitly trusted.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers one validated logical target.
    ///
    /// # Errors
    ///
    /// Returns a safe error for invalid or duplicate target IDs.
    pub fn register(&mut self, target: GraphqlExecutionTarget) -> Result<(), ToolExecutionError> {
        target.validate()?;
        if self.targets.contains_key(&target.id) {
            return Err(ToolExecutionError::InvalidTarget);
        }
        self.targets.insert(target.id.clone(), target);
        Ok(())
    }

    /// Resolves a logical target without making its transport destination model-visible.
    pub fn target(&self, id: &GraphqlExecutionTargetId) -> Option<&GraphqlExecutionTarget> {
        self.targets.get(id)
    }

    /// Returns `true` when `id` is registered and pinned to `fingerprint`.
    ///
    /// This checks only the registered finished-SDL pin; it grants no
    /// execution authority.
    pub fn matches_schema(&self, id: &GraphqlExecutionTargetId, fingerprint: &str) -> bool {
        self.target(id)
            .is_some_and(|target| target.schema_fingerprint == fingerprint)
    }

    fn validate_contract(
        &self,
        contract: &GraphqlOperationContract,
        document: &str,
    ) -> Result<&GraphqlExecutionTarget, ToolExecutionError> {
        let target = self
            .targets
            .get(&contract.target_id)
            .ok_or(ToolExecutionError::InvalidTarget)?;
        if target.schema_fingerprint != contract.schema_fingerprint
            || contract.document_hash != crate::stable_graphql_document_hash(document)
            || contract.operation_name.trim().is_empty()
            || contract.result_projection_fingerprint.trim().is_empty()
            || contract.disclosure_schema_fingerprint.trim().is_empty()
        {
            return Err(ToolExecutionError::StaleContract);
        }
        Ok(target)
    }
}

/// Invocation metadata linked into the host's normal audit context.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GraphqlInvocationContext {
    /// Run causing the operation.
    pub run_id: AiRunId,
    /// Tool call causing the operation.
    pub tool_call_id: AiToolCallId,
    /// Application scope in which tool policy and resolver authorization run.
    pub scope: AiScope,
    /// Correlation identifier shared with the outer AI audit.
    pub correlation_id: String,
    /// Causal command/event identifier propagated into application audit.
    pub causation_id: String,
    /// Safe delegation/grant reference; never a bearer credential.
    pub delegation_reference: Option<String>,
    /// Optional idempotency key for a descriptor proven idempotent.
    pub idempotency_key: Option<String>,
}

/// Opaque host request context produced through the same factory used by
/// ordinary GraphQL transports.
#[derive(Clone)]
pub struct GraphqlRequestContext {
    inner: Arc<dyn Any + Send + Sync>,
}

/// Crate-authored non-secret provenance of a durable application tool invocation.
///
/// The tool lifecycle derives this value from its trusted run, provider result,
/// and registered request. It contains no prompt, command source, credential or
/// role snapshot and grants no authority. Hosts can inspect it when issuing
/// exact delegation without reading private runtime tables. Deserialized values
/// alone are not proof; only the registered execution binding can attach them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiToolExecutionProvenance {
    session_id: crate::AiSessionId,
    run_id: AiRunId,
    tool_call_id: AiToolCallId,
    attempt_id: uuid::Uuid,
    lease_generation: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effect_attempt_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    effect_lease_generation: Option<i64>,
    provider_kind: crate::ProviderKind,
    provider_model: String,
    provider_profile_id: String,
    provider_call_id: String,
    provider_response_id: Option<String>,
    budget_reservation_id: crate::AiBudgetReservationId,
    execution_selection: Option<crate::AiSessionExecutionSelection>,
    provider_registration_fingerprint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_session_binding_id: Option<uuid::Uuid>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    provider_cursor_fingerprint: Option<String>,
    tool_fingerprint: String,
    argument_hash: String,
    approval_id: Option<crate::AiApprovalId>,
    approval_binding_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    authorization_state_digest: Option<String>,
}

impl AiToolExecutionProvenance {
    /// AI session owning the invocation.
    pub fn session_id(&self) -> crate::AiSessionId {
        self.session_id
    }

    /// Run owning the invocation.
    pub fn run_id(&self) -> AiRunId {
        self.run_id
    }

    /// Exact durable application tool call.
    pub fn tool_call_id(&self) -> AiToolCallId {
        self.tool_call_id
    }

    /// Provider execution attempt that produced the call.
    pub fn attempt_id(&self) -> uuid::Uuid {
        self.attempt_id
    }

    /// Provider execution fencing generation.
    pub fn lease_generation(&self) -> i64 {
        self.lease_generation
    }

    /// Actual effect attempt minted by the owning SDK immediately before invocation. It may
    /// differ from the originating provider attempt after human approval; absence proves no
    /// current effect fence. Deserialization alone grants no authority.
    pub const fn effect_attempt_id(&self) -> Option<uuid::Uuid> {
        self.effect_attempt_id
    }

    /// Actual effect generation minted alongside its attempt, never renewed by disclosure.
    pub const fn effect_lease_generation(&self) -> Option<i64> {
        self.effect_lease_generation
    }

    pub(crate) fn with_effect_execution(
        mut self,
        lease: &crate::AiRunLease,
    ) -> Result<Self, AiError> {
        if self.run_id != lease.run_id()
            || self.session_id != lease.session_id()
            || lease.state() != crate::AiRunState::Running
            || self.effect_attempt_id.is_some()
            || self.effect_lease_generation.is_some()
        {
            return Err(AiError::Conflict);
        }
        self.effect_attempt_id = Some(lease.attempt_id());
        self.effect_lease_generation = Some(lease.lease_generation());
        Ok(self)
    }

    /// Actual provider family.
    pub fn provider_kind(&self) -> &crate::ProviderKind {
        &self.provider_kind
    }

    /// Actual provider model.
    pub fn provider_model(&self) -> &str {
        &self.provider_model
    }

    /// Exact provider profile from the authorized inference manifest.
    pub fn provider_profile_id(&self) -> &str {
        &self.provider_profile_id
    }

    /// Opaque provider-native call identifier.
    pub fn provider_call_id(&self) -> &str {
        &self.provider_call_id
    }

    /// Opaque provider response identifier, when available.
    pub fn provider_response_id(&self) -> Option<&str> {
        self.provider_response_id.as_deref()
    }

    /// Provider accounting correlation.
    pub fn budget_reservation_id(&self) -> crate::AiBudgetReservationId {
        self.budget_reservation_id
    }

    /// Immutable admitted session routing selection, when present.
    pub fn execution_selection(&self) -> Option<&crate::AiSessionExecutionSelection> {
        self.execution_selection.as_ref()
    }

    /// Exact retained-provider registration fingerprint, when present.
    pub fn provider_registration_fingerprint(&self) -> Option<&str> {
        self.provider_registration_fingerprint.as_deref()
    }

    /// Original exact retained provider-session identity, when invocation came from an admitted
    /// native thread. This is correlation only, never authority to resume/read a provider cursor.
    pub const fn provider_session_binding_id(&self) -> Option<uuid::Uuid> {
        self.provider_session_binding_id
    }

    /// Original admitted provider cursor digest, derived from the owning binding before effect
    /// admission. It contains no cursor and permits no provider thread access.
    pub fn provider_cursor_fingerprint(&self) -> Option<&str> {
        self.provider_cursor_fingerprint.as_deref()
    }

    pub(crate) fn with_provider_cursor_fingerprint(
        mut self,
        fingerprint: String,
    ) -> Result<Self, AiError> {
        if self.provider_session_binding_id.is_none()
            || fingerprint.len() != 64
            || !fingerprint
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(AiError::Conflict);
        }
        self.provider_cursor_fingerprint = Some(fingerprint);
        Ok(self)
    }

    /// Exact compiled registered tool fingerprint.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }

    /// Canonical hash of the exact GraphQL variables.
    pub fn argument_hash(&self) -> &str {
        &self.argument_hash
    }

    /// Consumed one-shot approval, only for approved execution.
    pub fn approval_id(&self) -> Option<crate::AiApprovalId> {
        self.approval_id
    }

    /// Exact consumed approval envelope hash, when present.
    pub fn approval_binding_hash(&self) -> Option<&str> {
        self.approval_binding_hash.as_deref()
    }

    /// Policy version recomputed by the bridge immediately before execution.
    /// Absent in the earlier durable origin record.
    pub fn policy_version(&self) -> Option<&str> {
        self.policy_version.as_deref()
    }

    /// Safe current authorization digest recomputed immediately before execution.
    pub fn authorization_state_digest(&self) -> Option<&str> {
        self.authorization_state_digest.as_deref()
    }

    pub(crate) fn from_provider_call(
        lease: &crate::AiRunLease,
        provider: &crate::AiProviderCallResult,
        provider_call_id: &str,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
        execution_selection: Option<crate::AiSessionExecutionSelection>,
    ) -> Result<Self, ToolExecutionError> {
        if provider.session_id() != lease.session_id()
            || provider.run_id() != lease.run_id()
            || provider.attempt_id() != lease.attempt_id()
            || provider.lease_generation() != lease.lease_generation()
            || request.invocation.run_id != lease.run_id()
            || execution_selection.as_ref().is_some_and(|selection| {
                selection.provider_kind() != *provider.provider_kind()
                    || selection.model() != provider.provider_model()
            })
        {
            return Err(ToolExecutionError::StaleContract);
        }
        let mut calls = provider
            .tool_calls()
            .iter()
            .filter(|call| call.call_id() == provider_call_id);
        let call = calls.next().ok_or(ToolExecutionError::StaleContract)?;
        if calls.next().is_some()
            || call.tool_id() != &descriptor.id
            || call.tool_fingerprint() != descriptor.fingerprint
            || call.arguments() != &request.variables
        {
            return Err(ToolExecutionError::StaleContract);
        }
        Ok(Self {
            session_id: lease.session_id(),
            run_id: lease.run_id(),
            tool_call_id: request.invocation.tool_call_id,
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            effect_attempt_id: None,
            effect_lease_generation: None,
            provider_kind: provider.provider_kind().clone(),
            provider_model: provider.provider_model().to_owned(),
            provider_profile_id: provider
                .model_inference_manifest()
                .provider_profile_id
                .clone(),
            provider_call_id: call.call_id().to_owned(),
            provider_response_id: provider.provider_response_id().map(str::to_owned),
            budget_reservation_id: provider.budget_reservation_id(),
            execution_selection,
            provider_registration_fingerprint: provider
                .provider_session_claim()
                .map(|claim| claim.descriptor().registration_fingerprint().to_owned()),
            provider_session_binding_id: provider
                .provider_session_claim()
                .map(|claim| claim.binding_id()),
            provider_cursor_fingerprint: None,
            tool_fingerprint: descriptor.fingerprint.clone(),
            argument_hash: crate::tools::canonical_json_digest(&request.variables),
            approval_id: None,
            approval_binding_hash: None,
            policy_version: None,
            authorization_state_digest: None,
        })
    }

    pub(crate) fn with_consumed_approval(
        mut self,
        approval: &crate::ConsumedAiApproval,
        binding: &crate::AiApprovalBinding,
    ) -> Result<Self, ToolExecutionError> {
        if approval.binding_hash() != binding.stable_hash()
            || self.session_id != binding.session_id
            || self.tool_call_id != binding.tool_call_id
            || self.tool_fingerprint != binding.tool_fingerprint
            || self.argument_hash != binding.argument_hash
        {
            return Err(ToolExecutionError::StaleContract);
        }
        self.approval_id = Some(approval.approval_id());
        self.approval_binding_hash = Some(approval.binding_hash().to_owned());
        self.policy_version = Some(binding.policy_version.clone());
        self.authorization_state_digest = Some(binding.authorization_state_digest.clone());
        Ok(self)
    }

    // Derived only from the completed trusted runtime result. Keep the exact current policy
    // fields that the owning bridge placed on its actual executor binding, including for
    // unapproved effects; current disclosure policy remains an independent recheck.
    pub(crate) fn with_completed_authorization(
        mut self,
        policy_version: &str,
        state_digest: &str,
    ) -> Self {
        self.policy_version = Some(policy_version.to_owned());
        self.authorization_state_digest = Some(state_digest.to_owned());
        self
    }

    pub(crate) fn original_invocation(&self) -> Self {
        let mut original = self.clone();
        original.approval_id = None;
        original.approval_binding_hash = None;
        original.policy_version = None;
        original.authorization_state_digest = None;
        original.effect_attempt_id = None;
        original.effect_lease_generation = None;
        original
    }

    fn matches_request(&self, fingerprint: &str, request: &ToolGraphqlRequest) -> bool {
        self.run_id == request.invocation.run_id
            && self.tool_call_id == request.invocation.tool_call_id
            && self.tool_fingerprint == fingerprint
            && self.argument_hash == crate::tools::canonical_json_digest(&request.variables)
            && self.approval_id.is_some() == self.approval_binding_hash.is_some()
    }
}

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
    fn with_current_authorization(mut self, decision: &AiToolAuthorizationDecision) -> Self {
        if let Some(provenance) = self.provenance.as_mut() {
            provenance.policy_version = Some(decision.policy_version.clone());
            provenance.authorization_state_digest =
                Some(decision.authorization_state_digest.clone());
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

impl GraphqlRequestContext {
    /// Wraps a host-specific request context.
    pub fn new<T>(context: T) -> Self
    where
        T: Any + Send + Sync,
    {
        Self {
            inner: Arc::new(context),
        }
    }

    /// Downcasts to the host-specific context type.
    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.inner.downcast_ref()
    }
}

/// Server-authored GraphQL operation request.
///
/// `variables` can carry server-held state the model never sees, such as the
/// keyset cursor of a continued broker page. The `Debug` output therefore
/// lists variable names only. A host executor receives the values to run
/// the operation and must not log or forward them.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolGraphqlRequest {
    /// Static server-authored operation document.
    pub document: String,
    /// Operation name.
    pub operation_name: String,
    /// Exact target/schema/document/projection/disclosure binding.
    pub contract: GraphqlOperationContract,
    /// Schema-validated variables.
    pub variables: serde_json::Value,
    /// Invocation/audit metadata.
    pub invocation: GraphqlInvocationContext,
}

impl std::fmt::Debug for ToolGraphqlRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let variables = self.variables.as_object().map_or_else(
            || vec!["<redacted>".to_owned()],
            |object| {
                object
                    .keys()
                    .map(|name| format!("{name}: <redacted>"))
                    .collect()
            },
        );
        formatter
            .debug_struct("ToolGraphqlRequest")
            .field("document", &self.document)
            .field("operation_name", &self.operation_name)
            .field("contract", &self.contract)
            .field("variables", &variables)
            .field("invocation", &self.invocation)
            .finish()
    }
}

/// Bounded normalized GraphQL result.
///
/// Its `Debug` output redacts `data`, which can carry resolver state such as
/// a continued page's `pageInfo.endCursor` before the runtime removes it.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct ToolGraphqlResponse {
    /// Projected JSON result.
    pub data: serde_json::Value,
    /// Safe stable public error codes.
    pub error_codes: Vec<String>,
    /// Host application audit reference, when emitted.
    pub application_audit_ref: Option<String>,
}

impl std::fmt::Debug for ToolGraphqlResponse {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ToolGraphqlResponse")
            .field("data", &"<redacted>")
            .field("error_codes", &self.error_codes)
            .field("application_audit_ref", &self.application_audit_ref)
            .finish()
    }
}

/// Canonical host request-context factory shared with normal HTTP/WS paths.
#[async_trait]
pub trait GraphqlRequestContextFactory: Send + Sync {
    /// Builds the complete auth, DB-auth, loader, rate-limit, request, and audit
    /// envelope for the exact server-authored request.
    ///
    /// Receiving the complete request lets remote factories bind delegated
    /// authority to the operation document, variables, projection, disclosure,
    /// run/tool identity, and audit chain before execution.
    ///
    /// # Errors
    ///
    /// Returns a safe error when the context cannot be built. Return
    /// [`ToolExecutionError::AuthorityUnavailable`] when an authority service
    /// gave no answer, and [`ToolExecutionError::Authorization`] only for a
    /// completed refusal.
    async fn build(
        &self,
        principal: &ResolvedPrincipal,
        target: &GraphqlExecutionTarget,
        request: &ToolGraphqlRequest,
    ) -> Result<GraphqlRequestContext, ToolExecutionError>;

    /// Builds the canonical envelope with the crate-authored identity of the
    /// exact registered descriptor or generated-query capability.
    ///
    /// The default preserves existing local context factories by delegating to
    /// [`Self::build`]. Security-sensitive remote factories override this hook
    /// to bind short-lived delegated authority to `binding`. Callers cannot
    /// construct a generated binding independently of capability compilation
    /// and target-policy validation.
    async fn build_registered(
        &self,
        principal: &ResolvedPrincipal,
        target: &GraphqlExecutionTarget,
        binding: &AiRegisteredToolExecutionBinding,
        request: &ToolGraphqlRequest,
    ) -> Result<GraphqlRequestContext, ToolExecutionError> {
        let _ = binding;
        self.build(principal, target, request).await
    }
}

/// Executes a server-authored operation against the composed host schema.
#[async_trait]
pub trait AuthenticatedGraphqlExecutor: Send + Sync {
    /// Executes an admitted operation with its exact crate-authored binding.
    ///
    /// The default retains the ordinary executor. Trusted execution owners may
    /// return `RejectedBeforeExecution` only after proving no admission,
    /// dispatch, persisted work or effect for the exact invocation. A generic
    /// resolver error or an ambiguous response must retain its ordinary error.
    /// All returned rejection bindings are checked by the authenticated bridge.
    /// Report an authority outage from the request-context factory instead:
    /// the bridge treats [`ToolExecutionError::AuthorityUnavailable`] returned
    /// here for anything but a query as an uncertain execution failure.
    ///
    /// # Errors
    /// Returns a safe execution error or an exact trusted pre-execution refusal.
    async fn execute_registered(
        &self,
        context: GraphqlRequestContext,
        binding: &AiRegisteredToolExecutionBinding,
        request: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
        let _ = binding;
        self.execute(context, request).await
    }
    /// Executes a generated delete with a transaction-bound ORM effect guard.
    /// The implementation must attach `guard.clone()` to GraphQL request data.
    /// The bridge verifies the ORM committed it; unsupported executors refuse.
    /// GraphQL authorization and the registered binding remain mandatory.
    ///
    /// # Errors
    /// Returns authorization refusal by default, or the executor's safe error.
    async fn execute_registered_with_effect_guard(
        &self,
        _context: GraphqlRequestContext,
        _binding: &AiRegisteredToolExecutionBinding,
        _request: ToolGraphqlRequest,
        _guard: graphql_orm::graphql::orm::DependentDeleteGuard,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError> {
        Err(ToolExecutionError::Authorization)
    }

    /// Executes with the canonical host request context.
    async fn execute(
        &self,
        context: GraphqlRequestContext,
        request: ToolGraphqlRequest,
    ) -> Result<ToolGraphqlResponse, ToolExecutionError>;
}

/// Security-preserving bridge that always rehydrates before constructing and
/// executing a tool request.
#[derive(Clone)]
pub struct AuthenticatedToolBridge {
    principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    authorization_policy: Arc<dyn AiToolAuthorizationPolicy>,
    context_factory: Arc<dyn GraphqlRequestContextFactory>,
    executor: Arc<dyn AuthenticatedGraphqlExecutor>,
    targets: Arc<GraphqlExecutionTargetRegistry>,
}

impl AuthenticatedToolBridge {
    /// Creates a bridge from host implementations.
    pub fn new(
        principal_resolver: Arc<dyn CurrentPrincipalResolver>,
        authorization_policy: Arc<dyn AiToolAuthorizationPolicy>,
        context_factory: Arc<dyn GraphqlRequestContextFactory>,
        executor: Arc<dyn AuthenticatedGraphqlExecutor>,
        targets: GraphqlExecutionTargetRegistry,
    ) -> Self {
        Self {
            principal_resolver: principal_resolver.into(),
            authorization_policy,
            context_factory,
            executor,
            targets: Arc::new(targets),
        }
    }

    pub(crate) fn targets(&self) -> &Arc<GraphqlExecutionTargetRegistry> {
        &self.targets
    }

    /// Rehydrates the principal, builds the canonical request envelope, and
    /// executes the static request.
    ///
    /// Explicit identity-service unavailability during current-principal
    /// rehydration is reported as [`ToolExecutionError::AuthorityUnavailable`]
    /// without invoking host policy, context construction, or the executor;
    /// refusals, expired references, and changed bindings remain
    /// [`ToolExecutionError::Reauthorization`].
    pub async fn execute(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        let binding = AiRegisteredToolExecutionBinding::static_operation(descriptor, &request)?;
        self.execute_with_binding(principal_reference, descriptor, request, binding)
            .await
    }

    pub(crate) async fn execute_generated_query(
        &self,
        principal_reference: &PrincipalReference,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        self.execute_generated_query_admitted(
            principal_reference,
            capability_id,
            capability_fingerprint,
            descriptor,
            request,
            None,
        )
        .await
    }

    /// [`Self::execute_generated_query`] with a final admission check that
    /// runs after host tool policy and the request context are built,
    /// immediately before the executor. A refusal fails before execution.
    pub(crate) async fn execute_generated_query_admitted(
        &self,
        principal_reference: &PrincipalReference,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        final_admission: Option<&(dyn Fn() -> bool + Send + Sync)>,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        let binding = AiRegisteredToolExecutionBinding::generated_query(
            capability_id,
            capability_fingerprint,
            descriptor,
            &request,
        )?;
        let admission = final_admission.map(SyncFinalAdmission);
        self.execute_with_binding_and_effect_guard(
            principal_reference,
            descriptor,
            request,
            binding,
            None,
            admission
                .as_ref()
                .map(|admission| admission as &dyn AiFinalAdmission),
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_generated_mutation(
        &self,
        principal_reference: &PrincipalReference,
        capability_id: &AiToolId,
        capability_fingerprint: &str,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        effect_guard: Option<graphql_orm::graphql::orm::DependentDeleteGuard>,
        final_admission: Option<&dyn AiFinalAdmission>,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        let binding = AiRegisteredToolExecutionBinding::generated_mutation(
            capability_id,
            capability_fingerprint,
            descriptor,
            &request,
        )?;
        self.execute_with_binding_and_effect_guard(
            principal_reference,
            descriptor,
            request,
            binding,
            effect_guard,
            final_admission,
        )
        .await
    }

    pub(crate) async fn execute_with_binding(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        binding: AiRegisteredToolExecutionBinding,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        self.execute_with_binding_and_effect_guard(
            principal_reference,
            descriptor,
            request,
            binding,
            None,
            None,
        )
        .await
    }

    async fn execute_with_binding_and_effect_guard(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        binding: AiRegisteredToolExecutionBinding,
        effect_guard: Option<graphql_orm::graphql::orm::DependentDeleteGuard>,
        final_admission: Option<&dyn AiFinalAdmission>,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        if !binding.matches_request(&request) {
            return Err(ToolExecutionError::StaleContract);
        }
        let admission = async {
            let target = self
                .targets
                .validate_contract(&request.contract, &request.document)?;
            let principal = crate::principal_projection::resolve_current_reference(
                self.principal_resolver.as_ref(),
                principal_reference,
            )
            .await
            .map_err(|error| crate::principal_projection::tool_resolution_failure(&error))?;
            let authorization = self
                .authorization_policy
                .authorize_request(&principal, descriptor, &request)
                .await;
            if !authorization.is_complete_allow()
                || authorization.approval_requirement() != AiApprovalRule::None
            {
                if authorization.authentication_required() {
                    return Err(ToolExecutionError::Reauthorization);
                }
                return Err(ToolExecutionError::Authorization);
            }
            let admitted = binding.clone().with_current_authorization(&authorization);
            Ok((principal, target, admitted, authorization))
        }
        .await
        .map_err(|error| {
            crate::execution_rejection::before_executor_error(&binding, &request, error)
        })?;
        let (principal, target, binding, authorization) = admission;
        let context = self
            .context_factory
            .build_registered(&principal, target, &binding, &request)
            .await
            .map_err(|error| {
                crate::execution_rejection::before_executor_error(&binding, &request, error)
            })?;
        // The last check before the executor, after every awaited admission
        // step: a caller-held condition (such as a continuation handle's
        // retention and expiry, or a brokered mutation's rule admission)
        // must still hold now.
        refuse_unless_admitted(final_admission, &binding, &request).await?;
        let expected_request = request.clone();
        let response = match &effect_guard {
            Some(guard) => {
                self.executor
                    .execute_registered_with_effect_guard(context, &binding, request, guard.clone())
                    .await
            }
            None => {
                self.executor
                    .execute_registered(context, &binding, request)
                    .await
            }
        }
        .map_err(|error| {
            crate::execution_rejection::after_executor_error(&binding, &expected_request, error)
        })?;
        if effect_guard
            .as_ref()
            .is_some_and(|guard| !guard.was_committed())
        {
            return Err(ToolExecutionError::Authorization);
        }
        Ok((response, authorization))
    }

    /// Rehydrates and authorizes an exact registered request without invoking
    /// its resolver.
    ///
    /// This is only a current host tool-policy decision. It does not prove
    /// resolver authorization, unchanged application resources, approval, or
    /// successful execution.
    pub(crate) async fn preauthorize(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<(ResolvedPrincipal, AiToolAuthorizationDecision), ToolExecutionError> {
        self.preauthorize_resolving(principal_reference, descriptor, request)
            .await
            .unwrap_or_else(|error| {
                Err(crate::principal_projection::tool_resolution_failure(&error))
            })
    }

    /// Like [`Self::preauthorize`], for a durable wait that can try again later.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::PersistenceFailed`] only when the identity service
    /// reports itself as unavailable, so nothing was decided. Every other
    /// failure is the refusal [`AiError::Forbidden`].
    pub(crate) async fn preauthorize_durable(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<(ResolvedPrincipal, AiToolAuthorizationDecision), AiError> {
        match self
            .preauthorize_resolving(principal_reference, descriptor, request)
            .await
        {
            Ok(decided) => decided.map_err(|_| AiError::Forbidden),
            Err(error)
                if crate::principal_projection::is_transient_authorization_failure(&error) =>
            {
                Err(AiError::PersistenceFailed)
            }
            Err(_) => Err(AiError::Forbidden),
        }
    }

    /// The decision, or why the principal could not be resolved for one.
    async fn preauthorize_resolving(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: &ToolGraphqlRequest,
    ) -> Result<
        Result<(ResolvedPrincipal, AiToolAuthorizationDecision), ToolExecutionError>,
        agql_auth::AuthError,
    > {
        if request.operation_name != request.contract.operation_name {
            return Ok(Err(ToolExecutionError::StaleContract));
        }
        if let Err(error) = self
            .targets
            .validate_contract(&request.contract, &request.document)
        {
            return Ok(Err(error));
        }
        let principal = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            principal_reference,
        )
        .await?;
        let authorization = self
            .authorization_policy
            .authorize_request(&principal, descriptor, request)
            .await;
        if !authorization.is_complete_allow() {
            return Ok(Err(if authorization.authentication_required() {
                ToolExecutionError::Reauthorization
            } else {
                ToolExecutionError::Authorization
            }));
        }
        Ok(Ok((principal, authorization)))
    }

    /// Executes only when a newly recomputed host policy decision still
    /// matches the policy version and safe authorization-state digest bound to
    /// a consumed one-shot approval.
    #[cfg(test)]
    pub(crate) async fn execute_bound(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        expected_policy_version: &str,
        expected_authorization_state_digest: &str,
        required_approval: Option<AiApprovalRule>,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        let binding = AiRegisteredToolExecutionBinding::static_operation(descriptor, &request)?;
        self.execute_registered_bound_requiring(
            principal_reference,
            descriptor,
            request,
            binding,
            expected_policy_version,
            expected_authorization_state_digest,
            required_approval,
            None,
            None,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_registered_bound(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        binding: AiRegisteredToolExecutionBinding,
        expected_policy_version: &str,
        expected_authorization_state_digest: &str,
        effect_guard: Option<graphql_orm::graphql::orm::DependentDeleteGuard>,
        final_admission: Option<&dyn AiFinalAdmission>,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        self.execute_registered_bound_requiring(
            principal_reference,
            descriptor,
            request,
            binding,
            expected_policy_version,
            expected_authorization_state_digest,
            None,
            effect_guard,
            final_admission,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn execute_registered_bound_requiring(
        &self,
        principal_reference: &PrincipalReference,
        descriptor: &AiToolDescriptor,
        request: ToolGraphqlRequest,
        binding: AiRegisteredToolExecutionBinding,
        expected_policy_version: &str,
        expected_authorization_state_digest: &str,
        required_approval: Option<AiApprovalRule>,
        effect_guard: Option<graphql_orm::graphql::orm::DependentDeleteGuard>,
        final_admission: Option<&dyn AiFinalAdmission>,
    ) -> Result<(ToolGraphqlResponse, AiToolAuthorizationDecision), ToolExecutionError> {
        if !binding.matches_request(&request) {
            return Err(ToolExecutionError::StaleContract);
        }
        let admission = async {
            let (principal, authorization) = self
                .preauthorize(principal_reference, descriptor, &request)
                .await?;
            if authorization.policy_version != expected_policy_version
                || authorization.authorization_state_digest != expected_authorization_state_digest
                || required_approval
                    .is_some_and(|required| authorization.approval_requirement() != required)
            {
                return Err(ToolExecutionError::Authorization);
            }
            let target = self
                .targets
                .validate_contract(&request.contract, &request.document)?;
            let admitted = binding.clone().with_current_authorization(&authorization);
            Ok((principal, target, admitted, authorization))
        }
        .await
        .map_err(|error| {
            crate::execution_rejection::before_executor_error(&binding, &request, error)
        })?;
        let (principal, target, binding, authorization) = admission;
        let context = self
            .context_factory
            .build_registered(&principal, target, &binding, &request)
            .await
            .map_err(|error| {
                crate::execution_rejection::before_executor_error(&binding, &request, error)
            })?;
        refuse_unless_admitted(final_admission, &binding, &request).await?;
        let expected_request = request.clone();
        let response = match &effect_guard {
            Some(guard) => {
                self.executor
                    .execute_registered_with_effect_guard(context, &binding, request, guard.clone())
                    .await
            }
            None => {
                self.executor
                    .execute_registered(context, &binding, request)
                    .await
            }
        }
        .map_err(|error| {
            crate::execution_rejection::after_executor_error(&binding, &expected_request, error)
        })?;
        if effect_guard
            .as_ref()
            .is_some_and(|guard| !guard.was_committed())
        {
            return Err(ToolExecutionError::Authorization);
        }
        Ok((response, authorization))
    }
}

/// A caller-held condition checked as the last step before the executor,
/// after principal rehydration, host tool policy and request-context
/// construction have all been awaited.
#[async_trait]
pub(crate) trait AiFinalAdmission: Send + Sync {
    /// Whether execution may still proceed. `false` refuses it before the
    /// executor runs.
    async fn admits(&self) -> bool;

    /// Whether a refusal is attested as a trusted no-effect rejection. Only
    /// a caller whose durable lifecycle proves the invocation crossed no
    /// earlier effect boundary (a pre-effect checkpoint or a consumed
    /// one-shot approval) may return `true`.
    fn attests_no_effect(&self) -> bool {
        false
    }
}

/// The synchronous final admission a public caller passes.
struct SyncFinalAdmission<'a>(&'a (dyn Fn() -> bool + Send + Sync));

#[async_trait]
impl AiFinalAdmission for SyncFinalAdmission<'_> {
    async fn admits(&self) -> bool {
        (self.0)()
    }
}

/// Applies an optional final admission immediately before the executor.
async fn refuse_unless_admitted(
    final_admission: Option<&dyn AiFinalAdmission>,
    binding: &AiRegisteredToolExecutionBinding,
    request: &ToolGraphqlRequest,
) -> Result<(), ToolExecutionError> {
    let Some(admission) = final_admission else {
        return Ok(());
    };
    if admission.admits().await {
        return Ok(());
    }
    if admission.attests_no_effect() {
        return Err(ToolExecutionError::RejectedBeforeExecution(
            binding.reject_before_execution(
                request,
                crate::ToolPreExecutionRejectionReason::AuthorizationDenied,
            )?,
        ));
    }
    Err(crate::execution_rejection::before_executor_error(
        binding,
        request,
        ToolExecutionError::Authorization,
    ))
}
