use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use graphql_orm::graphql::orm::{GraphqlOperationCatalog, GraphqlOperationKind};

use super::catalog::{AiToolCatalog, RegisteredAiTool};
use crate::control_plane::{
    document_has_exact_operation, document_invokes_control_plane, is_ai_control_plane_root_field,
};
use crate::{
    AiDisclosureSchema, AiError, AiGeneratedGraphqlOperationPolicy,
    AiGraphqlMutationCapabilityCatalog, AiGraphqlQueryCapabilityCatalog,
    AiGraphqlSubscriptionCapabilityCatalog, AiGraphqlToolManifestCatalog, AiToolDescriptor,
    AiToolOperationDomain, AiToolOperationKind, DataClassification,
};

pub(super) const JSON_SCHEMA_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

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
    /// Registers a descriptor without exposing it.
    ///
    /// Static GraphQL variable definitions and the argument JSON Schema are
    /// host-authored and are not cross-checked against each other. Hosts keep
    /// those declarations consistent.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::AlreadyExists`] for duplicate stable IDs.
    pub fn register(&mut self, descriptor: AiToolDescriptor) -> Result<(), AiError> {
        if descriptor.operation_kind != AiToolOperationKind::Internal {
            return Err(AiError::InvalidConfiguration(
                "application tools require a static disclosure schema".to_owned(),
            ));
        }
        self.register_validated(descriptor, None)
    }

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

    /// Registers a GraphQL tool with its exact static disclosure schema.
    /// Registration remains discovery only and does not enable the tool.
    ///
    /// # Errors
    ///
    /// Returns a safe error for duplicate IDs, forbidden operation domains,
    /// introspection/AI-control-plane documents, a document that does not
    /// contain exactly one operation of the declared kind and contract name,
    /// or stale contract bindings.
    pub fn register_with_disclosure(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
    ) -> Result<(), AiError> {
        if descriptor
            .graphql_contract
            .as_ref()
            .is_some_and(|contract| contract.generated_operation().is_some())
        {
            return Err(AiError::InvalidConfiguration(
                "generated operation bindings require catalog revalidation".to_owned(),
            ));
        }
        self.register_disclosed(descriptor, disclosure_schema)
    }

    /// Registers a generated GraphQL resolver after exact catalog and host
    /// domain revalidation.
    ///
    /// The contract must have been created with
    /// [`crate::GraphqlOperationContract::with_generated_operation`]. This method
    /// re-resolves the current exposed catalog coordinate, verifies the
    /// catalog and operation fingerprints, proves that the server-authored
    /// document contains only that root field, and asks the host to classify
    /// the metadata as an application operation. Registration and metadata
    /// discovery still do not enable the tool or authorize resolver access.
    ///
    /// # Errors
    ///
    /// Returns a safe configuration error for a stale/hidden/ambiguous
    /// generated resolver, document or operation-kind drift, a denied host
    /// classification, subscriptions, or any ordinary disclosure/catalog
    /// validation failure.
    pub fn register_generated_with_disclosure(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError> {
        let contract = descriptor.graphql_contract.as_ref().ok_or_else(|| {
            AiError::InvalidConfiguration(
                "generated tools require an exact GraphQL operation contract".to_owned(),
            )
        })?;
        let operation = contract
            .resolve_generated_operation(operation_catalog, &descriptor.document)
            .map_err(|_| {
                AiError::InvalidConfiguration(
                    "generated GraphQL operation contract is stale".to_owned(),
                )
            })?;
        let kind_matches = matches!(
            (descriptor.operation_kind, operation.kind()),
            (AiToolOperationKind::Query, GraphqlOperationKind::Query)
                | (
                    AiToolOperationKind::Mutation,
                    GraphqlOperationKind::Mutation
                )
        );
        if descriptor.operation_domain != AiToolOperationDomain::Application
            || !kind_matches
            || !operation_policy.is_application_operation(operation)
        {
            return Err(AiError::InvalidConfiguration(
                "generated resolver is not an admitted application operation".to_owned(),
            ));
        }
        self.register_disclosed(descriptor, disclosure_schema)
    }

    fn register_disclosed(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
    ) -> Result<(), AiError> {
        if descriptor.operation_kind == AiToolOperationKind::Internal {
            return Err(AiError::InvalidConfiguration(
                "internal tools do not accept GraphQL disclosure schemas".to_owned(),
            ));
        }
        let contract = descriptor.graphql_contract.as_ref().ok_or_else(|| {
            AiError::InvalidConfiguration(
                "application tools require an exact GraphQL operation contract".to_owned(),
            )
        })?;
        if !document_has_exact_operation(
            &descriptor.document,
            descriptor.operation_kind,
            &contract.operation_name,
        ) {
            return Err(AiError::InvalidConfiguration(
                "tool document must contain exactly one operation of the declared kind and name"
                    .to_owned(),
            ));
        }
        disclosure_schema.validate()?;
        if contract.disclosure_schema_fingerprint != disclosure_schema.fingerprint
            || contract.operation_name.trim().is_empty()
            || descriptor.result_projection.trim().is_empty()
            || disclosure_schema
                .maximum_graphql_record_count()
                .is_none_or(|records| records > u64::from(descriptor.maximum_result_records))
        {
            return Err(AiError::InvalidConfiguration(
                "tool disclosure or projection contract is stale".to_owned(),
            ));
        }
        self.register_validated(descriptor, Some(disclosure_schema))
    }

    pub(crate) fn register_compiled_manifest_entry(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
    ) -> Result<(), AiError> {
        self.register_disclosed(descriptor, disclosure_schema)
    }

    fn register_validated(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: Option<AiDisclosureSchema>,
    ) -> Result<(), AiError> {
        if let Some(disclosure) = disclosure_schema.as_ref() {
            disclosure.validate()?;
        }
        if let Some(media) = &descriptor.result_media {
            let disclosure = disclosure_schema.as_ref().ok_or(AiError::Forbidden)?;
            media.validate_disclosure(&disclosure.root)?;
            if media.classification() > descriptor.maximum_classification {
                return Err(AiError::Forbidden);
            }
        }
        let invalid_schema = || {
            AiError::InvalidConfiguration(
                "tool arguments must use a valid JSON Schema 2020-12 contract".to_owned(),
            )
        };
        if !descriptor.has_valid_fingerprint()
            || descriptor
                .argument_schema
                .get("$schema")
                .and_then(serde_json::Value::as_str)
                != Some(JSON_SCHEMA_2020_12)
            || descriptor.browser_result_preview.is_some_and(|preview| {
                preview.maximum_bytes > descriptor.maximum_result_bytes
                    || preview.maximum_records > descriptor.maximum_result_records
                    || preview.maximum_classification > descriptor.maximum_classification
                    || preview.maximum_classification == DataClassification::Secret
            })
        {
            return Err(invalid_schema());
        }
        let argument_validator =
            jsonschema::validator_for(&descriptor.argument_schema).map_err(|_| invalid_schema())?;
        // An internal tool may omit its document; every present document must
        // parse and stay outside the AI control plane and introspection.
        let document_present = descriptor.operation_kind != AiToolOperationKind::Internal
            || !descriptor.document.trim().is_empty();
        if matches!(
            descriptor.operation_domain,
            AiToolOperationDomain::AiControlPlane | AiToolOperationDomain::SchemaIntrospection
        ) || (document_present && document_invokes_control_plane(&descriptor.document))
        {
            return Err(AiError::InvalidConfiguration(
                "AI control-plane and introspection operations cannot be tools".to_owned(),
            ));
        }
        if self.tools.contains_key(&descriptor.id)
            || self.query_capabilities.contains_key(&descriptor.id)
            || self.mutation_capabilities.contains_key(&descriptor.id)
            || self.subscription_capabilities.contains_key(&descriptor.id)
        {
            return Err(AiError::AlreadyExists(descriptor.id.as_str().to_owned()));
        }
        self.tools.insert(
            descriptor.id.clone(),
            RegisteredAiTool {
                descriptor,
                disclosure_schema,
                argument_validator: Arc::new(AssertUnwindSafe(argument_validator)),
            },
        );
        Ok(())
    }
}

impl AiGraphqlToolManifestCatalog for AiToolCatalog {
    fn register_generated_manifest_entry(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError> {
        self.register_generated_with_disclosure(
            descriptor,
            disclosure_schema,
            operation_catalog,
            operation_policy,
        )
    }

    fn register_custom_manifest_entry(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
    ) -> Result<(), AiError> {
        self.register_with_disclosure(descriptor, disclosure_schema)
    }

    fn register_aggregated_manifest_entry(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
    ) -> Result<(), AiError> {
        self.register_compiled_manifest_entry(descriptor, disclosure_schema)
    }
}
