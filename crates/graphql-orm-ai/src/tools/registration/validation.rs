use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use super::super::catalog::{AiToolCatalog, RegisteredAiTool};
use super::JSON_SCHEMA_2020_12;
use crate::control_plane::document_invokes_control_plane;
use crate::{
    AiDisclosureSchema, AiError, AiToolDescriptor, AiToolOperationDomain, AiToolOperationKind,
    DataClassification,
};

impl AiToolCatalog {
    pub(super) fn register_validated(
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
