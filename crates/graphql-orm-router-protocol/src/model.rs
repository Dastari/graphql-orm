use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{
    ProtocolError, ProtocolErrorKind, ProtocolVersion, SUPPORTED_PROTOCOL_VERSION,
    fingerprint::Fingerprint,
};

const KNOWN_REQUIRED_SEMANTICS: [&str; 3] = [
    "authorizationMetadata",
    "schemaFingerprints",
    "scopeTemplates",
];

/// A stable subgraph identifier controlled by the advertised service.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct SubgraphId(String);

impl SubgraphId {
    /// Returns the stable identifier text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SubgraphId {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        validate_token(&value, "subgraph id")?;
        Ok(Self(value))
    }
}

impl From<SubgraphId> for String {
    fn from(value: SubgraphId) -> Self {
        value.0
    }
}

/// A human-readable GraphQL subgraph name.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct SubgraphName(String);

impl SubgraphName {
    /// Returns the GraphQL-compatible name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SubgraphName {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        let mut characters = value.bytes();
        let Some(first) = characters.next() else {
            return Err("subgraph name must not be empty".to_string());
        };
        if !(first == b'_' || first.is_ascii_alphabetic())
            || !characters.all(|character| character == b'_' || character.is_ascii_alphanumeric())
        {
            return Err("subgraph name must be GraphQL-name compatible".to_string());
        }
        Ok(Self(value))
    }
}

impl From<SubgraphName> for String {
    fn from(value: SubgraphName) -> Self {
        value.0
    }
}

/// The advertised identity of a subgraph.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubgraphIdentity {
    /// Stable service identity used by registrations and status reports.
    pub id: SubgraphId,
    /// Human-readable and GraphQL-compatible subgraph name.
    pub name: SubgraphName,
}

/// An inert endpoint advertisement.
///
/// This only rejects an empty value. It intentionally does not parse, resolve,
/// normalize, connect to, or otherwise validate a URL.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct AdvertisedEndpoint(String);

impl AdvertisedEndpoint {
    /// Returns the unvalidated endpoint text advertised by the subgraph.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for AdvertisedEndpoint {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        if value.trim().is_empty() {
            return Err("advertised endpoint must not be empty".to_string());
        }
        Ok(Self(value))
    }
}

impl From<AdvertisedEndpoint> for String {
    fn from(value: AdvertisedEndpoint) -> Self {
        value.0
    }
}

/// Advertised GraphQL transport endpoints.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphqlEndpoints {
    /// GraphQL-over-HTTP endpoint advertisement.
    pub http: AdvertisedEndpoint,
    /// Optional GraphQL WebSocket endpoint advertisement.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub websocket: Option<AdvertisedEndpoint>,
}

/// A subgraph schema endpoint advertisement.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SchemaAdvertisement {
    /// Endpoint from which a router may retrieve the subgraph SDL.
    pub url: AdvertisedEndpoint,
}

/// Features a subgraph advertises to compatible routers.
#[derive(Clone, Debug, Default, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilitySet {
    /// The subgraph can serve GraphQL subscriptions.
    #[serde(default)]
    pub subscriptions: bool,
    /// The descriptor includes operation authorization metadata.
    #[serde(default)]
    pub authorization_metadata: bool,
    /// The descriptor includes schema and router-export fingerprints.
    #[serde(default)]
    pub schema_fingerprints: bool,
}

/// The GraphQL root operation containing a field.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum RootOperationType {
    /// GraphQL query root.
    Query,
    /// GraphQL mutation root.
    Mutation,
    /// GraphQL subscription root.
    Subscription,
}

/// One declared GraphQL root-field argument.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArgumentDescriptor {
    /// GraphQL argument name.
    pub name: String,
    /// Printed GraphQL input type, such as `ID!`.
    pub graphql_type: String,
    /// Whether the argument is non-null with no GraphQL default.
    pub required: bool,
}

/// One all-of scope alternative.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScopeSet {
    /// Every template in this set must match a granted scope.
    pub scopes: Vec<ScopeTemplate>,
}

/// A project-neutral scope string that may interpolate root-field arguments.
#[derive(Clone, Debug, Eq, Ord, PartialEq, PartialOrd, Deserialize, Serialize)]
#[serde(try_from = "String", into = "String")]
pub struct ScopeTemplate(String);

impl ScopeTemplate {
    /// Parses a template and validates balanced `{argument}` placeholders.
    pub fn parse(value: impl Into<String>) -> Result<Self, ProtocolError> {
        let value = value.into();
        validate_scope_template(&value).map_err(|detail| {
            ProtocolError::new(ProtocolErrorKind::InvalidScopeTemplate, detail)
        })?;
        Ok(Self(value))
    }

