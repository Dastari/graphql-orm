//! Finished-schema-validated GraphQL tool profile compilation.
//!
//! Profiles are explicit least-disclosure policy. They compile reviewed input
//! adapters and projections into immutable GraphQL documents and tool
//! descriptors; resolver discovery alone never makes an operation callable.

use std::collections::{BTreeMap, BTreeSet};

use async_graphql_parser::{
    Positioned, parse_schema,
    types::{FieldDefinition, InputValueDefinition, TypeSystemDefinition},
};
use async_graphql_value::Value as GraphqlValue;
use graphql_orm_operation_catalog::{GraphqlOperationCatalog, GraphqlOperationKind};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::{
    AiApprovalRule, AiBrowserResultPreviewPolicy, AiDisclosureDisposition, AiDisclosureSchema,
    AiDisclosureShape, AiError, AiGeneratedGraphqlOperationPolicy, AiToolDescriptor,
    AiToolOperationDomain, AiToolOperationKind, AiToolResultMediaPolicy, AiToolRisk,
    DataClassification, GraphqlExecutionTargetId, GraphqlOperationContract, ToolMaturity,
    canonical_json::canonical_json_bytes,
};

/// Current wire version for compiled GraphQL tool manifests.
pub const AI_GRAPHQL_TOOL_MANIFEST_VERSION: u16 = 2;

/// Stable optional router-descriptor extension identity for a compiled
/// GraphQL tool manifest.
pub const AI_GRAPHQL_TOOL_MANIFEST_EXTENSION_NAME: &str = "graphql-orm-ai.tool-manifest";

/// Maximum syntactic delimiter nesting depth (`[`, `{`, `(` outside strings,
/// block strings, and comments) permitted in a GraphQL tool document before
/// parsing.
///
/// This iterative pre-parse bound prevents stack overflow inside the recursive
/// GraphQL parser on deeply nested inline list, object, or argument structures
/// while comfortably exceeding realistic reviewed tool documents. The limit is
/// sized for a thread stack of at least 1 MiB in debug builds.
pub const AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH: usize = 128;

const MAXIMUM_DESCRIPTION_BYTES: usize = 512;
const MAXIMUM_PROJECTION_DEPTH: usize = 8;
const MAXIMUM_PROFILE_INPUTS: usize = 64;
const MAXIMUM_SELECTIONS_PER_LEVEL: usize = 128;

/// Consumer-side registration boundary for canonical tool manifests.
///
/// Implementations remain responsible for default-deny registration. Profile
/// compilation and transport never enable a tool or grant resolver authority.
pub trait AiGraphqlToolManifestCatalog {
    /// Registers one generated entry after current operation-catalog admission.
    fn register_generated_manifest_entry(
        &mut self,
        entry: AiValidatedGraphqlToolManifestEntry<'_>,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError>;

    /// Registers one finished-schema-validated custom entry.
    fn register_custom_manifest_entry(
        &mut self,
        entry: AiValidatedGraphqlToolManifestEntry<'_>,
    ) -> Result<(), AiError>;

    /// Registers one entry already validated by an aggregated active manifest set.
    fn register_aggregated_manifest_entry(
        &mut self,
        entry: AiValidatedGraphqlToolManifestEntry<'_>,
    ) -> Result<(), AiError>;
}

/// Borrowed manifest entry whose document passed validation against the
/// owning subgraph's finished SDL.
///
/// ```compile_fail
/// use graphql_orm_ai_tool_profiles::{AiGraphqlToolManifestEntry, AiValidatedGraphqlToolManifestEntry};
///
/// fn unvalidated(entry: &AiGraphqlToolManifestEntry) -> AiValidatedGraphqlToolManifestEntry<'_> {
///     AiValidatedGraphqlToolManifestEntry { entry }
/// }
/// ```
pub struct AiValidatedGraphqlToolManifestEntry<'a> {
    entry: &'a AiGraphqlToolManifestEntry,
}

impl<'a> AiValidatedGraphqlToolManifestEntry<'a> {
    /// Returns the validated descriptor and disclosure contract.
    pub fn entry(&self) -> &'a AiGraphqlToolManifestEntry {
        self.entry
    }
}

/// GraphQL operation root used by a tool profile.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiGraphqlRootType {
    /// Query root.
    Query,
    /// Mutation root, available only through an explicit reviewed write profile.
    Mutation,
}

impl AiGraphqlRootType {
    fn keyword(self) -> &'static str {
        match self {
            Self::Query => "query",
            Self::Mutation => "mutation",
        }
    }

    fn conventional_name(self) -> &'static str {
        match self {
            Self::Query => "Query",
            Self::Mutation => "Mutation",
        }
    }

    fn operation_kind(self) -> AiToolOperationKind {
        match self {
            Self::Query => AiToolOperationKind::Query,
            Self::Mutation => AiToolOperationKind::Mutation,
        }
    }

    fn orm_kind(self) -> GraphqlOperationKind {
        match self {
            Self::Query => GraphqlOperationKind::Query,
            Self::Mutation => GraphqlOperationKind::Mutation,
        }
    }
}

/// Whether a profile describes an ORM-generated or host-authored root field.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AiGraphqlToolSource {
    /// A resolver present in [`GraphqlOperationCatalog`].
    Generated,
    /// A handwritten resolver validated against the finished schema.
    Custom,
}

/// Closed model-facing input contract for one profile variable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AiGraphqlProfileInputType {
    /// A bounded string or GraphQL ID.
    String {
        /// Minimum UTF-8 character count.
        minimum_length: u32,
        /// Maximum UTF-8 character count.
        maximum_length: u32,
    },
    /// A bounded integer.
    Integer {
        /// Inclusive minimum.
        minimum: i64,
        /// Inclusive maximum.
        maximum: i64,
    },
    /// A bounded floating-point number.
    Number {
        /// Inclusive minimum.
        minimum: f64,
        /// Inclusive maximum.
        maximum: f64,
    },
    /// A boolean.
    Boolean,
    /// A closed subset of a GraphQL enum.
    Enum {
        /// Model-visible enum values.
        values: Vec<String>,
    },
}

/// One explicitly exposed model-facing profile input.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiGraphqlProfileInput {
    /// Semantic GraphQL-compatible variable name, which may differ from the
    /// resolver argument name.
    pub name: String,
    /// Bounded model-facing description.
    pub description: String,
    /// Whether the JSON input must contain the property.
    pub required: bool,
    /// Closed value constraints.
    pub input_type: AiGraphqlProfileInputType,
}

impl AiGraphqlProfileInput {
    /// Creates a bounded string/ID input.
    pub fn string(
        name: impl Into<String>,
        description: impl Into<String>,
        required: bool,
        minimum_length: u32,
        maximum_length: u32,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            required,
            input_type: AiGraphqlProfileInputType::String {
                minimum_length,
                maximum_length,
            },
        }
    }

    /// Creates a bounded integer input.
    pub fn integer(
        name: impl Into<String>,
        description: impl Into<String>,
        required: bool,
        minimum: i64,
        maximum: i64,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            required,
            input_type: AiGraphqlProfileInputType::Integer { minimum, maximum },
        }
    }

    /// Creates a bounded floating-point input.
    pub fn number(
        name: impl Into<String>,
        description: impl Into<String>,
        required: bool,
        minimum: f64,
        maximum: f64,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            required,
            input_type: AiGraphqlProfileInputType::Number { minimum, maximum },
        }
    }

    /// Creates a boolean input.
    pub fn boolean(
        name: impl Into<String>,
        description: impl Into<String>,
        required: bool,
    ) -> Self {
        Self {
            name: name.into(),
            description: description.into(),
            required,
            input_type: AiGraphqlProfileInputType::Boolean,
        }
    }

    /// Creates a closed enum input.
    pub fn enumeration<I, S>(
        name: impl Into<String>,
        description: impl Into<String>,
        required: bool,
        values: I,
    ) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            name: name.into(),
            description: description.into(),
            required,
            input_type: AiGraphqlProfileInputType::Enum {
                values: values.into_iter().map(Into::into).collect(),
            },
        }
    }
}

/// Closed typed value plan for a GraphQL field argument.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "snake_case")]
pub enum AiGraphqlArgumentValue {
    /// Reference one declared model-facing profile input.
    Input(String),
    /// A server-owned constant validated against the finished schema.
    Fixed(Value),
    /// A closed input-object adapter.
    Object(BTreeMap<String, AiGraphqlArgumentValue>),
    /// A fixed-shape list adapter.
    List(Vec<AiGraphqlArgumentValue>),
}

impl AiGraphqlArgumentValue {
    /// References a declared profile input.
    pub fn input(name: impl Into<String>) -> Self {
        Self::Input(name.into())
    }

    /// Creates a server-owned fixed argument.
    pub fn fixed(value: impl Into<Value>) -> Self {
        Self::Fixed(value.into())
    }

    /// Creates a closed input-object argument adapter.
    pub fn object<I, S>(fields: I) -> Self
    where
        I: IntoIterator<Item = (S, AiGraphqlArgumentValue)>,
        S: Into<String>,
    {
        Self::Object(
            fields
                .into_iter()
                .map(|(name, value)| (name.into(), value))
                .collect(),
        )
    }

    /// Creates a fixed-shape list argument adapter.
    pub fn list(values: impl IntoIterator<Item = AiGraphqlArgumentValue>) -> Self {
        Self::List(values.into_iter().collect())
    }
}

/// One named GraphQL argument and its closed value plan.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiGraphqlArgumentPlan {
    /// GraphQL argument or input-object field name.
    pub name: String,
    /// Server-owned value adapter.
    pub value: AiGraphqlArgumentValue,
}

impl AiGraphqlArgumentPlan {
    /// Creates a named argument plan.
    pub fn new(name: impl Into<String>, value: AiGraphqlArgumentValue) -> Self {
        Self {
            name: name.into(),
            value,
        }
    }
}

/// One explicitly selected result field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiGraphqlSelection {
    /// Exact field name in the finished schema.
    pub field_name: String,
    /// Optional model-facing response alias.
    pub alias: Option<String>,
    /// Closed nested field arguments.
    pub arguments: Vec<AiGraphqlArgumentPlan>,
    /// Explicit nested projection. Empty means a scalar/enum leaf.
    pub selections: Vec<AiGraphqlSelection>,
    /// Required upper bound when the field returns a list.
    pub maximum_items: Option<u32>,
}

impl AiGraphqlSelection {
    /// Creates a scalar or enum selection.
    pub fn scalar(field_name: impl Into<String>) -> Self {
        Self {
            field_name: field_name.into(),
            alias: None,
            arguments: Vec::new(),
            selections: Vec::new(),
            maximum_items: None,
        }
    }

    /// Creates an object selection with an explicit nested projection.
    pub fn object<I>(field_name: impl Into<String>, selections: I) -> Self
    where
        I: IntoIterator<Item = AiGraphqlSelection>,
    {
        Self {
            field_name: field_name.into(),
            alias: None,
            arguments: Vec::new(),
            selections: selections.into_iter().collect(),
            maximum_items: None,
        }
    }

    /// Creates a bounded list selection.
    pub fn bounded_list<I>(field_name: impl Into<String>, maximum_items: u32, selections: I) -> Self
    where
        I: IntoIterator<Item = AiGraphqlSelection>,
    {
        Self {
            field_name: field_name.into(),
            alias: None,
            arguments: Vec::new(),
            selections: selections.into_iter().collect(),
            maximum_items: Some(maximum_items),
        }
    }

    /// Applies a response alias.
    #[must_use]
    pub fn with_alias(mut self, alias: impl Into<String>) -> Self {
        self.alias = Some(alias.into());
        self
    }

    /// Adds closed nested arguments.
    #[must_use]
    pub fn with_arguments<I>(mut self, arguments: I) -> Self
    where
        I: IntoIterator<Item = AiGraphqlArgumentPlan>,
    {
        self.arguments = arguments.into_iter().collect();
        self
    }

    fn response_name(&self) -> &str {
        self.alias.as_deref().unwrap_or(&self.field_name)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum ProfileExecution {
    ReadOnly,
    SupervisedMutation,
    AutomaticMutation,
}

/// Reviewed policy profile used to generate one immutable GraphQL tool.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiGraphqlToolProfile {
    profile_id: String,
    root_type: AiGraphqlRootType,
    field_name: String,
    description: String,
    inputs: Vec<AiGraphqlProfileInput>,
    arguments: Vec<AiGraphqlArgumentPlan>,
    selections: Vec<AiGraphqlSelection>,
    root_maximum_items: Option<u32>,
    disclosure_schema: AiDisclosureSchema,
    maximum_result_bytes: u64,
    maximum_result_records: u32,
    execution: ProfileExecution,
    risk: AiToolRisk,
    approval: AiApprovalRule,
    idempotent: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    browser_result_preview: Option<AiBrowserResultPreviewPolicy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result_media: Option<AiToolResultMediaPolicy>,
}

impl AiGraphqlToolProfile {
    /// Creates a read-only query profile. Nothing is selected or exposed until
    /// explicit inputs, arguments, projection, and disclosure are supplied.
    pub fn read_only(
        profile_id: impl Into<String>,
        field_name: impl Into<String>,
        description: impl Into<String>,
        selections: Vec<AiGraphqlSelection>,
        disclosure_schema: AiDisclosureSchema,
        maximum_result_bytes: u64,
        maximum_result_records: u32,
    ) -> Self {
        Self {
            profile_id: profile_id.into(),
            root_type: AiGraphqlRootType::Query,
            field_name: field_name.into(),
            description: description.into(),
            inputs: Vec::new(),
            arguments: Vec::new(),
            selections,
            root_maximum_items: None,
            disclosure_schema,
            maximum_result_bytes,
            maximum_result_records,
            execution: ProfileExecution::ReadOnly,
            risk: AiToolRisk::ReadOnly,
            approval: AiApprovalRule::None,
            idempotent: true,
            browser_result_preview: None,
            result_media: None,
        }
    }

