use serde_json::Value;

use super::catalog::AiToolCatalog;
use crate::{
    AiApprovalRule, AiCompiledGraphqlMutation, AiCompiledGraphqlQuery,
    AiCompiledGraphqlSubscription, AiError, AiGraphqlQueryCapability, AiToolId,
    AiToolOperationDomain, AiToolOperationKind, AiToolRisk, DataClassification,
    ModelToolDefinition, ToolMaturity,
};

impl AiToolCatalog {
    /// Compact typed signature of one registered replayable subscription
    /// capability, as the capability broker's describe and describe-type
    /// return it.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an absent capability or a schema that cannot
    /// be rendered.
    pub fn subscription_capability_signature(
        &self,
        id: &AiToolId,
    ) -> Result<crate::AiCapabilitySignature, AiError> {
        self.subscription_capabilities
            .get(id)
            .ok_or(AiError::Forbidden)?
            .capability_signature()
    }

    /// Projects one registered automatic query capability for a provider.
    ///
    /// The provider receives a closed typed plan schema. It never receives a
    /// GraphQL document, target, credential, or authorization rule.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an absent capability or malformed provider
    /// alias.
    pub fn query_capability_model_definition(
        &self,
        id: &AiToolId,
        provider_name: impl Into<String>,
    ) -> Result<ModelToolDefinition, AiError> {
        let capability = self.query_capabilities.get(id).ok_or(AiError::Forbidden)?;
        let definition = ModelToolDefinition {
            tool_id: capability.id().as_str().to_owned(),
            provider_name: provider_name.into(),
            fingerprint: capability.fingerprint().to_owned(),
            description: capability.description().to_owned(),
            parameters: capability.compact_argument_schema().clone(),
            strict: true,
            defer_loading: false,
        };
        definition.validate().map_err(|_| {
            AiError::InvalidConfiguration("automatic query provider alias is invalid".to_owned())
        })?;
        Ok(definition)
    }

    /// Renders the plan schema of one registered automatic query capability
    /// with each repeated input type defined once.
    ///
    /// The result is a lossless rendering of the schema
    /// [`Self::query_capability_model_definition`] projects. It is what the
    /// fixed broker's describe returns; plans are still validated against the
    /// unchanged schema.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an absent capability or a schema that cannot
    /// be rendered.
    pub fn query_capability_shared_type_plan_schema(
        &self,
        id: &AiToolId,
    ) -> Result<crate::AiSharedTypePlanSchema, AiError> {
        self.query_capabilities
            .get(id)
            .ok_or(AiError::Forbidden)?
            .shared_type_plan_schema()
    }

    /// Compact typed signature of one registered automatic query capability,
    /// as broker version 2's describe and describe-type return it.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an absent capability or a schema that cannot
    /// be rendered.
    pub fn query_capability_signature(
        &self,
        id: &AiToolId,
    ) -> Result<crate::AiCapabilitySignature, AiError> {
        self.query_capabilities
            .get(id)
            .ok_or(AiError::Forbidden)?
            .capability_signature()
    }

    /// Compiles one provider-authored typed plan against the exact registered
    /// semantic capability.
    ///
    /// A broker call for an ungrouped count omits the grouping argument. The
    /// catalog translates that call to the aggregate's closed plan before
    /// compilation.
    ///
    /// Compilation does not authorize or execute the query.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an absent capability or invalid closed plan.
    pub fn compile_query_capability(
        &self,
        id: &AiToolId,
        expected_capability_fingerprint: &str,
        mut plan: serde_json::Value,
    ) -> Result<AiCompiledGraphqlQuery, AiError> {
        let capability = self.exact_query_capability(id, expected_capability_fingerprint)?;
        if capability.is_aggregate() {
            normalize_broker_ungrouped_count(&mut plan, capability.compact_argument_schema());
        }
        capability.compile_compact(plan)
    }

    /// Whether one registered automatic query capability returns continuable
    /// keyset pages ([`AiGraphqlQueryCapability::supports_continuation`]).
    ///
    /// An absent capability reports `false`.
    pub fn query_capability_supports_continuation(&self, id: &AiToolId) -> bool {
        self.query_capabilities
            .get(id)
            .is_some_and(AiGraphqlQueryCapability::supports_continuation)
    }

    /// Compiles one provider-authored compact plan as a continuable keyset
    /// page of the exact registered capability
    /// ([`AiGraphqlQueryCapability::compile_compact_page`]).
    ///
    /// Compilation does not authorize or execute the query.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an absent or drifted capability, a root
    /// without continuation, or an invalid plan or cursor.
    pub fn compile_query_capability_page(
        &self,
        id: &AiToolId,
        expected_capability_fingerprint: &str,
        plan: serde_json::Value,
        after: Option<&str>,
    ) -> Result<AiCompiledGraphqlQuery, AiError> {
        let capability = self.exact_query_capability(id, expected_capability_fingerprint)?;
        capability.compile_compact_page(plan, after)
    }

