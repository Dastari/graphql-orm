//! Fail-closed runtime builder configuration setters.

mod build;

use std::collections::BTreeMap;
use std::sync::Arc;

use agql_auth::CurrentPrincipalResolver;

use crate::{
    AiAccessPolicy, AiContentProtectionPolicyResolver, AiContentProtector,
    AiDeploymentEgressBoundary, AiEgressPolicy, AiError, AiGeneratedGraphqlTargetPolicySet,
    AiProposalCatalog, AiProvider, AiSecretStore, AiToolAuthorizationPolicy, AiToolCatalog,
    AuthenticatedGraphqlExecutor, GraphqlExecutionTargetRegistry, GraphqlRequestContextFactory,
    ProviderAdapterId, ToolMaturity,
};

use super::compaction::CompactionProviderAdmission;
use super::provider_registry::ProviderRegistry;

/// Runtime builder with fail-closed required dependencies.
#[derive(Default)]
#[must_use]
pub struct AiRuntimeBuilder {
    principal_resolver: Option<Arc<dyn CurrentPrincipalResolver>>,
    tool_authorization_policy: Option<Arc<dyn AiToolAuthorizationPolicy>>,
    access_policy: Option<Arc<dyn AiAccessPolicy>>,
    context_factory: Option<Arc<dyn GraphqlRequestContextFactory>>,
    graphql_executor: Option<Arc<dyn AuthenticatedGraphqlExecutor>>,
    graphql_targets: Option<GraphqlExecutionTargetRegistry>,
    egress_policy: Option<Arc<dyn AiEgressPolicy>>,
    deployment_egress: Option<AiDeploymentEgressBoundary>,
    tool_result_egress_boundaries: Vec<crate::AiToolResultEgressBoundary>,
    tool_result_media_resolvers: BTreeMap<String, Arc<dyn crate::AiToolResultMediaResolver>>,
    maximum_tool_maturity: Option<ToolMaturity>,
    generated_graphql_target_policy: AiGeneratedGraphqlTargetPolicySet,
    dependent_effect_policy: Option<crate::AiDependentEffectPolicy>,
    tool_catalog: AiToolCatalog,
    proposal_catalog: AiProposalCatalog,
    secret_store: Option<Arc<dyn AiSecretStore>>,
    content_protection_policy_resolver: Option<Arc<dyn AiContentProtectionPolicyResolver>>,
    content_protector: Option<Arc<dyn AiContentProtector>>,
    providers: ProviderRegistry,
    compaction_admission: BTreeMap<ProviderAdapterId, CompactionProviderAdmission>,
    entity_references: Option<crate::AiEntityReferenceRegistry>,
}

impl AiRuntimeBuilder {
    /// Installs the registry that resolves per-message entity references at
    /// provider dispatch.
    ///
    /// The provider-call executor and the background-submission service use
    /// it to resolve every reference of a request for the run's rehydrated
    /// principal, immediately before each provider call. Without it every
    /// reference is sent as the unavailable marker. Install the same registry
    /// on the session service
    /// (`OrmAiSessionService::with_entity_references`) so that messages may
    /// carry references at all.
    pub fn entity_references(mut self, registry: crate::AiEntityReferenceRegistry) -> Self {
        self.entity_references = Some(registry);
        self
    }

    /// Sets current-principal rehydration.
    pub fn principal_resolver(mut self, resolver: Arc<dyn CurrentPrincipalResolver>) -> Self {
        self.principal_resolver = Some(resolver);
        self
    }

    /// Sets host application scope/session access policy.
    pub fn access_policy(mut self, policy: Arc<dyn AiAccessPolicy>) -> Self {
        self.access_policy = Some(policy);
        self
    }

    /// Sets fresh current-principal authorization for registered application tools.
    pub fn tool_authorization_policy(mut self, policy: Arc<dyn AiToolAuthorizationPolicy>) -> Self {
        self.tool_authorization_policy = Some(policy);
        self
    }

    /// Sets the canonical host request-context factory.
    pub fn request_context_factory(
        mut self,
        factory: Arc<dyn GraphqlRequestContextFactory>,
    ) -> Self {
        self.context_factory = Some(factory);
        self
    }