    /// Creates an explicitly supervised mutation profile.
    ///
    /// Mutations are never inferred from resolver discovery and require a
    /// one-shot approval at execution time.
    #[allow(clippy::too_many_arguments)]
    pub fn supervised_mutation(
        profile_id: impl Into<String>,
        field_name: impl Into<String>,
        description: impl Into<String>,
        selections: Vec<AiGraphqlSelection>,
        disclosure_schema: AiDisclosureSchema,
        maximum_result_bytes: u64,
        maximum_result_records: u32,
        risk: AiToolRisk,
        idempotent: bool,
    ) -> Result<Self, AiError> {
        if !matches!(
            risk,
            AiToolRisk::LowRiskWrite | AiToolRisk::NonIdempotentWrite | AiToolRisk::HighImpact
        ) {
            return Err(configuration_error(
                "supervised mutations require an explicit write risk",
            ));
        }
        Ok(Self {
            profile_id: profile_id.into(),
            root_type: AiGraphqlRootType::Mutation,
            field_name: field_name.into(),
            description: description.into(),
            inputs: Vec::new(),
            arguments: Vec::new(),
            selections,
            root_maximum_items: None,
            disclosure_schema,
            maximum_result_bytes,
            maximum_result_records,
            execution: ProfileExecution::SupervisedMutation,
            risk,
            approval: AiApprovalRule::OneShot,
            idempotent,
            browser_result_preview: None,
            result_media: None,
        })
    }

    /// Creates an explicitly reviewed automatic application mutation profile.
    ///
    /// This emits an immutable `AutonomousWrite`/`None` descriptor. It does not
    /// enable the tool, authorize execution, or bypass current-principal policy.
    /// Runtime policy may require exact one-shot approval for particular arguments.
    ///
    /// # Errors
    ///
    /// Returns a configuration error unless risk is `LowRiskWrite` or
    /// `NonIdempotentWrite`. High-impact and secret operations cannot be given
    /// an automatic profile.
    #[allow(clippy::too_many_arguments)]
    pub fn automatic_mutation(
        profile_id: impl Into<String>,
        field_name: impl Into<String>,
        description: impl Into<String>,
        selections: Vec<AiGraphqlSelection>,
        disclosure_schema: AiDisclosureSchema,
        maximum_result_bytes: u64,
        maximum_result_records: u32,
        risk: AiToolRisk,
        idempotent: bool,
    ) -> Result<Self, AiError> {
        if !matches!(
            risk,
            AiToolRisk::LowRiskWrite | AiToolRisk::NonIdempotentWrite
        ) {
            return Err(configuration_error(
                "automatic mutations require a reviewed ordinary write risk",
            ));
        }
        let mut profile = Self::supervised_mutation(
            profile_id,
            field_name,
            description,
            selections,
            disclosure_schema,
            maximum_result_bytes,
            maximum_result_records,
            risk,
            idempotent,
        )?;
        profile.execution = ProfileExecution::AutomaticMutation;
        profile.approval = AiApprovalRule::None;
        Ok(profile)
    }

    /// Replaces the closed set of model-facing inputs.
    #[must_use]
    pub fn with_inputs<I>(mut self, inputs: I) -> Self
    where
        I: IntoIterator<Item = AiGraphqlProfileInput>,
    {
        self.inputs = inputs.into_iter().collect();
        self
    }

    /// Replaces the root argument adapter.
    #[must_use]
    pub fn with_arguments<I>(mut self, arguments: I) -> Self
    where
        I: IntoIterator<Item = AiGraphqlArgumentPlan>,
    {
        self.arguments = arguments.into_iter().collect();
        self
    }

    /// Sets a required bound when the root field directly returns a list.
    #[must_use]
    pub fn with_root_list_bound(mut self, maximum_items: u32) -> Self {
        self.root_maximum_items = Some(maximum_items);
        self
    }

    /// Enables a separately bounded owner-visible browser result preview.
    ///
    /// The browser path must still reauthorize current owner, scope, tool,
    /// row, and field policy; this profile flag grants no read authority.
    #[must_use]
    pub fn with_browser_result_preview(mut self, policy: AiBrowserResultPreviewPolicy) -> Self {
        self.browser_result_preview = Some(policy);
        self
    }

    /// Declares exact selected output-image metadata and one deployment-owned resolver. The
    /// compiler validates static disclosure paths and includes this policy in the tool fingerprint.
    #[must_use]
    pub fn with_result_media(mut self, policy: AiToolResultMediaPolicy) -> Self {
        self.result_media = Some(policy);
        self
    }

    /// Returns the stable host-authored profile identifier.
    pub fn profile_id(&self) -> &str {
        &self.profile_id
    }

    /// Returns the exact GraphQL root coordinate.
    pub fn coordinate(&self) -> (AiGraphqlRootType, &str) {
        (self.root_type, &self.field_name)
    }
}

/// One compiled entry carried in a versioned subgraph manifest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiGraphqlToolManifestEntry {
    /// Exact root type.
    pub root_type: AiGraphqlRootType,
    /// Exact root field.
    pub field_name: String,
    /// Stable profile identity within the root coordinate.
    pub profile_id: String,
    /// Resolver provenance.
    pub source: AiGraphqlToolSource,
    /// Immutable runtime descriptor with generated document and JSON Schema.
    pub descriptor: AiToolDescriptor,
    /// Exact response disclosure contract.
    pub disclosure_schema: AiDisclosureSchema,
}

/// Versioned manifest produced by one owning subgraph.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AiGraphqlToolManifest {
    /// Manifest wire version.
    pub version: u16,
    /// Stable public subgraph identity.
    pub subgraph_id: String,
    /// SHA-256 of the exact finished SDL used to compile the entries.
    pub finished_schema_fingerprint: String,
    /// Canonically ordered compiled profiles.
    pub entries: Vec<AiGraphqlToolManifestEntry>,
    /// Canonical manifest fingerprint.
    pub fingerprint: String,
}

impl AiGraphqlToolManifest {
    /// Validates the manifest version, canonical fingerprint, and current
    /// finished schema without performing introspection.
    ///
    /// Source the SDL from the mounted owner or verify it against an
    /// independently provisioned active owner and target fingerprint.
    ///
    /// # Errors
    ///
    /// Returns a configuration error for stale bindings, invalid manifests or
    /// SDL, or any mapped transient argument.
    pub fn validate_against_finished_schema(&self, finished_sdl: &str) -> Result<(), AiError> {
        if self.version != AI_GRAPHQL_TOOL_MANIFEST_VERSION
            || self.finished_schema_fingerprint != finished_schema_fingerprint(finished_sdl)
            || self.fingerprint != self.compute_fingerprint()
        {
            return Err(configuration_error(
                "GraphQL tool manifest version or schema binding is stale",
            ));
        }
        self.validate_entries()?;
        // A manifest is data: one written by an older compiler, or by hand,
        // can carry a document the current compiler would refuse. Check each
        // document's argument uses against the owning schema.
        let schema = FinishedSchema::parse(finished_sdl)?;
        for entry in &self.entries {
            schema.refuse_transient_argument_uses(entry.root_type, &entry.descriptor.document)?;
        }
        Ok(())
    }

