use super::super::catalog::AiToolCatalog;
use crate::control_plane::is_ai_control_plane_root_field;
use crate::{
    AiError, AiGraphqlMutationCapabilityCatalog, AiGraphqlQueryCapabilityCatalog,
    AiGraphqlSubscriptionCapabilityCatalog,
};

/// Tells operators which roots a catalogue left out. An excluded root is
/// unavailable to the model, and nothing else reports that at startup.
fn warn_excluded_capabilities(excluded: &[crate::AiGraphqlCapabilityExclusion]) {
    for exclusion in excluded {
        tracing::warn!(
            root = exclusion.field_name(),
            operation_kind = ?exclusion.operation_kind(),
            schema_bytes = exclusion.schema_bytes(),
            maximum_schema_bytes = exclusion.maximum_schema_bytes(),
            "generated AI capability excluded: its compact schema exceeds the provider contract"
        );
    }
}

/// Refuses a generated capability set that contains any AI control-plane root.
///
/// Registration is all-or-nothing, so one control-plane root refuses the set.
fn reject_control_plane_capabilities<'a>(
    mut field_names: impl Iterator<Item = &'a str>,
) -> Result<(), AiError> {
    if field_names.any(is_ai_control_plane_root_field) {
        return Err(AiError::InvalidConfiguration(
            "AI control-plane operations cannot be generated capabilities".to_owned(),
        ));
    }
    Ok(())
}

impl AiToolCatalog {
    /// Registers a complete automatic query-capability set for discovery.
    ///
    /// Registration is all-or-nothing and grants no execution authority. The
    /// host must separately install current-principal, target, resolver, and
    /// disclosure policy before a compiled query can execute.
    ///
    /// # Errors
    ///
    /// Returns an error for a stable-ID collision with a static tool or
    /// previously registered automatic query capability.
    pub fn register_query_capability_catalog(
        &mut self,
        catalog: &AiGraphqlQueryCapabilityCatalog,
    ) -> Result<(), AiError> {
        warn_excluded_capabilities(catalog.excluded_capabilities());
        reject_control_plane_capabilities(
            catalog
                .capabilities()
                .map(|capability| capability.field_name()),
        )?;
        for capability in catalog.capabilities() {
            if self.tools.contains_key(capability.id())
                || self.query_capabilities.contains_key(capability.id())
                || self.mutation_capabilities.contains_key(capability.id())
                || self.subscription_capabilities.contains_key(capability.id())
            {
                return Err(AiError::AlreadyExists(capability.id().as_str().to_owned()));
            }
        }
        self.query_capabilities.extend(
            catalog
                .capabilities()
                .map(|capability| (capability.id().clone(), capability.clone())),
        );
        Ok(())
    }

    /// Registers a complete classified mutation-capability set for discovery.
    ///
    /// Registration grants neither execution authority nor approval. The
    /// runtime must separately admit the exact target/schema/catalogue binding
    /// and apply the classified automatic or one-shot supervised path.
    ///
    /// # Errors
    ///
    /// Returns an error for a stable-ID collision with any registered tool or
    /// generated capability.
    pub fn register_mutation_capability_catalog(
        &mut self,
        catalog: &AiGraphqlMutationCapabilityCatalog,
    ) -> Result<(), AiError> {
        warn_excluded_capabilities(catalog.excluded_capabilities());
        reject_control_plane_capabilities(
            catalog
                .capabilities()
                .map(|capability| capability.field_name()),
        )?;
        for capability in catalog.capabilities() {
            if self.tools.contains_key(capability.id())
                || self.query_capabilities.contains_key(capability.id())
                || self.mutation_capabilities.contains_key(capability.id())
                || self.subscription_capabilities.contains_key(capability.id())
            {
                return Err(AiError::AlreadyExists(capability.id().as_str().to_owned()));
            }
        }
        self.mutation_capabilities.extend(
            catalog
                .capabilities()
                .map(|capability| (capability.id().clone(), capability.clone())),
        );
        Ok(())
    }

    /// Registers a complete replayable subscription-capability set.
    ///
    /// Registration publishes only a closed typed plan contract. It neither
    /// registers a durable source nor grants execution or disclosure authority.
    ///
    /// # Errors
    ///
    /// Returns an error for a stable-ID collision with any registered tool or
    /// generated capability.
    pub fn register_subscription_capability_catalog(
        &mut self,
        catalog: &AiGraphqlSubscriptionCapabilityCatalog,
    ) -> Result<(), AiError> {
        warn_excluded_capabilities(catalog.excluded_capabilities());
        reject_control_plane_capabilities(
            catalog
                .capabilities()
                .map(|capability| capability.field_name()),
        )?;
        for capability in catalog.capabilities() {
            if self.tools.contains_key(capability.id())
                || self.query_capabilities.contains_key(capability.id())
                || self.mutation_capabilities.contains_key(capability.id())
                || self.subscription_capabilities.contains_key(capability.id())
            {
                return Err(AiError::AlreadyExists(capability.id().as_str().to_owned()));
            }
        }
        self.subscription_capabilities.extend(
            catalog
                .capabilities()
                .map(|capability| (capability.id().clone(), capability.clone())),
        );
        Ok(())
    }
}
