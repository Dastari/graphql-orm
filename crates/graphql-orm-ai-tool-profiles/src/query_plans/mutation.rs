//! Typed mutation capabilities, mutation catalogues, and compiled mutations.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use graphql_orm_operation_catalog::{
    AiMutationExecutionPolicy, GeneratedGraphqlOperationCategory, GraphqlOperationKind,
    GraphqlSemanticCatalog, GraphqlSemanticOperationDescriptor,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    AiDisclosureSchema, AiError, AiToolDescriptor, AiToolId, AiToolOperationKind,
    GraphqlExecutionTargetId, execution::ValidatedSemanticCatalog,
};

use super::*;

/// One provider-visible typed mutation capability compiled from canonical semantics.
#[derive(Clone, Debug)]
pub struct AiGraphqlMutationCapability {
    pub(super) base: AiGraphqlQueryCapability,
    pub(super) execution_policy: AiMutationExecutionPolicy,
}

impl AiGraphqlMutationCapability {
    /// Returns the stable target/root capability ID.
    pub fn id(&self) -> &AiToolId {
        self.base.id()
    }

    /// Returns the model-safe mutation description.
    pub fn description(&self) -> &str {
        self.base.description()
    }

    /// Returns the finite JSON Schema 2020-12 mutation-plan contract.
    ///
    /// The verbose schema is validated during catalogue compilation and
    /// materialized lazily from the capability's immutable validated inputs on
    /// first access; clones share the materialized schema.
    pub fn argument_schema(&self) -> &Value {
        self.base.argument_schema()
    }

    /// Returns the compact non-recursive provider-facing mutation schema.
    pub fn compact_argument_schema(&self) -> &Value {
        self.base.compact_argument_schema()
    }

    /// Returns the complete capability fingerprint.
    pub fn fingerprint(&self) -> &str {
        self.base.fingerprint()
    }

    /// Returns the fingerprint of this root's model-facing contract
    /// ([`AiGraphqlQueryCapability::contract_fingerprint`]) and its reviewed
    /// execution classification. Never execution or approval authority.
    pub fn contract_fingerprint(&self) -> String {
        sha256_json(&json!({
            "version": 1,
            "contract": self.base.contract_fingerprint(),
            "execution_policy": self.execution_policy,
        }))
    }

    /// Returns the exact public Mutation root field.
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

    /// Returns the canonical semantic-catalogue fingerprint.
    pub fn semantic_catalog_fingerprint(&self) -> &str {
        self.base.semantic_catalog_fingerprint()
    }

    /// Returns the exact semantic operation fingerprint.
    pub fn semantic_operation_fingerprint(&self) -> &str {
        self.base.semantic_operation_fingerprint()
    }

    /// Returns the reviewed execution classification.
    pub const fn execution_policy(&self) -> AiMutationExecutionPolicy {
        self.execution_policy
    }

    /// Compact typed signature of this mutation for the capability broker.
    ///
    /// It renders [`Self::compact_argument_schema`] exactly as
    /// [`AiGraphqlQueryCapability::capability_signature`] renders a query.
    /// It is model-facing only: plans are still validated against the
    /// unchanged closed schema and the fingerprint is unaffected.
    ///
    /// # Errors
    ///
    /// Returns an error when the compact schema cannot be rendered.
    pub fn capability_signature(&self) -> Result<crate::AiCapabilitySignature, AiError> {
        self.base.capability_signature()
    }

    /// Returns the public entity this mutation was generated for, when it is
    /// a generated entity operation.
    pub fn generated_entity_name(&self) -> Option<&str> {
        self.base.generated_entity_name()
    }

    /// Returns the generated operation category of this mutation, when it
    /// has one.
    pub fn generated_category(&self) -> Option<GeneratedGraphqlOperationCategory> {
        self.base.generated_category()
    }

    /// Returns conservative result-record bounds owned by the closed compiler.
    pub fn result_record_cost_estimate(&self) -> AiGraphqlResultRecordCostEstimate {
        self.base.result_record_cost_estimate()
    }