    /// Validates and registers this manifest against its owning subgraph's
    /// finished SDL. Generated entries are also revalidated against the
    /// current operation catalogue and host classification.
    ///
    /// # Errors
    ///
    /// Returns an error for a stale or invalid manifest, a mapped transient
    /// argument, or a catalog refusal.
    pub fn register_into<C>(
        &self,
        finished_sdl: &str,
        catalog: &mut C,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError>
    where
        C: AiGraphqlToolManifestCatalog,
    {
        self.validate_against_finished_schema(finished_sdl)?;
        for entry in &self.entries {
            let validated = AiValidatedGraphqlToolManifestEntry { entry };
            match entry.source {
                AiGraphqlToolSource::Generated => catalog.register_generated_manifest_entry(
                    validated,
                    operation_catalog,
                    operation_policy,
                )?,
                AiGraphqlToolSource::Custom => catalog.register_custom_manifest_entry(validated)?,
            }
        }
        Ok(())
    }

    /// Registers a manifest against its owning subgraph's finished SDL.
    ///
    /// # Errors
    ///
    /// Returns the same errors as [`Self::register_into`].
    pub fn register_into_with_finished_schema<C>(
        &self,
        finished_sdl: &str,
        catalog: &mut C,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError>
    where
        C: AiGraphqlToolManifestCatalog,
    {
        self.register_into(finished_sdl, catalog, operation_catalog, operation_policy)
    }

    /// Returns a versioned JSON payload suitable for an optional generic
    /// router-descriptor extension.
    pub fn extension_payload(&self) -> Result<Value, AiError> {
        if self.version != AI_GRAPHQL_TOOL_MANIFEST_VERSION
            || self.fingerprint != self.compute_fingerprint()
        {
            return Err(configuration_error("GraphQL tool manifest is invalid"));
        }
        self.validate_entries()?;
        serde_json::to_value(self).map_err(|_| configuration_error("manifest encoding failed"))
    }

    /// Decodes and validates a router-extension payload against the exact
    /// finished SDL of its owning subgraph.
    ///
    /// # Errors
    ///
    /// Returns a configuration error for malformed, unsupported or stale
    /// payloads, invalid SDL, or mapped transient arguments.
    pub fn from_extension_payload(value: Value, finished_sdl: &str) -> Result<Self, AiError> {
        let manifest: Self = serde_json::from_value(value)
            .map_err(|_| configuration_error("GraphQL tool manifest payload is incomplete"))?;
        manifest.validate_against_finished_schema(finished_sdl)?;
        Ok(manifest)
    }

    fn compute_fingerprint(&self) -> String {
        let value = json!({
            "format": "graphql-orm-ai-graphql-tool-manifest-v1",
            "version": self.version,
            "subgraph_id": self.subgraph_id,
            "finished_schema_fingerprint": self.finished_schema_fingerprint,
            "entries": self.entries,
        });
        sha256_json(&value)
    }

    fn validate_entries(&self) -> Result<(), AiError> {
        validate_public_token(&self.subgraph_id, "subgraph identity")?;
        let mut profiles = BTreeSet::new();
        let mut ids = BTreeSet::new();
        for entry in &self.entries {
            validate_public_token(&entry.profile_id, "profile ID")?;
            validate_graphql_name(&entry.field_name, "root field")?;
            validate_compiled_descriptor(entry)?;
            if !profiles.insert((entry.root_type, &entry.field_name, &entry.profile_id))
                || !ids.insert(entry.descriptor.id.as_str())
                || entry.descriptor.id.as_str()
                    != stable_tool_id(
                        &self.subgraph_id,
                        entry.root_type,
                        &entry.field_name,
                        &entry.profile_id,
                    )
                || entry.descriptor.operation_kind != entry.root_type.operation_kind()
                || entry
                    .descriptor
                    .graphql_contract
                    .as_ref()
                    .is_none_or(|contract| {
                        contract.schema_fingerprint != self.finished_schema_fingerprint
                            || contract.disclosure_schema_fingerprint
                                != entry.disclosure_schema.fingerprint()
                            || contract.result_projection_fingerprint
                                != entry.descriptor.result_projection
                    })
                || matches!(entry.source, AiGraphqlToolSource::Generated)
                    != entry
                        .descriptor
                        .graphql_contract
                        .as_ref()
                        .and_then(GraphqlOperationContract::generated_operation)
                        .is_some()
            {
                return Err(configuration_error(
                    "GraphQL tool manifest entry is incomplete or inconsistent",
                ));
            }
        }
        Ok(())
    }
}

/// Validates a standalone GraphQL tool's schema binding and refuses any
/// document that maps a transient argument.
///
/// # Errors
///
/// Returns a configuration error for a missing or stale schema binding,
/// invalid SDL, or a document whose argument uses cannot be shown to exclude
/// transient input.
pub fn validate_graphql_tool_against_finished_schema(
    descriptor: &AiToolDescriptor,
    finished_sdl: &str,
) -> Result<(), AiError> {
    if descriptor.graphql_contract.as_ref().is_none_or(|contract| {
        contract.schema_fingerprint != finished_schema_fingerprint(finished_sdl)
    }) {
        return Err(configuration_error("GraphQL tool schema binding is stale"));
    }
    let schema = FinishedSchema::parse(finished_sdl)?;
    // Without any marked inputs, ordinary static document validation owns
    // operation shape, fragments and introspection.
    if !schema.has_transient_inputs() {
        return Ok(());
    }
    schema.check_document(descriptor.operation_kind, &descriptor.document, true)
}

/// Aggregated active manifests with duplicate-root and schema-drift checks.
#[derive(Clone, Debug)]
pub struct AiGraphqlToolManifestSet {
    manifests: Vec<AiGraphqlToolManifest>,
}

impl AiGraphqlToolManifestSet {
    /// Aggregates manifests against exact active finished SDL values.
    ///
    /// The host provisions the active SDL map independently of the manifests.
    ///
    /// Multiple profiles for one root are allowed only from the same owning
    /// subgraph. A root advertised by multiple subgraphs fails closed.
    pub fn aggregate(
        manifests: impl IntoIterator<Item = AiGraphqlToolManifest>,
        active_finished_schemas: &BTreeMap<String, String>,
    ) -> Result<Self, AiError> {
        let mut manifests = manifests.into_iter().collect::<Vec<_>>();
        let mut subgraphs = BTreeSet::new();
        let mut root_owners = BTreeMap::<(AiGraphqlRootType, String), String>::new();
        let mut tool_ids = BTreeSet::new();
        for manifest in &manifests {
            if !subgraphs.insert(manifest.subgraph_id.clone()) {
                return Err(configuration_error(
                    "duplicate GraphQL tool subgraph manifest",
                ));
            }
            let sdl = active_finished_schemas
                .get(&manifest.subgraph_id)
                .ok_or_else(|| configuration_error("active subgraph schema is missing"))?;
            manifest.validate_against_finished_schema(sdl)?;
            for entry in &manifest.entries {
                let coordinate = (entry.root_type, entry.field_name.clone());
                match root_owners.get(&coordinate) {
                    Some(owner) if owner != &manifest.subgraph_id => {
                        return Err(configuration_error(
                            "GraphQL tool root is advertised by multiple subgraphs",
                        ));
                    }
                    Some(_) => {}
                    None => {
                        root_owners.insert(coordinate, manifest.subgraph_id.clone());
                    }
                }
                if !tool_ids.insert(entry.descriptor.id.as_str().to_owned()) {
                    return Err(configuration_error("duplicate compiled GraphQL tool ID"));
                }
            }
        }
        manifests.sort_by(|left, right| left.subgraph_id.cmp(&right.subgraph_id));
        Ok(Self { manifests })
    }

    /// Returns canonically ordered active manifests.
    pub fn manifests(&self) -> &[AiGraphqlToolManifest] {
        &self.manifests
    }

    /// Registers entries from the schema-validated active manifest set.
    ///
    /// Generated-operation admission was evaluated by the owning subgraph
    /// while compiling its manifest. The consuming AI process therefore does
    /// not need to import that subgraph's ORM operation catalogue or service
    /// crate. This method grants no resolver authority; execution remains
    /// bound to each entry's exact GraphQL document, target, disclosure
    /// contract, and current-principal checks.
    ///
    /// # Errors
    ///
    /// Returns an error if any manifest entry is inconsistent or conflicts
    /// with an entry already registered in `catalog`.
    pub fn register_into<C>(&self, catalog: &mut C) -> Result<(), AiError>
    where
        C: AiGraphqlToolManifestCatalog,
    {
        for manifest in &self.manifests {
            for entry in &manifest.entries {
                catalog.register_aggregated_manifest_entry(
                    AiValidatedGraphqlToolManifestEntry { entry },
                )?;
            }
        }
        Ok(())
    }
}

/// Compiler owned by one subgraph after its complete schema has been built.
#[derive(Clone, Debug)]
pub struct AiGraphqlToolManifestBuilder {
    subgraph_id: String,
    target_id: GraphqlExecutionTargetId,
    schema: FinishedSchema,
    finished_schema_fingerprint: String,
    entries: Vec<AiGraphqlToolManifestEntry>,
}

impl AiGraphqlToolManifestBuilder {
    /// Parses a finished subgraph SDL and creates a fail-closed compiler.
    /// This is a local build/startup operation and performs no introspection or
    /// network discovery.
    pub fn new(
        subgraph_id: impl Into<String>,
        target_id: GraphqlExecutionTargetId,
        finished_sdl: &str,
    ) -> Result<Self, AiError> {
        let subgraph_id = subgraph_id.into();
        validate_public_token(&subgraph_id, "subgraph identity")?;
        let schema = FinishedSchema::parse(finished_sdl)?;
        Ok(Self {
            subgraph_id,
            target_id,
            schema,
            finished_schema_fingerprint: finished_schema_fingerprint(finished_sdl),
            entries: Vec::new(),
        })
    }

    /// Compiles one profile for an admitted ORM-generated resolver.
    ///
    /// The owning subgraph must supply its current operation catalogue and
    /// application-operation policy. Their decision is fingerprint-bound into
    /// the exported entry so a federated consumer need not import the owning
    /// service crate.
    ///
    /// # Errors
    ///
    /// Returns an error if the resolver is stale or not admitted, or if the
    /// profile does not exactly validate against the finished schema.
    pub fn add_generated_profile(
        &mut self,
        profile: AiGraphqlToolProfile,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError> {
        let operation = operation_catalog
            .resolve(profile.root_type.orm_kind(), &profile.field_name)
            .ok_or_else(|| configuration_error("generated resolver profile is stale"))?;
        if operation.kind() == GraphqlOperationKind::Subscription
            || !operation_policy.is_application_operation(operation)
        {
            return Err(configuration_error(
                "generated resolver is not an admitted application operation",
            ));
        }
        let mut entry = self.compile(profile, AiGraphqlToolSource::Generated)?;
        let contract = entry
            .descriptor
            .graphql_contract
            .take()
            .ok_or_else(|| configuration_error("compiled GraphQL contract is missing"))?
            .with_generated_operation(
                operation_catalog,
                operation.kind(),
                operation.field_name(),
                &entry.descriptor.document,
            )
            .map_err(|_| configuration_error("generated resolver profile is stale"))?;
        entry.descriptor = entry.descriptor.with_graphql_contract(contract);
        self.insert(entry)
    }

    /// Compiles one explicitly described handwritten root operation.
    pub fn add_custom_profile(&mut self, profile: AiGraphqlToolProfile) -> Result<(), AiError> {
        let entry = self.compile(profile, AiGraphqlToolSource::Custom)?;
        self.insert(entry)
    }

    /// Canonicalizes and fingerprints the subgraph manifest.
    pub fn build(mut self) -> Result<AiGraphqlToolManifest, AiError> {
        self.entries.sort_by(|left, right| {
            (left.root_type, &left.field_name, &left.profile_id).cmp(&(
                right.root_type,
                &right.field_name,
                &right.profile_id,
            ))
        });
        let mut manifest = AiGraphqlToolManifest {
            version: AI_GRAPHQL_TOOL_MANIFEST_VERSION,
            subgraph_id: self.subgraph_id,
            finished_schema_fingerprint: self.finished_schema_fingerprint,
            entries: self.entries,
            fingerprint: String::new(),
        };
        manifest.fingerprint = manifest.compute_fingerprint();
        Ok(manifest)
    }

    fn insert(&mut self, entry: AiGraphqlToolManifestEntry) -> Result<(), AiError> {
        if self.entries.iter().any(|existing| {
            existing.root_type == entry.root_type
                && existing.field_name == entry.field_name
                && existing.profile_id == entry.profile_id
        }) {
            return Err(configuration_error("duplicate GraphQL tool profile"));
        }
        self.entries.push(entry);
        Ok(())
    }

    fn compile(
        &self,
        profile: AiGraphqlToolProfile,
        source: AiGraphqlToolSource,
    ) -> Result<AiGraphqlToolManifestEntry, AiError> {
        validate_profile_shape(&profile)?;
        let root_name = self.schema.root_name(profile.root_type);
        let Some(SchemaType::Object(fields)) = self.schema.types.get(root_name) else {
            return Err(configuration_error("GraphQL operation root is missing"));
        };
        let root_field = fields
            .get(&profile.field_name)
            .ok_or_else(|| configuration_error("GraphQL field is missing from finished schema"))?;

        let input_map = profile
            .inputs
            .iter()
            .map(|input| (input.name.as_str(), input))
            .collect::<BTreeMap<_, _>>();
        let mut inferred_inputs = BTreeMap::<String, String>::new();
        let rendered_arguments = self.schema.render_arguments(
            root_name,
            Some(&profile.field_name),
            &root_field.arguments,
            &profile.arguments,
            &input_map,
            &mut inferred_inputs,
        )?;
        let (rendered_projection, projected_shape) = self.schema.render_projection(
            &root_field.ty,
            &profile.selections,
            profile.root_maximum_items,
            &input_map,
            &mut inferred_inputs,
            0,
        )?;
        if inferred_inputs.len() != input_map.len()
            || input_map
                .keys()
                .any(|name| !inferred_inputs.contains_key(*name))
        {
            return Err(configuration_error(
                "every profile input must be used exactly through the closed argument plan",
            ));
        }
        validate_inferred_inputs(&profile.inputs, &inferred_inputs, &self.schema)?;
        let response_shape = ProjectedShape::Object(BTreeMap::from([(
            profile.field_name.clone(),
            projected_shape,
        )]));
        profile.disclosure_schema.validate()?;
        validate_disclosure_shape(profile.disclosure_schema.root(), &response_shape)?;
        if let Some(media) = &profile.result_media {
            media.validate_disclosure(profile.disclosure_schema.root())?;
        }

        let operation_name = operation_name(
            &self.subgraph_id,
            profile.root_type,
            &profile.field_name,
            &profile.profile_id,
        );
        let variable_definitions = profile
            .inputs
            .iter()
            .map(|input| {
                let inferred = inferred_inputs
                    .get(&input.name)
                    .expect("all profile inputs were validated");
                let ty = if input.required && !inferred.ends_with('!') {
                    format!("{inferred}!")
                } else {
                    inferred.clone()
                };
                format!("${}: {}", input.name, ty)
            })
            .collect::<Vec<_>>();
        let variables = if variable_definitions.is_empty() {
            String::new()
        } else {
            format!("({})", variable_definitions.join(", "))
        };
        let arguments = if rendered_arguments.is_empty() {
            String::new()
        } else {
            format!("({})", rendered_arguments.join(", "))
        };
        let document = format!(
            "{} {}{} {{ {}{} {} }}",
            profile.root_type.keyword(),
            operation_name,
            variables,
            profile.field_name,
            arguments,
            rendered_projection,
        );
        validate_graphql_document_nesting_depth(&document)?;
        async_graphql::parser::parse_query(&document)
            .map_err(|_| configuration_error("compiled GraphQL document is invalid"))?;

        let argument_schema = argument_json_schema(&profile.inputs)?;
        let projection_fingerprint = sha256_json(&json!({
            "format": "graphql-orm-ai-result-projection-v1",
            "root_type": profile.root_type,
            "field_name": profile.field_name,
            "selections": profile.selections,
            "root_maximum_items": profile.root_maximum_items,
        }));
        let contract = GraphqlOperationContract::new(
            self.target_id.clone(),
            self.finished_schema_fingerprint.clone(),
            operation_name,
            &document,
            projection_fingerprint.clone(),
            profile.disclosure_schema.fingerprint().to_owned(),
        )
        .map_err(|_| configuration_error("compiled GraphQL contract is invalid"))?;
        let maximum_classification = maximum_classification(profile.disclosure_schema.root())?;
        let descriptor = AiToolDescriptor::new(
            stable_tool_id(
                &self.subgraph_id,
                profile.root_type,
                &profile.field_name,
                &profile.profile_id,
            ),
            profile.description,
            profile.root_type.operation_kind(),
            &document,
            argument_schema,
        )?
        .with_result_projection(projection_fingerprint)
        .with_graphql_contract(contract)
        .with_output_limits(profile.maximum_result_bytes, profile.maximum_result_records)
        .with_maximum_classification(maximum_classification)
        .with_maturity(match profile.execution {
            ProfileExecution::ReadOnly => ToolMaturity::ReadOnly,
            ProfileExecution::SupervisedMutation => ToolMaturity::SupervisedWrite,
            ProfileExecution::AutomaticMutation => ToolMaturity::AutonomousWrite,
        })
        .with_risk(profile.risk, profile.approval)
        .with_idempotent(profile.idempotent);
        let descriptor = match profile.browser_result_preview {
            Some(policy) => descriptor.with_browser_result_preview(policy),
            None => descriptor,
        };
        let descriptor = match profile.result_media {
            Some(policy) => descriptor.with_result_media(policy)?,
            None => descriptor,
        };
        Ok(AiGraphqlToolManifestEntry {
            root_type: profile.root_type,
            field_name: profile.field_name,
            profile_id: profile.profile_id,
            source,
            descriptor,
            disclosure_schema: profile.disclosure_schema,
        })
    }
}

#[derive(Clone, Debug)]
struct FinishedSchema {
    roots: BTreeMap<AiGraphqlRootType, String>,
    subscription_root: Option<String>,
    types: BTreeMap<String, SchemaType>,
    interface_implementations: BTreeMap<String, Vec<String>>,
    /// Input-object type names from which any `@transientInput` field is
    /// reachable through input-object fields (computed once in linear time).
    transient_input_types: BTreeSet<String>,
}

#[derive(Clone, Debug)]
enum SchemaType {
    Scalar,
    Enum(BTreeSet<String>),
    Object(BTreeMap<String, SchemaField>),
    InputObject(BTreeMap<String, SchemaInput>),
    Interface(BTreeMap<String, SchemaField>),
    Union(Vec<String>),
}

#[derive(Clone, Debug)]
struct SchemaField {
    ty: String,
    arguments: BTreeMap<String, SchemaInput>,
}

#[derive(Clone, Debug)]
struct SchemaInput {
    ty: String,
    has_default: bool,
    /// Declared `@transientInput`: request-only data that a tool must never
    /// carry, because tool arguments are retained with the run.
    transient: bool,
}

/// The schema directive marking a transient argument or input field.
pub(crate) const TRANSIENT_INPUT_DIRECTIVE: &str = "transientInput";

/// Performs a cheap iterative pre-parse scan of syntactic delimiter nesting
/// depth (`[`, `{`, `(` outside strings, block strings, and comments).
///
/// Rejecting documents deeper than
/// [`AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH`] before invoking the
/// recursive GraphQL parser prevents stack overflow on deeply nested inline
/// list, object, or argument structures. This checks syntax nesting only and
/// grants no execution authority.
///
/// # Errors
///
/// Returns [`AiError::InvalidConfiguration`] when the document exceeds
/// [`AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH`].
pub fn validate_graphql_document_nesting_depth(document: &str) -> Result<(), AiError> {
    let bytes = document.as_bytes();
    let len = bytes.len();
    let mut index = 0;
    let mut depth = 0_usize;
    while index < len {
        match bytes[index] {
            b'#' => {
                index += 1;
                while index < len && bytes[index] != b'\n' && bytes[index] != b'\r' {
                    index += 1;
                }
            }
            b'"' if bytes[index..].starts_with(b"\"\"\"") => {
                index += 3;
                while index < len {
                    if bytes[index..].starts_with(b"\\\"\"\"") {
                        index += 4;
                    } else if bytes[index..].starts_with(b"\"\"\"") {
                        index += 3;
                        break;
                    } else {
                        index += 1;
                    }
                }
            }
            b'"' => {
                index += 1;
                while index < len {
                    match bytes[index] {
                        b'\\' => index = (index + 2).min(len),
                        b'"' => {
                            index += 1;
                            break;
                        }
                        b'\n' | b'\r' => break,
                        _ => index += 1,
                    }
                }
            }
            b'[' | b'{' | b'(' => {
                depth += 1;
                if depth > AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH {
                    return Err(configuration_error(
                        "GraphQL tool document exceeds maximum nesting depth",
                    ));
                }
                index += 1;
            }
            b']' | b'}' | b')' => {
                depth = depth.saturating_sub(1);
                index += 1;
            }
            _ => index += 1,
        }
    }
    Ok(())
}

/// Computes the set of `InputObject` type names that can reach any
/// `@transientInput` field through an iterative reverse-graph traversal.
fn compute_transient_input_types(types: &BTreeMap<String, SchemaType>) -> BTreeSet<String> {
    let mut transient_refs: BTreeSet<&str> = BTreeSet::new();
    let mut worklist: Vec<&str> = Vec::new();
    for (type_name, schema_type) in types {
        if let SchemaType::InputObject(fields) = schema_type
            && fields.values().any(|field| field.transient)
            && transient_refs.insert(type_name.as_str())
        {
            worklist.push(type_name.as_str());
        }
    }
    if worklist.is_empty() {
        return BTreeSet::new();
    }

    let mut reverse_edges: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for (type_name, schema_type) in types {
        let SchemaType::InputObject(fields) = schema_type else {
            continue;
        };
        for field in fields.values() {
            let inner = field
                .ty
                .trim_matches(|c: char| matches!(c, '[' | ']' | '!') || c.is_whitespace());
            if !inner.is_empty() && matches!(types.get(inner), Some(SchemaType::InputObject(_))) {
                reverse_edges
                    .entry(inner)
                    .or_default()
                    .push(type_name.as_str());
            }
        }
    }

    while let Some(target) = worklist.pop() {
        if let Some(parents) = reverse_edges.get(target) {
            for &parent in parents {
                if transient_refs.insert(parent) {
                    worklist.push(parent);
                }
            }
        }
    }

    transient_refs.into_iter().map(str::to_owned).collect()
}

impl FinishedSchema {
    fn parse(sdl: &str) -> Result<Self, AiError> {
        if sdl.trim().is_empty() {
            return Err(configuration_error(
                "finished GraphQL SDL must not be empty",
            ));
        }
        let document = parse_schema(sdl)
            .map_err(|_| configuration_error("finished GraphQL SDL is invalid"))?;
        let mut roots = BTreeMap::new();
        let mut subscription_root = None;
        let mut types = BTreeMap::new();
        let mut interface_implementations = BTreeMap::<_, Vec<_>>::new();
        for definition in &document.definitions {
            if let TypeSystemDefinition::Schema(schema) = definition {
                if let Some(root) = &schema.node.subscription
                    && subscription_root.replace(root.node.to_string()).is_some()
                {
                    return Err(configuration_error("finished schema repeats a root type"));
                }
                for (kind, root) in [
                    (AiGraphqlRootType::Query, schema.node.query.as_ref()),
                    (AiGraphqlRootType::Mutation, schema.node.mutation.as_ref()),
                ] {
                    if let Some(root) = root
                        && roots.insert(kind, root.node.to_string()).is_some()
                    {
                        return Err(configuration_error("finished schema repeats a root type"));
                    }
                }
            }
        }
        for definition in document.definitions {
            let TypeSystemDefinition::Type(definition) = definition else {
                continue;
            };
            let name = definition.node.name.node.to_string();
            use async_graphql_parser::types::TypeKind;
            let converted = match definition.node.kind {
                TypeKind::Scalar => SchemaType::Scalar,
                TypeKind::Enum(value) => SchemaType::Enum(
                    value
                        .values
                        .into_iter()
                        .map(|value| value.node.value.node.to_string())
                        .collect(),
                ),
                TypeKind::Object(value) => {
                    for interface in value.implements {
                        interface_implementations
                            .entry(interface.node.to_string())
                            .or_default()
                            .push(name.clone());
                    }
                    SchemaType::Object(Self::parse_fields(value.fields)?)
                }
                TypeKind::Interface(value) => {
                    for interface in value.implements {
                        interface_implementations
                            .entry(interface.node.to_string())
                            .or_default()
                            .push(name.clone());
                    }
                    SchemaType::Interface(Self::parse_fields(value.fields)?)
                }
                TypeKind::InputObject(value) => {
                    SchemaType::InputObject(Self::parse_inputs(value.fields)?)
                }
                TypeKind::Union(value) => SchemaType::Union(
                    value
                        .members
                        .into_iter()
                        .map(|member| member.node.to_string())
                        .collect(),
                ),
            };
            if types.insert(name, converted).is_some() {
                return Err(configuration_error(
                    "finished schema contains duplicate type definitions",
                ));
            }
        }
        for kind in [AiGraphqlRootType::Query, AiGraphqlRootType::Mutation] {
            if !roots.contains_key(&kind) && types.contains_key(kind.conventional_name()) {
                roots.insert(kind, kind.conventional_name().to_owned());
            }
        }
        if !roots.contains_key(&AiGraphqlRootType::Query) {
            return Err(configuration_error("finished schema has no query root"));
        }
        let transient_input_types = compute_transient_input_types(&types);
        Ok(Self {
            roots,
            subscription_root,
            types,
            interface_implementations,
            transient_input_types,
        })
    }

    fn parse_inputs(
        definitions: Vec<Positioned<InputValueDefinition>>,
    ) -> Result<BTreeMap<String, SchemaInput>, AiError> {
        let mut inputs = BTreeMap::new();
        for definition in definitions {
            let input = definition.node;
            let entry = SchemaInput {
                ty: input.ty.node.to_string(),
                has_default: input.default_value.is_some(),
                transient: input
                    .directives
                    .iter()
                    .any(|directive| directive.node.name.node == TRANSIENT_INPUT_DIRECTIVE),
            };
            if inputs.insert(input.name.node.to_string(), entry).is_some() {
                return Err(configuration_error("finished schema repeats an input"));
            }
        }
        Ok(inputs)
    }

    fn parse_fields(
        definitions: Vec<Positioned<FieldDefinition>>,
    ) -> Result<BTreeMap<String, SchemaField>, AiError> {
        let mut fields = BTreeMap::new();
        for definition in definitions {
            let field = definition.node;
            let entry = SchemaField {
                ty: field.ty.node.to_string(),
                arguments: Self::parse_inputs(field.arguments)?,
            };
            if fields.insert(field.name.node.to_string(), entry).is_some() {
                return Err(configuration_error("finished schema repeats a field"));
            }
        }
        Ok(fields)
    }

    fn has_transient_inputs(&self) -> bool {
        !self.transient_input_types.is_empty()
            || self.types.values().any(|ty| match ty {
                SchemaType::Object(fields) | SchemaType::Interface(fields) => fields
                    .values()
                    .any(|field| field.arguments.values().any(|input| input.transient)),
                _ => false,
            })
    }

    fn check_variable_type(&self, ty: &str) -> Result<(), AiError> {
        if !self.input_type_contains_transient(ty) {
            return Ok(());
        }
        let mut pending = vec![innermost_type(ty)];
        let mut visited = BTreeSet::new();
        while let Some(name) = pending.pop() {
            if !visited.insert(name) {
                continue;
            }
            if let Some(SchemaType::InputObject(fields)) = self.types.get(name) {
                for (member, field) in fields {
                    if field.transient {
                        return Err(transient_input_error(name, member));
                    }
                    pending.push(innermost_type(&field.ty));
                }
            }
        }
        Ok(())
    }

    fn check_input_value(
        &self,
        ty: &str,
        value: &GraphqlValue,
        variables: &BTreeMap<&str, String>,
    ) -> Result<(), AiError> {
        enum PendingInput<'a> {
            Value {
                ty: &'a str,
                value: &'a GraphqlValue,
            },
            ObjectMember {
                parent: &'a str,
                fields: &'a BTreeMap<String, SchemaInput>,
                member: &'a str,
                value: &'a GraphqlValue,
            },
        }

        let mut pending = vec![PendingInput::Value { ty, value }];
        while let Some(item) = pending.pop() {
            match item {
                PendingInput::Value { ty, value } => {
                    if let GraphqlValue::Variable(name) = value {
                        let variable_type = variables.get(name.as_str()).ok_or_else(|| {
                            configuration_error("GraphQL tool document uses an undefined variable")
                        })?;
                        self.check_variable_type(variable_type)?;
                        self.check_variable_type(ty)?;
                        continue;
                    }
                    if let Some(item_type) = list_item_type(ty) {
                        // GraphQL also accepts a single value in a list position.
                        match value {
                            GraphqlValue::List(values) => {
                                pending.extend(values.iter().rev().map(|value| {
                                    PendingInput::Value {
                                        ty: item_type,
                                        value,
                                    }
                                }));
                            }
                            value => pending.push(PendingInput::Value {
                                ty: item_type,
                                value,
                            }),
                        }
                        continue;
                    }
                    let name = innermost_type(ty);
                    if let (Some(SchemaType::InputObject(fields)), GraphqlValue::Object(values)) =
                        (self.types.get(name), value)
                    {
                        // Push object members in reverse so each member is
                        // validated and descended depth-first in document
                        // order (first-error-wins).
                        pending.extend(values.iter().rev().map(|(member, value)| {
                            PendingInput::ObjectMember {
                                parent: name,
                                fields,
                                member: member.as_str(),
                                value,
                            }
                        }));
                    }
                }
                PendingInput::ObjectMember {
                    parent,
                    fields,
                    member,
                    value,
                } => {
                    let field = fields.get(member).ok_or_else(|| {
                        configuration_error("GraphQL input field is missing from finished schema")
                    })?;
                    if field.transient {
                        return Err(transient_input_error(parent, member));
                    }
                    pending.push(PendingInput::Value {
                        ty: &field.ty,
                        value,
                    });
                }
            }
        }
        Ok(())
    }

    fn check_field_arguments(
        &self,
        parent: &str,
        actual: &SchemaField,
        field: &async_graphql_parser::types::Field,
        variables: &BTreeMap<&str, String>,
    ) -> Result<(), AiError> {
        for (argument, value) in &field.arguments {
            let input = actual
                .arguments
                .get(argument.node.as_str())
                .ok_or_else(|| {
                    configuration_error("GraphQL argument is missing from finished schema")
                })?;
            if input.transient {
                return Err(transient_input_error(parent, field.name.node.as_str()));
            }
            self.check_input_value(&input.ty, &value.node, variables)?;
        }
        Ok(())
    }

    fn runtime_objects(&self, type_name: &str) -> Result<BTreeSet<&str>, AiError> {
        if !matches!(
            self.types.get(type_name),
            Some(SchemaType::Object(_) | SchemaType::Interface(_) | SchemaType::Union(_))
        ) {
            return Err(configuration_error(
                "GraphQL selection has no composite type",
            ));
        }
        let mut objects = BTreeSet::new();
        let mut pending = vec![type_name];
        let mut visited = BTreeSet::new();
        while let Some(name) = pending.pop() {
            if !visited.insert(name) {
                continue;
            }
            match self.types.get_key_value(name) {
                Some((name, SchemaType::Object(_))) => {
                    objects.insert(name.as_str());
                }
                Some((_, SchemaType::Interface(_))) => {
                    if let Some(implementations) = self.interface_implementations.get(name) {
                        pending.extend(implementations.iter().map(String::as_str));
                    }
                }
                Some((_, SchemaType::Union(members))) => {
                    pending.extend(members.iter().map(String::as_str));
                }
                _ => {}
            }
        }
        Ok(objects)
    }

    /// Refuse an executable document that passes any argument the schema
    /// declares `@transientInput`, at any selection depth.
    fn refuse_transient_argument_uses(
        &self,
        root: AiGraphqlRootType,
        document: &str,
    ) -> Result<(), AiError> {
        self.check_document(root.operation_kind(), document, false)
    }

    fn check_document(
        &self,
        kind: AiToolOperationKind,
        document: &str,
        allow_named_fragments: bool,
    ) -> Result<(), AiError> {
        use async_graphql_parser::types::{OperationType, Selection};

        validate_graphql_document_nesting_depth(document)?;
        let document = async_graphql_parser::parse_query(document)
            .map_err(|_| configuration_error("GraphQL tool document is invalid"))?;
        let fragments = allow_named_fragments.then_some(&document.fragments);
        for (_, operation) in document.operations.iter() {
            let root = match (operation.node.ty, kind) {
                (OperationType::Query, AiToolOperationKind::Query) => {
                    self.root_name(AiGraphqlRootType::Query)
                }
                (OperationType::Mutation, AiToolOperationKind::Mutation) => {
                    self.root_name(AiGraphqlRootType::Mutation)
                }
                (OperationType::Subscription, AiToolOperationKind::Subscription) => {
                    self.subscription_root.as_deref().unwrap_or("Subscription")
                }
                _ => {
                    return Err(configuration_error(
                        "GraphQL tool document does not execute on its declared root type",
                    ));
                }
            };
            if !matches!(self.types.get(root), Some(SchemaType::Object(_))) {
                return Err(configuration_error("GraphQL operation root is missing"));
            }
            let variables: BTreeMap<&str, String> = operation
                .node
                .variable_definitions
                .iter()
                .map(|variable| {
                    (
                        variable.node.name.node.as_str(),
                        variable.node.var_type.node.to_string(),
                    )
                })
                .collect();
            for variable_type in variables.values() {
                self.check_variable_type(variable_type)?;
            }
            // Named spreads can connect arbitrarily many shallow selection
            // sets. Keep their traversal on the heap, like inline selections.
            let mut pending = vec![(
                root,
                self.runtime_objects(root)?,
                operation.node.selection_set.node.items.iter(),
            )];
            let mut visited_fragments = BTreeSet::new();
            while let Some((parent, runtime_parents, selections)) = pending.last_mut() {
                let Some(selection) = selections.next() else {
                    pending.pop();
                    continue;
                };
                let parent = *parent;
                let (child_parent, child_types, child_selections) = match &selection.node {
                    Selection::Field(field) => {
                        let name = field.node.name.node.as_str();
                        if name.starts_with("__") {
                            continue;
                        }
                        let schema_field = self.selection_field(parent, name)?;
                        self.check_field_arguments(parent, schema_field, &field.node, &variables)?;
                        let children = &field.node.selection_set.node.items;
                        let mut child_types = BTreeSet::new();
                        for &runtime_parent in runtime_parents.iter() {
                            let actual = self.selection_field(runtime_parent, name)?;
                            if runtime_parent != parent {
                                self.check_field_arguments(
                                    runtime_parent,
                                    actual,
                                    &field.node,
                                    &variables,
                                )?;
                            }
                            if !children.is_empty() {
                                child_types
                                    .extend(self.runtime_objects(innermost_type(&actual.ty))?);
                            }
                        }
                        (innermost_type(&schema_field.ty), child_types, children)
                    }
                    Selection::InlineFragment(fragment) => {
                        let (parent, narrowed) =
                            if let Some(condition) = &fragment.node.type_condition {
                                let parent = condition.node.on.node.as_str();
                                let narrowed = runtime_parents
                                    .intersection(&self.runtime_objects(parent)?)
                                    .copied()
                                    .collect();
                                (parent, narrowed)
                            } else {
                                (parent, runtime_parents.clone())
                            };
                        (parent, narrowed, &fragment.node.selection_set.node.items)
                    }
                    Selection::FragmentSpread(spread) => {
                        let name = &spread.node.fragment_name.node;
                        let fragment = fragments
                            .and_then(|fragments| fragments.get(name))
                            .ok_or_else(|| {
                                configuration_error(
                                    "GraphQL tool document uses an unsupported fragment spread",
                                )
                            })?;
                        let parent = fragment.node.type_condition.node.on.node.as_str();
                        // Scan only reachable implementations, at most once per
                        // fragment and concrete type for this operation.
                        let narrowed = runtime_parents
                            .intersection(&self.runtime_objects(parent)?)
                            .copied()
                            .filter(|&runtime_parent| {
                                visited_fragments.insert((name.as_str(), runtime_parent))
                            })
                            .collect();
                        (parent, narrowed, &fragment.node.selection_set.node.items)
                    }
                };
                if !child_types.is_empty() {
                    pending.push((child_parent, child_types, child_selections.iter()));
                }
            }
        }
        Ok(())
    }

    fn input_type_contains_transient(&self, graphql_type: &str) -> bool {
        let inner =
            graphql_type.trim_matches(|c: char| matches!(c, '[' | ']' | '!') || c.is_whitespace());
        !inner.is_empty() && self.transient_input_types.contains(inner)
    }

    fn root_name(&self, kind: AiGraphqlRootType) -> &str {
        self.roots
            .get(&kind)
            .map(String::as_str)
            .unwrap_or_else(|| kind.conventional_name())
    }

    fn selection_field(&self, type_name: &str, field_name: &str) -> Result<&SchemaField, AiError> {
        let Some(SchemaType::Object(fields) | SchemaType::Interface(fields)) =
            self.types.get(type_name)
        else {
            return Err(configuration_error(
                "GraphQL field selection type is missing",
            ));
        };
        fields
            .get(field_name)
            .ok_or_else(|| configuration_error("GraphQL field is missing from finished schema"))
    }

    fn render_arguments(
        &self,
        parent: &str,
        field_name: Option<&str>,
        schema_arguments: &BTreeMap<String, SchemaInput>,
        plans: &[AiGraphqlArgumentPlan],
        inputs: &BTreeMap<&str, &AiGraphqlProfileInput>,
        inferred_inputs: &mut BTreeMap<String, String>,
    ) -> Result<Vec<String>, AiError> {
        if plans.len() > MAXIMUM_PROFILE_INPUTS {
            return Err(configuration_error("argument plan is too large"));
        }
        let mut names = BTreeSet::new();
        let mut rendered = Vec::new();
        for plan in plans {
            validate_graphql_name(&plan.name, "argument name")?;
            if !names.insert(plan.name.as_str()) {
                return Err(configuration_error("argument plan repeats a name"));
            }
            let schema_input = schema_arguments
                .get(&plan.name)
                .ok_or_else(|| configuration_error("argument plan contains an unknown field"))?;
            if schema_input.transient {
                return Err(transient_input_error(
                    parent,
                    field_name.unwrap_or(&plan.name),
                ));
            }
            let value =
                self.render_value(&schema_input.ty, &plan.value, inputs, inferred_inputs, 0)?;
            rendered.push(format!("{}: {}", plan.name, value));
        }
        for (name, input) in schema_arguments {
            if is_non_null(&input.ty) && !input.has_default && !names.contains(name.as_str()) {
                return Err(configuration_error(
                    "argument plan omits a required GraphQL argument",
                ));
            }
        }
        Ok(rendered)
    }

    fn render_value(
        &self,
        graphql_type: &str,
        value: &AiGraphqlArgumentValue,
        inputs: &BTreeMap<&str, &AiGraphqlProfileInput>,
        inferred_inputs: &mut BTreeMap<String, String>,
        depth: usize,
    ) -> Result<String, AiError> {
        if depth > MAXIMUM_PROJECTION_DEPTH {
            return Err(configuration_error("argument adapter nesting is too deep"));
        }
        match value {
            AiGraphqlArgumentValue::Input(name) => {
                self.check_variable_type(graphql_type)?;
                validate_graphql_name(name, "profile input name")?;
                if !inputs.contains_key(name.as_str()) {
                    return Err(configuration_error(
                        "argument adapter references an unknown profile input",
                    ));
                }
                match inferred_inputs.get(name) {
                    Some(existing) if existing != graphql_type => {
                        return Err(configuration_error(
                            "profile input has conflicting GraphQL type uses",
                        ));
                    }
                    Some(_) => {}
                    None => {
                        inferred_inputs.insert(name.clone(), graphql_type.to_owned());
                    }
                }
                Ok(format!("${name}"))
            }
            AiGraphqlArgumentValue::Fixed(value) => self.render_fixed(graphql_type, value, depth),
            AiGraphqlArgumentValue::Object(fields) => {
                let named = named_type(graphql_type)?;
                let Some(SchemaType::InputObject(schema_fields)) = self.types.get(named) else {
                    return Err(configuration_error(
                        "object argument adapter does not target an input object",
                    ));
                };
                let plans = fields
                    .iter()
                    .map(|(name, value)| AiGraphqlArgumentPlan {
                        name: name.clone(),
                        value: value.clone(),
                    })
                    .collect::<Vec<_>>();
                let rendered = self.render_arguments(
                    named,
                    None,
                    schema_fields,
                    &plans,
                    inputs,
                    inferred_inputs,
                )?;
                Ok(format!("{{ {} }}", rendered.join(", ")))
            }
            AiGraphqlArgumentValue::List(values) => {
                let item_type = list_item_type(graphql_type).ok_or_else(|| {
                    configuration_error("list argument adapter does not target a list")
                })?;
                let rendered = values
                    .iter()
                    .map(|value| {
                        self.render_value(item_type, value, inputs, inferred_inputs, depth + 1)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(format!("[{}]", rendered.join(", ")))
            }
        }
    }

    fn render_fixed(
        &self,
        graphql_type: &str,
        value: &Value,
        depth: usize,
    ) -> Result<String, AiError> {
        if depth > MAXIMUM_PROJECTION_DEPTH {
            return Err(configuration_error("fixed argument nesting is too deep"));
        }
        if value.is_null() {
            return (!is_non_null(graphql_type))
                .then(|| "null".to_owned())
                .ok_or_else(|| configuration_error("fixed null targets a non-null input"));
        }
        if let Some(item_type) = list_item_type(graphql_type) {
            let values = value.as_array().ok_or_else(|| {
                configuration_error("fixed list argument has the wrong JSON shape")
            })?;
            let rendered = values
                .iter()
                .map(|value| self.render_fixed(item_type, value, depth + 1))
                .collect::<Result<Vec<_>, _>>()?;
            return Ok(format!("[{}]", rendered.join(", ")));
        }
        let named = named_type(graphql_type)?;
        match self.types.get(named) {
            Some(SchemaType::InputObject(fields)) => {
                let object = value.as_object().ok_or_else(|| {
                    configuration_error("fixed input object has the wrong JSON shape")
                })?;
                let plans = object
                    .iter()
                    .map(|(name, value)| {
                        AiGraphqlArgumentPlan::new(
                            name,
                            AiGraphqlArgumentValue::Fixed(value.clone()),
                        )
                    })
                    .collect::<Vec<_>>();
                let rendered = self.render_arguments(
                    named,
                    None,
                    fields,
                    &plans,
                    &BTreeMap::new(),
                    &mut BTreeMap::new(),
                )?;
                Ok(format!("{{ {} }}", rendered.join(", ")))
            }
            Some(SchemaType::Enum(values)) => {
                let value = value
                    .as_str()
                    .ok_or_else(|| configuration_error("fixed enum argument must be a string"))?;
                if !values.contains(value) {
                    return Err(configuration_error("fixed enum value is not declared"));
                }
                Ok(value.to_owned())
            }
            Some(SchemaType::Scalar) | None => render_scalar(named, value),
            Some(SchemaType::Object(_)) => Err(configuration_error(
                "output object cannot be used as a fixed input",
            )),
            Some(SchemaType::Interface(_) | SchemaType::Union(_)) => Err(configuration_error(
                "unsupported GraphQL type cannot be used as a fixed input",
            )),
        }
    }

    fn render_projection(
        &self,
        graphql_type: &str,
        selections: &[AiGraphqlSelection],
        maximum_items: Option<u32>,
        inputs: &BTreeMap<&str, &AiGraphqlProfileInput>,
        inferred_inputs: &mut BTreeMap<String, String>,
        depth: usize,
    ) -> Result<(String, ProjectedShape), AiError> {
        if depth > MAXIMUM_PROJECTION_DEPTH || selections.len() > MAXIMUM_SELECTIONS_PER_LEVEL {
            return Err(configuration_error("result projection exceeds safe bounds"));
        }
        let list = list_item_type(graphql_type);
        if list.is_some() != maximum_items.is_some() {
            return Err(configuration_error(
                "every projected list requires one explicit cardinality bound",
            ));
        }
        if maximum_items == Some(0) {
            return Err(configuration_error("result list bound must be positive"));
        }
        let item_type = list.unwrap_or(graphql_type);
        let named = named_type(item_type)?;
        let projected = match self.types.get(named) {
            Some(SchemaType::Scalar | SchemaType::Enum(_)) | None => {
                if !selections.is_empty() {
                    return Err(configuration_error("scalar projection has nested fields"));
                }
                ProjectedShape::Scalar
            }
            Some(SchemaType::Object(fields)) => {
                if selections.is_empty() {
                    return Err(configuration_error(
                        "object relationships are excluded unless explicitly projected",
                    ));
                }
                let mut response_names = BTreeSet::new();
                let mut projected_fields = BTreeMap::new();
                let mut rendered = Vec::new();
                for selection in selections {
                    validate_graphql_name(&selection.field_name, "selection field")?;
                    if let Some(alias) = &selection.alias {
                        validate_graphql_name(alias, "selection alias")?;
                    }
                    if !response_names.insert(selection.response_name()) {
                        return Err(configuration_error(
                            "projection contains duplicate or conflicting aliases",
                        ));
                    }
                    let field = fields.get(&selection.field_name).ok_or_else(|| {
                        configuration_error("projection contains an unknown field")
                    })?;
                    let arguments = self.render_arguments(
                        named,
                        Some(&selection.field_name),
                        &field.arguments,
                        &selection.arguments,
                        inputs,
                        inferred_inputs,
                    )?;
                    let arguments = if arguments.is_empty() {
                        String::new()
                    } else {
                        format!("({})", arguments.join(", "))
                    };
                    let (nested, shape) = self.render_projection(
                        &field.ty,
                        &selection.selections,
                        selection.maximum_items,
                        inputs,
                        inferred_inputs,
                        depth + 1,
                    )?;
                    let alias = selection
                        .alias
                        .as_ref()
                        .map(|alias| format!("{alias}: "))
                        .unwrap_or_default();
                    rendered.push(format!(
                        "{alias}{}{}{}",
                        selection.field_name, arguments, nested
                    ));
                    projected_fields.insert(selection.response_name().to_owned(), shape);
                }
                return Ok((
                    format!("{{ {} }}", rendered.join(" ")),
                    wrap_list(ProjectedShape::Object(projected_fields), maximum_items),
                ));
            }
            Some(SchemaType::InputObject(_)) => {
                return Err(configuration_error("input object cannot be projected"));
            }
            Some(SchemaType::Interface(_) | SchemaType::Union(_)) => {
                return Err(configuration_error(
                    "interface and union projections require an explicit future profile version",
                ));
            }
        };
        Ok((String::new(), wrap_list(projected, maximum_items)))
    }
}

#[derive(Clone, Debug)]
enum ProjectedShape {
    Scalar,
    Object(BTreeMap<String, ProjectedShape>),
    List(u32, Box<ProjectedShape>),
}

fn wrap_list(shape: ProjectedShape, maximum_items: Option<u32>) -> ProjectedShape {
    match maximum_items {
        Some(maximum_items) => ProjectedShape::List(maximum_items, Box::new(shape)),
        None => shape,
    }
}

fn validate_profile_shape(profile: &AiGraphqlToolProfile) -> Result<(), AiError> {
    if let Some(media) = &profile.result_media {
        media.validate_disclosure(profile.disclosure_schema.root())?;
    }
    validate_public_token(&profile.profile_id, "profile ID")?;
    validate_graphql_name(&profile.field_name, "root field")?;
    validate_model_description(&profile.description, "tool description")?;
    if profile.inputs.len() > MAXIMUM_PROFILE_INPUTS
        || profile.maximum_result_bytes == 0
        || profile.maximum_result_records == 0
        || profile
            .disclosure_schema
            .maximum_graphql_record_count()
            .is_none_or(|records| records > u64::from(profile.maximum_result_records))
        || profile.selections.is_empty()
        || profile.browser_result_preview.is_some_and(|preview| {
            preview.maximum_bytes > profile.maximum_result_bytes
                || preview.maximum_records > profile.maximum_result_records
        })
    {
        return Err(configuration_error(
            "tool profile has invalid or empty bounds",
        ));
    }
    let mut names = BTreeSet::new();
    for argument in &profile.arguments {
        validate_argument_value_depth(&argument.value, 0)?;
    }
    validate_selection_plan_depth(&profile.selections, 0)?;
    for input in &profile.inputs {
        validate_graphql_name(&input.name, "profile input")?;
        validate_model_description(&input.description, "profile input description")?;
        if !names.insert(input.name.as_str()) {
            return Err(configuration_error("profile input names must be unique"));
        }
        match &input.input_type {
            AiGraphqlProfileInputType::String {
                minimum_length,
                maximum_length,
            } if maximum_length == &0 || minimum_length > maximum_length => {
                return Err(configuration_error("string input bounds are invalid"));
            }
            AiGraphqlProfileInputType::Integer { minimum, maximum } if minimum > maximum => {
                return Err(configuration_error("integer input bounds are invalid"));
            }
            AiGraphqlProfileInputType::Number { minimum, maximum }
                if !minimum.is_finite() || !maximum.is_finite() || minimum > maximum =>
            {
                return Err(configuration_error("number input bounds are invalid"));
            }
            AiGraphqlProfileInputType::Enum { values } => {
                let unique = values.iter().collect::<BTreeSet<_>>();
                if values.is_empty()
                    || unique.len() != values.len()
                    || values
                        .iter()
                        .any(|value| validate_graphql_name(value, "enum value").is_err())
                {
                    return Err(configuration_error("enum input values are invalid"));
                }
            }
            AiGraphqlProfileInputType::String { .. }
            | AiGraphqlProfileInputType::Integer { .. }
            | AiGraphqlProfileInputType::Number { .. }
            | AiGraphqlProfileInputType::Boolean => {}
        }
    }
    match (profile.execution, profile.root_type) {
        (ProfileExecution::ReadOnly, AiGraphqlRootType::Query)
            if profile.risk == AiToolRisk::ReadOnly
                && profile.approval == AiApprovalRule::None
                && profile.idempotent =>
        {
            Ok(())
        }
        (ProfileExecution::AutomaticMutation, AiGraphqlRootType::Mutation)
            if matches!(
                profile.risk,
                AiToolRisk::LowRiskWrite | AiToolRisk::NonIdempotentWrite
            ) && profile.approval == AiApprovalRule::None =>
        {
            Ok(())
        }
        (ProfileExecution::SupervisedMutation, AiGraphqlRootType::Mutation)
            if matches!(
                profile.risk,
                AiToolRisk::LowRiskWrite | AiToolRisk::NonIdempotentWrite | AiToolRisk::HighImpact
            ) && profile.approval == AiApprovalRule::OneShot =>
        {
            Ok(())
        }
        _ => Err(configuration_error(
            "tool execution profile has an unsafe root kind",
        )),
    }
}

fn validate_compiled_descriptor(entry: &AiGraphqlToolManifestEntry) -> Result<(), AiError> {
    entry.disclosure_schema.validate()?;
    let descriptor = &entry.descriptor;
    if let Some(media) = &descriptor.result_media {
        media.validate_disclosure(entry.disclosure_schema.root())?;
    }
    let safe_read = entry.root_type == AiGraphqlRootType::Query
        && descriptor.maturity == ToolMaturity::ReadOnly
        && descriptor.risk == AiToolRisk::ReadOnly
        && descriptor.approval == AiApprovalRule::None
        && descriptor.idempotent;
    let supervised_write = entry.root_type == AiGraphqlRootType::Mutation
        && descriptor.maturity == ToolMaturity::SupervisedWrite
        && matches!(
            descriptor.risk,
            AiToolRisk::LowRiskWrite | AiToolRisk::NonIdempotentWrite | AiToolRisk::HighImpact
        )
        && descriptor.approval == AiApprovalRule::OneShot;
    let automatic_write = entry.root_type == AiGraphqlRootType::Mutation
        && descriptor.maturity == ToolMaturity::AutonomousWrite
        && matches!(
            descriptor.risk,
            AiToolRisk::LowRiskWrite | AiToolRisk::NonIdempotentWrite
        )
        && descriptor.approval == AiApprovalRule::None;
    if !descriptor.has_valid_fingerprint()
        || descriptor.operation_domain != AiToolOperationDomain::Application
        || descriptor.maximum_result_bytes == 0
        || descriptor.maximum_result_records == 0
        || descriptor.maximum_classification
            != maximum_classification(entry.disclosure_schema.root())?.max(
                descriptor
                    .result_media
                    .as_ref()
                    .map_or(DataClassification::Public, |media| media.classification()),
            )
        || descriptor.browser_result_preview.is_some_and(|preview| {
            preview.maximum_bytes > descriptor.maximum_result_bytes
                || preview.maximum_records > descriptor.maximum_result_records
                || preview.maximum_classification > descriptor.maximum_classification
                || preview.maximum_classification == DataClassification::Secret
        })
        || !(safe_read || supervised_write || automatic_write)
    {
        return Err(configuration_error(
            "compiled GraphQL tool descriptor has unsafe execution semantics",
        ));
    }
    validate_model_description(&descriptor.description, "tool description")
}

fn validate_argument_value_depth(
    value: &AiGraphqlArgumentValue,
    depth: usize,
) -> Result<(), AiError> {
    if depth > MAXIMUM_PROJECTION_DEPTH {
        return Err(configuration_error("argument adapter nesting is too deep"));
    }
    match value {
        AiGraphqlArgumentValue::Object(fields) => {
            if fields.len() > MAXIMUM_PROFILE_INPUTS {
                return Err(configuration_error("argument adapter is too large"));
            }
            for value in fields.values() {
                validate_argument_value_depth(value, depth + 1)?;
            }
        }
        AiGraphqlArgumentValue::List(values) => {
            if values.len() > MAXIMUM_PROFILE_INPUTS {
                return Err(configuration_error("argument adapter is too large"));
            }
            for value in values {
                validate_argument_value_depth(value, depth + 1)?;
            }
        }
        AiGraphqlArgumentValue::Input(_) | AiGraphqlArgumentValue::Fixed(_) => {}
    }
    Ok(())
}

fn validate_selection_plan_depth(
    selections: &[AiGraphqlSelection],
    depth: usize,
) -> Result<(), AiError> {
    if depth > MAXIMUM_PROJECTION_DEPTH || selections.len() > MAXIMUM_SELECTIONS_PER_LEVEL {
        return Err(configuration_error("result projection exceeds safe bounds"));
    }
    for selection in selections {
        for argument in &selection.arguments {
            validate_argument_value_depth(&argument.value, depth)?;
        }
        validate_selection_plan_depth(&selection.selections, depth + 1)?;
    }
    Ok(())
}

fn validate_inferred_inputs(
    inputs: &[AiGraphqlProfileInput],
    inferred: &BTreeMap<String, String>,
    schema: &FinishedSchema,
) -> Result<(), AiError> {
    for input in inputs {
        let graphql_type = inferred
            .get(&input.name)
            .ok_or_else(|| configuration_error("profile input is unused"))?;
        if is_non_null(graphql_type) && !input.required {
            return Err(configuration_error(
                "optional profile input targets a required GraphQL position",
            ));
        }
        if list_item_type(graphql_type).is_some() {
            return Err(configuration_error(
                "model-facing list inputs require a separately reviewed adapter",
            ));
        }
        let named = named_type(graphql_type)?;
        let compatible = match &input.input_type {
            AiGraphqlProfileInputType::String { .. } => matches!(named, "String" | "ID"),
            AiGraphqlProfileInputType::Integer { .. } => named == "Int",
            AiGraphqlProfileInputType::Number { .. } => named == "Float",
            AiGraphqlProfileInputType::Boolean => named == "Boolean",
            AiGraphqlProfileInputType::Enum { values } => {
                let Some(SchemaType::Enum(schema_values)) = schema.types.get(named) else {
                    return Err(configuration_error("profile enum type is not declared"));
                };
                values.iter().all(|value| schema_values.contains(value))
            }
        };
        if !compatible {
            return Err(configuration_error(
                "profile input constraints do not match the finished schema",
            ));
        }
    }
    Ok(())
}

fn argument_json_schema(inputs: &[AiGraphqlProfileInput]) -> Result<Value, AiError> {
    let mut properties = serde_json::Map::new();
    let mut required = Vec::new();
    for input in inputs {
        let mut property = match &input.input_type {
            AiGraphqlProfileInputType::String {
                minimum_length,
                maximum_length,
            } => json!({
                "type": "string",
                "minLength": minimum_length,
                "maxLength": maximum_length,
            }),
            AiGraphqlProfileInputType::Integer { minimum, maximum } => json!({
                "type": "integer",
                "minimum": minimum,
                "maximum": maximum,
            }),
            AiGraphqlProfileInputType::Number { minimum, maximum } => json!({
                "type": "number",
                "minimum": minimum,
                "maximum": maximum,
            }),
            AiGraphqlProfileInputType::Boolean => json!({ "type": "boolean" }),
            AiGraphqlProfileInputType::Enum { values } => json!({
                "type": "string",
                "enum": values,
            }),
        };
        property
            .as_object_mut()
            .expect("input JSON Schema is an object")
            .insert(
                "description".to_owned(),
                Value::String(input.description.clone()),
            );
        properties.insert(input.name.clone(), property);
        if input.required {
            required.push(Value::String(input.name.clone()));
        }
    }
    Ok(json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    }))
}

fn validate_disclosure_shape(
    disclosure: &AiDisclosureShape,
    projection: &ProjectedShape,
) -> Result<(), AiError> {
    match (disclosure, projection) {
        (AiDisclosureShape::Scalar { rule }, ProjectedShape::Scalar) => {
            validate_disclosure_rule(*rule)
        }
        (AiDisclosureShape::Object { rule, fields }, ProjectedShape::Object(projected)) => {
            validate_disclosure_rule(*rule)?;
            if fields.len() != projected.len()
                || fields.keys().any(|field| !projected.contains_key(field))
            {
                return Err(configuration_error(
                    "disclosure schema does not exactly match the projection",
                ));
            }
            for (field, shape) in fields {
                validate_disclosure_shape(
                    shape,
                    projected
                        .get(field)
                        .expect("field sets were compared before lookup"),
                )?;
            }
            Ok(())
        }
        (
            AiDisclosureShape::List {
                rule,
                maximum_items,
                item,
                ..
            },
            ProjectedShape::List(projected_maximum, projected_item),
        ) if maximum_items == projected_maximum => {
            validate_disclosure_rule(*rule)?;
            validate_disclosure_shape(item, projected_item)
        }
        _ => Err(configuration_error(
            "disclosure schema does not exactly match the projection",
        )),
    }
}

fn validate_disclosure_rule(rule: crate::AiDisclosureRule) -> Result<(), AiError> {
    if rule.disposition == AiDisclosureDisposition::NeverExport {
        return Err(configuration_error(
            "a selected tool result field cannot be marked never-export",
        ));
    }
    Ok(())
}

fn maximum_classification(shape: &AiDisclosureShape) -> Result<DataClassification, AiError> {
    let (rule, nested) = match shape {
        AiDisclosureShape::Scalar { rule } => (*rule, Vec::new()),
        AiDisclosureShape::Object { rule, fields } => (*rule, fields.values().collect::<Vec<_>>()),
        AiDisclosureShape::List { rule, item, .. } => (*rule, vec![item.as_ref()]),
    };
    validate_disclosure_rule(rule)?;
    nested
        .into_iter()
        .try_fold(rule.classification, |maximum, child| {
            Ok(maximum.max(maximum_classification(child)?))
        })
}

fn render_scalar(name: &str, value: &Value) -> Result<String, AiError> {
    match name {
        "String" | "ID" => value
            .as_str()
            .map(|value| serde_json::to_string(value).expect("strings always encode"))
            .ok_or_else(|| configuration_error("fixed string argument has wrong JSON type")),
        "Int" => value
            .as_i64()
            .map(|value| value.to_string())
            .ok_or_else(|| configuration_error("fixed integer argument has wrong JSON type")),
        "Float" => value
            .as_f64()
            .filter(|value| value.is_finite())
            .map(|value| value.to_string())
            .ok_or_else(|| configuration_error("fixed number argument has wrong JSON type")),
        "Boolean" => value
            .as_bool()
            .map(|value| value.to_string())
            .ok_or_else(|| configuration_error("fixed boolean argument has wrong JSON type")),
        _ => Err(configuration_error(
            "fixed custom scalar arguments require an explicit reusable adapter",
        )),
    }
}

fn is_non_null(graphql_type: &str) -> bool {
    graphql_type.trim().ends_with('!')
}

fn named_type(graphql_type: &str) -> Result<&str, AiError> {
    let mut value = graphql_type.trim();
    if let Some(stripped) = value.strip_suffix('!') {
        value = stripped.trim();
    }
    if value.starts_with('[') {
        return Err(configuration_error("expected a named GraphQL type"));
    }
    validate_graphql_name(value, "GraphQL type")?;
    Ok(value)
}

fn list_item_type(graphql_type: &str) -> Option<&str> {
    let mut value = graphql_type.trim();
    if let Some(stripped) = value.strip_suffix('!') {
        value = stripped.trim();
    }
    value.strip_prefix('[')?.strip_suffix(']').map(str::trim)
}

/// Returns the lowercase SHA-256 fingerprint of the exact finished SDL bytes.
pub fn finished_schema_fingerprint(sdl: &str) -> String {
    hex::encode(Sha256::digest(sdl.as_bytes()))
}

fn operation_name(
    subgraph_id: &str,
    root: AiGraphqlRootType,
    field: &str,
    profile_id: &str,
) -> String {
    let hash = identity_hash(subgraph_id, root, field, profile_id);
    format!("AiTool_{}", &hash[..20])
}

fn stable_tool_id(
    subgraph_id: &str,
    root: AiGraphqlRootType,
    field: &str,
    profile_id: &str,
) -> String {
    let safe_subgraph = subgraph_id.to_ascii_lowercase();
    let safe_field = field.to_ascii_lowercase();
    let hash = identity_hash(subgraph_id, root, field, profile_id);
    format!(
        "{safe_subgraph}.{}.{}.{}-{}",
        root.keyword(),
        safe_field,
        profile_id,
        &hash[..16]
    )
}

fn identity_hash(
    subgraph_id: &str,
    root: AiGraphqlRootType,
    field: &str,
    profile_id: &str,
) -> String {
    let value = format!(
        "graphql-orm-ai-tool-identity-v1\0{subgraph_id}\0{}.{}\0{profile_id}",
        root.conventional_name(),
        field
    );
    hex::encode(Sha256::digest(value.as_bytes()))
}

fn sha256_json(value: &Value) -> String {
    let encoded = canonical_json_bytes(value);
    hex::encode(Sha256::digest(encoded))
}

fn validate_public_token(value: &str, label: &str) -> Result<(), AiError> {
    if value.is_empty()
        || value.len() > 128
        || !value.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'.' | b'_' | b'-')
        })
    {
        return Err(configuration_error(format!(
            "{label} must be a bounded lower-case public token"
        )));
    }
    Ok(())
}