    /// Returns the original template text.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns placeholders in their appearance order.
    pub fn referenced_arguments(&self) -> Vec<&str> {
        let mut references = Vec::new();
        let mut remaining = self.0.as_str();
        while let Some(start) = remaining.find('{') {
            let after_start = &remaining[start + 1..];
            let end = after_start.find('}').expect("validated scope template");
            references.push(&after_start[..end]);
            remaining = &after_start[end + 1..];
        }
        references
    }
}

impl TryFrom<String> for ScopeTemplate {
    type Error = String;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        validate_scope_template(&value)?;
        Ok(Self(value))
    }
}

impl From<ScopeTemplate> for String {
    fn from(value: ScopeTemplate) -> Self {
        value.0
    }
}

/// A reason a policy deliberately remains authoritative in the subgraph only.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnrepresentablePolicy {
    /// Stable reason category.
    pub code: UnrepresentablePolicyCode,
    /// Short implementation-neutral explanation for administrators.
    pub detail: String,
}

/// Stable categories for policies not represented as router permissions.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum UnrepresentablePolicyCode {
    /// Evaluation depends on dynamic state not advertised by the protocol.
    Dynamic,
    /// Evaluation relies on an application-specific policy implementation.
    Custom,
    /// The policy cannot be expressed as this protocol's fixed scope semantics.
    Unsupported,
}

/// Router-readable authorization metadata for one root field.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum AuthorizationRequirement {
    /// The field has no router preflight requirement.
    Public,
    /// A caller must be authenticated; scope checks are not declared.
    Authenticated,
    /// Every scope in `scopes` is required.
    AllScopes {
        /// Required scopes.
        scopes: Vec<ScopeTemplate>,
    },
    /// One all-of scope set must be satisfied.
    AnyScopes {
        /// OR alternatives; each member is an all-of scope set.
        alternatives: Vec<ScopeSet>,
    },
    /// The subgraph owns this policy and the router must not infer permission.
    SubgraphOnly {
        /// Reason router authorization is deliberately not representable.
        policy: UnrepresentablePolicy,
    },
}

/// One root field exposed by a subgraph.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OperationDescriptor {
    /// Root operation containing this field.
    pub root_type: RootOperationType,
    /// GraphQL root field name.
    pub field_name: String,
    /// Declared root-field arguments.
    #[serde(default)]
    pub arguments: Vec<ArgumentDescriptor>,
    /// Advisory router authorization metadata.
    pub authorization: AuthorizationRequirement,
}

/// One optional, project-neutral descriptor extension.
///
/// The protocol validates identity, version, canonical JSON, and fingerprint
/// but deliberately does not interpret the payload. A consumer of a named
/// extension must reject unsupported or incomplete extension versions.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DescriptorExtension {
    /// Stable lower-case extension identity.
    pub name: String,
    /// Extension-owned wire version. Zero is invalid.
    pub version: u16,
    /// Extension-owned JSON payload.
    pub payload: Value,
    /// Canonical fingerprint over name, version, and payload.
    pub fingerprint: Fingerprint,
}

impl DescriptorExtension {
    /// Creates and fingerprints a validated optional extension using
    /// [`DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES`].
    pub fn new(
        name: impl Into<String>,
        version: u16,
        payload: Value,
    ) -> Result<Self, ProtocolError> {
        Self::new_with_max_payload_bytes(
            name,
            version,
            payload,
            DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES,
        )
    }

    /// Creates and fingerprints a validated optional extension with an explicit
    /// bounded payload byte cap up to [`MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES`].
    pub fn new_with_max_payload_bytes(
        name: impl Into<String>,
        version: u16,
        payload: Value,
        max_payload_bytes: usize,
    ) -> Result<Self, ProtocolError> {
        let max_payload_bytes = validate_extension_payload_limit(max_payload_bytes)?;
        let mut extension = Self {
            name: name.into(),
            version,
            payload,
            fingerprint: Fingerprint::sha256("pending descriptor extension"),
        };
        extension.validate_shape_with_max_payload_bytes(max_payload_bytes)?;
        extension.canonicalize();
        extension.fingerprint = extension.compute_fingerprint();
        Ok(extension)
    }

    /// Returns the canonical fingerprint over this extension's contract.
    pub fn compute_fingerprint(&self) -> Fingerprint {
        fingerprint_json(&DescriptorExtensionInput {
            name: &self.name,
            version: self.version,
            payload: &canonical_json_value(self.payload.clone()),
        })
    }

    fn canonicalize(&mut self) {
        self.payload = canonical_json_value(std::mem::take(&mut self.payload));
    }

