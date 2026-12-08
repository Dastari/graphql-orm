//! Fail-closed builder for constructing an [`AiRuntime`].

use std::collections::BTreeMap;
use std::sync::Arc;

use agql_auth::CurrentPrincipalResolver;

use super::compaction::CompactionProviderAdmission;
use super::{AiRuntime, AiRuntimeStartGate, ai_schema_module_fingerprint};
use crate::{
    AiAccessPolicy, AiContentProtectionPolicyResolver, AiContentProtector,
    AiDeploymentEgressBoundary, AiEgressPolicy, AiError, AiGeneratedGraphqlTargetPolicySet,
    AiProposalCatalog, AiProvider, AiSecretStore, AiToolAuthorizationPolicy, AiToolCatalog,
    AuthenticatedGraphqlExecutor, AuthenticatedToolBridge, GraphqlExecutionTargetRegistry,
    GraphqlRequestContextFactory, ProviderKind, ToolMaturity,
};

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
    providers: BTreeMap<ProviderKind, Arc<dyn AiProvider>>,
    compaction_admission: BTreeMap<ProviderKind, CompactionProviderAdmission>,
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

    /// Registers a provider adapter.
    pub fn provider(mut self, provider: Arc<dyn AiProvider>) -> Result<Self, AiError> {
        let kind = provider.provider_kind();
        provider.capabilities().validate().map_err(|_| {
            AiError::InvalidConfiguration("invalid provider capabilities".to_owned())
        })?;
        if self.providers.insert(kind.clone(), provider).is_some() {
            return Err(AiError::AlreadyExists(format!("provider {kind:?}")));
        }
        Ok(self)
    }

    /// Registers the exact provider adapter and host profile used for context compaction.
    ///
    /// The resolver must approve the pinned selection and return the same adapter
    /// instance through its compaction provider method on every compaction dispatch.
    ///
    /// # Errors
    ///
    /// Returns an error for an invalid profile ID or provider registration.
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
        let kind = provider.provider_kind();
        let mut builder = self.provider(provider)?;
        builder.compaction_admission.insert(
            kind,
            CompactionProviderAdmission {
                profile_id,
                resolver,
            },
        );
        Ok(builder)
    }

    /// Validates required security seams and builds a closed runtime.
    ///
    /// # Errors
    ///
    /// Returns an error if a required security dependency or schema-module
    /// contract is missing/invalid.
    pub fn build(self) -> Result<AiRuntime, AiError> {
        let principal_resolver = self.principal_resolver.ok_or_else(|| {
            AiError::InvalidConfiguration("current-principal resolver is required".to_owned())
        })?;
        let access_policy = self.access_policy.ok_or_else(|| {
            AiError::InvalidConfiguration("AI access policy is required".to_owned())
        })?;
        let tool_authorization_policy = self.tool_authorization_policy.ok_or_else(|| {
            AiError::InvalidConfiguration("AI tool authorization policy is required".to_owned())
        })?;
        let context_factory = self.context_factory.ok_or_else(|| {
            AiError::InvalidConfiguration("GraphQL request-context factory is required".to_owned())
        })?;
        let graphql_executor = self.graphql_executor.ok_or_else(|| {
            AiError::InvalidConfiguration("authenticated GraphQL executor is required".to_owned())
        })?;
        let graphql_targets = self.graphql_targets.ok_or_else(|| {
            AiError::InvalidConfiguration("GraphQL target registry is required".to_owned())
        })?;
        let egress_policy = self.egress_policy.ok_or_else(|| {
            AiError::InvalidConfiguration("explicit egress policy is required".to_owned())
        })?;
        let deployment_egress = self.deployment_egress.ok_or_else(|| {
            AiError::InvalidConfiguration("deployment egress boundary is required".to_owned())
        })?;
        let maximum_tool_maturity = self.maximum_tool_maturity.ok_or_else(|| {
            AiError::InvalidConfiguration("deployment tool-maturity cap is required".to_owned())
        })?;
        let secret_store = self.secret_store.ok_or_else(|| {
            AiError::InvalidConfiguration("AI secret store is required".to_owned())
        })?;
        let content_protector = self.content_protector.ok_or_else(|| {
            AiError::InvalidConfiguration("AI content protector is required".to_owned())
        })?;
        let content_protection_policy_resolver =
            self.content_protection_policy_resolver.ok_or_else(|| {
                AiError::InvalidConfiguration(
                    "AI content-protection policy resolver is required".to_owned(),
                )
            })?;

        let fingerprint = ai_schema_module_fingerprint()?;
        let tool_bridge = AuthenticatedToolBridge::new(
            principal_resolver.clone(),
            tool_authorization_policy,
            context_factory,
            graphql_executor,
            graphql_targets,
        );

        {
            let mut bindings = std::collections::BTreeSet::new();
            for boundary in &self.tool_result_egress_boundaries {
                if !self
                    .tool_catalog
                    .descriptors()
                    .any(|descriptor| descriptor.fingerprint == boundary.tool_fingerprint())
                    || !bindings.insert((
                        boundary.tool_fingerprint(),
                        boundary.provider_profile_id(),
                        boundary.destination(),
                    ))
                {
                    return Err(AiError::InvalidConfiguration(
                        "unknown or duplicate tool-result egress boundary".into(),
                    ));
                }
            }
            if self
                .tool_catalog
                .descriptors()
                .filter_map(|descriptor| descriptor.result_media.as_ref())
                .any(|policy| {
                    !self
                        .tool_result_media_resolvers
                        .contains_key(policy.resolver_id())
                })
            {
                return Err(AiError::InvalidConfiguration(
                    "declared tool-result media resolver is unavailable".into(),
                ));
            }
        }

        Ok(AiRuntime {
            principal_resolver: principal_resolver.into(),
            access_policy,
            tool_bridge,
            egress_policy,
            deployment_egress,
            tool_result_egress_boundaries: self.tool_result_egress_boundaries,
            tool_result_media_resolvers: self.tool_result_media_resolvers,
            maximum_tool_maturity,
            generated_graphql_target_policy: self.generated_graphql_target_policy,
            dependent_effect_policy: self.dependent_effect_policy,
            tool_catalog: self.tool_catalog,
            proposal_catalog: self.proposal_catalog,
            secret_store,
            content_protection_policy_resolver,
            content_protector,
            providers: self.providers,
            compaction_admission: self.compaction_admission,
            entity_references: self.entity_references,
            start_gate: AiRuntimeStartGate::new(fingerprint),
        })
    }
}