fn validate_graphql_name(value: &str, label: &str) -> Result<(), AiError> {
    let mut bytes = value.bytes();
    let Some(first) = bytes.next() else {
        return Err(configuration_error(format!("{label} must not be empty")));
    };
    if value.len() > 256
        || !(first == b'_' || first.is_ascii_alphabetic())
        || !bytes.all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
        || value.starts_with("__")
    {
        return Err(configuration_error(format!(
            "{label} must be a safe GraphQL name"
        )));
    }
    Ok(())
}

fn validate_model_description(value: &str, label: &str) -> Result<(), AiError> {
    const INTERNAL_TERMS: &[&str] = &[
        "authorization",
        "column",
        "database",
        "permission",
        "resolver",
        "scope",
        "sql",
        "table",
    ];
    if value.trim().is_empty()
        || value.len() > MAXIMUM_DESCRIPTION_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(configuration_error(format!("{label} is not model-safe")));
    }
    let words = value
        .split(|character: char| !character.is_ascii_alphabetic())
        .filter(|word| !word.is_empty())
        .map(str::to_ascii_lowercase)
        .collect::<BTreeSet<_>>();
    if INTERNAL_TERMS.iter().any(|term| words.contains(*term)) {
        return Err(configuration_error(format!(
            "{label} contains implementation or policy internals"
        )));
    }
    Ok(())
}