    /// Sets composed host GraphQL execution.
    pub fn graphql_executor(mut self, executor: Arc<dyn AuthenticatedGraphqlExecutor>) -> Self {
        self.graphql_executor = Some(executor);
        self
    }

    /// Sets immutable deployment registration for local/remote GraphQL targets.
    ///
    /// Provision schema fingerprints from the mounted owners or authenticated
    /// deployment pins independently of the tool manifests being registered.
    pub fn graphql_targets(mut self, targets: GraphqlExecutionTargetRegistry) -> Self {
        self.graphql_targets = Some(targets);
        self
    }

    /// Sets scope/application egress policy.
    pub fn egress_policy(mut self, policy: Arc<dyn AiEgressPolicy>) -> Self {
        self.egress_policy = Some(policy);
        self
    }

    /// Sets immutable deployment egress limits.
    pub fn deployment_egress(mut self, boundary: AiDeploymentEgressBoundary) -> Self {
        self.deployment_egress = Some(boundary);
        self
    }

    /// Admits one immutable registered-tool/provider-profile disclosure boundary. It grants no
    /// current principal/resource/grant permission and leaves general/user egress unchanged.
    /// Aggregate request byte/image budgets remain intersected; per-source policies cannot add
    /// together their ceilings. Build rejects unknown fingerprints and duplicate bindings.
    pub fn tool_result_egress_boundary(
        mut self,
        boundary: crate::AiToolResultEgressBoundary,
    ) -> Self {
        self.tool_result_egress_boundaries.push(boundary);
        self
    }

