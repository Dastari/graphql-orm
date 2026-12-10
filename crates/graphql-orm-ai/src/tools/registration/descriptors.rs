use graphql_orm::graphql::orm::{GraphqlOperationCatalog, GraphqlOperationKind};

use super::super::catalog::AiToolCatalog;
use crate::control_plane::document_has_exact_operation;
use crate::{
    AiDisclosureSchema, AiError, AiGeneratedGraphqlOperationPolicy, AiToolDescriptor,
    AiToolOperationDomain, AiToolOperationKind,
};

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
}
