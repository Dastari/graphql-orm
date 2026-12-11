use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use graphql_orm::graphql::orm::{GraphqlOperationCatalog, GraphqlOperationKind};

use super::catalog::{AiToolCatalog, RegisteredAiTool};
use crate::control_plane::{document_has_exact_operation, document_invokes_control_plane};
use crate::{
    AiDisclosureSchema, AiError, AiGeneratedGraphqlOperationPolicy, AiGraphqlToolManifestCatalog,
    AiToolDescriptor, AiToolOperationDomain, AiToolOperationKind,
    AiValidatedGraphqlToolManifestEntry, DataClassification,
    validate_graphql_tool_against_finished_schema,
};

pub(super) const JSON_SCHEMA_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

impl AiToolCatalog {
    /// Registers an internal descriptor without exposing it.
    ///
    /// # Errors
    ///
    /// Returns a configuration error for a GraphQL document or operation
    /// contract, or [`AiError::AlreadyExists`] for a duplicate stable ID.
    pub fn register(&mut self, descriptor: AiToolDescriptor) -> Result<(), AiError> {
        if descriptor.operation_kind != AiToolOperationKind::Internal {
            return Err(AiError::InvalidConfiguration(
                "application tools require a static disclosure schema".to_owned(),
            ));
        }
        if !descriptor.document.trim().is_empty() || descriptor.graphql_contract.is_some() {
            return Err(AiError::InvalidConfiguration(
                "internal tools cannot carry a GraphQL document or operation contract".to_owned(),
            ));
        }
        self.register_validated(descriptor, None)
    }

    /// Registers a GraphQL tool with its exact static disclosure schema.
    /// Registration remains discovery only and does not enable the tool.
    ///
    /// Pass the exact finished SDL of the target that owns the document. Its
    /// SHA-256 fingerprint must match the descriptor's operation contract.
    ///
    /// # Errors
    ///
    /// Returns a safe error for duplicate IDs, forbidden operation domains,
    /// introspection/AI-control-plane documents, a document that does not
    /// contain exactly one operation of the declared kind and contract name,
    /// stale contract bindings, or mapped transient arguments.
    pub fn register_with_disclosure(
        &mut self,
        finished_sdl: &str,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
    ) -> Result<(), AiError> {
        validate_graphql_tool_against_finished_schema(&descriptor, finished_sdl)?;
        self.register_validated_custom(descriptor, disclosure_schema)
    }

    fn register_validated_custom(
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
    /// classification, subscriptions, mapped transient arguments, or other
    /// disclosure or catalog validation failures.
    pub fn register_generated_with_disclosure(
        &mut self,
        finished_sdl: &str,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError> {
        validate_graphql_tool_against_finished_schema(&descriptor, finished_sdl)?;
        self.register_validated_generated(
            descriptor,
            disclosure_schema,
            operation_catalog,
            operation_policy,
        )
    }

    fn register_validated_generated(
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
        if contract.disclosure_schema_fingerprint != disclosure_schema.fingerprint()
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
            media.validate_disclosure(disclosure.root())?;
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
        validated: AiValidatedGraphqlToolManifestEntry<'_>,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError> {
        let entry = validated.entry();
        self.register_validated_generated(
            entry.descriptor.clone(),
            entry.disclosure_schema.clone(),
            operation_catalog,
            operation_policy,
        )
    }

    fn register_custom_manifest_entry(
        &mut self,
        validated: AiValidatedGraphqlToolManifestEntry<'_>,
    ) -> Result<(), AiError> {
        let entry = validated.entry();
        self.register_validated_custom(entry.descriptor.clone(), entry.disclosure_schema.clone())
    }

    fn register_aggregated_manifest_entry(
        &mut self,
        validated: AiValidatedGraphqlToolManifestEntry<'_>,
    ) -> Result<(), AiError> {
        let entry = validated.entry();
        self.register_disclosed(entry.descriptor.clone(), entry.disclosure_schema.clone())
    }
}
