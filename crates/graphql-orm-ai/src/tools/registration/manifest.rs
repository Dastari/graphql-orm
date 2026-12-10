use graphql_orm::graphql::orm::GraphqlOperationCatalog;

use super::super::catalog::AiToolCatalog;
use crate::{
    AiDisclosureSchema, AiError, AiGeneratedGraphqlOperationPolicy, AiGraphqlToolManifestCatalog,
    AiToolDescriptor,
};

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