    /// Compiles one closed mutation plan into an exact server-owned operation.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale, malformed, hidden, prohibited,
    /// excessive, or unbounded plan content.
    pub fn compile(&self, plan: Value) -> Result<AiCompiledGraphqlMutation, AiError> {
        prevalidate_json_plan(&self.base, &plan)?;
        let validator = self
            .base
            .argument_plan_schema()
            .validator("mutation capability schema is invalid")?;
        if !validator.is_valid(&plan) {
            return Err(input_error(
                "mutation plan does not match the capability schema",
            ));
        }
        let typed_plan: AiGraphqlQueryPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("mutation plan has an invalid shape"))?;
        let compiled =
            self.base
                .compile_typed_plan(typed_plan, &plan, GraphqlOperationKind::Mutation)?;
        if compiled.descriptor.operation_kind != AiToolOperationKind::Mutation {
            return Err(configuration_error(
                "compiled mutation capability has invalid operation kind",
            ));
        }
        Ok(AiCompiledGraphqlMutation {
            execution_policy: self.execution_policy,
            compiled,
        })
    }

    /// Compiles one compact provider mutation plan through the authoritative
    /// schema-derived compiler and preserves the reviewed mutation policy.
    ///
    /// # Errors
    ///
    /// Returns a safe error for stale, malformed, hidden, excessive, or
    /// unbounded plan content.
    pub fn compile_compact(&self, plan: Value) -> Result<AiCompiledGraphqlMutation, AiError> {
        prevalidate_json_plan(&self.base, &plan)?;
        let validator = self
            .base
            .compact_argument_schema
            .validator("compact mutation capability schema is invalid")?;
        if !validator.is_valid(&plan) {
            if plan.get("fields").is_some() && plan.get("selections").is_none() {
                return self.compile(plan);
            }
            return Err(input_error(
                "compact mutation plan does not match the capability schema",
            ));
        }
        let compact: AiCompactGraphqlQueryPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("compact mutation plan has an invalid shape"))?;
        let expanded = self.base.expand_compact_plan(compact)?;
        let compiled =
            self.base
                .compile_typed_plan(expanded, &plan, GraphqlOperationKind::Mutation)?;
        Ok(AiCompiledGraphqlMutation {
            execution_policy: self.execution_policy,
            compiled,
        })
    }
}

/// Complete executable mutation capability set for one active finished schema.
///
/// Prohibited mutations are structurally absent rather than merely disabled.
#[derive(Clone, Debug)]
pub struct AiGraphqlMutationCapabilityCatalog {
    pub(super) diagnostics: Vec<AiGraphqlCapabilityDiagnostic>,
    pub(super) excluded: Vec<AiGraphqlCapabilityExclusion>,
    pub(super) semantic_catalog_fingerprint: String,
    pub(super) finished_schema_fingerprint: String,
    pub(super) capabilities: BTreeMap<AiToolId, AiGraphqlMutationCapability>,
    pub(super) fingerprint: String,
}

impl AiGraphqlMutationCapabilityCatalog {
    /// Returns host-only diagnostics for capabilities needing undisclosed input values.
    /// These coordinates are never part of provider-facing schemas or exports.
    pub fn diagnostics(&self) -> &[AiGraphqlCapabilityDiagnostic] {
        &self.diagnostics
    }

    /// Returns every mutation left out because its compact schema exceeds
    /// the provider contract. The rest of the target compiled normally.
    pub fn excluded_capabilities(&self) -> &[AiGraphqlCapabilityExclusion] {
        &self.excluded
    }