    pub(crate) fn exact_query_capability(
        &self,
        id: &AiToolId,
        fingerprint: &str,
    ) -> Result<&AiGraphqlQueryCapability, AiError> {
        self.query_capabilities
            .get(id)
            .filter(|capability| capability.fingerprint() == fingerprint)
            .ok_or(AiError::Forbidden)
    }

    /// Projects one registered classified mutation capability for a provider.
    ///
    /// The provider receives only the closed typed plan schema and model-safe
    /// description. It receives no GraphQL document, target, credential,
    /// approval token, or authorization rule.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an absent capability or malformed provider
    /// alias.
    pub fn mutation_capability_model_definition(
        &self,
        id: &AiToolId,
        provider_name: impl Into<String>,
    ) -> Result<ModelToolDefinition, AiError> {
        let capability = self
            .mutation_capabilities
            .get(id)
            .ok_or(AiError::Forbidden)?;
        let definition = ModelToolDefinition {
            tool_id: capability.id().as_str().to_owned(),
            provider_name: provider_name.into(),
            fingerprint: capability.fingerprint().to_owned(),
            description: capability.description().to_owned(),
            parameters: capability.compact_argument_schema().clone(),
            strict: true,
            defer_loading: false,
        };
        definition.validate().map_err(|_| {
            AiError::InvalidConfiguration(
                "classified mutation provider alias is invalid".to_owned(),
            )
        })?;
        Ok(definition)
    }

    /// Compact typed signature of one registered classified mutation
    /// capability, as the capability broker's describe and describe-type
    /// return it.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an absent capability or a schema that cannot
    /// be rendered.
    pub fn mutation_capability_signature(
        &self,
        id: &AiToolId,
    ) -> Result<crate::AiCapabilitySignature, AiError> {
        self.mutation_capabilities
            .get(id)
            .ok_or(AiError::Forbidden)?
            .capability_signature()
    }

    /// Compiles one provider-authored typed mutation plan against the exact
    /// registered semantic capability.
    ///
    /// Compilation neither authorizes nor executes the mutation and cannot
    /// satisfy one-shot approval.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an absent capability, stale fingerprint, or
    /// invalid closed plan.
    pub fn compile_mutation_capability(
        &self,
        id: &AiToolId,
        expected_capability_fingerprint: &str,
        plan: serde_json::Value,
    ) -> Result<AiCompiledGraphqlMutation, AiError> {
        let capability = self
            .mutation_capabilities
            .get(id)
            .ok_or(AiError::Forbidden)?;
        if capability.fingerprint() != expected_capability_fingerprint {
            return Err(AiError::Forbidden);
        }
        capability.compile_compact(plan)
    }

    /// Projects one registered subscription capability for a provider.
    ///
    /// The definition contains only the finite typed plan schema; it exposes
    /// no GraphQL document, target, cursor, transport, or credential.
    ///
    /// # Errors
    ///
    /// Returns an error for an absent capability or invalid provider alias.
    pub fn subscription_capability_model_definition(
        &self,
        id: &AiToolId,
        provider_name: impl Into<String>,
    ) -> Result<ModelToolDefinition, AiError> {
        let capability = self
            .subscription_capabilities
            .get(id)
            .ok_or(AiError::Forbidden)?;
        let definition = ModelToolDefinition {
            tool_id: capability.id().as_str().to_owned(),
            provider_name: provider_name.into(),
            fingerprint: capability.fingerprint().to_owned(),
            description: capability.description().to_owned(),
            parameters: capability.compact_argument_schema().clone(),
            strict: true,
            defer_loading: false,
        };
        definition.validate().map_err(|_| {
            AiError::InvalidConfiguration(
                "automatic subscription provider alias is invalid".to_owned(),
            )
        })?;
        Ok(definition)
    }

    /// Compiles one closed provider-authored subscription plan.
    ///
    /// Compilation does not register a replay source, authorize a principal,
    /// open a subscription, persist a waiter, or disclose an event.
    ///
    /// # Errors
    ///
    /// Returns an error for an absent/stale capability or invalid typed plan.
    pub fn compile_subscription_capability(
        &self,
        id: &AiToolId,
        expected_capability_fingerprint: &str,
        plan: serde_json::Value,
    ) -> Result<AiCompiledGraphqlSubscription, AiError> {
        let capability = self
            .subscription_capabilities
            .get(id)
            .ok_or(AiError::Forbidden)?;
        if capability.fingerprint() != expected_capability_fingerprint {
            return Err(AiError::Forbidden);
        }
        capability.compile_compact(plan)
    }

