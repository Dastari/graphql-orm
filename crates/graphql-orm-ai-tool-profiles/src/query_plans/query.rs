//! Query plan wire types, query capabilities, query catalogues, and compiled queries.

use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, OnceLock},
};

use graphql_orm_operation_catalog::{
    AiMutationExecutionPolicy, GeneratedGraphqlOperationCategory, GraphqlOperationKind,
    GraphqlResolverCatalog, GraphqlResolverCatalogBindingV1, GraphqlSemanticCatalog,
    GraphqlSemanticFieldMetadata, GraphqlSemanticOperationDescriptor,
    GraphqlSemanticOperationSource,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::{
    AiApprovalRule, AiDisclosureRule, AiDisclosureSchema, AiDisclosureShape, AiError,
    AiSharedTypePlanSchema, AiToolDescriptor, AiToolId, AiToolOperationKind, AiToolRisk,
    DataClassification, GraphqlExecutionTargetId, GraphqlOperationContract, ToolMaturity,
    execution::ValidatedSemanticCatalog,
};

use super::*;

/// Server-side paging state of one continuable keyset page, removed from the
/// resolver response by [`AiCompiledGraphqlQuery::take_page_info`].
///
/// The cursor is opaque resolver state. It is never part of a model-facing
/// result: a caller keeps it server-side and passes it back to
/// [`AiGraphqlQueryCapability::compile_compact_page`] for the next page.
/// Its `Debug` output redacts the cursor.
#[derive(Clone, Eq, PartialEq)]
pub struct AiGraphqlQueryPageInfo {
    /// Whether the resolver reports a further page.
    pub has_next_page: bool,
    /// End cursor of this page, when the resolver returned one within
    /// [`AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES`].
    pub end_cursor: Option<String>,
}

impl std::fmt::Debug for AiGraphqlQueryPageInfo {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiGraphqlQueryPageInfo")
            .field("has_next_page", &self.has_next_page)
            .field(
                "end_cursor",
                &self.end_cursor.as_ref().map(|_| REDACTED_CURSOR),
            )
            .finish()
    }
}

/// Placeholder `Debug` output for a resolver keyset cursor.
const REDACTED_CURSOR: &str = "<redacted cursor>";

impl AiGraphqlQueryPageInfo {
    /// The cursor of the next page, when one exists and can be requested.
    pub fn next_cursor(&self) -> Option<&str> {
        self.end_cursor.as_deref().filter(|_| self.has_next_page)
    }
}

/// Exact page-info field names of one continuable keyset connection, in the
/// finished schema's own field case.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(super) struct KeysetPageInfoFields {
    pub(super) page_info: String,
    pub(super) has_next_page: String,
    pub(super) end_cursor: String,
}

/// Server-owned keyset page input schema of one compiled variable.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub(super) enum ServerPageSchema {
    /// An ordinary variable.
    None,
    /// The server-owned keyset page of a first page.
    Limit,
    /// The server-owned keyset page of a continued page.
    LimitAfter,
}

/// Server-owned page request of one continuable keyset page.
pub(super) struct ServerPage<'a> {
    pub(super) fields: KeysetPageInfoFields,
    pub(super) after: Option<&'a str>,
}

/// Conservative compiler-owned result-record cost bounds for one capability.
///
/// These values describe the largest root and complete selected result the
/// closed compiler can admit. They are planning metadata only: they do not
/// reserve budget, authorize execution, or predict the number of rows an
/// authoritative resolver will actually return.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiGraphqlResultRecordCostEstimate {
    /// Maximum records admitted at the root before relationship expansion.
    pub maximum_root_records: u32,
    /// Maximum records admitted across the complete selected result.
    pub maximum_total_records: u32,
    /// Whether the provider plan must choose an explicit positive root bound.
    pub root_bound_required: bool,
}

/// One closed model-authored relationship selection.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiGraphqlRelationshipQueryPlan {
    /// Exact typed relationship arguments, excluding the server-owned limit.
    #[serde(default)]
    pub arguments: Map<String, Value>,
    /// Public scalar or enum fields selected from the related entity. Values
    /// must be `true`; the closed object form preserves per-field descriptions
    /// in provider schemas.
    #[serde(default)]
    pub fields: BTreeMap<String, bool>,
    /// Explicit nested relationship selections.
    #[serde(default)]
    pub relationships: BTreeMap<String, AiGraphqlRelationshipQueryPlan>,
    /// Positive result ceiling, required for a collection relationship.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_items: Option<u32>,
}

/// One closed model-authored query plan.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiGraphqlQueryPlan {
    /// Exact typed root arguments, excluding any server-owned result limit.
    #[serde(default)]
    pub arguments: Map<String, Value>,
    /// Public scalar or enum fields selected from the root entity. Values must
    /// be `true`; the closed object form preserves per-field descriptions.
    #[serde(default)]
    pub fields: BTreeMap<String, bool>,
    /// Explicit relationship selections.
    #[serde(default)]
    pub relationships: BTreeMap<String, AiGraphqlRelationshipQueryPlan>,
    /// Positive root result ceiling when the root returns a collection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_items: Option<u32>,
}

/// Compact provider-facing query plan compiled back into the canonical closed
/// tree before ordinary validation and execution.
///
/// Selection paths contain public GraphQL names only. Every path must end in
/// one selectable scalar field; intermediate segments must be declared
/// relationships. Relationship argument and limit maps may address only
/// relationships already traversed by a selected path.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AiCompactGraphqlQueryPlan {
    /// Exact typed root arguments, excluding a server-owned page bound.
    #[serde(default)]
    pub arguments: Map<String, Value>,
    /// Explicit public scalar selection paths such as `id` or `labour.name`.
    #[serde(default)]
    pub selections: Vec<String>,
    /// Typed arguments keyed by an exact selected relationship path.
    #[serde(default)]
    pub relationship_arguments: BTreeMap<String, Map<String, Value>>,
    /// Positive collection bounds keyed by an exact selected relationship path.
    #[serde(default)]
    pub relationship_maximum_items: BTreeMap<String, u32>,
    /// Positive root result ceiling when the root returns a collection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub maximum_items: Option<u32>,
}

/// Closed model-safe reason a compact query plan could not compile.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiGraphqlQueryPlanFailureCode {
    /// Arguments or public paths are malformed or unknown.
    InvalidArguments,
    /// Selection complexity exceeds the configured field bound.
    SelectionTooLarge,
    /// Relationship depth exceeds the configured bound.
    RelationshipDepthExceeded,
    /// Aggregate root/relationship cardinality exceeds the total record bound.
    ResultBudgetExceeded,
    /// The capability no longer matches the active schema/catalogue/target.
    CapabilityStale,
}

/// Bounded correction envelope returned by the staged compact compiler.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiGraphqlQueryPlanCorrection {
    /// Current correction-envelope version.
    pub version: u16,
    /// Stable safe failure code.
    pub code: AiGraphqlQueryPlanFailureCode,
    /// Maximum selected scalar paths.
    pub maximum_selected_fields: u16,
    /// Maximum relationship depth.
    pub maximum_relationship_depth: u8,
    /// Total result-record ceiling across the complete selection.
    pub maximum_result_records: u32,
    /// Result-byte ceiling.
    pub maximum_result_bytes: u64,
}

#[derive(Debug)]
pub(super) struct PlanCompileError {
    pub(super) error: AiError,
    pub(super) code: AiGraphqlQueryPlanFailureCode,
}