    fn validate_shape_with_max_payload_bytes(
        &self,
        max_payload_bytes: usize,
    ) -> Result<(), ProtocolError> {
        validate_token(&self.name, "descriptor extension name")
            .map_err(|detail| ProtocolError::new(ProtocolErrorKind::InvalidDescriptor, detail))?;
        if self.name.bytes().any(|byte| byte.is_ascii_uppercase()) || self.version == 0 {
            return Err(ProtocolError::new(
                ProtocolErrorKind::InvalidDescriptor,
                "descriptor extension name must be lower-case and version must be positive",
            ));
        }
        validate_json_depth(&self.payload, MAX_EXTENSION_JSON_DEPTH)?;
        let mut counter = BoundedByteCounter {
            written: 0,
            limit: max_payload_bytes,
            exceeded: false,
        };
        if serde_json::to_writer(&mut counter, &self.payload).is_err() {
            if counter.exceeded {
                let message = if max_payload_bytes == DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES {
                    "descriptor extension payload exceeds one mebibyte".to_string()
                } else {
                    format!(
                        "descriptor extension payload exceeds configured limit of {max_payload_bytes} bytes"
                    )
                };
                return Err(ProtocolError::new(
                    ProtocolErrorKind::InvalidDescriptor,
                    message,
                ));
            }
            return Err(ProtocolError::new(
                ProtocolErrorKind::InvalidDescriptor,
                "descriptor extension payload is not valid JSON",
            ));
        }
        Ok(())
    }
}

/// Independently meaningful fingerprints for one subgraph advertisement.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DescriptorFingerprints {
    /// Fingerprint of the advertised subgraph schema, generated by the subgraph.
    pub schema: Fingerprint,
    /// Canonical fingerprint of declared operation authorization metadata.
    pub authorization: Fingerprint,
    /// Canonical fingerprint of router-relevant descriptor metadata.
    pub combined: Fingerprint,
}

/// A complete subgraph advertisement for protocol version 1.
#[derive(Clone, Debug, Eq, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SubgraphDescriptor {
    /// Version of the producer's protocol payload.
    pub protocol_version: ProtocolVersion,
    /// Advertised subgraph identity.
    pub subgraph: SubgraphIdentity,
    /// Advertised GraphQL transport endpoints.
    pub graphql: GraphqlEndpoints,
    /// Advertised schema endpoint.
    pub schema: SchemaAdvertisement,
    /// Subgraph feature advertisements.
    #[serde(default)]
    pub capabilities: CapabilitySet,
    /// Semantics the producer requires this reader to understand.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub required_semantics: Vec<String>,
    /// Declared root operation metadata.
    #[serde(default)]
    pub operations: Vec<OperationDescriptor>,
    /// Optional versioned project-neutral extension payloads.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<DescriptorExtension>,
    /// Schema, authorization, and router-export fingerprints.
    pub fingerprints: DescriptorFingerprints,
}

/// Framework-neutral constructor for a complete protocol v1 descriptor.
///
/// Host applications can serialize the built value from any HTTP framework at
/// `/.well-known/graphql-router`; this package deliberately owns no server.
#[derive(Clone, Debug)]
pub struct SubgraphDescriptorBuilder {
    descriptor: SubgraphDescriptor,
    max_extension_payload_bytes: usize,
}

impl SubgraphDescriptorBuilder {
    /// Starts a v1 descriptor with stable identity and required endpoints.
    pub fn new(
        id: impl Into<String>,
        name: impl Into<String>,
        graphql_http: impl Into<String>,
        schema_url: impl Into<String>,
        schema_fingerprint: Fingerprint,
    ) -> Result<Self, ProtocolError> {
        let id = SubgraphId::try_from(id.into())
            .map_err(|detail| ProtocolError::new(ProtocolErrorKind::InvalidDescriptor, detail))?;
        let name = SubgraphName::try_from(name.into())
            .map_err(|detail| ProtocolError::new(ProtocolErrorKind::InvalidDescriptor, detail))?;
        let endpoint = |value: String| {
            AdvertisedEndpoint::try_from(value)
                .map_err(|detail| ProtocolError::new(ProtocolErrorKind::InvalidDescriptor, detail))
        };
        Ok(Self {
            descriptor: SubgraphDescriptor {
                protocol_version: SUPPORTED_PROTOCOL_VERSION,
                subgraph: SubgraphIdentity { id, name },
                graphql: GraphqlEndpoints {
                    http: endpoint(graphql_http.into())?,
                    websocket: None,
                },
                schema: SchemaAdvertisement {
                    url: endpoint(schema_url.into())?,
                },
                capabilities: CapabilitySet::default(),
                required_semantics: Vec::new(),
                operations: Vec::new(),
                extensions: Vec::new(),
                fingerprints: DescriptorFingerprints {
                    schema: schema_fingerprint,
                    authorization: Fingerprint::sha256("pending authorization"),
                    combined: Fingerprint::sha256("pending combined"),
                },
            },
            max_extension_payload_bytes: DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES,
        })
    }

