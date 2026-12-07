//! Bounded subscription capabilities, subscription catalogues, and compiled subscriptions.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use graphql_orm_operation_catalog::{
    GraphqlOperationKind, GraphqlSemanticCatalog, GraphqlSubscriptionConditionOperator,
    GraphqlSubscriptionReplayMode,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    AiDisclosureSchema, AiError, AiSharedTypePlanSchema, AiToolDescriptor, AiToolId,
    DataClassification, GraphqlExecutionTargetId, execution::ValidatedSemanticCatalog,
};

use super::*;

/// Immutable deployment ceilings for bounded subscription capabilities.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiGraphqlSubscriptionCapabilityLimits {
    /// Shared finite input, selection, result, catalogue, and SDL ceilings.
    pub query: AiGraphqlQueryCapabilityLimits,
    /// Deployment maximum duration of one suspended observation.
    pub maximum_duration_seconds: u32,
    /// Deployment maximum events examined by one observation.
    pub maximum_events: u32,
    /// Effective inclusion-list limit of the GraphQL target's database.
    /// Omit to publish equality predicates only. This is independent of the
    /// database used to store AI state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub changed_where_target_maximum_items: Option<u32>,
}

impl AiGraphqlSubscriptionCapabilityLimits {
    /// Creates validated subscription ceilings.
    ///
    /// # Errors
    ///
    /// Returns an error for invalid shared limits or zero/excessive wait
    /// bounds.
    pub fn new(
        query: AiGraphqlQueryCapabilityLimits,
        maximum_duration_seconds: u32,
        maximum_events: u32,
    ) -> Result<Self, AiError> {
        validate_limits(query)?;
        if maximum_duration_seconds == 0
            || maximum_duration_seconds > 31_536_000
            || maximum_events == 0
            || maximum_events > 1_000_000
        {
            return Err(configuration_error(
                "automatic subscription capability limits are invalid",
            ));
        }
        Ok(Self {
            query,
            maximum_duration_seconds,
            maximum_events,
            changed_where_target_maximum_items: None,
        })
    }
}

impl Default for AiGraphqlSubscriptionCapabilityLimits {
    fn default() -> Self {
        Self {
            query: AiGraphqlQueryCapabilityLimits::default(),
            maximum_duration_seconds: 3_600,
            maximum_events: 1_000,
            changed_where_target_maximum_items: None,
        }
    }
}

/// One closed top-level event predicate for a bounded subscription wait.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiGraphqlSubscriptionCondition {
    /// Exact selected event field.
    pub field: String,
    /// Exact operator admitted by canonical subscription semantics.
    pub operator: GraphqlSubscriptionConditionOperator,
    /// Typed comparison value validated against the finished SDL.
    pub value: Value,
}

/// Closed provider-authored bounded subscription plan.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiGraphqlSubscriptionPlan {
    /// Exact typed root arguments.
    #[serde(default)]
    pub arguments: Map<String, Value>,
    /// Selected public scalar or enum fields; every value must be `true`.
    #[serde(default)]
    pub fields: BTreeMap<String, bool>,
    /// Explicit nested relational selections.
    #[serde(default)]
    pub relationships: BTreeMap<String, AiGraphqlRelationshipQueryPlan>,
    /// Optional closed completion predicate. Absence means the next event.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<AiGraphqlSubscriptionCondition>,
    /// Positive bounded observation timeout.
    pub timeout_seconds: u32,
    /// Positive bounded number of events examined.
    pub maximum_events: u32,
}

/// Compact provider-facing bounded subscription plan.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiCompactGraphqlSubscriptionPlan {
    /// Exact typed root arguments.
    #[serde(default)]
    pub arguments: Map<String, Value>,
    /// Explicit public scalar selection paths.
    pub selections: Vec<String>,
    /// Typed arguments keyed by selected relationship path.
    #[serde(default)]
    pub relationship_arguments: BTreeMap<String, Map<String, Value>>,
    /// Positive collection bounds keyed by selected relationship path.
    #[serde(default)]
    pub relationship_maximum_items: BTreeMap<String, u32>,
    /// Optional closed completion predicate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub condition: Option<AiGraphqlSubscriptionCondition>,
    /// Positive bounded observation timeout.
    pub timeout_seconds: u32,
    /// Positive bounded number of events examined.
    pub maximum_events: u32,
}