impl PlanCompileError {
    pub(super) fn invalid_input(code: AiGraphqlQueryPlanFailureCode, message: &str) -> Self {
        Self {
            error: input_error(message),
            code,
        }
    }
}

impl From<AiError> for PlanCompileError {
    fn from(error: AiError) -> Self {
        let code = if matches!(error, AiError::InvalidConfiguration(_)) {
            AiGraphqlQueryPlanFailureCode::CapabilityStale
        } else {
            AiGraphqlQueryPlanFailureCode::InvalidArguments
        };
        Self { error, code }
    }
}

impl From<PlanCompileError> for AiError {
    fn from(error: PlanCompileError) -> Self {
        error.error
    }
}

/// One deterministic provider-facing query capability segment.
#[derive(Clone, Debug)]
pub struct AiGraphqlQueryCapability {
    pub(super) id: AiToolId,
    pub(super) operation: GraphqlSemanticOperationDescriptor,
    pub(super) description: String,
    pub(super) argument_schema: ArgumentPlanSchema,
    pub(super) argument_schema_bytes: usize,
    pub(super) compact_argument_schema: PlanSchema,
    pub(super) variable_schemas: VariableSchemas,
    pub(super) fingerprint: String,
    pub(super) contract_fingerprint: String,
    pub(super) schema_fingerprint: String,
    pub(super) target_id: GraphqlExecutionTargetId,
    // Shared by every capability of one catalogue. A private copy per
    // capability made catalogue memory and compile time quadratic in the
    // number of roots.
    pub(super) semantic_catalog: ValidatedSemanticCatalog,
    pub(super) schema: Arc<FinishedSchema>,
    pub(super) limits: AiGraphqlQueryCapabilityLimits,
    pub(super) output: QueryOutput,
    pub(super) relationship_argument_depth: u8,
    // Input-type names recovered once, on the first signature or shared
    // rendering, and shared by clones. Derived from the fields above.
    pub(super) input_type_names: InputTypeNames,
}

/// Lazily recovered input-type names of one capability's compact schema.
#[derive(Clone, Debug, Default)]
pub(super) struct InputTypeNames(pub(super) Arc<OnceLock<Arc<BTreeMap<String, String>>>>);

impl AiGraphqlQueryCapability {
    /// Materializes or returns the cached verbose JSON Schema 2020-12 plan
    /// schema.
    ///
    /// # Deterministic rebuild invariant
    ///
    /// For `ArgumentPlanSchema::Lazy`, `compile_capability` already ran
    /// `build_plan_schema` and `jsonschema::validator_for` on the exact
    /// `(schema, semantic_catalog, operation, output, limits)` stored in
    /// `self`. None of those inputs are mutated after construction (no `&mut`
    /// setters exist on `AiGraphqlQueryCapability`), and `build_plan_schema`
    /// is purely deterministic (no hash-order or external-state dependence),
    /// so lazy reconstruction cannot fail. Any future mutable setter on those
    /// fields must revalidate or replace `argument_schema` before mutating.
    pub(super) fn argument_plan_schema(&self) -> &PlanSchema {
        match &self.argument_schema {
            ArgumentPlanSchema::Eager(schema) => schema,
            ArgumentPlanSchema::Lazy(cell) => cell.get_or_init(|| {
                let value = build_plan_schema(
                    &self.schema,
                    &self.semantic_catalog,
                    &self.operation,
                    &self.output,
                    self.limits,
                )
                .expect(
                    "validated query capability plan schema rebuilds deterministically from immutable inputs",
                );
                PlanSchema::new(value)
            }),
        }
    }

    pub(super) fn variable_schema(
        &self,
        graphql_type: &str,
        description: Option<&str>,
        server_keyset_page: ServerPageSchema,
        changed_where_schema: Option<&Value>,
    ) -> Result<Arc<CompiledVariableSchema>, AiError> {
        const MAXIMUM_CACHED_VARIABLE_SCHEMAS: usize = 128;

        let key = (
            graphql_type.to_owned(),
            description.map(str::to_owned),
            server_keyset_page,
            changed_where_schema.is_some(),
        );
        {
            let mut cache = self
                .variable_schemas
                .0
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(compiled) = cache.get(&key) {
                return Ok(compiled);
            }
        }
        // Release the mutex before building the JSON schema and compiling the
        // validator so concurrent callers are never serialized across compilation.
        let value = if let Some(projected) = changed_where_schema {
            projected.clone()
        } else if server_keyset_page != ServerPageSchema::None {
            // The compiler supplies only a limit, and for a continued page
            // its server-held position. The resolver applies its page cap
            // and the schema supplies the other input defaults.
            let maximum = self
                .limits
                .maximum_list_items
                .min(self.limits.maximum_result_records);
            let mut value = if server_keyset_page == ServerPageSchema::LimitAfter {
                json!({
                    "type": "object",
                    "properties": {
                        "limit": bounded_integer_schema(1, i64::from(maximum)),
                        "after": {
                            "type": "string",
                            "minLength": 1,
                            "maxLength": AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES,
                        },
                    },
                    "required": ["limit", "after"],
                    "additionalProperties": false,
                })
            } else {
                json!({
                    "type": "object",
                    "properties": { "limit": bounded_integer_schema(1, i64::from(maximum)) },
                    "required": ["limit"],
                    "additionalProperties": false,
                })
            };
            insert_description(&mut value, description)?;
            value
        } else {
            input_type_schema(
                &self.schema,
                &self.semantic_catalog,
                graphql_type,
                description,
                self.limits,
                0,
                &mut Vec::new(),
            )?
        };
        let value = finish_json_schema(value)?;
        let validator = jsonschema::validator_for(&value)
            .map_err(|_| configuration_error("compiled variable schema is invalid"))?;
        let compiled = Arc::new(CompiledVariableSchema { value, validator });
        let mut cache = self
            .variable_schemas
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        Ok(cache.insert(key, compiled, MAXIMUM_CACHED_VARIABLE_SCHEMAS))
    }

    /// Returns the stable public subgraph/root capability ID.
    pub fn id(&self) -> &AiToolId {
        &self.id
    }

    /// Returns the model-safe root description.
    pub fn description(&self) -> &str {
        &self.description
    }

    /// Returns the finite JSON Schema 2020-12 query-plan contract.
    ///
    /// The verbose schema is validated during catalogue compilation and
    /// materialized lazily from the capability's immutable validated inputs on
    /// first access; clones share the materialized schema.
    pub fn argument_schema(&self) -> &Value {
        self.argument_plan_schema().value()
    }

    /// Returns the compact non-recursive provider-facing plan schema.
    ///
    /// The compact schema is a reversible projection of the unchanged closed
    /// execution plan. It contains only public schema names and finite typed
    /// arguments; it never accepts GraphQL text, aliases, fragments, targets,
    /// introspection, SQL, URLs, or callbacks.
    pub fn compact_argument_schema(&self) -> &Value {
        self.compact_argument_schema.value()
    }

    /// Renders [`Self::compact_argument_schema`] with each repeated input
    /// type defined once in a shared type dictionary.
    ///
    /// The rendering is lossless and model-facing only:
    /// [`AiSharedTypePlanSchema::expand`] returns the compact schema, the
    /// capability fingerprint is unaffected, and plans are still validated
    /// against the unchanged closed schema. Dictionary entries are named
    /// after the GraphQL input types they were generated from.
    ///
    /// # Errors
    ///
    /// Returns an error when the compact schema cannot be rendered.
    pub fn shared_type_plan_schema(&self) -> Result<AiSharedTypePlanSchema, AiError> {
        AiSharedTypePlanSchema::compile(self.compact_argument_schema(), &self.input_type_names())
    }