    /// Compiles every exposed mutation explicitly classified for AI execution.
    ///
    /// # Errors
    ///
    /// Returns an error for semantic/SDL drift, unsupported shapes, unsafe
    /// inputs/results, collisions, or incomplete admission of a non-prohibited
    /// mutation.
    pub fn compile(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlQueryCapabilityLimits,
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

    /// Compiles every classified mutation with an explicit provider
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
        limits: AiGraphqlQueryCapabilityLimits,
        options: AiGraphqlQueryCapabilityOptions,
    ) -> Result<Self, AiError> {
        validate_public_token(subgraph_id, "subgraph ID")?;
        let shared_semantic_catalog = ValidatedSemanticCatalog::new(semantic_catalog)
            .map_err(|_| configuration_error("semantic catalogue is invalid"))?;
        if finished_sdl.len() > limits.maximum_schema_bytes as usize {
            return Err(configuration_error("finished GraphQL SDL is too large"));
        }
        validate_limits(limits)?;
        let schema = Arc::new(
            FinishedSchema::parse(finished_sdl)?.bind_custom_input_disclosure(
                options.custom_input_disclosure(),
                semantic_catalog,
            )?,
        );
        validate_semantic_entities_against_schema(&schema, semantic_catalog)?;
        let schema_mutation_roots = schema.mutation_root_fields()?;
        let semantic_mutations = semantic_catalog
            .operations
            .iter()
            .filter(|operation| operation.kind == GraphqlOperationKind::Mutation)
            .collect::<Vec<_>>();
        let semantic_mutation_roots = semantic_mutations
            .iter()
            .map(|operation| operation.field_name.as_str())
            .collect::<BTreeSet<_>>();
        if schema_mutation_roots != semantic_mutation_roots {
            return Err(configuration_error(
                "finished GraphQL Mutation roots and semantic operations differ",
            ));
        }
        let classified_for_ai = |operation: &GraphqlSemanticOperationDescriptor| {
            matches!(
                operation.ai_mutation_execution,
                Some(
                    AiMutationExecutionPolicy::Automatic
                        | AiMutationExecutionPolicy::ApprovalRequired
                )
            )
        };
        // A mutation classified for AI execution must not take a transient
        // argument: a plan's arguments are retained with the run. Checked on
        // every classified mutation, before the result-disclosure filter, so
        // such a declaration is always an error and never a silent omission,
        // and before any plan schema is built, so the argument is never
        // offered.
        for operation in semantic_mutations
            .iter()
            .filter(|operation| classified_for_ai(operation))
        {
            let root = schema.mutation_root_field(&operation.field_name)?;
            schema.check_transient_arguments(
                schema.operation_root_name(GraphqlOperationKind::Mutation)?,
                &operation.field_name,
                root,
            )?;
        }
        let executable = semantic_mutations
            .into_iter()
            .filter(|operation| {
                operation_result_is_provider_exportable(operation) && classified_for_ai(operation)
            })
            .collect::<Vec<_>>();
        let (executable, diagnostics) =
            admit_input_capabilities(&schema, semantic_catalog, executable, limits, &options)?;
        if executable.len() > limits.maximum_capabilities as usize {
            return Err(configuration_error(
                "mutation capability capacity would omit active roots",
            ));
        }
        let finished_schema_fingerprint = hex::encode(Sha256::digest(finished_sdl.as_bytes()));
        let mut capabilities = BTreeMap::new();
        let mut excluded = Vec::new();
        for operation in executable {
            let execution_policy = operation
                .ai_mutation_execution
                .ok_or_else(|| configuration_error("mutation execution policy is absent"))?;
            let base = match compile_capability(
                subgraph_id,
                target_id.clone(),
                &schema,
                &finished_schema_fingerprint,
                &shared_semantic_catalog,
                operation,
                limits,
                &options,
                GraphqlOperationKind::Mutation,
            )? {
                CompiledCapability::Included(base) => *base,
                CompiledCapability::Excluded(exclusion) => {
                    excluded.push(exclusion);
                    continue;
                }
            };
            let capability = AiGraphqlMutationCapability {
                base,
                execution_policy,
            };
            if capabilities
                .insert(capability.id().clone(), capability)
                .is_some()
            {
                return Err(configuration_error("mutation capability identity collides"));
            }
        }
        let fingerprint = sha256_json(&json!({
            "version": AI_GRAPHQL_MUTATION_CAPABILITY_VERSION,
            "semantic_catalog_fingerprint": semantic_catalog.fingerprint,
            "finished_schema_fingerprint": finished_schema_fingerprint,
            "capabilities": capabilities.values().map(|capability| json!({
                "id": capability.id().as_str(),
                "fingerprint": capability.fingerprint(),
                "execution_policy": capability.execution_policy(),
            })).collect::<Vec<_>>(),
        }));
        Ok(Self {
            diagnostics,
            excluded,
            semantic_catalog_fingerprint: semantic_catalog.fingerprint.clone(),
            finished_schema_fingerprint,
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

    /// Returns executable mutation capabilities ordered by stable ID.
    pub fn capabilities(&self) -> impl Iterator<Item = &AiGraphqlMutationCapability> {
        self.capabilities.values()
    }

    /// Returns one exact executable mutation capability.
    pub fn capability(&self, id: &AiToolId) -> Option<&AiGraphqlMutationCapability> {
        self.capabilities.get(id)
    }
}

/// Exact server-compiled mutation ready for classified runtime handling.
#[derive(Clone, Debug)]
pub struct AiCompiledGraphqlMutation {
    pub(super) execution_policy: AiMutationExecutionPolicy,
    pub(super) compiled: AiCompiledGraphqlQuery,
}

impl AiCompiledGraphqlMutation {
    /// Returns the reviewed execution classification.
    pub const fn execution_policy(&self) -> AiMutationExecutionPolicy {
        self.execution_policy
    }

    /// Returns the capability fingerprint offered to the provider.
    pub fn capability_fingerprint(&self) -> &str {
        self.compiled.capability_fingerprint()
    }

    /// Returns the exact canonical plan fingerprint.
    pub fn plan_fingerprint(&self) -> &str {
        self.compiled.plan_fingerprint()
    }

    /// Returns the exact dynamic descriptor.
    pub fn descriptor(&self) -> &AiToolDescriptor {
        self.compiled.descriptor()
    }

    /// Returns the selected static disclosure contract.
    pub fn disclosure_schema(&self) -> &AiDisclosureSchema {
        self.compiled.disclosure_schema()
    }

    /// Returns the server-compiled variables.
    pub fn variables(&self) -> &Value {
        self.compiled.variables()
    }

    /// Decomposes the compiled mutation for the runtime execution boundary.
    pub fn into_parts(
        self,
    ) -> (
        AiMutationExecutionPolicy,
        AiToolDescriptor,
        AiDisclosureSchema,
        Value,
    ) {
        let (descriptor, disclosure, variables) = self.compiled.into_parts();
        (self.execution_policy, descriptor, disclosure, variables)
    }
}