fn transient_input_error(parent: &str, field: &str) -> AiError {
    configuration_error(format!(
        "GraphQL tool document maps a transient argument at {parent}.{field}"
    ))
}

fn innermost_type(graphql_type: &str) -> &str {
    graphql_type.trim_matches(|c: char| matches!(c, '[' | ']' | '!') || c.is_whitespace())
}

fn configuration_error(message: impl Into<String>) -> AiError {
    AiError::InvalidConfiguration(message.into())
}

#[cfg(test)]
mod transient_admission_tests {
    use super::*;
    use crate::{AiDisclosureRule, AiDisclosureShape, AiToolRisk, DataClassification};

    const MARKED_SDL: &str = r#"
        directive @transientInput on ARGUMENT_DEFINITION
        schema { query: Query, mutation: Mutation }
        type Query { record: Record! }
        type Mutation { changeRecord(value: String! @transientInput): Record! }
        type Record { id: ID! }
    "#;

    /// The document walk follows list and non-null wrappers and finds a
    /// transient argument at any depth.
    #[test]
    fn transient_argument_uses_are_found_at_any_depth() {
        let schema = FinishedSchema::parse(
            r#"
            schema { query: Query }
            type Query { records(filter: String @transientInput, page: Int): [Record!]! }
            type Record { id: ID! children(proof: String @transientInput, page: Int): [Record!] }
            "#,
        )
        .unwrap();
        let check = |document: &str| {
            schema.refuse_transient_argument_uses(AiGraphqlRootType::Query, document)
        };
        check("{ records(page: 1) { id __typename children(page: 2) { id children { id } } } }")
            .unwrap();
        for document in [
            "{ records(filter: \"x\") { id } }",
            "query($f: String) { records(filter: $f) { id } }",
            "{ records(page: 1) { children(proof: \"x\") { id } } }",
            "{ records { children { children(proof: \"x\") { id } } } }",
            "{ records { ... on Record { children(proof: \"x\") { id } } } }",
            "{ records { ...Fields } } fragment Fields on Record { id }",
            "{ records { unknown } }",
            // A document that executes on another root than its entry claims.
            "mutation { records(page: 1) { id } }",
            "subscription { records(page: 1) { id } }",
        ] {
            assert!(check(document).is_err(), "{document}");
        }
        // The wrong root is refused for what it is, before any field lookup:
        // a mutation document cannot be passed off as a query entry in order
        // to be checked against the query root's unmarked arguments.
        let schema = FinishedSchema::parse(
            r#"
            schema { query: Query, mutation: Mutation }
            type Query { change(proof: String): Record! }
            type Mutation { change(proof: String @transientInput): Record! }
            type Record { id: ID! }
            "#,
        )
        .unwrap();
        let document = "mutation { change(proof: \"x\") { id } }";
        for (root, expected) in [
            (AiGraphqlRootType::Query, "root type"),
            (AiGraphqlRootType::Mutation, "transient"),
        ] {
            let refusal = schema
                .refuse_transient_argument_uses(root, document)
                .unwrap_err()
                .to_string();
            assert!(refusal.contains(expected), "{root:?}: {refusal}");
        }
        schema
            .refuse_transient_argument_uses(
                AiGraphqlRootType::Query,
                "{ change(proof: \"x\") { id } }",
            )
            .unwrap();
    }