    /// Compact typed signature of this capability for broker version 2.
    ///
    /// The signature renders [`Self::compact_argument_schema`] with every
    /// GraphQL input type referenced by name, plus the selection tree. It is
    /// model-facing only: plans are validated against the unchanged closed
    /// schema and the capability fingerprint is unaffected.
    ///
    /// # Errors
    ///
    /// Returns an error when the compact schema cannot be rendered.
    pub fn capability_signature(&self) -> Result<crate::AiCapabilitySignature, AiError> {
        self.signature_for_plan_schema(self.compact_argument_schema(), &self.input_type_names())
    }

    pub(super) fn signature_for_plan_schema(
        &self,
        compact: &Value,
        names: &BTreeMap<String, String>,
    ) -> Result<crate::AiCapabilitySignature, AiError> {
        let mut signature = crate::AiCapabilitySignature::compile(
            self.field_name(),
            AiSharedTypePlanSchema::compile_named(compact, names)?,
        )?;
        if let (Some(visibility), QueryOutput::Entity { entity, .. }) =
            (&self.schema.resolver_visibility, &self.output)
        {
            signature
                .bind_relationship_targets(entity.clone(), Arc::clone(&visibility.relationships));
        }
        Ok(signature)
    }

    /// GraphQL input-type names of the compact schema's subschemas, keyed for
    /// [`AiSharedTypePlanSchema::compile`].
    ///
    /// Recovering them regenerates the whole compact schema, which for a
    /// wide entity costs far more than rendering a signature, and broker
    /// describe and describe-type render one on every call. The table is
    /// recovered once per capability and kept; it is small, unlike the
    /// signature it names.
    pub(super) fn input_type_names(&self) -> Arc<BTreeMap<String, String>> {
        Arc::clone(
            self.input_type_names
                .0
                .get_or_init(|| Arc::new(self.recover_input_type_names())),
        )
    }

    pub(super) fn recover_input_type_names(&self) -> BTreeMap<String, String> {
        // Names are recovered by regenerating the compact schema with a
        // recorder. A schema that does not regenerate identically still
        // shares its types under positional names.
        let (regenerated, names) = record_input_type_names(|| {
            AiGraphqlQueryCapabilityOptions::new(self.relationship_argument_depth).and_then(
                |options| {
                    build_compact_plan_schema(
                        &self.schema,
                        &self.semantic_catalog,
                        &self.operation,
                        &self.output,
                        self.limits,
                        &options,
                    )
                },
            )
        });
        if regenerated.is_ok_and(|schema| schema == *self.compact_argument_schema.value) {
            names
        } else {
            BTreeMap::new()
        }
    }

    pub(crate) fn field_visible(&self, entity: &str, field: &GraphqlSemanticFieldMetadata) -> bool {
        self.schema.field_visible(entity, field)
    }

    pub(crate) fn indexes_field(
        &self,
        entity: &str,
        field: &GraphqlSemanticFieldMetadata,
    ) -> Result<bool, AiError> {
        if self.schema.resolver_visibility.is_none() {
            return Ok(true);
        }
        if field.relationship.is_none() {
            return Ok(self.field_visible(entity, field));
        }
        Ok(selectable_relationship(
            &self.schema,
            &self.semantic_catalog,
            entity,
            field,
            self.limits,
            0,
            &[entity.to_owned()],
        )?
        .is_some())
    }

    /// Returns the complete capability fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns the fingerprint of this root's model-facing contract: its
    /// identity, target, semantic operation, plan schemas and limits, and
    /// the resolved inputs that shape what is advertised or compiled (output
    /// route and projection, injected root bound, keyset page argument,
    /// continuation page-info fields and relationship-argument depth).
    /// Operation assurance is not part of it: it is enforced at execution.
    ///
    /// Unlike [`Self::fingerprint`] it omits the finished-schema and
    /// semantic-catalogue fingerprints, so an edit that leaves this root's
    /// own contract unchanged (for example to another root of the same
    /// catalogue) leaves it unchanged too. It identifies what a model was
    /// shown, never what may execute: execution still binds
    /// [`Self::fingerprint`].
    pub fn contract_fingerprint(&self) -> &str {
        &self.contract_fingerprint
    }

    /// Returns the exact public GraphQL root field.
    pub fn field_name(&self) -> &str {
        &self.operation.field_name
    }

    /// Returns the public entity this root was generated for, when it is a
    /// generated entity operation.
    pub fn generated_entity_name(&self) -> Option<&str> {
        self.operation.generated_entity_name.as_deref()
    }

    /// Returns the generated operation category of this root, when it has one.
    pub fn generated_category(&self) -> Option<GeneratedGraphqlOperationCategory> {
        self.operation.generated_category
    }

    /// Returns the exact logical execution target.
    pub fn target_id(&self) -> &GraphqlExecutionTargetId {
        &self.target_id
    }

    /// Returns the active finished-SDL fingerprint.
    pub fn finished_schema_fingerprint(&self) -> &str {
        &self.schema_fingerprint
    }

    /// Returns the canonical semantic-catalogue fingerprint.
    pub fn semantic_catalog_fingerprint(&self) -> &str {
        &self.semantic_catalog.fingerprint
    }

    /// Returns the exact semantic operation fingerprint.
    pub fn semantic_operation_fingerprint(&self) -> &str {
        &self.operation.fingerprint
    }

    /// Returns whether this is an opt-in generated aggregate root.
    pub fn is_aggregate(&self) -> bool {
        self.operation.generated_category == Some(GeneratedGraphqlOperationCategory::Aggregate)
    }

    /// Returns conservative result-record bounds owned by the closed compiler.
    ///
    /// The estimate is independent of runtime data and grants no authority.
    /// Relationship selections remain subject to the total-record ceiling.
    pub fn result_record_cost_estimate(&self) -> AiGraphqlResultRecordCostEstimate {
        let root_bound_required = self.output.requires_root_bound();
        let maximum_root_records = match self.output {
            QueryOutput::Scalar {
                maximum_items: Some(maximum),
                ..
            } => maximum,
            QueryOutput::Entity { .. } | QueryOutput::Aggregate { .. } if root_bound_required => {
                self.limits
                    .maximum_list_items
                    .min(self.limits.maximum_result_records)
            }
            QueryOutput::Entity { .. } | QueryOutput::Scalar { .. } => 1,
            QueryOutput::Aggregate { .. } => self.limits.maximum_result_records,
        };
        AiGraphqlResultRecordCostEstimate {
            maximum_root_records,
            maximum_total_records: self.limits.maximum_result_records,
            root_bound_required,
        }
    }

    /// Compiles one typed plan into an exact immutable execution contract.
    ///
    /// # Errors
    ///
    /// Returns a safe input error for unknown, hidden, cyclic, stale,
    /// excessive, malformed, or unbounded plan content.
    pub fn compile(&self, plan: Value) -> Result<AiCompiledGraphqlQuery, AiError> {
        self.compile_plan(plan).map_err(AiError::from)
    }