    /// Registers a trusted owning opener under one immutable logical resolver identity.
    /// Output JSON cannot select a resolver; only the registered fingerprint-bound profile can.
    ///
    /// Note that [`Self::build`] requires the opt-in `tool-media-image` Cargo feature whenever a
    /// tool-result media resolver or a tool declaring `result_media` is configured.
    ///
    /// # Errors
    /// Returns a safe configuration error for duplicate or unsafe logical identities.
    pub fn tool_result_media_resolver(
        mut self,
        id: impl Into<String>,
        resolver: Arc<dyn crate::AiToolResultMediaResolver>,
    ) -> Result<Self, AiError> {
        let id = id.into();
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            || self.tool_result_media_resolvers.contains_key(&id)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid or duplicate tool-result media resolver".into(),
            ));
        }
        self.tool_result_media_resolvers.insert(id, resolver);
        Ok(self)
    }

    /// Sets immutable deployment tool-maturity cap.
    pub fn maximum_tool_maturity(mut self, maturity: ToolMaturity) -> Self {
        self.maximum_tool_maturity = Some(maturity);
        self
    }

    /// Sets explicit exact-target policy for generated GraphQL capabilities.
    ///
    /// An omitted or empty policy denies every generated query and mutation;
    /// static application tools retain their existing independent policy.
    pub fn generated_graphql_target_policy(
        mut self,
        policy: AiGeneratedGraphqlTargetPolicySet,
    ) -> Self {
        self.generated_graphql_target_policy = policy;
        self
    }

    /// Installs the effect-aware AI policy for generated delete roots.
    ///
    /// Without one, a generated delete is decided by its own classification
    /// alone, as before. With one, every generated `Delete` or `DeleteMany`
    /// capability is refused unless the policy declares its dependent effects
    /// and each dependent entity's own AI policy allows them. See
    /// [`crate::AiDependentEffectPolicy`].
    pub fn dependent_effect_policy(mut self, policy: crate::AiDependentEffectPolicy) -> Self {
        self.dependent_effect_policy = Some(policy);
        self
    }

    /// Sets registered tool metadata.
    pub fn tool_catalog(mut self, catalog: AiToolCatalog) -> Self {
        self.tool_catalog = catalog;
        self
    }

    /// Sets registered proposal contracts.
    pub fn proposal_catalog(mut self, catalog: AiProposalCatalog) -> Self {
        self.proposal_catalog = catalog;
        self
    }

    /// Sets provider credential/key indirection.
    pub fn secret_store(mut self, store: Arc<dyn AiSecretStore>) -> Self {
        self.secret_store = Some(store);
        self
    }

    /// Sets per-scope conversational content protection.
    pub fn content_protector(mut self, protector: Arc<dyn AiContentProtector>) -> Self {
        self.content_protector = Some(protector);
        self
    }

    /// Sets authorized GraphQL-managed per-scope protection-policy lookup.
    pub fn content_protection_policy_resolver(
        mut self,
        resolver: Arc<dyn AiContentProtectionPolicyResolver>,
    ) -> Self {
        self.content_protection_policy_resolver = Some(resolver);
        self
    }

    /// Registers a provider adapter under its [`AiProvider::adapter_id`].
    ///
    /// Adapters of one provider kind can be registered together when each one
    /// is bound to a different provider profile. Every call is then routed by
    /// the provider kind and the provider profile ID of its egress manifest or
    /// retained session, with no default adapter.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid capabilities, for an identity that is
    /// already registered, and for a kind-wide adapter beside a profile-bound
    /// adapter of the same kind.
    pub fn provider(mut self, provider: Arc<dyn AiProvider>) -> Result<Self, AiError> {
        provider.capabilities().validate().map_err(|_| {
            AiError::InvalidConfiguration("invalid provider capabilities".to_owned())
        })?;
        self.providers.insert(provider)?;
        Ok(self)
    }

    /// Routes a session execution profile to one registered adapter.
    ///
    /// The profile ID of an [`crate::AiSessionExecutionSelection`] is a host
    /// routing name. It needs no route when it equals the provider profile ID
    /// of the adapter, or when the kind has a kind-wide adapter. A different
    /// name needs a route as soon as several adapters of the kind are
    /// registered; without one the selection resolves to no adapter.
    ///
    /// [`Self::build`] refuses a route to an unregistered adapter and a route
    /// whose name is the profile of a different adapter.
    ///
    /// Context compaction does not use routes. It resolves the selection's
    /// profile ID as a provider profile, so a routed selection whose name is
    /// not the profile of a registered adapter cannot compact, and compaction
    /// fails closed with [`AiError::SessionExecutionUnavailable`]. A turn of a
    /// kind with several adapters must go to the routed adapter; see
    /// [`crate::AiProviderCallExecutor::with_context_compaction_selection_reader`].
    ///
    /// # Errors
    ///
    /// Returns an error for a malformed profile ID or a second route for the
    /// same provider kind and profile ID.
    pub fn execution_route(
        mut self,
        profile_id: impl Into<String>,
        adapter: ProviderAdapterId,
    ) -> Result<Self, AiError> {
        self.providers.insert_route(profile_id.into(), adapter)?;
        Ok(self)
    }

    /// Registers the exact provider adapter and host profile used for context compaction.
    ///
    /// The resolver must approve the pinned selection and return the same adapter
    /// instance through its compaction provider method on every compaction dispatch.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid profile ID or provider registration, and
    /// for a profile-bound adapter whose own profile is not `profile_id`.
    pub fn provider_with_compaction_admission(
        self,
        provider: Arc<dyn AiProvider>,
        profile_id: impl Into<String>,
        resolver: Arc<dyn crate::AiSessionExecutionSelectionResolver>,
    ) -> Result<Self, AiError> {
        let profile_id = profile_id.into();
        if profile_id.is_empty()
            || profile_id.len() > 200
            || profile_id.trim() != profile_id
            || profile_id.chars().any(char::is_control)
        {
            return Err(AiError::InvalidConfiguration(
                "invalid compaction provider profile".into(),
            ));
        }
        let adapter_id = provider.adapter_id();
        if adapter_id
            .profile_id()
            .is_some_and(|bound| bound != profile_id)
        {
            return Err(AiError::InvalidConfiguration(
                "compaction provider profile does not match its adapter".into(),
            ));
        }
        let mut builder = self.provider(provider)?;
        builder.compaction_admission.insert(
            adapter_id,
            CompactionProviderAdmission {
                profile_id,
                resolver,
            },
        );
        Ok(builder)
    }
}