    /// Advertises the optional GraphQL WebSocket destination.
    pub fn websocket(mut self, endpoint: impl Into<String>) -> Result<Self, ProtocolError> {
        self.descriptor.graphql.websocket = Some(
            AdvertisedEndpoint::try_from(endpoint.into()).map_err(|detail| {
                ProtocolError::new(ProtocolErrorKind::InvalidDescriptor, detail)
            })?,
        );
        Ok(self)
    }

    /// Replaces the advertised capability set.
    #[must_use]
    pub fn capabilities(mut self, capabilities: CapabilitySet) -> Self {
        self.descriptor.capabilities = capabilities;
        self
    }

    /// Adds one required semantic understood by compatible readers.
    #[must_use]
    pub fn require_semantic(mut self, semantic: impl Into<String>) -> Self {
        self.descriptor.required_semantics.push(semantic.into());
        self
    }

    /// Adds one root operation declaration.
    #[must_use]
    pub fn operation(mut self, operation: OperationDescriptor) -> Self {
        self.descriptor.operations.push(operation);
        self
    }

    /// Adds one optional versioned descriptor extension.
    #[must_use]
    pub fn extension(mut self, extension: DescriptorExtension) -> Self {
        self.descriptor.extensions.push(extension);
        self
    }

    /// Overrides the maximum serialized extension payload size enforced by
    /// [`Self::build`], bounded by [`MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES`].
    #[must_use]
    pub fn max_extension_payload_bytes(mut self, max_payload_bytes: usize) -> Self {
        self.max_extension_payload_bytes = max_payload_bytes;
        self
    }

    /// Canonicalizes, fingerprints, and validates the complete descriptor.
    pub fn build(mut self) -> Result<SubgraphDescriptor, ProtocolError> {
        let max_payload_bytes = validate_extension_payload_limit(self.max_extension_payload_bytes)?;
        for extension in &self.descriptor.extensions {
            extension.validate_shape_with_max_payload_bytes(max_payload_bytes)?;
        }
        self.descriptor.canonicalize();
        self.descriptor.fingerprints.authorization = self.descriptor.authorization_fingerprint();
        self.descriptor.fingerprints.combined = self.descriptor.combined_fingerprint();
        self.descriptor
            .validate_compatible_with_max_extension_payload_bytes(max_payload_bytes)?;
        Ok(self.descriptor)
    }
}

impl SubgraphDescriptor {
    /// Decodes and validates a descriptor against this crate's supported version
    /// using [`DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES`].
    pub fn from_json_compatible(json: &str) -> Result<Self, ProtocolError> {
        Self::from_json_compatible_with_max_extension_payload_bytes(
            json,
            DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES,
        )
    }

    /// Decodes and validates a descriptor against this crate's supported version
    /// using an explicit bounded extension payload cap up to
    /// [`MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES`].
    pub fn from_json_compatible_with_max_extension_payload_bytes(
        json: &str,
        max_payload_bytes: usize,
    ) -> Result<Self, ProtocolError> {
        let max_payload_bytes = validate_extension_payload_limit(max_payload_bytes)?;
        let descriptor: Self = serde_json::from_str(json).map_err(|error| {
            ProtocolError::new(ProtocolErrorKind::MalformedPayload, error.to_string())
        })?;
        descriptor.validate_compatible_with_max_extension_payload_bytes(max_payload_bytes)?;
        Ok(descriptor)
    }

    /// Validates version compatibility and all protocol v1 invariants using
    /// [`DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES`].
    pub fn validate_compatible(&self) -> Result<(), ProtocolError> {
        self.validate_compatible_with_max_extension_payload_bytes(
            DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES,
        )
    }

    /// Validates version compatibility and all protocol v1 invariants using an
    /// explicit bounded extension payload cap up to
    /// [`MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES`].
    pub fn validate_compatible_with_max_extension_payload_bytes(
        &self,
        max_payload_bytes: usize,
    ) -> Result<(), ProtocolError> {
        let max_payload_bytes = validate_extension_payload_limit(max_payload_bytes)?;
        self.protocol_version
            .ensure_compatible_with(SUPPORTED_PROTOCOL_VERSION)?;
        self.validate_required_semantics()?;
        self.validate_operations()?;
        self.validate_extensions(max_payload_bytes)?;
        self.validate_fingerprints()
    }

