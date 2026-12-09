//! Client-deferred provider definition and compact operation-signature projection.

use crate::{AiError, AiRunLease};

use super::super::application::OrmAiApplicationToolCallService;
use super::super::broker_support::brokered_static_plan_schema;

impl OrmAiApplicationToolCallService {
    /// Projects the exact provider definitions for the capabilities currently
    /// loaded by one client-deferred broker run.
    ///
    /// The definitions are minted from the registered capability catalogue,
    /// never from model output, and are the only definitions the internal
    /// deferred-definition installer accepts.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::Forbidden`] when a loaded capability is no longer a
    /// registered generated read capability, and a safe error when its
    /// provider projection is invalid.
    pub async fn loaded_capability_definitions(
        &self,
        lease: &AiRunLease,
        provider_kind: &crate::ProviderKind,
        delivery: &crate::AiCapabilityDeliveryTurn,
    ) -> Result<Vec<crate::ModelToolDefinition>, AiError> {
        let run = crate::AiCapabilityRunBinding::from_lease(
            lease,
            provider_kind.clone(),
            delivery.session_binding(),
        );
        let mut definitions = Vec::new();
        for binding in delivery.session().loaded_bindings() {
            delivery
                .broker()
                .authorize_execution(lease.principal_reference(), &run, &binding)
                .await?;
            let definition = self
                .runtime
                .tool_catalog()
                .query_capability_model_definition(
                    binding.capability_id(),
                    crate::capability_provider_alias(binding.capability_id()),
                )?;
            if definition.fingerprint != binding.capability_fingerprint() {
                return Err(AiError::Forbidden);
            }
            definitions.push(definition);
        }
        Ok(definitions)
    }

    /// Compact signature of one described operation, from its exact
    /// registered capability, and its inline plan schema when requested.
    ///
    /// The registered capability must still carry the fingerprint the broker
    /// loaded; anything else fails closed.
    pub(super) fn operation_signature(
        &self,
        operation: &crate::AiCapabilityDescribedOperation,
        inline_schema: bool,
    ) -> Result<(crate::AiCapabilitySignature, Option<serde_json::Value>), AiError> {
        if operation.capability_kind() == crate::AiCapabilityKind::ReviewedStatic {
            let descriptor = self.brokered_static_descriptor(
                operation.capability_id(),
                operation.capability_fingerprint(),
            )?;
            let schema = brokered_static_plan_schema(descriptor);
            let signature = crate::AiCapabilitySignature::compile(
                operation.operation_name(),
                crate::AiSharedTypePlanSchema::compile_named(
                    &schema,
                    &std::collections::BTreeMap::new(),
                )?,
            )?;
            return Ok((signature, inline_schema.then_some(schema)));
        }
        let catalog = self.runtime.tool_catalog();
        let definition = catalog.query_capability_model_definition(
            operation.capability_id(),
            crate::capability_provider_alias(operation.capability_id()),
        )?;
        if definition.fingerprint != operation.capability_fingerprint() {
            return Err(AiError::Forbidden);
        }
        let signature = catalog.query_capability_signature(operation.capability_id())?;
        Ok((signature, inline_schema.then_some(definition.parameters)))
    }
}