    pub(super) fn compile_plan(
        &self,
        plan: Value,
    ) -> Result<AiCompiledGraphqlQuery, PlanCompileError> {
        prevalidate_json_plan(self, &plan)?;
        let validator = self
            .argument_plan_schema()
            .validator("query capability schema is invalid")?;
        if !validator.is_valid(&plan) {
            return Err(input_error("query plan does not match the capability schema").into());
        }
        let typed_plan: AiGraphqlQueryPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("query plan has an invalid shape"))?;
        self.compile_typed_plan(typed_plan, &plan, GraphqlOperationKind::Query)
    }

    /// Compiles one compact provider plan through the same authoritative
    /// schema-derived compiler as [`Self::compile`].
    ///
    /// # Errors
    ///
    /// Returns a safe input error for an unknown, hidden, stale, cyclic,
    /// over-depth, over-cardinality, or over-budget public selection.
    pub fn compile_compact(&self, plan: Value) -> Result<AiCompiledGraphqlQuery, AiError> {
        self.compile_compact_plan(plan).map_err(AiError::from)
    }

    /// Whether this root returns continuable keyset pages: a generated keyset
    /// list whose page argument is server-owned and whose connection exposes
    /// `pageInfo { hasNextPage endCursor }`.
    pub fn supports_continuation(&self) -> bool {
        self.keyset_page_info_fields().is_some()
    }

    fn keyset_page_info_fields(&self) -> Option<KeysetPageInfoFields> {
        keyset_page_info_fields(&self.schema, &self.operation, &self.output)
    }

    /// Compiles one compact plan as a continuable keyset page.
    ///
    /// The plan is the same compact plan [`Self::compile_compact`] accepts.
    /// The compiler additionally selects the connection's page info and, for
    /// a later page, supplies `after` as the server-owned keyset position.
    /// `after` must be an end cursor a previous page of the same plan
    /// returned through [`AiCompiledGraphqlQuery::take_page_info`]; the
    /// resolver still applies its own authorization and row policy to every
    /// page, so a cursor only ever moves the position.
    ///
    /// # Errors
    ///
    /// Returns a configuration error when the root does not support
    /// continuation, and a safe input error for an invalid plan or cursor.
    pub fn compile_compact_page(
        &self,
        plan: Value,
        after: Option<&str>,
    ) -> Result<AiCompiledGraphqlQuery, AiError> {
        let fields = self
            .keyset_page_info_fields()
            .ok_or_else(|| configuration_error("query capability does not support continuation"))?;
        if after.is_some_and(|cursor| {
            cursor.is_empty()
                || cursor.len() > AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES
                || cursor.chars().any(char::is_control)
        }) {
            return Err(input_error("continuation cursor is invalid"));
        }
        let page = ServerPage { fields, after };
        self.compile_compact_plan_page(plan, Some(&page))
            .map_err(AiError::from)
    }

    pub(super) fn compile_compact_plan(
        &self,
        plan: Value,
    ) -> Result<AiCompiledGraphqlQuery, PlanCompileError> {
        self.compile_compact_plan_page(plan, None)
    }

    fn compile_compact_plan_page(
        &self,
        plan: Value,
        page: Option<&ServerPage<'_>>,
    ) -> Result<AiCompiledGraphqlQuery, PlanCompileError> {
        prevalidate_json_plan(self, &plan)?;
        let validator = self
            .compact_argument_schema
            .validator("compact query capability schema is invalid")?;
        if !validator.is_valid(&plan) {
            // Keep the pre-v3 closed plan readable for host-owned persisted
            // work and a bounded migration window. It is never advertised by
            // the v3 model definition and remains subject to the same final
            // schema-derived compiler and budgets.
            if page.is_none() && plan.get("fields").is_some() && plan.get("selections").is_none() {
                return self.compile_plan(plan);
            }
            return Err(
                input_error("compact query plan does not match the capability schema").into(),
            );
        }
        let compact: AiCompactGraphqlQueryPlan = serde_json::from_value(plan.clone())
            .map_err(|_| input_error("compact query plan has an invalid shape"))?;
        let expanded = self.expand_compact_plan(compact)?;
        self.compile_typed_plan_page(expanded, &plan, GraphqlOperationKind::Query, page)
    }

    /// Staged compact compilation that converts every correctable local
    /// validation failure into a bounded model-safe envelope. The authoritative
    /// compiler remains the final validator.
    pub fn compile_compact_correctable(
        &self,
        plan: Value,
    ) -> Result<AiCompiledGraphqlQuery, AiGraphqlQueryPlanCorrection> {
        self.compile_compact_plan(plan)
            .map_err(|error| AiGraphqlQueryPlanCorrection {
                version: 1,
                code: error.code,
                maximum_selected_fields: self.limits.maximum_selected_fields,
                maximum_relationship_depth: self.limits.maximum_depth,
                maximum_result_records: self.limits.maximum_result_records,
                maximum_result_bytes: self.limits.maximum_result_bytes,
            })
    }

    pub(super) fn expand_compact_plan(
        &self,
        compact: AiCompactGraphqlQueryPlan,
    ) -> Result<AiGraphqlQueryPlan, PlanCompileError> {
        if compact.selections.len() > self.limits.maximum_selected_fields as usize {
            return Err(PlanCompileError::invalid_input(
                AiGraphqlQueryPlanFailureCode::SelectionTooLarge,
                "compact query selection is too large",
            ));
        }
        let mut plan = AiGraphqlQueryPlan {
            arguments: compact.arguments,
            maximum_items: compact.maximum_items,
            ..AiGraphqlQueryPlan::default()
        };
        let mut selected_relationships = BTreeSet::new();
        for selection in &compact.selections {
            expand_compact_selection(
                &mut plan,
                selection,
                &compact.relationship_arguments,
                &compact.relationship_maximum_items,
                &mut selected_relationships,
                self.limits.maximum_depth,
            )?;
        }
        if compact
            .relationship_arguments
            .keys()
            .chain(compact.relationship_maximum_items.keys())
            .any(|path| !selected_relationships.contains(path))
        {
            return Err(input_error(
                "compact query relationship options do not match a selected path",
            )
            .into());
        }
        Ok(plan)
    }

    pub(super) fn compile_typed_plan(
        &self,
        plan: AiGraphqlQueryPlan,
        fingerprint_plan: &Value,
        expected_kind: GraphqlOperationKind,
    ) -> Result<AiCompiledGraphqlQuery, PlanCompileError> {
        self.compile_typed_plan_page(plan, fingerprint_plan, expected_kind, None)
    }

    fn changed_where_classification(
        &self,
        root: &SchemaField,
        arguments: &Map<String, Value>,
    ) -> Option<DataClassification> {
        let argument = generated_changed_argument(root, &self.operation)?;
        let predicates = arguments.get(argument)?.as_object()?;
        self.changed_where_entity()?
            .fields
            .iter()
            .filter(|field| predicates.contains_key(&field.field_name))
            .map(|field| classification(field.classification))
            .max()
    }

    pub(super) fn changed_where_entity(
        &self,
    ) -> Option<&graphql_orm_operation_catalog::GraphqlEntitySemanticMetadata> {
        let name = self.operation.generated_entity_name.as_deref()?;
        find_semantic_entity(&self.semantic_catalog, name)
    }

    fn compile_typed_plan_page(
        &self,
        plan: AiGraphqlQueryPlan,
        fingerprint_plan: &Value,
        expected_kind: GraphqlOperationKind,
        page: Option<&ServerPage<'_>>,
    ) -> Result<AiCompiledGraphqlQuery, PlanCompileError> {
        if page.is_some() && expected_kind != GraphqlOperationKind::Query {
            return Err(configuration_error("only a query compiles as a page").into());
        }
        if self.operation.kind != expected_kind {
            return Err(configuration_error(
                "semantic operation kind does not match the plan compiler",
            )
            .into());
        }
        let mut context = CompileContext::new(self);
        let root_field = self
            .schema
            .operation_root_field(expected_kind, &self.operation.field_name)?;
        let inject_root_bound = root_bound_argument(&self.schema, root_field, &self.output)?;
        let arguments = context.compile_arguments(
            &root_field.arguments,
            &self.operation.arguments,
            &plan.arguments,
            plan.maximum_items,
            self.output.requires_root_bound(),
            inject_root_bound,
            generated_keyset_page_argument(&self.schema, &self.operation),
            page.map(|page| page.after),
            generated_changed_argument(root_field, &self.operation)
                .zip(root_field.changed_where.as_deref()),
        )?;
        if page.is_some() && plan.maximum_items.is_none() {
            return Err(input_error("query collection bound is missing or unexpected").into());
        }

        let (projection, disclosure) = match &self.output {
            QueryOutput::Entity {
                entity,
                route,
                result_floor,
            } => {
                let selection = EntityPlanRef {
                    fields: &plan.fields,
                    relationships: &plan.relationships,
                };
                let mut ancestry = vec![entity.clone()];
                let (entity_projection, entity_disclosure) =
                    context.compile_entity_selection(entity, selection, &mut ancestry, 0)?;
                let maximum = plan.maximum_items.unwrap_or(1);
                let (mut projection, mut disclosure) =
                    wrap_projection_route(route, entity_projection, entity_disclosure, maximum);
                if let Some(floor) = result_floor {
                    tighten_disclosure_root(&mut disclosure, *floor);
                }
                // The page info is server state: it is selected beside the
                // connection's edges but is not part of the disclosure
                // schema, and the runtime removes it before disclosure.
                if let Some(page) = page {
                    let inner = projection
                        .strip_suffix(" }")
                        .ok_or_else(|| configuration_error("page projection is malformed"))?;
                    projection = format!(
                        "{inner} {} {{ {} {} }} }}",
                        page.fields.page_info, page.fields.has_next_page, page.fields.end_cursor
                    );
                }
                (projection, disclosure)
            }
            QueryOutput::Scalar {
                classification,
                maximum_items,
            } => {
                if !plan.fields.is_empty()
                    || !plan.relationships.is_empty()
                    || maximum_items.is_some() != plan.maximum_items.is_some()
                    || plan.maximum_items.is_some_and(|requested| {
                        requested == 0 || maximum_items.is_none_or(|maximum| requested > maximum)
                    })
                {
                    return Err(input_error("scalar query plans cannot select fields").into());
                }
                let scalar =
                    AiDisclosureShape::scalar(AiDisclosureRule::exportable(*classification));
                let disclosure = match plan.maximum_items {
                    Some(maximum) => AiDisclosureShape::list(
                        AiDisclosureRule::exportable(*classification),
                        maximum,
                        scalar,
                    ),
                    None => scalar,
                };
                (String::new(), disclosure)
            }
            QueryOutput::Aggregate {
                entity,
                projection,
                groups_field,
                metrics_field,
                value_fields,
            } => {
                if !plan.fields.is_empty() || !plan.relationships.is_empty() {
                    return Err(
                        input_error("aggregate query plans use a fixed result shape").into(),
                    );
                }
                (
                    projection.clone(),
                    exact_aggregate_disclosure(
                        &self.schema,
                        &self.semantic_catalog,
                        entity,
                        groups_field,
                        metrics_field,
                        value_fields,
                        &plan.arguments,
                        plan.maximum_items.ok_or_else(|| {
                            input_error("aggregate result group bound is missing")
                        })?,
                    )?,
                )
            }
        };
        context.ensure_totals()?;

        let variable_schema = context.variable_schema()?;
        let variables = context.variables;
        let variable_definitions = context.variable_definitions;
        let variable_clause = if variable_definitions.is_empty() {
            String::new()
        } else {
            format!("({})", variable_definitions.join(", "))
        };
        let argument_clause = if arguments.is_empty() {
            String::new()
        } else {
            format!("({})", arguments.join(", "))
        };
        let mut fingerprint_input = json!({
            "version": match expected_kind {
                GraphqlOperationKind::Query => AI_GRAPHQL_QUERY_CAPABILITY_VERSION,
                GraphqlOperationKind::Mutation => AI_GRAPHQL_MUTATION_CAPABILITY_VERSION,
                GraphqlOperationKind::Subscription => AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION,
                _ => 0,
            },
            "capability_fingerprint": self.fingerprint,
            "plan": fingerprint_plan,
        });
        // A page is a distinct plan: its document selects page info and its
        // position is part of its variables. Unpaged fingerprints are
        // unchanged.
        if let (Some(page), Some(object)) = (page, fingerprint_input.as_object_mut()) {
            object.insert(
                "page".to_owned(),
                json!({"version": 1, "after": page.after}),
            );
        }
        let plan_fingerprint = sha256_json(&fingerprint_input);
        let operation_name = format!(
            "{}_{}",
            match expected_kind {
                GraphqlOperationKind::Query => "AiQuery",
                GraphqlOperationKind::Mutation => "AiMutation",
                GraphqlOperationKind::Subscription => "AiSubscription",
                _ => return Err(configuration_error("unsupported plan operation kind").into()),
            },
            &plan_fingerprint[..20]
        );
        let operation_keyword = match expected_kind {
            GraphqlOperationKind::Query => "query",
            GraphqlOperationKind::Mutation => "mutation",
            GraphqlOperationKind::Subscription => "subscription",
            _ => return Err(configuration_error("unsupported plan operation kind").into()),
        };
        let document = if projection.is_empty() {
            format!(
                "{operation_keyword} {operation_name}{variable_clause} {{ {}{argument_clause} }}",
                self.operation.field_name
            )
        } else {
            format!(
                "{operation_keyword} {operation_name}{variable_clause} {{ {}{argument_clause} {projection} }}",
                self.operation.field_name
            )
        };
        async_graphql::parser::parse_query(&document)
            .map_err(|_| configuration_error("compiled query document is invalid"))?;
        let predicate_classification = self
            .changed_where_classification(root_field, &plan.arguments)
            .unwrap_or(DataClassification::Public);
        let disclosure = AiDisclosureShape::object(
            AiDisclosureRule::exportable(
                maximum_classification(&disclosure).max(predicate_classification),
            ),
            [(self.operation.field_name.clone(), disclosure)],
        );
        let disclosure_schema = AiDisclosureSchema::new(
            match expected_kind {
                GraphqlOperationKind::Query => {
                    format!("automatic-query-v{AI_GRAPHQL_QUERY_CAPABILITY_VERSION}")
                }
                GraphqlOperationKind::Mutation => {
                    format!("classified-mutation-v{AI_GRAPHQL_MUTATION_CAPABILITY_VERSION}")
                }
                GraphqlOperationKind::Subscription => {
                    format!("bounded-subscription-v{AI_GRAPHQL_SUBSCRIPTION_CAPABILITY_VERSION}")
                }
                _ => return Err(configuration_error("unsupported plan operation kind").into()),
            },
            disclosure,
        )?;
        if disclosure_schema
            .maximum_graphql_record_count()
            .is_none_or(|records| records > u64::from(self.limits.maximum_result_records))
        {
            return Err(PlanCompileError::invalid_input(
                AiGraphqlQueryPlanFailureCode::ResultBudgetExceeded,
                "operation selection exceeds the total result record budget",
            ));
        }
        let projection_fingerprint = sha256_json(&json!({
            "capability": self.fingerprint,
            "plan": plan_fingerprint,
            "document": document,
            "disclosure": disclosure_schema.fingerprint(),
        }));
        let contract = GraphqlOperationContract::new(
            self.target_id.clone(),
            self.schema_fingerprint.clone(),
            operation_name,
            &document,
            projection_fingerprint.clone(),
            disclosure_schema.fingerprint().to_owned(),
        )
        .map_err(|_| configuration_error("compiled query contract is invalid"))?
        .with_validated_semantic_operation(
            &self.semantic_catalog,
            expected_kind,
            &self.operation.field_name,
            &document,
        )
        .map_err(|_| configuration_error("semantic query contract is stale"))?;
        let descriptor = AiToolDescriptor::new(
            self.id.as_str(),
            &self.description,
            match expected_kind {
                GraphqlOperationKind::Query => AiToolOperationKind::Query,
                GraphqlOperationKind::Mutation => AiToolOperationKind::Mutation,
                GraphqlOperationKind::Subscription => AiToolOperationKind::Subscription,
                _ => return Err(configuration_error("unsupported plan operation kind").into()),
            },
            &document,
            variable_schema,
        )?
        .with_result_projection(projection_fingerprint)
        .with_graphql_contract(contract)
        .with_output_limits(
            self.limits.maximum_result_bytes,
            self.limits.maximum_result_records,
        )
        .with_maximum_classification(maximum_classification(disclosure_schema.root()))
        .with_maturity(
            match (expected_kind, self.operation.ai_mutation_execution) {
                (GraphqlOperationKind::Query | GraphqlOperationKind::Subscription, None) => {
                    ToolMaturity::ReadOnly
                }
                (GraphqlOperationKind::Mutation, Some(AiMutationExecutionPolicy::Automatic)) => {
                    ToolMaturity::AutonomousWrite
                }
                (
                    GraphqlOperationKind::Mutation,
                    Some(AiMutationExecutionPolicy::ApprovalRequired),
                ) => ToolMaturity::SupervisedWrite,
                _ => return Err(configuration_error("operation capability is prohibited").into()),
            },
        )
        .with_risk(
            match (expected_kind, self.operation.ai_mutation_execution) {
                (GraphqlOperationKind::Query | GraphqlOperationKind::Subscription, None) => {
                    AiToolRisk::ReadOnly
                }
                (GraphqlOperationKind::Mutation, Some(AiMutationExecutionPolicy::Automatic)) => {
                    AiToolRisk::NonIdempotentWrite
                }
                (
                    GraphqlOperationKind::Mutation,
                    Some(AiMutationExecutionPolicy::ApprovalRequired),
                ) => AiToolRisk::NonIdempotentWrite,
                _ => return Err(configuration_error("operation capability is prohibited").into()),
            },
            match (expected_kind, self.operation.ai_mutation_execution) {
                (GraphqlOperationKind::Query | GraphqlOperationKind::Subscription, None)
                | (GraphqlOperationKind::Mutation, Some(AiMutationExecutionPolicy::Automatic)) => {
                    AiApprovalRule::None
                }
                (
                    GraphqlOperationKind::Mutation,
                    Some(AiMutationExecutionPolicy::ApprovalRequired),
                ) => AiApprovalRule::OneShot,
                _ => return Err(configuration_error("operation capability is prohibited").into()),
            },
        )
        .with_idempotent(matches!(
            expected_kind,
            GraphqlOperationKind::Query | GraphqlOperationKind::Subscription
        ));
        Ok(AiCompiledGraphqlQuery {
            capability_fingerprint: self.fingerprint.clone(),
            plan_fingerprint,
            descriptor,
            disclosure_schema,
            variables: Value::Object(variables),
            page_info: page.map(|page| (self.operation.field_name.clone(), page.fields.clone())),
        })
    }
}

