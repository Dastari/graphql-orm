//! Egress authorization and tool-result media preflight checks.

use std::sync::Arc;

use agql_auth::PrincipalReference;

use super::AiRuntime;
use crate::{AiEgressDecision, AiEgressManifest, AiError, AiToolDescriptor, ProviderKind};

impl AiRuntime {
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
        kind: &ProviderKind,
    ) -> Result<(), AiError> {
        if (descriptor.result_media.is_some()
            || descriptor.maximum_classification >= crate::DataClassification::Restricted)
            && !self
                .providers
                .get(kind)
                .is_some_and(|provider| provider.supports_tool_result_source_delivery())
        {
            return Err(AiError::Forbidden);
        }
        if let Some(policy) = &descriptor.result_media {
            self.tool_media_resolver(policy.resolver_id())?;
            if !self.providers.get(kind).is_some_and(|provider| {
                provider.capabilities().image_input
                    && provider.supports_tool_result_image_policy(descriptor)
            }) {
                return Err(AiError::Forbidden);
            }
        }
        Ok(())
    }

    /// Applies deployment hard limits and scope policy to an exact egress
    /// manifest after current-principal rehydration.
    pub async fn authorize_egress(
        &self,
        principal_reference: &PrincipalReference,
        manifest: &AiEgressManifest,
    ) -> Result<AiEgressDecision, AiError> {
        if let Err(reason) = self.deployment_egress.evaluate(manifest) {
            return Ok(AiEgressDecision::deny(
                manifest,
                reason,
                "deployment-boundary",
                &principal_reference.subject,
            ));
        }
        let principal = crate::principal_projection::resolve_current_reference(
            self.principal_resolver.as_ref(),
            principal_reference,
        )
        .await
        .map_err(|_| AiError::ReauthorizationFailed)?;
        Ok(self.egress_policy.authorize(&principal, manifest).await)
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
