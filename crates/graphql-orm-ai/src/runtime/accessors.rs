//! Read-only runtime accessors, provider metadata queries, and broker binding.

use std::sync::Arc;

use crate::{
    AiAccessPolicy, AiContentProtectionPolicyResolver, AiContentProtector, AiProposalCatalog,
    AiSecretStore, AiToolCatalog, ProviderKind, ToolMaturity,
};

use super::builder::AiRuntimeBuilder;
use super::readiness::AiRuntimeStartGate;
use super::types::AiRuntime;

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

    pub(crate) fn bind_capability_broker(
        &self,
        broker: &crate::AiCapabilityDiscoveryBroker,
    ) -> crate::AiCapabilityDiscoveryBroker {
        broker
            .clone()
            .with_active_targets(self.tool_bridge.targets().clone())
            .with_active_capability_targets(self.active_capability_targets.clone())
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
}