/// Complete finite capability set for one active finished schema.
#[derive(Clone, Debug)]
pub struct AiGraphqlQueryCapabilityCatalog {
    pub(super) strict_resolver_catalog: bool,
    pub(super) diagnostics: Vec<AiGraphqlCapabilityDiagnostic>,
    pub(super) excluded: Vec<AiGraphqlCapabilityExclusion>,
    pub(super) semantic_catalog_fingerprint: String,
    pub(super) finished_schema_fingerprint: String,
    pub(super) capabilities: BTreeMap<AiToolId, AiGraphqlQueryCapability>,
    pub(super) fingerprint: String,
}

impl AiGraphqlQueryCapabilityCatalog {
    /// Returns host-only diagnostics for capabilities needing undisclosed input values.
    /// These coordinates are never part of provider-facing schemas or exports.
    pub fn diagnostics(&self) -> &[AiGraphqlCapabilityDiagnostic] {
        &self.diagnostics
    }

    /// Returns every root left out because its compact schema exceeds the
    /// provider contract. The rest of the target compiled normally. Report
    /// these to operators: an excluded root is unavailable to the model.
    pub fn excluded_capabilities(&self) -> &[AiGraphqlCapabilityExclusion] {
        &self.excluded
    }

    /// Compiles every exposed public query root into exactly one segment.
    ///
    /// Unsupported roots and excessive root counts fail readiness. A root
    /// requiring an undisclosed generated member is omitted with a host-only
    /// diagnostic, and a root whose compact schema exceeds the provider
    /// contract is omitted and listed by [`Self::excluded_capabilities`].
    /// Mutations and subscriptions are ignored by this query-only contract.
    ///
    /// # Errors
    ///
    /// Returns an error for stale semantics/SDL, ambiguous output graphs,
    /// unbounded collections, unsupported input shapes, collisions, or
    /// capacity exhaustion.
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