    pub(crate) fn compile_subscription_capability_with_changed_where_ceiling(
        &self,
        id: &AiToolId,
        expected_capability_fingerprint: &str,
        plan: serde_json::Value,
        ceiling: DataClassification,
    ) -> Result<AiCompiledGraphqlSubscription, AiError> {
        let capability = self
            .subscription_capabilities
            .get(id)
            .ok_or(AiError::Forbidden)?;
        if capability.fingerprint() != expected_capability_fingerprint {
            return Err(AiError::Forbidden);
        }
        capability.compile_compact_with_changed_where_ceiling(plan, ceiling)
    }

    /// Builds one provider-facing definition from the exact registered
    /// read-only descriptor.
    ///
    /// This is a canonical projection of catalog metadata, not a second tool
    /// declaration and not authorization. The caller supplies only the
    /// provider-safe alias used to correlate one model request; the stable ID,
    /// description, argument schema, and fingerprint are copied from the
    /// registered descriptor. Ordinary policy, current-principal, delegated
    /// authority, resolver, and disclosure checks still run when a plan is
    /// built and when a call executes.
    ///
    /// # Errors
    ///
    /// Returns a safe error when the tool is absent, is not an idempotent
    /// read-only application query, or the provider alias is malformed.
    pub fn read_only_model_definition(
        &self,
        id: &AiToolId,
        provider_name: impl Into<String>,
    ) -> Result<ModelToolDefinition, AiError> {
        let descriptor = self.descriptor(id).ok_or(AiError::Forbidden)?;
        if descriptor.operation_kind != AiToolOperationKind::Query
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.maturity != ToolMaturity::ReadOnly
            || descriptor.risk != AiToolRisk::ReadOnly
            || descriptor.approval != AiApprovalRule::None
            || !descriptor.idempotent
        {
            return Err(AiError::Forbidden);
        }
        let definition = ModelToolDefinition {
            tool_id: descriptor.id.as_str().to_owned(),
            provider_name: provider_name.into(),
            fingerprint: descriptor.fingerprint.clone(),
            description: descriptor.description.clone(),
            parameters: descriptor.argument_schema.clone(),
            strict: true,
            defer_loading: false,
        };
        definition.validate().map_err(|_| {
            AiError::InvalidConfiguration("provider-facing tool alias is invalid".to_owned())
        })?;
        Ok(definition)
    }
}

/// Bridges the scalar-path broker wrapper to a fixed-result aggregate plan.
/// Preserve explicit grouping and any nonempty or malformed wrapper fields
/// for the strict compiler to validate.
fn normalize_broker_ungrouped_count(plan: &mut Value, schema: &Value) {
    let Some(plan) = plan.as_object_mut() else {
        return;
    };
    // Only the fixed broker's query wrapper is eligible for translation.
    if plan.keys().any(|name| {
        !matches!(
            name.as_str(),
            "arguments"
                | "selections"
                | "relationshipArguments"
                | "relationshipMaximumItems"
                | "maximumItems"
        )
    }) || !matches!(plan.get("selections"), Some(Value::Array(items)) if items.is_empty())
        || !["relationshipArguments", "relationshipMaximumItems"]
            .iter()
            .all(|name| matches!(plan.get(*name), Some(Value::Object(options)) if options.is_empty()))
    {
        return;
    }
    let Some(arguments) = plan.get_mut("arguments").and_then(Value::as_object_mut) else {
        return;
    };
    let Some(metrics) = arguments
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("metrics"))
        .and_then(|(_, value)| value.as_array())
    else {
        return;
    };
    if metrics.is_empty()
        || !metrics.iter().all(|metric| {
            metric.as_object().is_some_and(|metric| {
                metric.iter().any(|(name, value)| {
                    name.eq_ignore_ascii_case("operator") && value.as_str() == Some("COUNT")
                })
            })
        })
    {
        return;
    }
    // The target can use a different argument naming convention from the host.
    // Read the exact grouping name from its registered closed schema.
    let is_group_by =
        |name: &str| name.eq_ignore_ascii_case("groupBy") || name.eq_ignore_ascii_case("group_by");
    let Some(required) = schema
        .pointer("/properties/arguments/required")
        .and_then(Value::as_array)
    else {
        return;
    };
    let mut grouping_names = required
        .iter()
        .filter_map(Value::as_str)
        .filter(|name| is_group_by(name));
    let Some(group_by) = grouping_names.next() else {
        return;
    };
    if grouping_names.next().is_some()
        || schema["properties"]["arguments"]["properties"][group_by]["type"] != "array"
        || arguments.keys().any(|name| is_group_by(name))
    {
        return;
    }
    arguments.insert(group_by.to_owned(), Value::Array(Vec::new()));
    plan.remove("selections");
    plan.remove("relationshipArguments");
    plan.remove("relationshipMaximumItems");
}