    #[test]
    fn long_named_fragment_chain_checks_the_terminal_field() {
        use std::fmt::Write;

        let schema = FinishedSchema::parse(
            "type Query { record: Record! } type Record { id(proof: String @transientInput): ID! }",
        )
        .unwrap();
        let mut document = "{ record { ...Fields0 } }".to_owned();
        for n in 0..8_000 {
            writeln!(
                document,
                "fragment Fields{n} on Record {{ ...Fields{} }}",
                n + 1
            )
            .unwrap();
        }
        document.push_str("fragment Fields8000 on Record { id }");
        schema
            .check_document(AiToolOperationKind::Query, &document, true)
            .unwrap();
        let marked = document.replace("{ id }", "{ id(proof: \"private\") }");
        assert!(matches!(
            schema.check_document(AiToolOperationKind::Query, &marked, true),
            Err(AiError::InvalidConfiguration(message)) if message.ends_with("Record.id")
        ));
    }

    #[test]
    fn nested_transient_input_is_refused_without_rejecting_safe_literals() {
        let schema = FinishedSchema::parse(
            r#"
            directive @transientInput on INPUT_FIELD_DEFINITION
            type Query { records(filters: [Filter!]!): [Record!]! }
            input Filter { nested: [Nested!]!, next: Filter }
            input Nested { page: Int, proof: String @transientInput }
            type Record { id: ID! }
        "#,
        )
        .unwrap();
        let check = |document| schema.check_document(AiToolOperationKind::Query, document, true);
        check("{ records(filters: [{nested: [{page: 1}]}]) { id } }").unwrap();
        for document in [
            r#"{ alias: records(filters: [{nested: [{proof: "private"}]}]) { id } }"#,
            r#"{ records(filters: {nested: {proof: "private"}}) { id } }"#,
            "query Search($filters: [Filter!]!) { records(filters: $filters) { id } }",
            "query Search($nested: [Nested!]!) { records(filters: [{nested: $nested}]) { id } }",
        ] {
            assert!(
                matches!(
                    check(document),
                    Err(AiError::InvalidConfiguration(message))
                        if message == "GraphQL tool document maps a transient argument at Nested.proof"
                ),
                "{document}"
            );
        }
    }

