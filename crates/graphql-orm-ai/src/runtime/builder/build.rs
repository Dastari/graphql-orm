//! Fail-closed runtime construction validation and assembly.

use std::sync::Arc;

use crate::{AiError, AuthenticatedToolBridge};

use super::super::readiness::{AiRuntimeStartGate, ai_schema_module_fingerprint};
use super::super::types::AiRuntime;
use super::AiRuntimeBuilder;

impl AiRuntimeBuilder {
    /// Validates required security seams and builds a closed runtime.
    ///
    /// # Errors
    ///
    /// Returns an error for a missing or invalid security dependency or
    /// schema-module contract, a registered GraphQL tool or typed
    /// capability with a missing or mismatched target schema pin, an
    /// execution route that names no registered adapter or is ambiguous, or
    /// tool-result media configuration (tools declaring `result_media` or
    /// registered `tool_result_media_resolver` entries) when the
    /// `tool-media-image` feature is disabled.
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

        for descriptor in self.tool_catalog.descriptors() {
            if let Some(contract) = &descriptor.graphql_contract
                && !graphql_targets
                    .matches_schema(&contract.target_id, &contract.schema_fingerprint)
            {
                return Err(AiError::InvalidConfiguration(
                    "GraphQL tool schema binding does not match its active target".to_owned(),
                ));
            }
        }

        self.tool_catalog
            .validate_typed_target_bindings(&graphql_targets)?;

        self.providers.validate_routes()?;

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
            if !cfg!(feature = "tool-media-image")
                && (self
                    .tool_catalog
                    .descriptors()
                    .any(|descriptor| descriptor.result_media.is_some())
                    || !self.tool_result_media_resolvers.is_empty())
            {
                return Err(AiError::InvalidConfiguration(
                    "tool-result media requires the graphql-orm-ai `tool-media-image` feature"
                        .into(),
                ));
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

        let active_capability_targets = Arc::new(
            crate::capability_delivery::ActiveCapabilityTargets::from_catalog(&self.tool_catalog),
        );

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
            active_capability_targets,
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