    /// Compiles every exposed public query root with an explicit provider
    /// projection policy.
    ///
    /// Relationship selection, scalar allow-lists, collection bounds, the
    /// canonical typed compiler, and resolver-side validation are unaffected
    /// by the relationship-argument depth. Paths beyond the selected depth
    /// simply cannot carry provider-authored arguments.
    ///
    /// # Errors
    ///
    /// Returns the same fail-closed catalogue errors as [`Self::compile`], or
    /// an error when the provider projection policy is invalid.
    pub fn compile_with_options(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlQueryCapabilityLimits,
        options: AiGraphqlQueryCapabilityOptions,
    ) -> Result<Self, AiError> {
        Self::compile_inner(
            subgraph_id,
            target_id,
            finished_sdl,
            semantic_catalog,
            limits,
            options,
            None,
        )
    }

    /// Compiles one generated-query target with a reviewed resolver catalogue.
    ///
    /// Provision the receiver pin independently from the export JSON. The v1
    /// decoder validates both the pin and the binding to the full semantic
    /// catalogue. The reviewed export is descriptive evidence. Ordinary
    /// resolver authorization and the broker's current caller policy still apply.
    ///
    /// A relationship must be present in the export and carry an unguarded
    /// `SameAsRoot` reference to a public query root. This first slice has
    /// no row-independent discovery authority for nonpublic relations or
    /// policy-guarded fields, so it omits them for every caller.
    ///
    /// # Errors
    ///
    /// Fails the entire target on missing, invalid, unsupported, stale or
    /// unpinned metadata, SDL drift, or an unavailable selected generated root.
    #[allow(clippy::too_many_arguments)]
    pub fn compile_with_resolver_catalog(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlQueryCapabilityLimits,
        options: AiGraphqlQueryCapabilityOptions,
        binding: &GraphqlResolverCatalogBindingV1,
        resolver_export: &str,
    ) -> Result<Self, AiError> {
        if resolver_export.len() > limits.maximum_schema_bytes as usize {
            return Err(configuration_error(
                "resolver catalogue export is too large",
            ));
        }
        let resolvers = binding
            .decode_export_json(resolver_export, semantic_catalog)
            .map_err(|_| configuration_error("reviewed resolver catalogue is invalid"))?;
        Self::compile_inner(
            subgraph_id,
            target_id,
            finished_sdl,
            semantic_catalog,
            limits,
            options,
            Some(&resolvers),
        )
    }