    /// A manifest is data. One written by a compiler that did not know the
    /// marker can map a transient argument, and can be sealed consistently
    /// for the marked schema. Schema-aware admission refuses it before
    /// anything is registered.
    #[test]
    fn manifests_from_older_compilers_cannot_map_transient_arguments() {
        // The older compiler: the same schema as it saw it, without the marker.
        let unmarked_sdl = MARKED_SDL.replace(" @transientInput)", ")");
        let rule = AiDisclosureRule::exportable(DataClassification::Internal);
        let disclosure = AiDisclosureSchema::new(
            "change-result-v1",
            AiDisclosureShape::object(
                rule,
                [(
                    "changeRecord".to_owned(),
                    AiDisclosureShape::object(
                        rule,
                        [("id".to_owned(), AiDisclosureShape::scalar(rule))],
                    ),
                )],
            ),
        )
        .unwrap();
        let profile = AiGraphqlToolProfile::automatic_mutation(
            "reviewed-change",
            "changeRecord",
            "Perform one reviewed record change",
            vec![AiGraphqlSelection::scalar("id")],
            disclosure,
            4096,
            1,
            AiToolRisk::NonIdempotentWrite,
            false,
        )
        .unwrap()
        .with_inputs([AiGraphqlProfileInput::string(
            "Value",
            "Reviewed value",
            true,
            1,
            128,
        )])
        .with_arguments([AiGraphqlArgumentPlan::new(
            "value",
            AiGraphqlArgumentValue::input("Value"),
        )]);
        let target = || GraphqlExecutionTargetId::parse("application-graph").unwrap();
        let mut builder =
            AiGraphqlToolManifestBuilder::new("records-service", target(), &unmarked_sdl).unwrap();
        builder.add_custom_profile(profile.clone()).unwrap();
        let mut manifest = builder.build().unwrap();
        assert!(
            manifest.entries[0]
                .descriptor
                .document
                .contains("value: $Value")
        );
        manifest
            .validate_against_finished_schema(&unmarked_sdl)
            .unwrap();

        // Today's compiler refuses the same profile for the marked schema.
        let mut current =
            AiGraphqlToolManifestBuilder::new("records-service", target(), MARKED_SDL).unwrap();
        assert!(matches!(
            current.add_custom_profile(profile),
            Err(AiError::InvalidConfiguration(message))
                if message == "GraphQL tool document maps a transient argument at Mutation.changeRecord"
        ));

        // Re-seal the old manifest for the marked schema, every fingerprint
        // consistent, as a stale export or a forged payload would be.
        let marked = finished_schema_fingerprint(MARKED_SDL);
        manifest.finished_schema_fingerprint = marked.clone();
        for entry in &mut manifest.entries {
            let mut contract = entry
                .descriptor
                .graphql_contract
                .take()
                .expect("compiled contract");
            contract.schema_fingerprint = marked.clone();
            entry.descriptor = entry.descriptor.clone().with_graphql_contract(contract);
        }
        manifest.fingerprint = manifest.compute_fingerprint();
        manifest
            .validate_entries()
            .expect("the manifest is internally consistent");
        let payload = manifest.extension_payload().unwrap();
        let error = AiGraphqlToolManifest::from_extension_payload(payload, MARKED_SDL)
            .expect_err("extension decoding must refuse a transient argument");
        assert!(
            matches!(error, AiError::InvalidConfiguration(message) if message.contains("transient"))
        );

        let refusal = |error: AiError| error.to_string();
        assert!(
            refusal(
                manifest
                    .validate_against_finished_schema(MARKED_SDL)
                    .unwrap_err()
            )
            .contains("transient")
        );
        assert!(
            refusal(
                AiGraphqlToolManifestSet::aggregate(
                    [manifest],
                    &BTreeMap::from([("records-service".to_owned(), MARKED_SDL.to_owned())]),
                )
                .unwrap_err()
            )
            .contains("transient")
        );
    }

    #[test]
    fn deep_inline_literals_return_clean_validation_error_without_overflowing() {
        let schema = FinishedSchema::parse(
            r#"
            type Query {
                record(ids: [ID!], filter: Filter, text: String): ID
            }
            input Filter {
                next: Filter
            }
        "#,
        )
        .unwrap();

        // Reviewer's parser probe shape: 1,000-deep inline list literal aborts
        // with stack overflow inside async_graphql_parser::parse_query without
        // the pre-parse nesting scan.
        let deep_list = format!("{}\"a\"{}", "[".repeat(1_000), "]".repeat(1_000));
        let list_doc = format!("{{ record(ids: {deep_list}) }}");
        let list_err = schema
            .check_document(AiToolOperationKind::Query, &list_doc, false)
            .expect_err("deep inline list literal must be refused cleanly");
        assert!(
            matches!(list_err, AiError::InvalidConfiguration(ref msg) if msg.contains("nesting depth")),
            "unexpected error: {list_err}"
        );

        let deep_object = format!("{}{{}}{}", "{ next: ".repeat(1_000), " }".repeat(1_000));
        let object_doc = format!("{{ record(filter: {deep_object}) }}");
        let object_err = schema
            .check_document(AiToolOperationKind::Query, &object_doc, false)
            .expect_err("deep inline input object must be refused cleanly");
        assert!(
            matches!(object_err, AiError::InvalidConfiguration(ref msg) if msg.contains("nesting depth")),
            "unexpected error: {object_err}"
        );

        // Delimiters inside string literals, escaped quotes, block strings
        // (including escaped triple-quotes), and comments must not count toward
        // syntactic nesting depth.
        let string_delims = "[".repeat(500);
        let comment_delims = "{".repeat(500);
        let safe_string_doc = format!(
            "# {comment_delims}\n{{ record(text: \"{string_delims}\\\"{string_delims}\") }}"
        );
        schema
            .check_document(AiToolOperationKind::Query, &safe_string_doc, false)
            .expect("delimiters inside comments and strings must not count");

        let safe_block_string_doc =
            format!("{{ record(text: \"\"\"{string_delims}\\\"\"\"{string_delims}\"\"\") }}");
        schema
            .check_document(AiToolOperationKind::Query, &safe_block_string_doc, false)
            .expect("delimiters inside block strings must not count");

        // Exact nesting boundary: AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH
        // passes the pre-parse scan while +1 is refused.
        let at_limit = format!(
            "{}{}",
            "[".repeat(AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH),
            "]".repeat(AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH)
        );
        validate_graphql_document_nesting_depth(&at_limit)
            .expect("nesting depth at the documented limit must pass");
        let over_limit = format!(
            "{}{}",
            "[".repeat(AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH + 1),
            "]".repeat(AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH + 1)
        );
        assert!(matches!(
            validate_graphql_document_nesting_depth(&over_limit),
            Err(AiError::InvalidConfiguration(ref msg)) if msg.contains("nesting depth")
        ));

        // Verify a full GraphQL document right at the nesting limit fits
        // comfortably inside a 2 MiB debug thread stack when passed to the
        // recursive parser.
        // Outer `{ record(ids: ...) }` consumes 2 delimiters (`{` and `(`).
        let list_depth = AI_GRAPHQL_TOOL_DOCUMENT_MAXIMUM_NESTING_DEPTH - 2;
        let max_list = format!("{}\"a\"{}", "[".repeat(list_depth), "]".repeat(list_depth));
        let max_doc = format!("{{ record(ids: {max_list}) }}");
        std::thread::Builder::new()
            .stack_size(2 * 1024 * 1024)
            .spawn(move || {
                schema
                    .check_document(AiToolOperationKind::Query, &max_doc, false)
                    .expect(
                        "document at the documented nesting limit must pass within 2 MiB stack",
                    );
            })
            .expect("spawn 2 MiB stack thread")
            .join()
            .expect("2 MiB stack thread must not overflow");
    }

