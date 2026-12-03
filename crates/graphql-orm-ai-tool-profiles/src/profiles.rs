//! Finished-schema-validated GraphQL tool profile compilation.
//!
//! Profiles are explicit least-disclosure policy. They compile reviewed input
//! adapters and projections into immutable GraphQL documents and tool
//! descriptors; resolver discovery alone never makes an operation callable.

use std::collections::{BTreeMap, BTreeSet};

use async_graphql_parser::{parse_schema, types::TypeSystemDefinition};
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
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError>;

    /// Registers one finished-schema-validated custom entry.
    fn register_custom_manifest_entry(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
    ) -> Result<(), AiError>;

    /// Registers one entry already validated by an aggregated active manifest set.
    fn register_aggregated_manifest_entry(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
    ) -> Result<(), AiError>;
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

    /// Validates this manifest against its owning subgraph's finished SDL,
    /// then registers it as [`Self::register_into`] does.
    ///
    /// Prefer this over [`Self::register_into`] whenever the manifest was not
    /// compiled in this process from the same SDL: only schema-aware
    /// validation can refuse a document that maps a `@transientInput`
    /// argument.
    ///
    /// # Errors
    ///
    /// Returns an error if the manifest is stale for `finished_sdl`, maps a
    /// transient argument, or fails registration.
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
        self.validate_against_finished_schema(finished_sdl)?;
        self.register_into(catalog, operation_catalog, operation_policy)
    }

    /// Registers every compiled entry. Generated entries are revalidated
    /// against the current ORM operation catalog and host classification;
    /// custom roots remain bound to the same finished-schema fingerprint.
    ///
    /// This method does not see the finished SDL. A manifest that was loaded
    /// rather than compiled here must first pass
    /// [`Self::validate_against_finished_schema`], or be registered with
    /// [`Self::register_into_with_finished_schema`].
    pub fn register_into<C>(
        &self,
        catalog: &mut C,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError>
    where
        C: AiGraphqlToolManifestCatalog,
    {
        if self.version != AI_GRAPHQL_TOOL_MANIFEST_VERSION
            || self.fingerprint != self.compute_fingerprint()
        {
            return Err(configuration_error("GraphQL tool manifest is invalid"));
        }
        self.validate_entries()?;
        for entry in &self.entries {
            match entry.source {
                AiGraphqlToolSource::Generated => catalog.register_generated_manifest_entry(
                    entry.descriptor.clone(),
                    entry.disclosure_schema.clone(),
                    operation_catalog,
                    operation_policy,
                )?,
                AiGraphqlToolSource::Custom => catalog.register_custom_manifest_entry(
                    entry.descriptor.clone(),
                    entry.disclosure_schema.clone(),
                )?,
            }
        }
        Ok(())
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

    /// Decodes an optional router-extension payload and rejects incomplete or
    /// unsupported versions.
    pub fn from_extension_payload(value: Value) -> Result<Self, AiError> {
        let manifest: Self = serde_json::from_value(value)
            .map_err(|_| configuration_error("GraphQL tool manifest payload is incomplete"))?;
        if manifest.version != AI_GRAPHQL_TOOL_MANIFEST_VERSION
            || manifest.fingerprint != manifest.compute_fingerprint()
        {
            return Err(configuration_error(
                "GraphQL tool manifest payload is unsupported or stale",
            ));
        }
        manifest.validate_entries()?;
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
                                != entry.disclosure_schema.fingerprint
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

/// Aggregated active manifests with duplicate-root and schema-drift checks.
#[derive(Clone, Debug)]
pub struct AiGraphqlToolManifestSet {
    manifests: Vec<AiGraphqlToolManifest>,
}

impl AiGraphqlToolManifestSet {
    /// Aggregates manifests against exact active finished SDL values.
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
            manifest.validate_entries()?;
            for entry in &manifest.entries {
                catalog.register_aggregated_manifest_entry(
                    entry.descriptor.clone(),
                    entry.disclosure_schema.clone(),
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
        let root_field = self.schema.object_field(root_name, &profile.field_name)?;

        let input_map = profile
            .inputs
            .iter()
            .map(|input| (input.name.as_str(), input))
            .collect::<BTreeMap<_, _>>();
        let mut inferred_inputs = BTreeMap::<String, String>::new();
        let rendered_arguments = self.schema.render_arguments(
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
        validate_disclosure_shape(&profile.disclosure_schema.root, &response_shape)?;
        if let Some(media) = &profile.result_media {
            media.validate_disclosure(&profile.disclosure_schema.root)?;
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
            profile.disclosure_schema.fingerprint.clone(),
        )
        .map_err(|_| configuration_error("compiled GraphQL contract is invalid"))?;
        let maximum_classification = maximum_classification(&profile.disclosure_schema.root)?;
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
    types: BTreeMap<String, SchemaType>,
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
    Unsupported,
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

/// The schema directive marking a transient mutation argument.
const TRANSIENT_INPUT_DIRECTIVE: &str = "transientInput";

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
        let mut types = BTreeMap::new();
        for definition in &document.definitions {
            if let TypeSystemDefinition::Schema(schema) = definition {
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
                TypeKind::Object(value) => SchemaType::Object(
                    value
                        .fields
                        .into_iter()
                        .map(|field| {
                            let arguments = field
                                .node
                                .arguments
                                .into_iter()
                                .map(|argument| {
                                    (
                                        argument.node.name.node.to_string(),
                                        SchemaInput {
                                            ty: argument.node.ty.node.to_string(),
                                            has_default: argument.node.default_value.is_some(),
                                            transient: argument.node.directives.iter().any(
                                                |directive| {
                                                    directive.node.name.node
                                                        == TRANSIENT_INPUT_DIRECTIVE
                                                },
                                            ),
                                        },
                                    )
                                })
                                .collect();
                            (
                                field.node.name.node.to_string(),
                                SchemaField {
                                    ty: field.node.ty.node.to_string(),
                                    arguments,
                                },
                            )
                        })
                        .collect(),
                ),
                TypeKind::InputObject(value) => SchemaType::InputObject(
                    value
                        .fields
                        .into_iter()
                        .map(|field| {
                            (
                                field.node.name.node.to_string(),
                                SchemaInput {
                                    ty: field.node.ty.node.to_string(),
                                    has_default: field.node.default_value.is_some(),
                                    transient: field.node.directives.iter().any(|directive| {
                                        directive.node.name.node == TRANSIENT_INPUT_DIRECTIVE
                                    }),
                                },
                            )
                        })
                        .collect(),
                ),
                TypeKind::Interface(_) | TypeKind::Union(_) => SchemaType::Unsupported,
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
            types,
            transient_input_types,
        })
    }

    /// Refuse an executable document that passes any argument the schema
    /// declares `@transientInput`, at any selection depth.
    fn refuse_transient_argument_uses(
        &self,
        root: AiGraphqlRootType,
        document: &str,
    ) -> Result<(), AiError> {
        use async_graphql_parser::types::{Selection, SelectionSet};
        fn walk(
            schema: &FinishedSchema,
            parent: &str,
            selections: &SelectionSet,
        ) -> Result<(), AiError> {
            for selection in &selections.items {
                match &selection.node {
                    Selection::Field(field) => {
                        let name = field.node.name.node.as_str();
                        if name.starts_with("__") {
                            continue;
                        }
                        let schema_field = schema.object_field(parent, name)?;
                        for (argument, value) in &field.node.arguments {
                            if let Some(schema_input) =
                                schema_field.arguments.get(argument.node.as_str())
                            {
                                if schema_input.transient {
                                    return Err(configuration_error(
                                        "GraphQL tool document maps a transient mutation argument",
                                    ));
                                }
                                let Ok(const_value) = value.node.clone().into_const_with(|_| {
                                    Ok::<_, std::convert::Infallible>(async_graphql::Value::Enum(
                                        async_graphql::Name::new("__transient_variable"),
                                    ))
                                });
                                schema.refuse_transient_const_value(
                                    &schema_input.ty,
                                    &const_value,
                                    0,
                                )?;
                            }
                        }
                        if !field.node.selection_set.node.items.is_empty() {
                            // The innermost named type, through any list
                            // and non-null wrappers.
                            let inner = schema_field.ty.trim_matches(|c: char| {
                                matches!(c, '[' | ']' | '!') || c.is_whitespace()
                            });
                            walk(schema, inner, &field.node.selection_set.node)?;
                        }
                    }
                    Selection::InlineFragment(fragment) => {
                        let parent = fragment
                            .node
                            .type_condition
                            .as_ref()
                            .map_or(parent, |condition| condition.node.on.node.as_str());
                        walk(schema, parent, &fragment.node.selection_set.node)?;
                    }
                    // Compiled tool documents are self-contained.
                    Selection::FragmentSpread(_) => {
                        return Err(configuration_error(
                            "GraphQL tool document uses a fragment spread",
                        ));
                    }
                }
            }
            Ok(())
        }
        let document = async_graphql_parser::parse_query(document)
            .map_err(|_| configuration_error("GraphQL tool document is invalid"))?;
        for (_, operation) in document.operations.iter() {
            // Walk from the root the document actually executes on. An entry
            // that claims another root would otherwise be checked against
            // the wrong type's fields.
            use async_graphql_parser::types::OperationType;
            let executes_on = match operation.node.ty {
                OperationType::Query => Some(AiGraphqlRootType::Query),
                OperationType::Mutation => Some(AiGraphqlRootType::Mutation),
                OperationType::Subscription => None,
            };
            if executes_on != Some(root) {
                return Err(configuration_error(
                    "GraphQL tool document does not execute on its entry's root type",
                ));
            }
            for variable in &operation.node.variable_definitions {
                let variable_type = variable.node.var_type.node.to_string();
                if self.input_type_contains_transient(&variable_type) {
                    return Err(configuration_error(
                        "GraphQL tool document maps a transient mutation argument",
                    ));
                }
            }
            walk(
                self,
                self.root_name(root),
                &operation.node.selection_set.node,
            )?;
        }
        Ok(())
    }

    fn input_type_contains_transient(&self, graphql_type: &str) -> bool {
        let inner =
            graphql_type.trim_matches(|c: char| matches!(c, '[' | ']' | '!') || c.is_whitespace());
        !inner.is_empty() && self.transient_input_types.contains(inner)
    }

    fn refuse_transient_const_value(
        &self,
        graphql_type: &str,
        value: &async_graphql::Value,
        depth: usize,
    ) -> Result<(), AiError> {
        if depth > MAXIMUM_PROJECTION_DEPTH {
            return Err(configuration_error("argument adapter nesting is too deep"));
        }
        match value {
            async_graphql::Value::Enum(_) => {
                if self.input_type_contains_transient(graphql_type) {
                    return Err(configuration_error(
                        "GraphQL tool document maps a transient mutation argument",
                    ));
                }
                Ok(())
            }
            async_graphql::Value::List(items) => {
                if let Some(item_type) = list_item_type(graphql_type) {
                    for item in items {
                        self.refuse_transient_const_value(item_type, item, depth + 1)?;
                    }
                }
                Ok(())
            }
            async_graphql::Value::Object(map) => {
                let inner = graphql_type
                    .trim_matches(|c: char| matches!(c, '[' | ']' | '!') || c.is_whitespace());
                if let Some(SchemaType::InputObject(fields)) = self.types.get(inner) {
                    for (name, field_value) in map {
                        if let Some(schema_field) = fields.get(name.as_str()) {
                            if schema_field.transient {
                                return Err(configuration_error(
                                    "GraphQL tool document maps a transient mutation argument",
                                ));
                            }
                            self.refuse_transient_const_value(
                                &schema_field.ty,
                                field_value,
                                depth + 1,
                            )?;
                        }
                    }
                }
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn root_name(&self, kind: AiGraphqlRootType) -> &str {
        self.roots
            .get(&kind)
            .map(String::as_str)
            .unwrap_or_else(|| kind.conventional_name())
    }

    fn object_field(&self, type_name: &str, field_name: &str) -> Result<&SchemaField, AiError> {
        let Some(SchemaType::Object(fields)) = self.types.get(type_name) else {
            return Err(configuration_error("GraphQL object type is missing"));
        };
        fields
            .get(field_name)
            .ok_or_else(|| configuration_error("GraphQL field is missing from finished schema"))
    }

    fn render_arguments(
        &self,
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
                return Err(configuration_error(
                    "argument plan maps a transient mutation argument",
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
                let rendered =
                    self.render_arguments(schema_fields, &plans, inputs, inferred_inputs)?;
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
                let rendered =
                    self.render_arguments(fields, &plans, &BTreeMap::new(), &mut BTreeMap::new())?;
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
            Some(SchemaType::Unsupported) => Err(configuration_error(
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
            Some(SchemaType::Unsupported) => {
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
        media.validate_disclosure(&profile.disclosure_schema.root)?;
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
        media.validate_disclosure(&entry.disclosure_schema.root)?;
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
            != maximum_classification(&entry.disclosure_schema.root)?.max(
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

fn finished_schema_fingerprint(sdl: &str) -> String {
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
        assert!(current.add_custom_profile(profile).is_err());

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
        let reloaded =
            AiGraphqlToolManifest::from_extension_payload(manifest.extension_payload().unwrap())
                .expect("loading alone does not see the schema");

        let refusal = |error: AiError| error.to_string();
        assert!(
            refusal(
                reloaded
                    .validate_against_finished_schema(MARKED_SDL)
                    .unwrap_err()
            )
            .contains("transient")
        );
        assert!(
            refusal(
                AiGraphqlToolManifestSet::aggregate(
                    [reloaded],
                    &BTreeMap::from([("records-service".to_owned(), MARKED_SDL.to_owned())]),
                )
                .unwrap_err()
            )
            .contains("transient")
        );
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

        // Tamper the entry's disclosure root while preserving its fingerprint
        // string and resealing the outer manifest fingerprint.
        if let AiDisclosureShape::Object { fields, .. } =
            &mut manifest.entries[0].disclosure_schema.root
        {
            fields.insert(
                "__typename".to_owned(),
                AiDisclosureShape::scalar(exportable),
            );
        }
        manifest.fingerprint = manifest.compute_fingerprint();

        assert!(
            manifest.validate_entries().is_err(),
            "validate_entries must reject tampered disclosure schema"
        );
        assert!(
            manifest.validate_against_finished_schema(sdl).is_err(),
            "validate_against_finished_schema must reject tampered disclosure schema"
        );
        assert!(
            manifest.extension_payload().is_err(),
            "extension_payload must reject tampered disclosure schema"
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