    /// Sorts unordered logical collections into their canonical protocol order.
    pub fn canonicalize(&mut self) {
        self.required_semantics.sort();
        self.required_semantics.dedup();
        self.operations.sort_by(operation_order);
        for operation in &mut self.operations {
            operation
                .arguments
                .sort_by(|left, right| left.name.cmp(&right.name));
            canonicalize_authorization(&mut operation.authorization);
        }
        for extension in &mut self.extensions {
            extension.canonicalize();
        }
        self.extensions
            .sort_by(|left, right| left.name.cmp(&right.name));
    }

    /// Returns the canonical authorization fingerprint for `operations`.
    pub fn authorization_fingerprint(&self) -> Fingerprint {
        let mut operations = self.operations.clone();
        operations.sort_by(operation_order);
        for operation in &mut operations {
            operation
                .arguments
                .sort_by(|left, right| left.name.cmp(&right.name));
            canonicalize_authorization(&mut operation.authorization);
        }
        fingerprint_json(
            &operations
                .iter()
                .map(|operation| AuthorizationInput {
                    root_type: operation.root_type,
                    field_name: &operation.field_name,
                    arguments: referenced_template_arguments(operation),
                    authorization: &operation.authorization,
                })
                .collect::<Vec<_>>(),
        )
    }

    /// Returns the canonical fingerprint of router-relevant descriptor metadata.
    pub fn combined_fingerprint(&self) -> Fingerprint {
        let mut canonical = self.clone();
        canonical.canonicalize();
        fingerprint_json(&CombinedInput {
            protocol_major: canonical.protocol_version.major,
            subgraph: &canonical.subgraph,
            graphql: &canonical.graphql,
            schema: &canonical.schema,
            capabilities: &canonical.capabilities,
            required_semantics: &canonical.required_semantics,
            operations: &canonical.operations,
            extensions: &canonical.extensions,
            schema_fingerprint: &canonical.fingerprints.schema,
            authorization_fingerprint: &canonical.authorization_fingerprint(),
        })
    }

    fn validate_required_semantics(&self) -> Result<(), ProtocolError> {
        for semantic in &self.required_semantics {
            if !KNOWN_REQUIRED_SEMANTICS.contains(&semantic.as_str()) {
                return Err(ProtocolError::new(
                    ProtocolErrorKind::UnknownRequiredSemantics,
                    format!("descriptor requires unsupported semantic {semantic:?}"),
                ));
            }
        }
        Ok(())
    }

    fn validate_operations(&self) -> Result<(), ProtocolError> {
        let mut operations = BTreeSet::new();
        for operation in &self.operations {
            validate_graphql_name(&operation.field_name, "operation field name")?;
            let key = (operation.root_type, operation.field_name.as_str());
            if !operations.insert(key) {
                return Err(ProtocolError::new(
                    ProtocolErrorKind::DuplicateOperation,
                    format!(
                        "duplicate {} root field {}",
                        root_name(operation.root_type),
                        operation.field_name
                    ),
                ));
            }

            let mut argument_names = BTreeSet::new();
            for argument in &operation.arguments {
                validate_graphql_name(&argument.name, "argument name")?;
                if argument.graphql_type.trim().is_empty() {
                    return Err(ProtocolError::new(
                        ProtocolErrorKind::InvalidDescriptor,
                        format!("argument {} has an empty GraphQL type", argument.name),
                    ));
                }
                if !argument_names.insert(argument.name.as_str()) {
                    return Err(ProtocolError::new(
                        ProtocolErrorKind::InvalidDescriptor,
                        format!(
                            "operation {} repeats argument {}",
                            operation.field_name, argument.name
                        ),
                    ));
                }
            }
            validate_authorization(&operation.authorization, &argument_names)?;
        }
        Ok(())
    }

    fn validate_extensions(&self, max_payload_bytes: usize) -> Result<(), ProtocolError> {
        let mut names = BTreeSet::new();
        for extension in &self.extensions {
            extension.validate_shape_with_max_payload_bytes(max_payload_bytes)?;
            if !names.insert(extension.name.as_str()) {
                return Err(ProtocolError::new(
                    ProtocolErrorKind::InvalidDescriptor,
                    "descriptor contains duplicate extension identities",
                ));
            }
            if extension.fingerprint != extension.compute_fingerprint() {
                return Err(ProtocolError::new(
                    ProtocolErrorKind::FingerprintMismatch,
                    "descriptor extension fingerprint does not match its payload",
                ));
            }
        }
        Ok(())
    }