    pub(crate) fn is_resolver_pinned(&self) -> bool {
        self.strict_resolver_catalog
    }

    fn compile_inner(
        subgraph_id: &str,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
        semantic_catalog: &GraphqlSemanticCatalog,
        limits: AiGraphqlQueryCapabilityLimits,
        options: AiGraphqlQueryCapabilityOptions,
        resolver_catalog: Option<&GraphqlResolverCatalog>,
    ) -> Result<Self, AiError> {
        validate_public_token(subgraph_id, "subgraph ID")?;
        let shared_semantic_catalog = ValidatedSemanticCatalog::new(semantic_catalog)
            .map_err(|_| configuration_error("semantic catalogue is invalid"))?;
        if finished_sdl.len() > limits.maximum_schema_bytes as usize {
            return Err(configuration_error("finished GraphQL SDL is too large"));
        }
        validate_limits(limits)?;
        let mut schema = FinishedSchema::parse(finished_sdl)?;
        validate_semantic_entities_against_schema(&schema, semantic_catalog)?;
        if let Some(resolvers) = resolver_catalog {
            schema.bind_resolver_catalog(semantic_catalog, resolvers)?;
        }
        let schema =
            Arc::new(schema.bind_custom_input_disclosure(
                options.custom_input_disclosure(),
                semantic_catalog,
            )?);
        let schema_query_roots = schema.query_root_fields()?;
        let semantic_query_roots = semantic_catalog
            .operations
            .iter()
            .filter(|operation| operation.kind == GraphqlOperationKind::Query)
            .map(|operation| operation.field_name.as_str())
            .collect::<BTreeSet<_>>();
        if schema_query_roots != semantic_query_roots {
            return Err(configuration_error(
                "finished GraphQL Query roots and semantic operations differ",
            ));
        }
        let finished_schema_fingerprint = hex::encode(Sha256::digest(finished_sdl.as_bytes()));
        let mut operations = semantic_catalog
            .operations
            .iter()
            .filter(|operation| {
                operation.kind == GraphqlOperationKind::Query
                    && operation_result_is_provider_exportable(operation)
                    && (resolver_catalog.is_none()
                        || operation.source == GraphqlSemanticOperationSource::Generated)
            })
            .collect::<Vec<_>>();
        if let Some(strict_roots) = options.strict_query_roots() {
            // Strict mode offers only the roots the host listed. A listed
            // root that cannot be offered is a configuration error, never a
            // silently shorter catalogue.
            let exportable = operations
                .iter()
                .map(|operation| operation.field_name.as_str())
                .collect::<BTreeSet<_>>();
            if strict_roots
                .iter()
                .any(|root| !exportable.contains(root.as_str()))
            {
                return Err(configuration_error(
                    "strict query root is not an exportable public Query root",
                ));
            }
            operations.retain(|operation| strict_roots.contains(&operation.field_name));
        }
        let (operations, diagnostics) =
            admit_input_capabilities(&schema, semantic_catalog, operations, limits, &options)?;
        if resolver_catalog.is_some() && (operations.is_empty() || !diagnostics.is_empty()) {
            return Err(configuration_error(
                "pinned query target has an unavailable root",
            ));
        }
        let expected_capabilities = operations.len();
        if operations.len() > limits.maximum_capabilities as usize {
            return Err(configuration_error(
                "query capability capacity would omit active roots",
            ));
        }
        let mut capabilities = BTreeMap::new();
        let mut excluded = Vec::new();
        for operation in operations {
            let capability = match compile_capability(
                subgraph_id,
                target_id.clone(),
                &schema,
                &finished_schema_fingerprint,
                &shared_semantic_catalog,
                operation,
                limits,
                &options,
                GraphqlOperationKind::Query,
            )? {
                CompiledCapability::Included(capability) => *capability,
                CompiledCapability::Excluded(exclusion) => {
                    if resolver_catalog.is_some() {
                        return Err(configuration_error(
                            "pinned query root exceeds provider capacity",
                        ));
                    }
                    excluded.push(exclusion);
                    continue;
                }
            };
            if capabilities
                .insert(capability.id.clone(), capability)
                .is_some()
            {
                return Err(configuration_error("query capability identity collides"));
            }
        }
        if capabilities.len() + excluded.len() != expected_capabilities {
            return Err(configuration_error(
                "query capability coverage is incomplete",
            ));
        }
        let total_provider_schema_bytes = capabilities
            .values()
            .try_fold(0_usize, |total, capability| {
                total.checked_add(capability.argument_schema_bytes)
            });
        if total_provider_schema_bytes
            .is_none_or(|bytes| bytes > limits.maximum_schema_bytes as usize)
        {
            return Err(configuration_error(
                "complete query capability schemas exceed deployment capacity",
            ));
        }
        let fingerprint = sha256_json(&json!({
            "version": AI_GRAPHQL_QUERY_CAPABILITY_VERSION,
            "semantic_catalog_fingerprint": semantic_catalog.fingerprint,
            "finished_schema_fingerprint": finished_schema_fingerprint,
            "capabilities": capabilities.values().map(|capability| json!({
                "id": capability.id.as_str(),
                "fingerprint": capability.fingerprint,
            })).collect::<Vec<_>>(),
        }));
        Ok(Self {
            strict_resolver_catalog: resolver_catalog.is_some(),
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

    /// Returns the complete deterministic capability-set fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// Returns every capability ordered by stable ID.
    pub fn capabilities(&self) -> impl Iterator<Item = &AiGraphqlQueryCapability> {
        self.capabilities.values()
    }

    /// Returns one exact capability by stable ID.
    pub fn capability(&self, id: &AiToolId) -> Option<&AiGraphqlQueryCapability> {
        self.capabilities.get(id)
    }
}

/// Exact server-compiled query ready for ordinary authorization and routing.
///
/// The `Debug` output of a continuable page redacts its variables, which
/// carry the server-held keyset cursor.
#[derive(Clone)]
pub struct AiCompiledGraphqlQuery {
    pub(super) capability_fingerprint: String,
    pub(super) plan_fingerprint: String,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_schema: AiDisclosureSchema,
    pub(super) variables: Value,
    /// Root field and server-side page-info selection of a page compiled by
    /// [`AiGraphqlQueryCapability::compile_compact_page`]; `None` otherwise.
    pub(super) page_info: Option<(String, KeysetPageInfoFields)>,
}

impl std::fmt::Debug for AiCompiledGraphqlQuery {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut debug = formatter.debug_struct("AiCompiledGraphqlQuery");
        debug
            .field("capability_fingerprint", &self.capability_fingerprint)
            .field("plan_fingerprint", &self.plan_fingerprint)
            .field("descriptor", &self.descriptor)
            .field("disclosure_schema", &self.disclosure_schema);
        if self.page_info.is_some() {
            debug.field("variables", &"<redacted page variables>");
        } else {
            debug.field("variables", &self.variables);
        }
        debug.field("page", &self.page_info.is_some()).finish()
    }
}

impl AiCompiledGraphqlQuery {
    /// Returns the discovery capability fingerprint offered to the provider.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Returns the exact canonical query-plan fingerprint.
    pub fn plan_fingerprint(&self) -> &str {
        &self.plan_fingerprint
    }

    /// Returns the exact dynamic descriptor for current policy evaluation.
    pub fn descriptor(&self) -> &AiToolDescriptor {
        &self.descriptor
    }

    /// Returns the selected disclosure contract.
    pub fn disclosure_schema(&self) -> &AiDisclosureSchema {
        &self.disclosure_schema
    }

    /// Returns the server-compiled GraphQL variables.
    pub fn variables(&self) -> &Value {
        &self.variables
    }

    /// Decomposes the compiled query for a runtime execution boundary.
    pub fn into_parts(self) -> (AiToolDescriptor, AiDisclosureSchema, Value) {
        (self.descriptor, self.disclosure_schema, self.variables)
    }

    /// Whether this query was compiled as a continuable page and its
    /// document also selects the connection's page info.
    pub const fn is_page(&self) -> bool {
        self.page_info.is_some()
    }

    /// Removes the page info a continuable page selected from the resolver
    /// response `data`, leaving exactly the shape the disclosure schema
    /// describes, and returns it.
    ///
    /// Returns `Ok(None)` and leaves `data` unchanged for a query that was
    /// not compiled as a page. A null root reports no further page.
    ///
    /// # Errors
    ///
    /// Fails closed with a configuration error when the response of a page
    /// lacks the selected page info or carries it in another shape.
    pub fn take_page_info(
        &self,
        data: &mut Value,
    ) -> Result<Option<AiGraphqlQueryPageInfo>, AiError> {
        let Some((root_field, fields)) = &self.page_info else {
            return Ok(None);
        };
        let malformed = || configuration_error("continuable page response has no page info");
        let root = data
            .as_object_mut()
            .and_then(|object| object.get_mut(root_field))
            .ok_or_else(malformed)?;
        if root.is_null() {
            return Ok(Some(AiGraphqlQueryPageInfo {
                has_next_page: false,
                end_cursor: None,
            }));
        }
        let page_info = root
            .as_object_mut()
            .and_then(|object| object.remove(&fields.page_info))
            .ok_or_else(malformed)?;
        let page_info = page_info.as_object().ok_or_else(malformed)?;
        if page_info.len() != 2 {
            return Err(malformed());
        }
        let has_next_page = page_info
            .get(&fields.has_next_page)
            .and_then(Value::as_bool)
            .ok_or_else(malformed)?;
        let end_cursor = match page_info.get(&fields.end_cursor) {
            Some(Value::Null) => None,
            Some(Value::String(cursor)) => (!cursor.is_empty()
                && cursor.len() <= AI_GRAPHQL_QUERY_MAXIMUM_CURSOR_BYTES
                && !cursor.chars().any(char::is_control))
            .then(|| cursor.clone()),
            _ => return Err(malformed()),
        };
        Ok(Some(AiGraphqlQueryPageInfo {
            has_next_page,
            end_cursor,
        }))
    }
}

/// Page-info fields of a continuable generated keyset root, or `None` when
/// the root cannot continue.
pub(super) fn keyset_page_info_fields(
    schema: &FinishedSchema,
    operation: &GraphqlSemanticOperationDescriptor,
    output: &QueryOutput,
) -> Option<KeysetPageInfoFields> {
    generated_keyset_page_argument(schema, operation)?;
    if !matches!(output, QueryOutput::Entity { route, .. }
        if route.first().is_some_and(|segment| !segment.field_name.is_empty()))
    {
        return None;
    }
    let root = schema
        .operation_root_field(GraphqlOperationKind::Query, &operation.field_name)
        .ok()?;
    let Some(SchemaType::Object(connection)) = schema.types.get(named_type(&root.ty).ok()?) else {
        return None;
    };
    let field = unique_case_insensitive_field;
    let (page_info, page_info_field) = field(connection, "pageInfo", None)?;
    let Some(SchemaType::Object(page_info_type)) =
        schema.types.get(named_type(&page_info_field.ty).ok()?)
    else {
        return None;
    };
    let (has_next_page, _) = field(page_info_type, "hasNextPage", Some("Boolean!"))?;
    let (end_cursor, _) = field(page_info_type, "endCursor", Some("String"))?;
    Some(KeysetPageInfoFields {
        page_info,
        has_next_page,
        end_cursor,
    })
}

/// Model-facing contract inputs of one resolved output: its route and how
/// its result is projected, which shape what the compiled document selects.
pub(super) fn output_contract(output: &QueryOutput) -> Value {
    match output {
        QueryOutput::Entity {
            entity,
            route,
            result_floor,
        } => json!({
            "entity": entity,
            "route": route
                .iter()
                .map(|segment| json!({"field": segment.field_name, "list": segment.is_list}))
                .collect::<Vec<_>>(),
            "resultFloor": result_floor,
        }),
        QueryOutput::Scalar {
            classification,
            maximum_items,
        } => json!({
            "scalar": classification,
            "maximumItems": maximum_items,
        }),
        QueryOutput::Aggregate {
            entity,
            projection,
            groups_field,
            metrics_field,
            value_fields,
        } => json!({
            "aggregate": entity,
            "projection": projection,
            "groups": groups_field,
            "metrics": metrics_field,
            "values": value_fields,
        }),
    }
}

#[derive(Clone, Debug)]
pub(super) enum QueryOutput {
    Entity {
        entity: String,
        route: Vec<OutputRouteSegment>,
        result_floor: Option<DataClassification>,
    },
    Scalar {
        classification: DataClassification,
        maximum_items: Option<u32>,
    },
    Aggregate {
        entity: String,
        projection: String,
        groups_field: String,
        metrics_field: String,
        value_fields: Vec<String>,
    },
}

impl QueryOutput {
    pub(super) fn requires_root_bound(&self) -> bool {
        match self {
            Self::Entity { route, .. } => route.iter().any(|segment| segment.is_list),
            Self::Aggregate { .. } => true,
            Self::Scalar { maximum_items, .. } => maximum_items.is_some(),
        }
    }
}

pub(super) fn root_bound_argument(
    schema: &FinishedSchema,
    root: &SchemaField,
    output: &QueryOutput,
) -> Result<bool, AiError> {
    let candidates = root
        .arguments
        .iter()
        .filter(|(name, field)| is_page_argument(name, &field.ty, schema))
        .count();
    let required = matches!(output, QueryOutput::Aggregate { .. })
        || matches!(output, QueryOutput::Entity { route, .. } if route.iter().any(|segment| segment.is_list));
    if candidates > 1 || required && candidates != 1 {
        return Err(configuration_error(
            "collection root has no unique server-owned bound argument",
        ));
    }
    Ok(candidates == 1)
}
