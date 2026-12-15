//! Principal rehydration, tool-media preflight, and egress authorization boundaries.

use std::sync::Arc;

use agql_auth::PrincipalReference;

use crate::{AiEgressDecision, AiEgressManifest, AiError, AiToolDescriptor, ProviderAdapterId};

use super::types::AiRuntime;

impl AiRuntime {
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

    /// Resolves the principal of durable work that another attempt can
    /// continue.
    ///
    /// Unlike [`Self::resolve_current_principal`], an unavailable identity
    /// service is [`AiError::PersistenceFailed`], not a refusal.
    pub(crate) async fn resolve_durable_principal(
        &self,
        reference: &PrincipalReference,
    ) -> Result<agql_auth::ResolvedPrincipal, AiError> {
        crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            reference,
        )
        .await
        .map_err(|error| crate::principal_projection::durable_resolution_failure(&error))
    }

    pub(crate) fn tool_media_resolver(
        &self,
        id: &str,
    ) -> Result<&Arc<dyn crate::AiToolResultMediaResolver>, AiError> {
        self.tool_result_media_resolvers
            .get(id)
            .ok_or(AiError::Forbidden)
    }

    pub(crate) fn preflight_tool_result_media(
        &self,
        descriptor: &AiToolDescriptor,
        adapter: Option<&ProviderAdapterId>,
    ) -> Result<(), AiError> {
        let provider = adapter.and_then(|adapter| self.providers.get(adapter).ok());
        if (descriptor.result_media.is_some()
            || descriptor.maximum_classification >= crate::DataClassification::Restricted)
            && !provider.is_some_and(|provider| provider.supports_tool_result_source_delivery())
        {
            return Err(AiError::Forbidden);
        }
        if let Some(policy) = &descriptor.result_media {
            if !cfg!(feature = "tool-media-image") {
                return Err(AiError::Forbidden);
            }
            self.tool_media_resolver(policy.resolver_id())?;
            if !provider.is_some_and(|provider| {
                provider.capabilities().image_input
                    && provider.supports_tool_result_image_policy(descriptor)
            }) {
                return Err(AiError::Forbidden);
            }
        }
        Ok(())
    }

    /// Hard deployment maximum classification for outbound egress.
    pub(crate) const fn deployment_egress_maximum_classification(
        &self,
    ) -> crate::DataClassification {
        self.deployment_egress.maximum_classification
    }

    /// Clamps a broker session's Changed predicate ceiling to the runtime's
    /// deployment egress boundary and never permits `Secret`.
    pub(crate) fn effective_changed_where_ceiling(
        &self,
        requested: crate::DataClassification,
    ) -> crate::DataClassification {
        let deployment = self
            .deployment_egress
            .maximum_classification
            .min(crate::DataClassification::Restricted);
        requested.min(deployment)
    }

    /// Applies deployment hard limits and scope policy to an exact egress
    /// manifest after current-principal rehydration.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::ReauthorizationFailed`] when the current principal
    /// cannot be resolved.
    pub async fn authorize_egress(
        &self,
        principal_reference: &PrincipalReference,
        manifest: &AiEgressManifest,
    ) -> Result<AiEgressDecision, AiError> {
        self.decide_egress(
            principal_reference,
            manifest,
            self.resolve_current_principal(principal_reference),
        )
        .await
    }

    /// [`Self::authorize_egress`] for durable work that another attempt can
    /// continue: an unavailable identity service is
    /// [`AiError::PersistenceFailed`], not a refusal.
    pub(crate) async fn authorize_durable_egress(
        &self,
        principal_reference: &PrincipalReference,
        manifest: &AiEgressManifest,
    ) -> Result<AiEgressDecision, AiError> {
        self.decide_egress(
            principal_reference,
            manifest,
            self.resolve_durable_principal(principal_reference),
        )
        .await
    }

    async fn decide_egress(
        &self,
        principal_reference: &PrincipalReference,
        manifest: &AiEgressManifest,
        principal: impl Future<Output = Result<agql_auth::ResolvedPrincipal, AiError>>,
    ) -> Result<AiEgressDecision, AiError> {
        if let Err(reason) = self.deployment_egress.evaluate(manifest) {
            return Ok(AiEgressDecision::deny(
                manifest,
                reason,
                "deployment-boundary",
                &principal_reference.subject,
            ));
        }
        Ok(self
            .egress_policy
            .authorize(&principal.await?, manifest)
            .await)
    }

    pub(crate) async fn authorize_tool_source_egress(
        &self,
        principal_reference: &PrincipalReference,
        manifest: &AiEgressManifest,
        sources: &[crate::AiToolResultDisclosureContext],
    ) -> Result<AiEgressDecision, AiError> {
        if sources.iter().any(|source| {
            source.current_principal_reference() != principal_reference
                || !self.tool_catalog.descriptors().any(|descriptor| {
                    descriptor.fingerprint == source.execution_provenance().tool_fingerprint()
                })
        }) {
            return Err(AiError::EgressDenied);
        }
        if let Err(reason) = crate::tool_media::evaluate_tool_source_boundaries(
            &self.deployment_egress,
            &self.tool_result_egress_boundaries,
            manifest,
            sources,
        ) {
            return Ok(AiEgressDecision::deny(
                manifest,
                reason,
                "deployment-tool-source-boundary",
                &principal_reference.subject,
            ));
        }
        let principal = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            principal_reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        Ok(self
            .egress_policy
            .authorize_tool_sources(&principal, manifest, sources)
            .await)
    }
}