/// One replayable subscription root compiled from finished schema semantics.
#[derive(Clone, Debug)]
pub struct AiGraphqlSubscriptionCapability {
    pub(super) base: AiGraphqlQueryCapability,
    pub(super) condition_values: Arc<BTreeMap<String, PlanSchema>>,
    pub(super) maximum_duration_seconds: u32,
    pub(super) maximum_events: u32,
}

impl AiGraphqlSubscriptionCapability {
    /// Returns the stable capability identity.
    pub fn id(&self) -> &AiToolId {
        self.base.id()
    }

    /// Returns the model-safe semantic description.
    pub fn description(&self) -> &str {
        self.base.description()
    }

    /// Returns the closed finite provider plan schema.
    ///
    /// Subscription capabilities retain their validated verbose plan schema
    /// eagerly and share it across clones.
    pub fn argument_schema(&self) -> &Value {
        self.base.argument_schema()
    }

    /// Returns the compact non-recursive provider-facing subscription schema.
    pub fn compact_argument_schema(&self) -> &Value {
        self.base.compact_argument_schema()
    }

    /// Returns the complete capability fingerprint.
    pub fn fingerprint(&self) -> &str {
        self.base.fingerprint()
    }

    /// Returns the fingerprint of this root's model-facing contract
    /// ([`AiGraphqlQueryCapability::contract_fingerprint`]).
    pub fn contract_fingerprint(&self) -> &str {
        self.base.contract_fingerprint()
    }

    /// Returns the exact public Subscription root field.
    pub fn field_name(&self) -> &str {
        self.base.field_name()
    }

    /// Returns the exact logical execution target.
    pub fn target_id(&self) -> &GraphqlExecutionTargetId {
        self.base.target_id()
    }

    /// Returns the active finished-SDL fingerprint.
    pub fn finished_schema_fingerprint(&self) -> &str {
        self.base.finished_schema_fingerprint()
    }

    /// Returns the exact semantic operation fingerprint.
    pub fn semantic_operation_fingerprint(&self) -> &str {
        self.base.semantic_operation_fingerprint()
    }

    /// Returns conservative per-event result-record bounds owned by the closed compiler.
    pub fn result_record_cost_estimate(&self) -> AiGraphqlResultRecordCostEstimate {
        self.base.result_record_cost_estimate()
    }

    /// Compact typed signature of this subscription's compact plan schema,
    /// built exactly as for a query
    /// ([`AiGraphqlQueryCapability::capability_signature`]).
    ///
    /// It renders the root arguments and selections only. The observation
    /// bounds and completion condition a wait also takes are summarized by
    /// [`Self::observation_summary`]. The value is a presentation: plans are
    /// still validated against the unchanged closed schema and the
    /// capability fingerprint is unaffected.
    ///
    /// # Errors
    ///
    /// Returns an error when the compact schema cannot be rendered.
    pub fn capability_signature(&self) -> Result<crate::AiCapabilitySignature, AiError> {
        self.base.capability_signature()
    }