    #[test]
    fn nested_input_error_precedes_later_sibling_error() {
        let schema = FinishedSchema::parse(
            r#"
            directive @transientInput on INPUT_FIELD_DEFINITION
            type Query { records(outer: OuterInput!): ID }
            input OuterInput {
                first: InnerInput
                second: String @transientInput
            }
            input InnerInput {
                secret: String @transientInput
            }
        "#,
        )
        .unwrap();

        let doc = r#"{ records(outer: { first: { secret: "a" }, second: "b" }) }"#;
        assert!(matches!(
            schema.check_document(AiToolOperationKind::Query, doc, false),
            Err(AiError::InvalidConfiguration(message))
                if message == "GraphQL tool document maps a transient argument at InnerInput.secret"
        ));

        let doc_missing_sibling =
            r#"{ records(outer: { first: { secret: "a" }, unknownSibling: "b" }) }"#;
        assert!(matches!(
            schema.check_document(AiToolOperationKind::Query, doc_missing_sibling, false),
            Err(AiError::InvalidConfiguration(message))
                if message == "GraphQL tool document maps a transient argument at InnerInput.secret"
        ));
    }

    #[test]
    fn manifest_validation_refuses_tampered_disclosure_schema() {
        let sdl = r#"
            type Query {
                record(id: ID!): Record
            }
            type Record {
                id: ID!
                secret: String!
            }
        "#;
        let exportable = AiDisclosureRule::exportable(DataClassification::Internal);
        let disclosure = AiDisclosureSchema::new(
            "record-v1",
            AiDisclosureShape::object(
                exportable,
                [(
                    "record".to_owned(),
                    AiDisclosureShape::object(
                        exportable,
                        [("id".to_owned(), AiDisclosureShape::scalar(exportable))],
                    ),
                )],
            ),
        )
        .expect("valid disclosure");
        let profile = AiGraphqlToolProfile::read_only(
            "read-record",
            "record",
            "Read one record identifier",
            vec![AiGraphqlSelection::scalar("id")],
            disclosure,
            4096,
            1,
        )
        .with_inputs([AiGraphqlProfileInput::string(
            "Id",
            "Record ID",
            true,
            1,
            64,
        )])
        .with_arguments([AiGraphqlArgumentPlan::new(
            "id",
            AiGraphqlArgumentValue::input("Id"),
        )]);
        let target = GraphqlExecutionTargetId::parse("application-graph").unwrap();
        let mut builder =
            AiGraphqlToolManifestBuilder::new("records-service", target, sdl).unwrap();
        builder.add_custom_profile(profile).unwrap();
        let mut manifest = builder.build().unwrap();

        // 1. Tampering the serialized manifest disclosure root while preserving
        // its fingerprint string fails fail-closed during deserialization.
        let mut tampered_json = serde_json::to_value(&manifest).unwrap();
        tampered_json["entries"][0]["disclosure_schema"]["root"]["fields"]["__typename"] = json!({
            "shape": "scalar",
            "rule": { "classification": "internal", "disposition": "exportable" }
        });
        assert!(
            serde_json::from_value::<AiGraphqlToolManifest>(tampered_json).is_err(),
            "deserializing a manifest with a tampered disclosure schema must fail"
        );

        // 2. Replacing the entry's disclosure schema with a different valid
        // schema and resealing the outer manifest fingerprint is refused.
        let alternate_disclosure = AiDisclosureSchema::new(
            "record-v2",
            AiDisclosureShape::object(
                exportable,
                [(
                    "record".to_owned(),
                    AiDisclosureShape::object(
                        exportable,
                        [
                            ("id".to_owned(), AiDisclosureShape::scalar(exportable)),
                            ("extra".to_owned(), AiDisclosureShape::scalar(exportable)),
                        ],
                    ),
                )],
            ),
        )
        .unwrap();
        manifest.entries[0].disclosure_schema = alternate_disclosure;
        manifest.fingerprint = manifest.compute_fingerprint();

        assert!(
            manifest.validate_entries().is_err(),
            "validate_entries must reject mismatched disclosure schema"
        );
        assert!(
            manifest.validate_against_finished_schema(sdl).is_err(),
            "validate_against_finished_schema must reject mismatched disclosure schema"
        );
        assert!(
            manifest.extension_payload().is_err(),
            "extension_payload must reject mismatched disclosure schema"
        );
    }

    #[test]
    fn input_object_transient_input_directive_is_refused() {
        const INPUT_OBJECT_SDL: &str = r#"
            directive @transientInput on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION
            type Query { ping: Boolean! }
            input ChangeInput {
                value: String! @transientInput
                note: String
            }
            type Mutation {
                changeRecord(input: ChangeInput!): Record!
            }
            type Record { id: ID! }
        "#;
        let unmarked_sdl =
            INPUT_OBJECT_SDL.replace("value: String! @transientInput", "value: String!");
        let exportable = AiDisclosureRule::exportable(DataClassification::Internal);
        let disclosure = AiDisclosureSchema::new(
            "record-v1",
            AiDisclosureShape::object(
                exportable,
                [(
                    "changeRecord".to_owned(),
                    AiDisclosureShape::object(
                        exportable,
                        [("id".to_owned(), AiDisclosureShape::scalar(exportable))],
                    ),
                )],
            ),
        )
        .unwrap();
        let profile = AiGraphqlToolProfile::supervised_mutation(
            "reviewed-change",
            "changeRecord",
            "Perform one reviewed record change",
            vec![AiGraphqlSelection::scalar("id")],
            disclosure,
            4096,
            1,
            AiToolRisk::NonIdempotentWrite,
            false,
        )
        .unwrap()
        .with_inputs([AiGraphqlProfileInput::string(
            "Value",
            "Reviewed value",
            true,
            1,
            128,
        )])
        .with_arguments([AiGraphqlArgumentPlan::new(
            "input",
            AiGraphqlArgumentValue::object([(
                "value".to_owned(),
                AiGraphqlArgumentValue::input("Value"),
            )]),
        )]);

        let target = || GraphqlExecutionTargetId::parse("application-graph").unwrap();
        let mut marked_builder =
            AiGraphqlToolManifestBuilder::new("records-service", target(), INPUT_OBJECT_SDL)
                .unwrap();
        assert!(
            matches!(
                marked_builder.add_custom_profile(profile.clone()),
                Err(AiError::InvalidConfiguration(message)) if message.contains("transient")
            ),
            "compiling a profile that maps an @transientInput input-object field must be refused"
        );

        // Compile against unmarked SDL, then validate against marked SDL.
        let mut unmarked_builder =
            AiGraphqlToolManifestBuilder::new("records-service", target(), &unmarked_sdl).unwrap();
        unmarked_builder.add_custom_profile(profile).unwrap();
        let mut manifest = unmarked_builder.build().unwrap();
        let marked_fp = finished_schema_fingerprint(INPUT_OBJECT_SDL);
        manifest.finished_schema_fingerprint = marked_fp.clone();
        for entry in &mut manifest.entries {
            let mut contract = entry
                .descriptor
                .graphql_contract
                .take()
                .expect("compiled contract");
            contract.schema_fingerprint = marked_fp.clone();
            entry.descriptor = entry.descriptor.clone().with_graphql_contract(contract);
        }
        manifest.fingerprint = manifest.compute_fingerprint();
        assert!(
            matches!(
                manifest.validate_against_finished_schema(INPUT_OBJECT_SDL),
                Err(AiError::InvalidConfiguration(message)) if message.contains("transient")
            ),
            "manifest validation must refuse documents passing an @transientInput input-object field"
        );
    }

    fn transient_input_test_profile(
        field: &str,
        argument: &str,
        value: AiGraphqlArgumentValue,
    ) -> AiGraphqlToolProfile {
        let exportable = AiDisclosureRule::exportable(DataClassification::Internal);
        let disclosure = AiDisclosureSchema::new(
            "record-v1",
            AiDisclosureShape::object(
                exportable,
                [(
                    field.to_owned(),
                    AiDisclosureShape::object(
                        exportable,
                        [("id".to_owned(), AiDisclosureShape::scalar(exportable))],
                    ),
                )],
            ),
        )
        .unwrap();
        AiGraphqlToolProfile::supervised_mutation(
            "reviewed-change",
            field,
            "Perform one reviewed record change",
            vec![AiGraphqlSelection::scalar("id")],
            disclosure,
            4096,
            1,
            AiToolRisk::NonIdempotentWrite,
            false,
        )
        .unwrap()
        .with_inputs([AiGraphqlProfileInput::string(
            "Value",
            "Reviewed value",
            true,
            1,
            128,
        )])
        .with_arguments([AiGraphqlArgumentPlan::new(argument, value)])
    }

    #[test]
    fn list_recursive_and_fixed_transient_input_objects_are_refused() {
        const SDL: &str = r#"
            directive @transientInput on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION
            type Query { ping: Boolean! }
            input ChangeInput {
                value: String @transientInput
                note: String
                child: ChangeInput
                children: [ChangeInput!]
            }
            type Mutation {
                changeMany(inputs: [ChangeInput!]!): Record!
                changeNested(input: ChangeInput!): Record!
            }
            type Record { id: ID! }
        "#;
        let target = || GraphqlExecutionTargetId::parse("application-graph").unwrap();
        let cases = [
            (
                "list literal -> transient",
                transient_input_test_profile(
                    "changeMany",
                    "inputs",
                    AiGraphqlArgumentValue::List(vec![AiGraphqlArgumentValue::object([(
                        "value".to_owned(),
                        AiGraphqlArgumentValue::input("Value"),
                    )])]),
                ),
                true,
            ),
            (
                "recursive child -> transient",
                transient_input_test_profile(
                    "changeNested",
                    "input",
                    AiGraphqlArgumentValue::object([(
                        "child".to_owned(),
                        AiGraphqlArgumentValue::object([(
                            "child".to_owned(),
                            AiGraphqlArgumentValue::object([(
                                "value".to_owned(),
                                AiGraphqlArgumentValue::input("Value"),
                            )]),
                        )]),
                    )]),
                ),
                true,
            ),
            (
                "nested list -> transient",
                transient_input_test_profile(
                    "changeNested",
                    "input",
                    AiGraphqlArgumentValue::object([(
                        "children".to_owned(),
                        AiGraphqlArgumentValue::List(vec![AiGraphqlArgumentValue::object([(
                            "value".to_owned(),
                            AiGraphqlArgumentValue::input("Value"),
                        )])]),
                    )]),
                ),
                true,
            ),
            (
                "fixed transient value",
                transient_input_test_profile(
                    "changeNested",
                    "input",
                    AiGraphqlArgumentValue::object([
                        ("note".to_owned(), AiGraphqlArgumentValue::input("Value")),
                        ("value".to_owned(), AiGraphqlArgumentValue::fixed("server")),
                    ]),
                ),
                true,
            ),
            (
                "non-transient sibling only",
                transient_input_test_profile(
                    "changeNested",
                    "input",
                    AiGraphqlArgumentValue::object([(
                        "note".to_owned(),
                        AiGraphqlArgumentValue::input("Value"),
                    )]),
                ),
                false,
            ),
        ];
        for (label, profile, expect_refused) in cases {
            let mut builder =
                AiGraphqlToolManifestBuilder::new("records-service", target(), SDL).unwrap();
            let result = builder.add_custom_profile(profile);
            assert_eq!(result.is_err(), expect_refused, "{label}");
        }
    }

    #[test]
    fn deep_non_transient_input_chain_variable_is_accepted_and_transient_leaf_refused() {
        let build_chain = |depth: usize, transient_leaf: bool| {
            let mut sdl = String::from(
                "directive @transientInput on ARGUMENT_DEFINITION | INPUT_FIELD_DEFINITION\n\
                 type Query { ping: Boolean! }\n\
                 type Record { id: ID! }\n",
            );
            for i in 0..depth {
                sdl.push_str(&format!(
                    "input Chain{i} {{ leaf: String next: Chain{} }}\n",
                    i + 1
                ));
            }
            let leaf_field = if transient_leaf {
                "leaf: String @transientInput"
            } else {
                "leaf: String"
            };
            sdl.push_str(&format!("input Chain{depth} {{ {leaf_field} }}\n"));
            sdl.push_str("type Mutation { change(input: Chain0!): Record! }\n");
            sdl
        };

        let document = "mutation Change($input: Chain0!) { change(input: $input) { id } }";
        for depth in [12usize, 70usize] {
            let clean_schema = FinishedSchema::parse(&build_chain(depth, false)).unwrap();
            assert!(
                clean_schema
                    .refuse_transient_argument_uses(AiGraphqlRootType::Mutation, document)
                    .is_ok(),
                "deep non-transient input chain of depth {} must be accepted",
                depth + 1
            );

            let marked_schema = FinishedSchema::parse(&build_chain(depth, true)).unwrap();
            assert!(
                matches!(
                    marked_schema
                        .refuse_transient_argument_uses(AiGraphqlRootType::Mutation, document),
                    Err(AiError::InvalidConfiguration(message)) if message.contains("transient")
                ),
                "deep input chain of depth {} ending in @transientInput must be refused as transient",
                depth + 1
            );
        }
    }
}