    fn validate_fingerprints(&self) -> Result<(), ProtocolError> {
        let authorization = self.authorization_fingerprint();
        if self.fingerprints.authorization != authorization {
            return Err(ProtocolError::new(
                ProtocolErrorKind::FingerprintMismatch,
                "authorization fingerprint does not match canonical operation metadata",
            ));
        }
        let combined = self.combined_fingerprint();
        if self.fingerprints.combined != combined {
            return Err(ProtocolError::new(
                ProtocolErrorKind::FingerprintMismatch,
                "combined fingerprint does not match canonical router metadata",
            ));
        }
        Ok(())
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct AuthorizationInput<'a> {
    root_type: RootOperationType,
    field_name: &'a str,
    /// Only declarations referenced by a scope placeholder affect the
    /// authorization contract. Other argument drift belongs to the schema and
    /// combined fingerprints.
    arguments: Vec<&'a ArgumentDescriptor>,
    authorization: &'a AuthorizationRequirement,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CombinedInput<'a> {
    protocol_major: u16,
    subgraph: &'a SubgraphIdentity,
    graphql: &'a GraphqlEndpoints,
    schema: &'a SchemaAdvertisement,
    capabilities: &'a CapabilitySet,
    required_semantics: &'a [String],
    operations: &'a [OperationDescriptor],
    #[serde(skip_serializing_if = "<[DescriptorExtension]>::is_empty")]
    extensions: &'a [DescriptorExtension],
    schema_fingerprint: &'a Fingerprint,
    authorization_fingerprint: &'a Fingerprint,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DescriptorExtensionInput<'a> {
    name: &'a str,
    version: u16,
    payload: &'a Value,
}

fn fingerprint_json(value: &impl Serialize) -> Fingerprint {
    let bytes = serde_json::to_vec(value).expect("protocol fingerprint inputs always serialize");
    Fingerprint::sha256(bytes)
}

/// Default serialized byte limit for one [`DescriptorExtension::payload`]
/// (1 MiB).
pub const DEFAULT_MAX_EXTENSION_PAYLOAD_BYTES: usize = 1024 * 1024;

/// Hard upper ceiling for a host-configured [`DescriptorExtension::payload`]
/// byte limit (16 MiB). Limits above this ceiling or equal to zero are refused.
pub const MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES: usize = 16 * 1024 * 1024;

fn validate_extension_payload_limit(max_payload_bytes: usize) -> Result<usize, ProtocolError> {
    if max_payload_bytes == 0 || max_payload_bytes > MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES {
        return Err(ProtocolError::new(
            ProtocolErrorKind::InvalidDescriptor,
            format!(
                "descriptor extension payload limit must be between 1 and {MAX_CONFIGURABLE_EXTENSION_PAYLOAD_BYTES} bytes"
            ),
        ));
    }
    Ok(max_payload_bytes)
}
/// `serde_json` begins deserializing a JSON document with a recursion budget
/// of 128 and rejects once the counter reaches 0, so a whole document may nest
/// at most 127 JSON containers.
const SERDE_JSON_MAX_DOCUMENT_DEPTH: usize = 127;
/// Wrapping container levels around `DescriptorExtension::payload` inside a
/// serialized `SubgraphDescriptor` (`{` -> `"extensions": [` -> `{`).
const DESCRIPTOR_EXTENSION_WRAPPER_DEPTH: usize = 3;
/// Maximum JSON container nesting depth for an extension payload so every
/// payload accepted by protocol validation also decodes over the wire via
/// `SubgraphDescriptor::from_json_compatible`.
const MAX_EXTENSION_JSON_DEPTH: usize =
    SERDE_JSON_MAX_DOCUMENT_DEPTH - DESCRIPTOR_EXTENSION_WRAPPER_DEPTH;

struct BoundedByteCounter {
    written: usize,
    limit: usize,
    exceeded: bool,
}

impl std::io::Write for BoundedByteCounter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let Some(next) = self.written.checked_add(buf.len()) else {
            self.exceeded = true;
            return Err(std::io::Error::other("payload byte limit exceeded"));
        };
        if next > self.limit {
            self.exceeded = true;
            return Err(std::io::Error::other("payload byte limit exceeded"));
        }
        self.written = next;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

enum JsonDepthFrame<'a> {
    Array(std::slice::Iter<'a, Value>),
    Object(serde_json::map::Values<'a>),
}

fn validate_json_depth(root: &Value, max_depth: usize) -> Result<(), ProtocolError> {
    let mut stack = Vec::new();
    let mut current = root;
    loop {
        match current {
            Value::Array(values) => {
                if stack.len() >= max_depth {
                    return Err(ProtocolError::new(
                        ProtocolErrorKind::InvalidDescriptor,
                        "descriptor extension payload exceeds maximum nesting depth",
                    ));
                }
                stack.push(JsonDepthFrame::Array(values.iter()));
            }
            Value::Object(values) => {
                if stack.len() >= max_depth {
                    return Err(ProtocolError::new(
                        ProtocolErrorKind::InvalidDescriptor,
                        "descriptor extension payload exceeds maximum nesting depth",
                    ));
                }
                stack.push(JsonDepthFrame::Object(values.values()));
            }
            _ => {}
        }

        let next = loop {
            match stack.last_mut() {
                None => return Ok(()),
                Some(JsonDepthFrame::Array(iter)) => {
                    if let Some(value) = iter.next() {
                        break value;
                    }
                    stack.pop();
                }
                Some(JsonDepthFrame::Object(iter)) => {
                    if let Some(value) = iter.next() {
                        break value;
                    }
                    stack.pop();
                }
            }
        };
        current = next;
    }
}

enum CanonicalJsonFrame {
    Array {
        remaining: std::vec::IntoIter<Value>,
        built: Vec<Value>,
    },
    Object {
        current_key: String,
        remaining: std::vec::IntoIter<(String, Value)>,
        built: serde_json::Map<String, Value>,
    },
}

fn canonical_json_value(mut current: Value) -> Value {
    let mut stack: Vec<CanonicalJsonFrame> = Vec::new();
    loop {
        match current {
            Value::Array(values) => {
                let len = values.len();
                let mut remaining = values.into_iter();
                if let Some(first) = remaining.next() {
                    stack.push(CanonicalJsonFrame::Array {
                        remaining,
                        built: Vec::with_capacity(len),
                    });
                    current = first;
                    continue;
                }
                current = Value::Array(Vec::new());
            }
            Value::Object(values) => {
                let mut entries = values.into_iter().collect::<Vec<_>>();
                entries.sort_by(|left, right| left.0.cmp(&right.0));
                let len = entries.len();
                let mut remaining = entries.into_iter();
                if let Some((key, first)) = remaining.next() {
                    stack.push(CanonicalJsonFrame::Object {
                        current_key: key,
                        remaining,
                        built: serde_json::Map::with_capacity(len),
                    });
                    current = first;
                    continue;
                }
                current = Value::Object(serde_json::Map::new());
            }
            scalar => {
                current = scalar;
            }
        }

        loop {
            let Some(frame) = stack.last_mut() else {
                return current;
            };
            match frame {
                CanonicalJsonFrame::Array { remaining, built } => {
                    built.push(current);
                    if let Some(next) = remaining.next() {
                        current = next;
                        break;
                    }
                    let Some(CanonicalJsonFrame::Array { built, .. }) = stack.pop() else {
                        unreachable!("top frame was just matched as Array");
                    };
                    current = Value::Array(built);
                }
                CanonicalJsonFrame::Object {
                    current_key,
                    remaining,
                    built,
                } => {
                    let finished_key = std::mem::take(current_key);
                    built.insert(finished_key, current);
                    if let Some((next_key, next_value)) = remaining.next() {
                        *current_key = next_key;
                        current = next_value;
                        break;
                    }
                    let Some(CanonicalJsonFrame::Object { built, .. }) = stack.pop() else {
                        unreachable!("top frame was just matched as Object");
                    };
                    current = Value::Object(built);
                }
            }
        }
    }
}

fn canonicalize_authorization(authorization: &mut AuthorizationRequirement) {
    match authorization {
        AuthorizationRequirement::AllScopes { scopes } => {
            scopes.sort();
            scopes.dedup();
        }
        AuthorizationRequirement::AnyScopes { alternatives } => {
            for alternative in alternatives.iter_mut() {
                alternative.scopes.sort();
                alternative.scopes.dedup();
            }
            alternatives.sort();
            alternatives.dedup();
        }
        AuthorizationRequirement::Public
        | AuthorizationRequirement::Authenticated
        | AuthorizationRequirement::SubgraphOnly { .. } => {}
    }
}

fn referenced_template_arguments(operation: &OperationDescriptor) -> Vec<&ArgumentDescriptor> {
    let mut referenced = BTreeSet::new();
    match &operation.authorization {
        AuthorizationRequirement::AllScopes { scopes } => {
            for scope in scopes {
                referenced.extend(scope.referenced_arguments());
            }
        }
        AuthorizationRequirement::AnyScopes { alternatives } => {
            for scope in alternatives
                .iter()
                .flat_map(|alternative| &alternative.scopes)
            {
                referenced.extend(scope.referenced_arguments());
            }
        }
        AuthorizationRequirement::Public
        | AuthorizationRequirement::Authenticated
        | AuthorizationRequirement::SubgraphOnly { .. } => {}
    }
    operation
        .arguments
        .iter()
        .filter(|argument| referenced.contains(argument.name.as_str()))
        .collect()
}

fn validate_authorization(
    authorization: &AuthorizationRequirement,
    arguments: &BTreeSet<&str>,
) -> Result<(), ProtocolError> {
    let scopes: Vec<&ScopeTemplate> = match authorization {
        AuthorizationRequirement::AllScopes { scopes } => {
            if scopes.is_empty() {
                return Err(ProtocolError::new(
                    ProtocolErrorKind::InvalidDescriptor,
                    "allScopes must contain at least one scope",
                ));
            }
            scopes.iter().collect()
        }
        AuthorizationRequirement::AnyScopes { alternatives } => {
            if alternatives.is_empty()
                || alternatives
                    .iter()
                    .any(|alternative| alternative.scopes.is_empty())
            {
                return Err(ProtocolError::new(
                    ProtocolErrorKind::InvalidDescriptor,
                    "anyScopes must contain non-empty alternatives",
                ));
            }
            alternatives
                .iter()
                .flat_map(|alternative| alternative.scopes.iter())
                .collect()
        }
        AuthorizationRequirement::SubgraphOnly { policy } if policy.detail.trim().is_empty() => {
            return Err(ProtocolError::new(
                ProtocolErrorKind::InvalidDescriptor,
                "subgraphOnly policy detail must not be empty",
            ));
        }
        AuthorizationRequirement::Public
        | AuthorizationRequirement::Authenticated
        | AuthorizationRequirement::SubgraphOnly { .. } => Vec::new(),
    };

    for scope in scopes {
        for argument in scope.referenced_arguments() {
            if !arguments.contains(argument) {
                return Err(ProtocolError::new(
                    ProtocolErrorKind::UnknownTemplateArgument,
                    format!(
                        "scope template {:?} references unknown argument {:?}",
                        scope.as_str(),
                        argument
                    ),
                ));
            }
        }
    }
    Ok(())
}

fn operation_order(left: &OperationDescriptor, right: &OperationDescriptor) -> std::cmp::Ordering {
    (left.root_type, &left.field_name).cmp(&(right.root_type, &right.field_name))
}

fn root_name(root: RootOperationType) -> &'static str {
    match root {
        RootOperationType::Query => "query",
        RootOperationType::Mutation => "mutation",
        RootOperationType::Subscription => "subscription",
    }
}

fn validate_token(value: &str, label: &str) -> Result<(), String> {
    if value.is_empty()
        || !value.bytes().all(|character| {
            character.is_ascii_alphanumeric() || matches!(character, b'-' | b'_' | b'.')
        })
    {
        return Err(format!(
            "{label} must contain only ASCII letters, digits, '-', '_' or '.'"
        ));
    }
    Ok(())
}

fn validate_graphql_name(value: &str, label: &str) -> Result<(), ProtocolError> {
    SubgraphName::try_from(value.to_string())
        .map(|_| ())
        .map_err(|detail| {
            ProtocolError::new(
                ProtocolErrorKind::InvalidDescriptor,
                format!("{label}: {detail}"),
            )
        })
}

fn validate_scope_template(value: &str) -> Result<(), String> {
    if value.is_empty() {
        return Err("scope template must not be empty".to_string());
    }
    let mut remaining = value;
    while let Some(start) = remaining.find('{') {
        if remaining[..start].contains('}') {
            return Err("scope template has an unmatched closing brace".to_string());
        }
        let after_start = &remaining[start + 1..];
        let Some(end) = after_start.find('}') else {
            return Err("scope template has an unmatched opening brace".to_string());
        };
        let argument = &after_start[..end];
        SubgraphName::try_from(argument.to_string()).map_err(|_| {
            "scope template placeholders must contain GraphQL argument names".to_string()
        })?;
        remaining = &after_start[end + 1..];
    }
    if remaining.contains('}') {
        return Err("scope template has an unmatched closing brace".to_string());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn bounded_byte_counter_stops_at_limit_without_buffering() {
        let mut counter = BoundedByteCounter {
            written: 0,
            limit: 16,
            exceeded: false,
        };
        let payload = json!({"a": "0123456789abcdef0123456789abcdef"});
        assert!(serde_json::to_writer(&mut counter, &payload).is_err());
        assert!(counter.exceeded);
        assert!(counter.written <= 16);
    }

    #[test]
    fn canonical_json_value_sorts_nested_objects_iteratively() {
        let input = json!({
            "z": [{"b": 2, "a": 1}, []],
            "a": {"d": {}, "c": true}
        });
        let canonical = canonical_json_value(input);
        assert_eq!(
            serde_json::to_string(&canonical).unwrap(),
            r#"{"a":{"c":true,"d":{}},"z":[{"a":1,"b":2},[]]}"#
        );
    }
}
