//! Built project-agnostic runtime struct, accessors, and principal/entity-reference helpers.

use std::collections::BTreeMap;
use std::sync::Arc;

use agql_auth::PrincipalReference;

use super::compaction::CompactionProviderAdmission;
use super::{AiRuntimeBuilder, AiRuntimeStartGate};
use crate::{
    AiAccessPolicy, AiContentProtectionPolicyResolver, AiContentProtector,
    AiDeploymentEgressBoundary, AiEgressPolicy, AiError, AiGeneratedGraphqlTargetPolicySet,
    AiProposalCatalog, AiProvider, AiSecretStore, AiToolCatalog, AuthenticatedToolBridge,
    ModelRequest, ProviderKind, ToolMaturity,
};

/// Built project-agnostic runtime.
pub struct AiRuntime {
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) access_policy: Arc<dyn AiAccessPolicy>,
    pub(super) tool_bridge: AuthenticatedToolBridge,
    pub(super) egress_policy: Arc<dyn AiEgressPolicy>,
    pub(super) deployment_egress: AiDeploymentEgressBoundary,
    pub(super) tool_result_egress_boundaries: Vec<crate::AiToolResultEgressBoundary>,
    pub(super) tool_result_media_resolvers:
        BTreeMap<String, Arc<dyn crate::AiToolResultMediaResolver>>,
    pub(super) maximum_tool_maturity: ToolMaturity,
    pub(super) generated_graphql_target_policy: AiGeneratedGraphqlTargetPolicySet,
    pub(super) dependent_effect_policy: Option<crate::AiDependentEffectPolicy>,
    pub(super) tool_catalog: AiToolCatalog,
    pub(super) proposal_catalog: AiProposalCatalog,
    pub(super) secret_store: Arc<dyn AiSecretStore>,
    pub(super) content_protection_policy_resolver: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(super) content_protector: Arc<dyn AiContentProtector>,
    pub(super) providers: BTreeMap<ProviderKind, Arc<dyn AiProvider>>,
    pub(super) compaction_admission: BTreeMap<ProviderKind, CompactionProviderAdmission>,
    pub(super) entity_references: Option<crate::AiEntityReferenceRegistry>,
    pub(super) start_gate: AiRuntimeStartGate,
}

impl AiRuntime {
    /// Returns the declared capabilities of one exact registered provider.
    ///
    /// This is negotiation metadata only. It grants no runtime readiness,
    /// egress, budget, rule, tool, or provider-call authority. A host can use
    /// it to omit optional features such as visible reasoning summaries when
    /// the selected adapter does not support them.
    pub fn provider_capabilities(
        &self,
        provider_kind: &ProviderKind,
    ) -> Option<crate::ProviderCapabilities> {
        self.providers.get(provider_kind).and_then(|provider| {
            (provider.provider_kind() == *provider_kind).then(|| provider.capabilities())
        })
    }

    /// Whether the exact registered provider freezes its retained-session tool surface.
    pub(crate) fn provider_freezes_session_tool_surface(
        &self,
        provider_kind: &ProviderKind,
    ) -> bool {
        self.providers.get(provider_kind).is_some_and(|provider| {
            provider.provider_kind() == *provider_kind && provider.freezes_session_tool_surface()
        })
    }

    /// Starts constructing a runtime.
    pub fn builder() -> AiRuntimeBuilder {
        AiRuntimeBuilder::default()
    }

    /// Returns the runtime start gate.
    pub fn start_gate(&self) -> &AiRuntimeStartGate {
        &self.start_gate
    }

    /// Returns registered tool metadata. Exposure still requires a separate
    /// scope policy and the deployment maturity cap.
    pub fn tool_catalog(&self) -> &AiToolCatalog {
        &self.tool_catalog
    }

    /// Returns the installed dependent-effect policy for generated deletes,
    /// when the host installed one.
    pub fn dependent_effect_policy(&self) -> Option<&crate::AiDependentEffectPolicy> {
        self.dependent_effect_policy.as_ref()
    }

    /// Returns registered proposal contracts.
    pub fn proposal_catalog(&self) -> &AiProposalCatalog {
        &self.proposal_catalog
    }

    /// Returns the immutable deployment maturity ceiling.
    pub fn maximum_tool_maturity(&self) -> ToolMaturity {
        self.maximum_tool_maturity
    }

    /// Returns the host application access policy used by session/service
    /// implementations.
    pub fn access_policy(&self) -> &Arc<dyn AiAccessPolicy> {
        &self.access_policy
    }

    /// Returns the configured credential/key indirection store.
    pub fn secret_store(&self) -> &Arc<dyn AiSecretStore> {
        &self.secret_store
    }

    /// Returns the configured conversational content protector.
    pub fn content_protector(&self) -> &Arc<dyn AiContentProtector> {
        &self.content_protector
    }

    /// Returns the current per-scope content-protection policy resolver.
    pub fn content_protection_policy_resolver(
        &self,
    ) -> &Arc<dyn AiContentProtectionPolicyResolver> {
        &self.content_protection_policy_resolver
    }

    pub(crate) async fn resolve_current_principal(
        &self,
        reference: &PrincipalReference,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)
    }

    /// Returns the registry that resolves per-message entity references, if
    /// the deployment installed one.
    pub const fn entity_reference_registry(&self) -> Option<&crate::AiEntityReferenceRegistry> {
        self.entity_references.as_ref()
    }

    #[cfg(all(test, feature = "sqlite"))]
    pub(crate) fn install_entity_references_for_test(
        &mut self,
        registry: crate::AiEntityReferenceRegistry,
    ) {
        self.entity_references = Some(registry);
    }

    /// Builds the one value that may carry resolved reference data to a
    /// provider, for `principal`, now. Without a registry every reference
    /// becomes the unavailable marker.
    pub(crate) async fn resolve_dispatch_request(
        &self,
        principal: &agql_auth::AuthPrincipal,
        scope: &crate::AiScope,
        request: ModelRequest,
    ) -> crate::ModelDispatchRequest {
        crate::ModelDispatchRequest::resolve(
            self.entity_references.as_ref(),
            principal,
            scope,
            request,
        )
        .await
    }
}