    fn visible_changed_where_fields<'a>(
        &'a self,
        root: &'a SchemaField,
        ceiling: DataClassification,
    ) -> Option<(&'a str, BTreeSet<&'a str>)> {
        let argument = generated_changed_argument(root, &self.base.operation)?;
        let ceiling = ceiling.min(DataClassification::Restricted);
        let mut visible = BTreeSet::new();
        if let Some(entity) = self.base.changed_where_entity()
            && let Some(fields) =
                self.compact_argument_schema()["properties"]["arguments"]["properties"]
                    .get(argument)
                    .and_then(|projected| projected.get("properties"))
                    .and_then(Value::as_object)
        {
            for name in fields.keys() {
                if entity.fields.iter().any(|field| {
                    field.field_name == name.as_str()
                        && classification(field.classification) <= ceiling
                }) {
                    visible.insert(name.as_str());
                }
            }
        }
        Some((argument, visible))
    }

    fn check_changed_where_ceiling_prevalidated(
        &self,
        plan: &Value,
        ceiling: DataClassification,
    ) -> Result<(), AiError> {
        let root = self
            .base
            .schema
            .operation_root_field(GraphqlOperationKind::Subscription, self.field_name())?;
        if let Some((argument, visible)) = self.visible_changed_where_fields(root, ceiling)
            && let Some(where_value) = plan
                .get("arguments")
                .and_then(Value::as_object)
                .and_then(|arguments| arguments.get(argument))
        {
            let invalid = visible.is_empty()
                || match where_value.as_object() {
                    Some(predicates) => {
                        predicates.keys().any(|key| !visible.contains(key.as_str()))
                    }
                    None => true,
                };
            if invalid {
                let message = if plan.get("fields").is_some() && plan.get("selections").is_none() {
                    "subscription plan does not match the capability schema"
                } else {
                    "compact subscription plan does not match the capability schema"
                };
                return Err(input_error(message));
            }
        }
        Ok(())
    }

    /// Renders the compact signature and plan schema with Changed predicates
    /// above the provider's class ceiling omitted. `Secret` is clamped to
    /// `Restricted`.
    ///
    /// # Errors
    ///
    /// Returns an error when the projected schema cannot be rendered.
    pub fn broker_projection(
        &self,
        ceiling: DataClassification,
    ) -> Result<(crate::AiCapabilitySignature, Value), AiError> {
        let mut compact = self.compact_argument_schema().clone();
        let root = self
            .base
            .schema
            .operation_root_field(GraphqlOperationKind::Subscription, self.field_name())?;
        let mut names = self.base.input_type_names().as_ref().clone();
        if let Some((argument, visible)) = self.visible_changed_where_fields(root, ceiling)
            && let Some(arguments) =
                compact["properties"]["arguments"]["properties"].as_object_mut()
            && let Some(projected) = arguments.get_mut(argument)
            && let Some(fields) = projected["properties"].as_object_mut()
        {
            fields.retain(|name, _| visible.contains(name.as_str()));
            if fields.is_empty() {
                arguments.remove(argument);
            } else {
                names.insert(
                    AiSharedTypePlanSchema::type_name_key(projected),
                    "ChangedWhereInput".to_owned(),
                );
            }
        }
        let signature = self.base.signature_for_plan_schema(&compact, &names)?;
        Ok((signature, compact))
    }

    /// Checks a subscription plan's Changed predicate fields against the exact
    /// predicate set visible under the provider's class ceiling. `Secret` is
    /// clamped to `Restricted`.
    ///
    /// Hidden and unknown predicate fields follow the same check in the same
    /// order and return the same error. The ordinary compiler still validates
    /// the rest of the closed schema.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] with the schema-mismatch error when
    /// any Changed predicate field is absent from the ceiling-projected
    /// predicate set, or when the JSON plan exceeds structural prevalidation
    /// bounds.
    pub fn check_changed_where_ceiling(
        &self,
        plan: &Value,
        ceiling: DataClassification,
    ) -> Result<(), AiError> {
        prevalidate_json_plan(&self.base, plan)?;
        self.check_changed_where_ceiling_prevalidated(plan, ceiling)
    }

    /// Largest observation timeout, in seconds, a plan may request.
    pub const fn maximum_duration_seconds(&self) -> u32 {
        self.maximum_duration_seconds
    }

    /// Largest number of events a plan may ask one wait to examine.
    pub const fn maximum_events(&self) -> u32 {
        self.maximum_events
    }

    /// Model-facing summary of the bounded observation one wait takes: the
    /// largest timeout and event count, and each admitted completion
    /// condition field with its operators.
    ///
    /// It is public schema metadata already present in the compact plan
    /// schema, rendered compactly. It carries no authority and changes no
    /// fingerprint.
    pub fn observation_summary(&self) -> Value {
        let conditions = self
            .base
            .operation
            .subscription_observation
            .as_ref()
            .map(|observation| {
                observation
                    .condition_fields
                    .iter()
                    .map(|condition| {
                        json!({
                            "field": condition.field_name,
                            "operators": condition.operators,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        json!({
            "maximumTimeoutSeconds": self.maximum_duration_seconds,
            "maximumEvents": self.maximum_events,
            "conditions": conditions,
        })
    }

    /// Compiles one bounded plan into an immutable subscription contract.
    ///
    /// # Errors
    ///
    /// Returns a safe error for a malformed, stale, hidden, excessive,
    /// unbounded, or semantically unsupported plan.
    pub fn compile(&self, plan: Value) -> Result<AiCompiledGraphqlSubscription, AiError> {
        prevalidate_json_plan(&self.base, &plan)?;
        self.compile_prevalidated(plan)
    }

    fn compile_prevalidated(&self, plan: Value) -> Result<AiCompiledGraphqlSubscription, AiError> {
        let validator = self
            .base
            .argument_plan_schema()
            .validator("subscription capability schema is invalid")?;
        #[cfg(test)]
        SUBSCRIPTION_SCHEMA_VALIDATIONS.with(|count| count.set(count.get() + 1));
        if !validator.is_valid(&plan) {
            return Err(input_error(
                "subscription plan does not match the capability schema",
            ));
        }
        let typed: AiGraphqlSubscriptionPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("subscription plan has an invalid shape"))?;
        if typed.timeout_seconds == 0
            || typed.timeout_seconds > self.maximum_duration_seconds
            || typed.maximum_events == 0
            || typed.maximum_events > self.maximum_events
        {
            return Err(input_error("subscription observation bounds are invalid"));
        }
        validate_subscription_condition(self, &typed)?;
        let query_plan = AiGraphqlQueryPlan {
            arguments: typed.arguments,
            fields: typed.fields,
            relationships: typed.relationships,
            maximum_items: None,
        };
        let compiled =
            self.base
                .compile_typed_plan(query_plan, &plan, GraphqlOperationKind::Subscription)?;
        Ok(AiCompiledGraphqlSubscription {
            capability_fingerprint: compiled.capability_fingerprint,
            plan_fingerprint: compiled.plan_fingerprint,
            descriptor: compiled.descriptor,
            disclosure_schema: compiled.disclosure_schema,
            variables: compiled.variables,
            condition: typed.condition,
            timeout_seconds: typed.timeout_seconds,
            maximum_events: typed.maximum_events,
        })
    }

    /// Compiles one compact bounded subscription through the authoritative
    /// schema-derived compiler.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an invalid condition, bound, public path, or
    /// stale/hidden/excessive selection.
    pub fn compile_compact(&self, plan: Value) -> Result<AiCompiledGraphqlSubscription, AiError> {
        prevalidate_json_plan(&self.base, &plan)?;
        self.compile_compact_prevalidated(plan)
    }

    /// Compiles one compact bounded subscription after checking its Changed
    /// predicate fields against the provider's class ceiling. `Secret` is
    /// clamped to `Restricted`.
    ///
    /// Structural prevalidation runs once before the ceiling check and the
    /// closed schema compiler, so predicate fields omitted by the ceiling and
    /// unknown predicate fields follow the same validation path and return the
    /// same error.
    ///
    /// # Errors
    ///
    /// Returns a safe error for an invalid condition, bound, public path,
    /// stale/hidden/excessive selection, or a Changed predicate outside the
    /// ceiling.
    pub fn compile_compact_with_changed_where_ceiling(
        &self,
        plan: Value,
        ceiling: DataClassification,
    ) -> Result<AiCompiledGraphqlSubscription, AiError> {
        prevalidate_json_plan(&self.base, &plan)?;
        self.check_changed_where_ceiling_prevalidated(&plan, ceiling)?;
        self.compile_compact_prevalidated(plan)
    }

    fn compile_compact_prevalidated(
        &self,
        plan: Value,
    ) -> Result<AiCompiledGraphqlSubscription, AiError> {
        let validator = self
            .base
            .compact_argument_schema
            .validator("compact subscription schema is invalid")?;
        #[cfg(test)]
        COMPACT_SUBSCRIPTION_SCHEMA_VALIDATIONS.with(|count| count.set(count.get() + 1));
        if !validator.is_valid(&plan) {
            if plan.get("fields").is_some() && plan.get("selections").is_none() {
                return self.compile_prevalidated(plan);
            }
            return Err(input_error(
                "compact subscription plan does not match the capability schema",
            ));
        }
        let typed: AiCompactGraphqlSubscriptionPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("compact subscription plan has an invalid shape"))?;
        if typed.timeout_seconds == 0
            || typed.timeout_seconds > self.maximum_duration_seconds
            || typed.maximum_events == 0
            || typed.maximum_events > self.maximum_events
        {
            return Err(input_error("subscription observation bounds are invalid"));
        }
        let expanded = self.base.expand_compact_plan(AiCompactGraphqlQueryPlan {
            arguments: typed.arguments,
            selections: typed.selections,
            relationship_arguments: typed.relationship_arguments,
            relationship_maximum_items: typed.relationship_maximum_items,
            maximum_items: None,
        })?;
        let legacy = AiGraphqlSubscriptionPlan {
            arguments: expanded.arguments.clone(),
            fields: expanded.fields.clone(),
            relationships: expanded.relationships.clone(),
            condition: typed.condition.clone(),
            timeout_seconds: typed.timeout_seconds,
            maximum_events: typed.maximum_events,
        };
        validate_subscription_condition(self, &legacy)?;
        let compiled =
            self.base
                .compile_typed_plan(expanded, &plan, GraphqlOperationKind::Subscription)?;
        Ok(AiCompiledGraphqlSubscription {
            capability_fingerprint: compiled.capability_fingerprint,
            plan_fingerprint: compiled.plan_fingerprint,
            descriptor: compiled.descriptor,
            disclosure_schema: compiled.disclosure_schema,
            variables: compiled.variables,
            condition: typed.condition,
            timeout_seconds: typed.timeout_seconds,
            maximum_events: typed.maximum_events,
        })
    }
}

/// Complete replayable subscription capability set for one finished schema.
#[derive(Clone, Debug)]
pub struct AiGraphqlSubscriptionCapabilityCatalog {
    pub(super) diagnostics: Vec<AiGraphqlCapabilityDiagnostic>,
    pub(super) excluded: Vec<AiGraphqlCapabilityExclusion>,
    pub(super) semantic_catalog_fingerprint: String,
    pub(super) finished_schema_fingerprint: String,
    pub(super) capabilities: BTreeMap<AiToolId, AiGraphqlSubscriptionCapability>,
    pub(super) fingerprint: String,
}

impl AiGraphqlSubscriptionCapabilityCatalog {
    /// Returns host-only diagnostics for capabilities needing undisclosed input values.
    /// These coordinates are never part of provider-facing schemas or exports.
    pub fn diagnostics(&self) -> &[AiGraphqlCapabilityDiagnostic] {
        &self.diagnostics
    }

    /// Returns every replayable subscription left out because its compact
    /// schema exceeds the provider contract. The rest of the target compiled
    /// normally.
    pub fn excluded_capabilities(&self) -> &[AiGraphqlCapabilityExclusion] {
        &self.excluded
    }

    /// Validates every finished-SDL Subscription root and compiles exactly the
    /// roots that declare replay-then-live delivery. Described best-effort
    /// roots remain ineligible and receive no durable execution path.
    ///
    /// # Errors
    ///
    /// Returns an error for schema/semantic drift, missing observation
    /// semantics, invalid replayable bounds, unsafe fields, or capacity
    /// exhaustion that would omit a replayable root.
    pub fn compile(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlSubscriptionCapabilityLimits,
    ) -> Result<Self, AiError> {
        Self::compile_with_options(
            subgraph_id,
            target_id,
            finished_sdl,
            semantic_catalog,
            limits,
            AiGraphqlQueryCapabilityOptions::default(),
        )
    }

    /// Compiles every replayable subscription with an explicit provider
    /// projection policy, including the host's handwritten-input disclosure.
    ///
    /// # Errors
    ///
    /// Returns the same fail-closed errors as [`Self::compile`], or an error
    /// for a stale handwritten-input declaration.
    pub fn compile_with_options(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlSubscriptionCapabilityLimits,
        options: AiGraphqlQueryCapabilityOptions,
    ) -> Result<Self, AiError> {
        validate_public_token(subgraph_id, "subgraph ID")?;
        let shared_semantic_catalog = ValidatedSemanticCatalog::new(semantic_catalog)
            .map_err(|_| configuration_error("semantic catalogue is invalid"))?;
        AiGraphqlSubscriptionCapabilityLimits::new(
            limits.query,
            limits.maximum_duration_seconds,
            limits.maximum_events,
        )?;
        if finished_sdl.len() > limits.query.maximum_schema_bytes as usize {
            return Err(configuration_error("finished GraphQL SDL is too large"));
        }
        let mut schema = FinishedSchema::parse(finished_sdl)?
            .bind_custom_input_disclosure(options.custom_input_disclosure(), semantic_catalog)?;
        schema.changed_where_target_maximum_items = limits.changed_where_target_maximum_items;
        schema.unguarded_changed_entities = options.unguarded_changed_entities.clone();
        let schema = Arc::new(schema);
        validate_semantic_entities_against_schema(&schema, semantic_catalog)?;
        let schema_roots = schema.subscription_root_fields()?;
        let operations = semantic_catalog
            .operations
            .iter()
            .filter(|operation| operation.kind == GraphqlOperationKind::Subscription)
            .collect::<Vec<_>>();
        let semantic_roots = operations
            .iter()
            .map(|operation| operation.field_name.as_str())
            .collect::<BTreeSet<_>>();
        if schema_roots != semantic_roots {
            return Err(configuration_error(
                "finished GraphQL Subscription roots and semantic operations differ",
            ));
        }
        let eligible = operations
            .iter()
            .copied()
            .filter(|operation| {
                operation_result_is_provider_exportable(operation)
                    && operation
                        .subscription_observation
                        .as_ref()
                        .is_some_and(|observation| {
                            observation.replay_mode == GraphqlSubscriptionReplayMode::ReplayThenLive
                        })
            })
            .collect::<Vec<_>>();
        let (eligible, diagnostics) =
            admit_input_capabilities(&schema, semantic_catalog, eligible, limits.query, &options)?;
        if eligible.len() > limits.query.maximum_capabilities as usize {
            return Err(configuration_error(
                "subscription capability capacity would omit active roots",
            ));
        }
        let eligible = eligible
            .iter()
            .map(|operation| operation.field_name.as_str())
            .collect::<BTreeSet<_>>();
        let schema_fingerprint = hex::encode(Sha256::digest(finished_sdl.as_bytes()));
        let mut capabilities = BTreeMap::new();
        let mut excluded = Vec::new();
        for operation in operations {
            let observation = operation
                .subscription_observation
                .as_ref()
                .ok_or_else(|| configuration_error("subscription has no observation semantics"))?;
            if observation.replay_mode != GraphqlSubscriptionReplayMode::ReplayThenLive {
                continue;
            }
            if !operation_result_is_provider_exportable(operation) {
                continue;
            }
            if !eligible.contains(operation.field_name.as_str()) {
                continue;
            }
            let maximum_duration_seconds = observation
                .maximum_duration_seconds
                .ok_or_else(|| configuration_error("subscription duration is unbounded"))?
                .min(limits.maximum_duration_seconds);
            let maximum_events = observation
                .maximum_events
                .ok_or_else(|| configuration_error("subscription event count is unbounded"))?
                .min(limits.maximum_events);
            let capability = match compile_subscription_capability(
                subgraph_id,
                target_id.clone(),
                &schema,
                &schema_fingerprint,
                &shared_semantic_catalog,
                operation,
                limits,
                maximum_duration_seconds,
                maximum_events,
                &options,
            )? {
                CompiledSubscriptionCapability::Included(capability) => *capability,
                CompiledSubscriptionCapability::Excluded(exclusion) => {
                    excluded.push(exclusion);
                    continue;
                }
            };
            if capabilities
                .insert(capability.id().clone(), capability)
                .is_some()
            {
                return Err(configuration_error(
                    "subscription capability identity collides",
                ));
            }
        }
        let total_provider_schema_bytes = capabilities
            .values()
            .try_fold(0_usize, |total, capability| {
                total.checked_add(capability.base.argument_schema_bytes)
            });
        if total_provider_schema_bytes
            .is_none_or(|bytes| bytes > limits.query.maximum_schema_bytes as usize)
        {
            return Err(configuration_error(
                "complete subscription capability schemas exceed deployment capacity",
            ));
        }
        let fingerprint = sha256_json(&json!({
            "version": AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION,
            "semantic_catalog_fingerprint": semantic_catalog.fingerprint,
            "finished_schema_fingerprint": schema_fingerprint,
            "capabilities": capabilities.values().map(|capability| json!({
                "id": capability.id().as_str(),
                "fingerprint": capability.fingerprint(),
            })).collect::<Vec<_>>(),
        }));
        Ok(Self {
            diagnostics,
            excluded,
            semantic_catalog_fingerprint: semantic_catalog.fingerprint.clone(),
            finished_schema_fingerprint: schema_fingerprint,
            capabilities,
            fingerprint,
        })
    }

    /// Returns the exact semantic-catalogue fingerprint.
    pub fn semantic_catalog_fingerprint(&self) -> &str {
        &self.semantic_catalog_fingerprint
    }

    /// Returns the exact finished-SDL fingerprint.
    pub fn finished_schema_fingerprint(&self) -> &str {
        &self.finished_schema_fingerprint
    }

    /// Returns the deterministic complete-catalogue fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns all capabilities ordered by stable ID.
    pub fn capabilities(&self) -> impl Iterator<Item = &AiGraphqlSubscriptionCapability> {
        self.capabilities.values()
    }

    /// Returns one exact capability.
    pub fn capability(&self, id: &AiToolId) -> Option<&AiGraphqlSubscriptionCapability> {
        self.capabilities.get(id)
    }
}

/// Exact compiled subscription observation contract for durable registration.
#[derive(Clone, Debug)]
pub struct AiCompiledGraphqlSubscription {
    pub(super) capability_fingerprint: String,
    pub(super) plan_fingerprint: String,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_schema: AiDisclosureSchema,
    pub(super) variables: Value,
    pub(super) condition: Option<AiGraphqlSubscriptionCondition>,
    pub(super) timeout_seconds: u32,
    pub(super) maximum_events: u32,
}

impl AiCompiledGraphqlSubscription {
    /// Returns the offered capability fingerprint.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Returns the exact complete-plan fingerprint.
    pub fn plan_fingerprint(&self) -> &str {
        &self.plan_fingerprint
    }

    /// Returns the exact server-authored descriptor and document.
    pub fn descriptor(&self) -> &AiToolDescriptor {
        &self.descriptor
    }

    /// Returns the exact disclosure schema for selected event fields.
    pub fn disclosure_schema(&self) -> &AiDisclosureSchema {
        &self.disclosure_schema
    }

    /// Returns the typed root variables.
    pub fn variables(&self) -> &Value {
        &self.variables
    }

    /// Returns the optional closed completion predicate.
    pub fn condition(&self) -> Option<&AiGraphqlSubscriptionCondition> {
        self.condition.as_ref()
    }

    /// Returns the positive observation timeout.
    pub const fn timeout_seconds(&self) -> u32 {
        self.timeout_seconds
    }

    /// Returns the positive event-examination ceiling.
    pub const fn maximum_events(&self) -> u32 {
        self.maximum_events
    }

    /// Decomposes this value for a durable waiter implementation.
    #[allow(clippy::type_complexity)]
    pub fn into_parts(
        self,
    ) -> (
        AiToolDescriptor,
        AiDisclosureSchema,
        Value,
        Option<AiGraphqlSubscriptionCondition>,
        u32,
        u32,
        String,
        String,
    ) {
        (
            self.descriptor,
            self.disclosure_schema,
            self.variables,
            self.condition,
            self.timeout_seconds,
            self.maximum_events,
            self.capability_fingerprint,
            self.plan_fingerprint,
        )
    }
}
