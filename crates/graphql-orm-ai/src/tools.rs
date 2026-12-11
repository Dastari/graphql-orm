//! Runtime registration and current-principal policy for canonical AI tools.

use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use agql_auth::ResolvedPrincipal;
use async_trait::async_trait;
use graphql_orm::graphql::orm::{
    AiMutationExecutionPolicy, GraphqlOperationCatalog, GraphqlOperationKind,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::control_plane::{
    document_has_exact_operation, document_invokes_control_plane, is_ai_control_plane_root_field,
};
use crate::{AiApprovalRule, AiToolRisk, ModelToolDefinition};
use crate::{
    AiCompiledGraphqlMutation, AiCompiledGraphqlQuery, AiCompiledGraphqlSubscription,
    AiDisclosureSchema, AiError, AiGeneratedGraphqlOperationPolicy, AiGraphqlMutationCapability,
    AiGraphqlMutationCapabilityCatalog, AiGraphqlQueryCapability, AiGraphqlQueryCapabilityCatalog,
    AiGraphqlSubscriptionCapability, AiGraphqlSubscriptionCapabilityCatalog,
    AiGraphqlToolManifestCatalog, AiScope, AiToolDescriptor, AiToolId, AiToolOperationDomain,
    AiToolOperationKind, AiValidatedGraphqlToolManifestEntry, DataClassification,
    GraphqlExecutionTargetId, ToolGraphqlRequest, ToolMaturity,
    validate_graphql_tool_against_finished_schema,
};

const JSON_SCHEMA_2020_12: &str = "https://json-schema.org/draft/2020-12/schema";

/// Registered tool catalog. Registration does not enable tools.
#[derive(Clone, Debug, Default)]
pub struct AiToolCatalog {
    tools: BTreeMap<AiToolId, RegisteredAiTool>,
    query_capabilities: BTreeMap<AiToolId, AiGraphqlQueryCapability>,
    mutation_capabilities: BTreeMap<AiToolId, AiGraphqlMutationCapability>,
    subscription_capabilities: BTreeMap<AiToolId, AiGraphqlSubscriptionCapability>,
}

#[derive(Clone, Debug)]
struct RegisteredAiTool {
    descriptor: AiToolDescriptor,
    disclosure_schema: Option<AiDisclosureSchema>,
    // The built-in validator has no host callbacks and leaves the
    // registered descriptor immutable. Preserve the catalog's unwind traits.
    argument_validator: Arc<AssertUnwindSafe<jsonschema::Validator>>,
}

/// Explicit deployment policy for generated GraphQL capabilities on one
/// exact logical target and active schema/semantic graph.
///
/// This binding is not resolver authority. It only admits capability classes
/// to the ordinary fresh-principal, exact-operation, resolver, and disclosure
/// checks. Every capability class is disabled until explicitly enabled.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AiGeneratedGraphqlTargetPolicyBinding {
    target_id: GraphqlExecutionTargetId,
    finished_schema_fingerprint: String,
    semantic_catalog_fingerprint: String,
    queries: bool,
    automatic_mutations: bool,
    approval_required_mutations: bool,
    replayable_subscriptions: bool,
}

impl AiGeneratedGraphqlTargetPolicyBinding {
    /// Creates a default-deny binding for one exact active target contract.
    ///
    /// # Errors
    ///
    /// Returns an error unless both fingerprints are lowercase SHA-256 hex.
    pub fn new(
        target_id: GraphqlExecutionTargetId,
        finished_schema_fingerprint: impl Into<String>,
        semantic_catalog_fingerprint: impl Into<String>,
    ) -> Result<Self, AiError> {
        let binding = Self {
            target_id,
            finished_schema_fingerprint: finished_schema_fingerprint.into(),
            semantic_catalog_fingerprint: semantic_catalog_fingerprint.into(),
            queries: false,
            automatic_mutations: false,
            approval_required_mutations: false,
            replayable_subscriptions: false,
        };
        binding.validate()?;
        Ok(binding)
    }

    /// Explicitly admits generated read capabilities for this exact binding.
    pub fn allow_queries(mut self) -> Self {
        self.queries = true;
        self
    }

    /// Explicitly admits classified automatic mutations for this exact binding.
    pub fn allow_automatic_mutations(mut self) -> Self {
        self.automatic_mutations = true;
        self
    }

    /// Explicitly admits classified one-shot approval mutations for this binding.
    pub fn allow_approval_required_mutations(mut self) -> Self {
        self.approval_required_mutations = true;
        self
    }

    /// Explicitly admits bounded replayable subscriptions for this binding.
    pub fn allow_replayable_subscriptions(mut self) -> Self {
        self.replayable_subscriptions = true;
        self
    }

    /// Returns the exact logical target.
    pub fn target_id(&self) -> &GraphqlExecutionTargetId {
        &self.target_id
    }

    /// Returns the exact active finished-SDL fingerprint.
    pub fn finished_schema_fingerprint(&self) -> &str {
        &self.finished_schema_fingerprint
    }

    /// Returns the exact active semantic-catalogue fingerprint.
    pub fn semantic_catalog_fingerprint(&self) -> &str {
        &self.semantic_catalog_fingerprint
    }

    fn validate(&self) -> Result<(), AiError> {
        if !is_sha256(&self.finished_schema_fingerprint)
            || !is_sha256(&self.semantic_catalog_fingerprint)
        {
            return Err(AiError::InvalidConfiguration(
                "generated GraphQL target fingerprints are invalid".to_owned(),
            ));
        }
        Ok(())
    }
}

/// Default-deny deployment policy for generated GraphQL capabilities.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct AiGeneratedGraphqlTargetPolicySet(
    BTreeMap<GraphqlExecutionTargetId, AiGeneratedGraphqlTargetPolicyBinding>,
);

impl AiGeneratedGraphqlTargetPolicySet {
    /// Creates an empty default-deny target policy.
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds one exact target binding without replacing existing policy.
    ///
    /// # Errors
    ///
    /// Returns an error for malformed fingerprints or a duplicate target.
    pub fn bind(&mut self, binding: AiGeneratedGraphqlTargetPolicyBinding) -> Result<(), AiError> {
        binding.validate()?;
        if self.0.contains_key(binding.target_id()) {
            return Err(AiError::AlreadyExists(
                binding.target_id().as_str().to_owned(),
            ));
        }
        self.0.insert(binding.target_id.clone(), binding);
        Ok(())
    }

    pub(crate) fn allows_query(&self, descriptor: &AiToolDescriptor) -> bool {
        self.matching(descriptor).is_some_and(|binding| {
            binding.queries
                && descriptor.operation_kind == AiToolOperationKind::Query
                && descriptor.maturity == ToolMaturity::ReadOnly
                && descriptor.risk == AiToolRisk::ReadOnly
                && descriptor.approval == AiApprovalRule::None
                && descriptor.idempotent
        })
    }

    pub(crate) fn allows_query_capability(&self, capability: &AiGraphqlQueryCapability) -> bool {
        self.0.get(capability.target_id()).is_some_and(|binding| {
            binding.queries
                && binding.finished_schema_fingerprint == capability.finished_schema_fingerprint()
                && binding.semantic_catalog_fingerprint == capability.semantic_catalog_fingerprint()
        })
    }

    pub(crate) fn allows_mutation(
        &self,
        descriptor: &AiToolDescriptor,
        policy: AiMutationExecutionPolicy,
    ) -> bool {
        self.matching(descriptor).is_some_and(|binding| {
            descriptor.operation_kind == AiToolOperationKind::Mutation
                && !descriptor.idempotent
                && descriptor.risk == AiToolRisk::NonIdempotentWrite
                && match policy {
                    AiMutationExecutionPolicy::Automatic => {
                        binding.automatic_mutations
                            && descriptor.maturity == ToolMaturity::AutonomousWrite
                            && descriptor.approval == AiApprovalRule::None
                    }
                    AiMutationExecutionPolicy::ApprovalRequired => {
                        binding.approval_required_mutations
                            && descriptor.maturity == ToolMaturity::SupervisedWrite
                            && descriptor.approval == AiApprovalRule::OneShot
                    }
                    AiMutationExecutionPolicy::Prohibited => false,
                }
        })
    }

    pub(crate) fn allows_mutation_capability(
        &self,
        capability: &AiGraphqlMutationCapability,
    ) -> bool {
        self.0.get(capability.target_id()).is_some_and(|binding| {
            binding.finished_schema_fingerprint == capability.finished_schema_fingerprint()
                && binding.semantic_catalog_fingerprint == capability.semantic_catalog_fingerprint()
                && match capability.execution_policy() {
                    AiMutationExecutionPolicy::Automatic => binding.automatic_mutations,
                    AiMutationExecutionPolicy::ApprovalRequired => {
                        binding.approval_required_mutations
                    }
                    AiMutationExecutionPolicy::Prohibited => false,
                }
        })
    }

    pub(crate) fn allows_subscription(&self, descriptor: &AiToolDescriptor) -> bool {
        self.matching(descriptor).is_some_and(|binding| {
            binding.replayable_subscriptions
                && descriptor.operation_kind == AiToolOperationKind::Subscription
                && descriptor.maturity == ToolMaturity::ReadOnly
                && descriptor.risk == AiToolRisk::ReadOnly
                && descriptor.approval == AiApprovalRule::None
                && descriptor.idempotent
        })
    }

    fn matching(
        &self,
        descriptor: &AiToolDescriptor,
    ) -> Option<&AiGeneratedGraphqlTargetPolicyBinding> {
        let contract = descriptor.graphql_contract.as_ref()?;
        let semantic = contract.semantic_operation()?;
        let binding = self.0.get(&contract.target_id)?;
        (binding.finished_schema_fingerprint == contract.schema_fingerprint
            && binding.semantic_catalog_fingerprint == semantic.catalog_fingerprint())
        .then_some(binding)
    }

    fn allows_generated_descriptor(&self, descriptor: &AiToolDescriptor) -> bool {
        self.allows_query(descriptor)
            || self.allows_mutation(descriptor, AiMutationExecutionPolicy::Automatic)
            || self.allows_mutation(descriptor, AiMutationExecutionPolicy::ApprovalRequired)
            || self.allows_subscription(descriptor)
    }

    /// Returns a deterministic fingerprint of the complete exact target policy.
    pub fn fingerprint(&self) -> String {
        let mut digest = Sha256::new();
        digest.update(b"generated-graphql-target-policy-v1\0");
        for (target, binding) in &self.0 {
            for value in [
                target.as_str(),
                &binding.finished_schema_fingerprint,
                &binding.semantic_catalog_fingerprint,
            ] {
                digest.update(value.len().to_be_bytes());
                digest.update(value.as_bytes());
            }
            digest.update([
                u8::from(binding.queries),
                u8::from(binding.automatic_mutations),
                u8::from(binding.approval_required_mutations),
                u8::from(binding.replayable_subscriptions),
            ]);
        }
        hex::encode(digest.finalize())
    }
}

fn is_sha256(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// Fresh-principal authorization adapter for exact generated GraphQL targets.
///
/// Generated semantic descriptors matching the target policy are admitted
/// without a per-capability ID list; static tools delegate to the host's
/// existing policy. A generated descriptor that is absent or stale in the
/// exact target policy is denied and cannot fall through to static policy.
#[derive(Clone)]
pub struct AiGeneratedGraphqlAuthorizationPolicy {
    targets: AiGeneratedGraphqlTargetPolicySet,
    static_tools: Arc<dyn AiToolAuthorizationPolicy>,
}

impl std::fmt::Debug for AiGeneratedGraphqlAuthorizationPolicy {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiGeneratedGraphqlAuthorizationPolicy")
            .field("target_policy_fingerprint", &self.targets.fingerprint())
            .finish_non_exhaustive()
    }
}

impl AiGeneratedGraphqlAuthorizationPolicy {
    /// Creates a generated-target adapter with an independent static-tool fallback.
    pub fn new(
        targets: AiGeneratedGraphqlTargetPolicySet,
        static_tools: Arc<dyn AiToolAuthorizationPolicy>,
    ) -> Self {
        Self {
            targets,
            static_tools,
        }
    }

    /// Creates an adapter that denies all static application tools.
    pub fn generated_only(targets: AiGeneratedGraphqlTargetPolicySet) -> Self {
        Self::new(targets, Arc::new(DenyAllAiToolAuthorizationPolicy))
    }
}

/// Tells operators which roots a catalogue left out. An excluded root is
/// unavailable to the model, and nothing else reports that at startup.
fn warn_excluded_capabilities(excluded: &[crate::AiGraphqlCapabilityExclusion]) {
    for exclusion in excluded {
        tracing::warn!(
            root = exclusion.field_name(),
            operation_kind = ?exclusion.operation_kind(),
            schema_bytes = exclusion.schema_bytes(),
            maximum_schema_bytes = exclusion.maximum_schema_bytes(),
            "generated AI capability excluded: its compact schema exceeds the provider contract"
        );
    }
}

/// Refuses a generated capability set that contains any AI control-plane root.
///
/// Registration is all-or-nothing, so one control-plane root refuses the set.
fn reject_control_plane_capabilities<'a>(
    mut field_names: impl Iterator<Item = &'a str>,
) -> Result<(), AiError> {
    if field_names.any(is_ai_control_plane_root_field) {
        return Err(AiError::InvalidConfiguration(
            "AI control-plane operations cannot be generated capabilities".to_owned(),
        ));
    }
    Ok(())
}

impl AiToolCatalog {
    /// Creates an empty catalog.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers an internal descriptor without exposing it.
    ///
    /// # Errors
    ///
    /// Returns a configuration error for a GraphQL document or operation
    /// contract, or [`AiError::AlreadyExists`] for a duplicate stable ID.
    pub fn register(&mut self, descriptor: AiToolDescriptor) -> Result<(), AiError> {
        if descriptor.operation_kind != AiToolOperationKind::Internal {
            return Err(AiError::InvalidConfiguration(
                "application tools require a static disclosure schema".to_owned(),
            ));
        }
        if !descriptor.document.trim().is_empty() || descriptor.graphql_contract.is_some() {
            return Err(AiError::InvalidConfiguration(
                "internal tools cannot carry a GraphQL document or operation contract".to_owned(),
            ));
        }
        self.register_validated(descriptor, None)
    }

    /// Registers a complete automatic query-capability set for discovery.
    ///
    /// Registration is all-or-nothing and grants no execution authority. The
    /// host must separately install current-principal, target, resolver, and
    /// disclosure policy before a compiled query can execute.
    ///
    /// # Errors
    ///
    /// Returns an error for a stable-ID collision with a static tool or
    /// previously registered automatic query capability.
    pub fn register_query_capability_catalog(
        &mut self,
        catalog: &AiGraphqlQueryCapabilityCatalog,
    ) -> Result<(), AiError> {
        warn_excluded_capabilities(catalog.excluded_capabilities());
        reject_control_plane_capabilities(
            catalog
                .capabilities()
                .map(|capability| capability.field_name()),
        )?;
        for capability in catalog.capabilities() {
            if self.tools.contains_key(capability.id())
                || self.query_capabilities.contains_key(capability.id())
                || self.mutation_capabilities.contains_key(capability.id())
                || self.subscription_capabilities.contains_key(capability.id())
            {
                return Err(AiError::AlreadyExists(capability.id().as_str().to_owned()));
            }
        }
        self.query_capabilities.extend(
            catalog
                .capabilities()
                .map(|capability| (capability.id().clone(), capability.clone())),
        );
        Ok(())
    }

    /// Registers a complete classified mutation-capability set for discovery.
    ///
    /// Registration grants neither execution authority nor approval. The
    /// runtime must separately admit the exact target/schema/catalogue binding
    /// and apply the classified automatic or one-shot supervised path.
    ///
    /// # Errors
    ///
    /// Returns an error for a stable-ID collision with any registered tool or
    /// generated capability.
    pub fn register_mutation_capability_catalog(
        &mut self,
        catalog: &AiGraphqlMutationCapabilityCatalog,
    ) -> Result<(), AiError> {
        warn_excluded_capabilities(catalog.excluded_capabilities());
        reject_control_plane_capabilities(
            catalog
                .capabilities()
                .map(|capability| capability.field_name()),
        )?;
        for capability in catalog.capabilities() {
            if self.tools.contains_key(capability.id())
                || self.query_capabilities.contains_key(capability.id())
                || self.mutation_capabilities.contains_key(capability.id())
                || self.subscription_capabilities.contains_key(capability.id())
            {
                return Err(AiError::AlreadyExists(capability.id().as_str().to_owned()));
            }
        }
        self.mutation_capabilities.extend(
            catalog
                .capabilities()
                .map(|capability| (capability.id().clone(), capability.clone())),
        );
        Ok(())
    }

    /// Registers a complete replayable subscription-capability set.
    ///
    /// Registration publishes only a closed typed plan contract. It neither
    /// registers a durable source nor grants execution or disclosure authority.
    ///
    /// # Errors
    ///
    /// Returns an error for a stable-ID collision with any registered tool or
    /// generated capability.
    pub fn register_subscription_capability_catalog(
        &mut self,
        catalog: &AiGraphqlSubscriptionCapabilityCatalog,
    ) -> Result<(), AiError> {
        warn_excluded_capabilities(catalog.excluded_capabilities());
        reject_control_plane_capabilities(
            catalog
                .capabilities()
                .map(|capability| capability.field_name()),
        )?;
        for capability in catalog.capabilities() {
            if self.tools.contains_key(capability.id())
                || self.query_capabilities.contains_key(capability.id())
                || self.mutation_capabilities.contains_key(capability.id())
                || self.subscription_capabilities.contains_key(capability.id())
            {
                return Err(AiError::AlreadyExists(capability.id().as_str().to_owned()));
            }
        }
        self.subscription_capabilities.extend(
            catalog
                .capabilities()
                .map(|capability| (capability.id().clone(), capability.clone())),
        );
        Ok(())
    }

    /// Registers a GraphQL tool with its exact static disclosure schema.
    /// Registration remains discovery only and does not enable the tool.
    ///
    /// Pass the exact finished SDL of the target that owns the document. Its
    /// SHA-256 fingerprint must match the descriptor's operation contract.
    ///
    /// # Errors
    ///
    /// Returns a safe error for duplicate IDs, forbidden operation domains,
    /// introspection/AI-control-plane documents, a document that does not
    /// contain exactly one operation of the declared kind and contract name,
    /// stale contract bindings, or mapped transient arguments.
    pub fn register_with_disclosure(
        &mut self,
        finished_sdl: &str,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
    ) -> Result<(), AiError> {
        validate_graphql_tool_against_finished_schema(&descriptor, finished_sdl)?;
        self.register_validated_custom(descriptor, disclosure_schema)
    }

    fn register_validated_custom(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
    ) -> Result<(), AiError> {
        if descriptor
            .graphql_contract
            .as_ref()
            .is_some_and(|contract| contract.generated_operation().is_some())
        {
            return Err(AiError::InvalidConfiguration(
                "generated operation bindings require catalog revalidation".to_owned(),
            ));
        }
        self.register_disclosed(descriptor, disclosure_schema)
    }

    /// Registers a generated GraphQL resolver after exact catalog and host
    /// domain revalidation.
    ///
    /// The contract must have been created with
    /// [`crate::GraphqlOperationContract::with_generated_operation`]. This method
    /// re-resolves the current exposed catalog coordinate, verifies the
    /// catalog and operation fingerprints, proves that the server-authored
    /// document contains only that root field, and asks the host to classify
    /// the metadata as an application operation. Registration and metadata
    /// discovery still do not enable the tool or authorize resolver access.
    ///
    /// # Errors
    ///
    /// Returns a safe configuration error for a stale/hidden/ambiguous
    /// generated resolver, document or operation-kind drift, a denied host
    /// classification, subscriptions, mapped transient arguments, or other
    /// disclosure or catalog validation failures.
    pub fn register_generated_with_disclosure(
        &mut self,
        finished_sdl: &str,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError> {
        validate_graphql_tool_against_finished_schema(&descriptor, finished_sdl)?;
        self.register_validated_generated(
            descriptor,
            disclosure_schema,
            operation_catalog,
            operation_policy,
        )
    }

    fn register_validated_generated(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError> {
        let contract = descriptor.graphql_contract.as_ref().ok_or_else(|| {
            AiError::InvalidConfiguration(
                "generated tools require an exact GraphQL operation contract".to_owned(),
            )
        })?;
        let operation = contract
            .resolve_generated_operation(operation_catalog, &descriptor.document)
            .map_err(|_| {
                AiError::InvalidConfiguration(
                    "generated GraphQL operation contract is stale".to_owned(),
                )
            })?;
        let kind_matches = matches!(
            (descriptor.operation_kind, operation.kind()),
            (AiToolOperationKind::Query, GraphqlOperationKind::Query)
                | (
                    AiToolOperationKind::Mutation,
                    GraphqlOperationKind::Mutation
                )
        );
        if descriptor.operation_domain != AiToolOperationDomain::Application
            || !kind_matches
            || !operation_policy.is_application_operation(operation)
        {
            return Err(AiError::InvalidConfiguration(
                "generated resolver is not an admitted application operation".to_owned(),
            ));
        }
        self.register_disclosed(descriptor, disclosure_schema)
    }

    fn register_disclosed(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: AiDisclosureSchema,
    ) -> Result<(), AiError> {
        if descriptor.operation_kind == AiToolOperationKind::Internal {
            return Err(AiError::InvalidConfiguration(
                "internal tools do not accept GraphQL disclosure schemas".to_owned(),
            ));
        }
        let contract = descriptor.graphql_contract.as_ref().ok_or_else(|| {
            AiError::InvalidConfiguration(
                "application tools require an exact GraphQL operation contract".to_owned(),
            )
        })?;
        if !document_has_exact_operation(
            &descriptor.document,
            descriptor.operation_kind,
            &contract.operation_name,
        ) {
            return Err(AiError::InvalidConfiguration(
                "tool document must contain exactly one operation of the declared kind and name"
                    .to_owned(),
            ));
        }
        disclosure_schema.validate()?;
        if contract.disclosure_schema_fingerprint != disclosure_schema.fingerprint()
            || contract.operation_name.trim().is_empty()
            || descriptor.result_projection.trim().is_empty()
            || disclosure_schema
                .maximum_graphql_record_count()
                .is_none_or(|records| records > u64::from(descriptor.maximum_result_records))
        {
            return Err(AiError::InvalidConfiguration(
                "tool disclosure or projection contract is stale".to_owned(),
            ));
        }
        self.register_validated(descriptor, Some(disclosure_schema))
    }

    fn register_validated(
        &mut self,
        descriptor: AiToolDescriptor,
        disclosure_schema: Option<AiDisclosureSchema>,
    ) -> Result<(), AiError> {
        if let Some(disclosure) = disclosure_schema.as_ref() {
            disclosure.validate()?;
        }
        if let Some(media) = &descriptor.result_media {
            let disclosure = disclosure_schema.as_ref().ok_or(AiError::Forbidden)?;
            media.validate_disclosure(disclosure.root())?;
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

    /// Returns a descriptor by ID. This is discovery, not authorization.
    pub fn descriptor(&self, id: &AiToolId) -> Option<&AiToolDescriptor> {
        self.tools.get(id).map(|tool| &tool.descriptor)
    }

    /// Returns the static disclosure schema for a registered GraphQL tool.
    pub fn disclosure_schema(&self, id: &AiToolId) -> Option<&AiDisclosureSchema> {
        self.tools
            .get(id)
            .and_then(|tool| tool.disclosure_schema.as_ref())
    }

    /// Returns all registered descriptors.
    pub fn descriptors(&self) -> impl Iterator<Item = &AiToolDescriptor> {
        self.tools.values().map(|tool| &tool.descriptor)
    }

    pub(crate) fn validate_typed_target_bindings(
        &self,
        targets: &crate::GraphqlExecutionTargetRegistry,
    ) -> Result<(), AiError> {
        let bindings = self
            .query_capabilities()
            .map(|capability| {
                (
                    capability.id(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                )
            })
            .chain(self.mutation_capabilities().map(|capability| {
                (
                    capability.id(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                )
            }))
            .chain(self.subscription_capabilities().map(|capability| {
                (
                    capability.id(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                )
            }));
        for (id, target, fingerprint) in bindings {
            if !targets.matches_schema(target, fingerprint) {
                return Err(AiError::InvalidConfiguration(format!(
                    "GraphQL capability {} schema binding does not match its active target",
                    id.as_str()
                )));
            }
        }
        Ok(())
    }

    pub(crate) fn validate_offered_tool_binding(
        &self,
        definition: &ModelToolDefinition,
        targets: &crate::GraphqlExecutionTargetRegistry,
    ) -> Result<(), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let (fingerprint, target, schema, description, parameters) =
            if let Some(descriptor) = self.descriptor(&id) {
                let contract = descriptor
                    .graphql_contract
                    .as_ref()
                    .ok_or(AiError::Forbidden)?;
                (
                    descriptor.fingerprint.as_str(),
                    &contract.target_id,
                    contract.schema_fingerprint.as_str(),
                    descriptor.description.as_str(),
                    &descriptor.argument_schema,
                )
            } else if let Some(capability) = self.query_capabilities.get(&id) {
                (
                    capability.fingerprint(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                    capability.description(),
                    capability.compact_argument_schema(),
                )
            } else if let Some(capability) = self.mutation_capability(&id) {
                (
                    capability.fingerprint(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                    capability.description(),
                    capability.compact_argument_schema(),
                )
            } else if let Some(capability) = self.subscription_capability(&id) {
                (
                    capability.fingerprint(),
                    capability.target_id(),
                    capability.finished_schema_fingerprint(),
                    capability.description(),
                    capability.compact_argument_schema(),
                )
            } else {
                return if crate::AiCapabilityBrokerOperation::from_tool_id(&id).is_some()
                    && crate::capability_delivery::is_broker_surface_definition(definition)
                {
                    Ok(())
                } else {
                    Err(AiError::Forbidden)
                };
            };
        if definition.fingerprint != fingerprint
            || definition.description != description
            || definition.parameters != *parameters
            || !targets.matches_schema(target, schema)
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    /// Returns all automatic query capabilities ordered by stable ID.
    ///
    /// This is discovery only and does not imply current authority.
    pub fn query_capabilities(&self) -> impl Iterator<Item = &AiGraphqlQueryCapability> {
        self.query_capabilities.values()
    }

    /// Returns classified mutation capabilities ordered by stable ID.
    ///
    /// This is discovery only and grants neither authority nor approval.
    pub fn mutation_capabilities(&self) -> impl Iterator<Item = &AiGraphqlMutationCapability> {
        self.mutation_capabilities.values()
    }

    /// Returns one exact classified mutation capability for revalidation.
    ///
    /// This remains discovery metadata and does not grant execution authority.
    pub fn mutation_capability(&self, id: &AiToolId) -> Option<&AiGraphqlMutationCapability> {
        self.mutation_capabilities.get(id)
    }

    /// Returns all registered replayable subscription capabilities in stable
    /// ID order. Discovery grants no source or user authority.
    pub fn subscription_capabilities(
        &self,
    ) -> impl Iterator<Item = &AiGraphqlSubscriptionCapability> {
        self.subscription_capabilities.values()
    }

    /// Returns one exact replayable subscription capability for
    /// revalidation.
    ///
    /// This remains discovery metadata and does not grant source, user or
    /// execution authority.
    pub fn subscription_capability(
        &self,
        id: &AiToolId,
    ) -> Option<&AiGraphqlSubscriptionCapability> {
        self.subscription_capabilities.get(id)
    }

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

    pub(crate) fn validate_execution_request(
        &self,
        id: &AiToolId,
        request: &ToolGraphqlRequest,
        maximum_maturity: ToolMaturity,
    ) -> Result<(&AiToolDescriptor, &AiDisclosureSchema), AiError> {
        let registered = self.tools.get(id).ok_or(AiError::Forbidden)?;
        let descriptor = &registered.descriptor;
        let disclosure = registered
            .disclosure_schema
            .as_ref()
            .ok_or(AiError::Forbidden)?;
        if descriptor.maturity > maximum_maturity
            || descriptor.operation_kind == AiToolOperationKind::Internal
            || descriptor.document != request.document
            || descriptor.graphql_contract.as_ref() != Some(&request.contract)
            || request.operation_name != request.contract.operation_name
            || descriptor.result_projection != request.contract.result_projection_fingerprint
            || disclosure.validate().is_err()
            || disclosure.fingerprint() != request.contract.disclosure_schema_fingerprint
        {
            return Err(AiError::Forbidden);
        }
        if !registered.argument_validator.is_valid(&request.variables) {
            return Err(AiError::InvalidInput(
                "tool arguments do not match the registered schema".to_owned(),
            ));
        }
        Ok((descriptor, disclosure))
    }

    pub(crate) fn validate_read_only_model_definition(
        &self,
        definition: &ModelToolDefinition,
        policy: &AiToolPolicySet,
    ) -> Result<(), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let descriptor = self.descriptor(&id).ok_or(AiError::Forbidden)?;
        if !policy.allows(descriptor)
            || descriptor.operation_kind != AiToolOperationKind::Query
            || descriptor.operation_domain != AiToolOperationDomain::Application
            || descriptor.maturity != ToolMaturity::ReadOnly
            || descriptor.risk != AiToolRisk::ReadOnly
            || descriptor.approval != AiApprovalRule::None
            || !descriptor.idempotent
            || definition.fingerprint != descriptor.fingerprint
            || definition.description != descriptor.description
            || definition.parameters != descriptor.argument_schema
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    pub(crate) fn validate_generated_query_model_definition(
        &self,
        definition: &ModelToolDefinition,
        targets: &AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<(), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let capability = self.query_capabilities.get(&id).ok_or(AiError::Forbidden)?;
        if !targets.allows_query_capability(capability)
            || definition.fingerprint != capability.fingerprint()
            || definition.description != capability.description()
            || definition.parameters != *capability.compact_argument_schema()
            || !definition.strict
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
    }

    pub(crate) fn validate_classified_model_definition(
        &self,
        definition: &ModelToolDefinition,
        static_policy: &AiToolPolicySet,
        generated_targets: &AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<(ToolMaturity, AiApprovalRule), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let registered_kinds = usize::from(self.tools.contains_key(&id))
            + usize::from(self.query_capabilities.contains_key(&id))
            + usize::from(self.mutation_capabilities.contains_key(&id))
            + usize::from(self.subscription_capabilities.contains_key(&id));
        if registered_kinds != 1 {
            return Err(AiError::Forbidden);
        }
        if let Some(descriptor) = self.descriptor(&id) {
            if crate::runtime::is_automatic_application_mutation(descriptor) {
                if !static_policy.allows(descriptor)
                    || definition.fingerprint != descriptor.fingerprint
                    || definition.description != descriptor.description
                    || definition.parameters != descriptor.argument_schema
                    || !definition.strict
                {
                    return Err(AiError::Forbidden);
                }
            } else {
                self.validate_supervised_model_definition(definition, static_policy)?;
            }
            return Ok((descriptor.maturity, descriptor.approval));
        }
        if self.query_capabilities.contains_key(&id) {
            self.validate_generated_query_model_definition(definition, generated_targets)?;
            return Ok((ToolMaturity::ReadOnly, AiApprovalRule::None));
        }
        match self.validate_generated_mutation_model_definition(definition, generated_targets)? {
            AiMutationExecutionPolicy::Automatic => {
                Ok((ToolMaturity::AutonomousWrite, AiApprovalRule::None))
            }
            AiMutationExecutionPolicy::ApprovalRequired => {
                Ok((ToolMaturity::SupervisedWrite, AiApprovalRule::OneShot))
            }
            AiMutationExecutionPolicy::Prohibited => Err(AiError::Forbidden),
        }
    }

    pub(crate) fn validate_read_capability_model_definition(
        &self,
        definition: &ModelToolDefinition,
        static_policy: &AiToolPolicySet,
        generated_targets: &AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<(), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let registered_kinds = usize::from(self.tools.contains_key(&id))
            + usize::from(self.query_capabilities.contains_key(&id))
            + usize::from(self.mutation_capabilities.contains_key(&id))
            + usize::from(self.subscription_capabilities.contains_key(&id));
        if registered_kinds != 1 {
            return Err(AiError::Forbidden);
        }
        if self.tools.contains_key(&id) {
            return self.validate_read_only_model_definition(definition, static_policy);
        }
        if self.query_capabilities.contains_key(&id) {
            return self.validate_generated_query_model_definition(definition, generated_targets);
        }
        Err(AiError::Forbidden)
    }

    pub(crate) fn validate_generated_mutation_model_definition(
        &self,
        definition: &ModelToolDefinition,
        targets: &AiGeneratedGraphqlTargetPolicySet,
    ) -> Result<AiMutationExecutionPolicy, AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let capability = self
            .mutation_capabilities
            .get(&id)
            .ok_or(AiError::Forbidden)?;
        if !targets.allows_mutation_capability(capability)
            || definition.fingerprint != capability.fingerprint()
            || definition.description != capability.description()
            || definition.parameters != *capability.compact_argument_schema()
            || !definition.strict
        {
            return Err(AiError::Forbidden);
        }
        Ok(capability.execution_policy())
    }

    pub(crate) fn validate_supervised_model_definition(
        &self,
        definition: &ModelToolDefinition,
        policy: &AiToolPolicySet,
    ) -> Result<(), AiError> {
        let id = AiToolId::parse(definition.tool_id.clone())?;
        let descriptor = self.descriptor(&id).ok_or(AiError::Forbidden)?;
        let safe_read = descriptor.operation_kind == AiToolOperationKind::Query
            && descriptor.operation_domain == AiToolOperationDomain::Application
            && descriptor.maturity == ToolMaturity::ReadOnly
            && descriptor.risk == AiToolRisk::ReadOnly
            && descriptor.approval == AiApprovalRule::None
            && descriptor.idempotent;
        let supervised_write = descriptor.operation_kind == AiToolOperationKind::Mutation
            && descriptor.operation_domain == AiToolOperationDomain::Application
            && descriptor.maturity == ToolMaturity::SupervisedWrite
            && matches!(
                descriptor.risk,
                AiToolRisk::LowRiskWrite | AiToolRisk::NonIdempotentWrite | AiToolRisk::HighImpact
            )
            && descriptor.approval == AiApprovalRule::OneShot;
        if !policy.allows(descriptor)
            || !(safe_read || supervised_write)
            || definition.fingerprint != descriptor.fingerprint
            || definition.description != descriptor.description
            || definition.parameters != descriptor.argument_schema
        {
            return Err(AiError::Forbidden);
        }
        Ok(())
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
            "arguments" | "selections" | "relationshipArguments" | "relationshipMaximumItems" | "maximumItems"
        )
    }) || !matches!(plan.get("selections"), Some(Value::Array(items)) if items.is_empty())
        || !["relationshipArguments", "relationshipMaximumItems"].iter().all(|name| {
            matches!(plan.get(*name), Some(Value::Object(options)) if options.is_empty())
        })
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

impl AiGraphqlToolManifestCatalog for AiToolCatalog {
    fn register_generated_manifest_entry(
        &mut self,
        validated: AiValidatedGraphqlToolManifestEntry<'_>,
        operation_catalog: &GraphqlOperationCatalog,
        operation_policy: &dyn AiGeneratedGraphqlOperationPolicy,
    ) -> Result<(), AiError> {
        let entry = validated.entry();
        self.register_validated_generated(
            entry.descriptor.clone(),
            entry.disclosure_schema.clone(),
            operation_catalog,
            operation_policy,
        )
    }

    fn register_custom_manifest_entry(
        &mut self,
        validated: AiValidatedGraphqlToolManifestEntry<'_>,
    ) -> Result<(), AiError> {
        let entry = validated.entry();
        self.register_validated_custom(entry.descriptor.clone(), entry.disclosure_schema.clone())
    }

    fn register_aggregated_manifest_entry(
        &mut self,
        validated: AiValidatedGraphqlToolManifestEntry<'_>,
    ) -> Result<(), AiError> {
        let entry = validated.entry();
        self.register_disclosed(entry.descriptor.clone(), entry.disclosure_schema.clone())
    }
}

/// Persisted policy binding for one exact descriptor fingerprint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiToolPolicyBinding {
    /// Stable tool ID.
    pub tool_id: AiToolId,
    /// Reviewed descriptor fingerprint.
    pub fingerprint: String,
    /// Explicit enablement.
    pub enabled: bool,
}

/// Current host authorization outcome for one exact registered tool request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiToolAuthorizationDecision {
    allowed: bool,
    #[serde(default)]
    one_shot_required: bool,
    #[serde(default)]
    authentication_required: bool,
    /// Stable non-sensitive reason code for audit and diagnostics.
    pub reason_code: String,
    /// Current host policy version used for the decision.
    pub policy_version: String,
    /// Current safe authorization-state digest used by approval workflows.
    pub authorization_state_digest: String,
}

impl AiToolAuthorizationDecision {
    /// Creates an allowed current-principal decision.
    pub fn allow(
        reason_code: impl Into<String>,
        policy_version: impl Into<String>,
        authorization_state_digest: impl Into<String>,
    ) -> Self {
        Self {
            allowed: true,
            one_shot_required: false,
            authentication_required: false,
            reason_code: reason_code.into(),
            policy_version: policy_version.into(),
            authorization_state_digest: authorization_state_digest.into(),
        }
    }

    /// Creates a denied current-principal decision.
    pub fn deny(reason_code: impl Into<String>, policy_version: impl Into<String>) -> Self {
        Self {
            allowed: false,
            one_shot_required: false,
            authentication_required: false,
            reason_code: reason_code.into(),
            policy_version: policy_version.into(),
            authorization_state_digest: String::new(),
        }
    }

    /// Returns whether current host policy allowed this exact request.
    pub const fn is_allowed(&self) -> bool {
        self.allowed
    }

    /// Denies this request until current authentication or assurance is renewed.
    /// This is a trusted host policy distinction, not proof that earlier
    /// application work under a reused idempotency key does not exist.
    pub fn require_authentication(
        reason_code: impl Into<String>,
        policy_version: impl Into<String>,
    ) -> Self {
        Self {
            authentication_required: true,
            ..Self::deny(reason_code, policy_version)
        }
    }

    pub(crate) const fn authentication_required(&self) -> bool {
        !self.allowed && self.authentication_required
    }

    /// Allows the exact current-principal request only after one-shot approval.
    ///
    /// This can tighten an explicitly enabled automatic mutation based on its
    /// validated variables. It never changes the registered descriptor, grants
    /// approval, or replaces ordinary resolver authorization. Automatic execution
    /// refuses this decision; approved execution rehydrates and checks it again.
    pub fn require_one_shot(
        reason_code: impl Into<String>,
        policy_version: impl Into<String>,
        authorization_state_digest: impl Into<String>,
    ) -> Self {
        Self {
            allowed: true,
            one_shot_required: true,
            authentication_required: false,
            reason_code: reason_code.into(),
            policy_version: policy_version.into(),
            authorization_state_digest: authorization_state_digest.into(),
        }
    }

    /// Additional approval required by this exact current host decision.
    ///
    /// The immutable descriptor's approval requirement still applies; a denied
    /// decision remains denied regardless of this value.
    pub const fn approval_requirement(&self) -> AiApprovalRule {
        if self.one_shot_required {
            AiApprovalRule::OneShot
        } else {
            AiApprovalRule::None
        }
    }

    pub(crate) fn is_complete_allow(&self) -> bool {
        self.allowed
            && !self.reason_code.trim().is_empty()
            && !self.policy_version.trim().is_empty()
            && !self.authorization_state_digest.trim().is_empty()
    }
}

/// Fresh, principal-aware host policy for registered application tool calls.
///
/// This is evaluated after principal rehydration for every execution. The
/// ordinary resolver authorization path still runs afterward and remains
/// authoritative.
#[async_trait]
pub trait AiToolAuthorizationPolicy: Send + Sync {
    /// Authorizes one validated, server-authored invocation with its audit context.
    ///
    /// Hosts can use the run identifier to resolve current, owner-authorized
    /// session policy through the runtime's public services. Request metadata is
    /// correlation, not a session grant, approval or proof of resolver authority;
    /// never trust a provider-supplied session ID or authorization flag. The bridge
    /// rehydrates the principal and validates the operation contract first, and
    /// invokes this hook again when reauthorizing an approved execution.
    ///
    /// The default preserves existing implementations by calling
    /// [`Self::authorize`] with the exact request scope and variables.
    async fn authorize_request(
        &self,
        principal: &ResolvedPrincipal,
        descriptor: &AiToolDescriptor,
        request: &crate::ToolGraphqlRequest,
    ) -> AiToolAuthorizationDecision {
        self.authorize(
            principal,
            &request.invocation.scope,
            descriptor,
            &request.variables,
        )
        .await
    }

    /// Authorizes the exact registered descriptor, scope, and validated
    /// variables using the freshly resolved principal.
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        scope: &AiScope,
        descriptor: &AiToolDescriptor,
        variables: &serde_json::Value,
    ) -> AiToolAuthorizationDecision;
}

/// Fail-closed tool policy suitable as an explicit disabled implementation.
#[derive(Clone, Copy, Debug, Default)]
pub struct DenyAllAiToolAuthorizationPolicy;

#[async_trait]
impl AiToolAuthorizationPolicy for DenyAllAiToolAuthorizationPolicy {
    async fn authorize(
        &self,
        _principal: &ResolvedPrincipal,
        _scope: &AiScope,
        _descriptor: &AiToolDescriptor,
        _variables: &serde_json::Value,
    ) -> AiToolAuthorizationDecision {
        AiToolAuthorizationDecision::deny("default_deny", "deny-all")
    }
}

#[async_trait]
impl AiToolAuthorizationPolicy for AiGeneratedGraphqlAuthorizationPolicy {
    async fn authorize(
        &self,
        principal: &ResolvedPrincipal,
        scope: &AiScope,
        descriptor: &AiToolDescriptor,
        variables: &serde_json::Value,
    ) -> AiToolAuthorizationDecision {
        if descriptor
            .graphql_contract
            .as_ref()
            .is_some_and(|contract| contract.semantic_operation().is_some())
        {
            if !self.targets.allows_generated_descriptor(descriptor) {
                return AiToolAuthorizationDecision::deny(
                    "generated_graphql_target_denied",
                    format!("generated-graphql-v1:{}", self.targets.fingerprint()),
                );
            }
            let policy_version = format!("generated-graphql-v1:{}", self.targets.fingerprint());
            let state = serde_json::json!({
                "policy": policy_version,
                "principal": principal.reference(),
                "scope": scope,
                "tool": descriptor.fingerprint,
                "variables": canonical_json_digest(variables),
            });
            let state_digest = serde_json::to_vec(&state)
                .map(|encoded| hex::encode(Sha256::digest(encoded)))
                .unwrap_or_default();
            if state_digest.is_empty() {
                return AiToolAuthorizationDecision::deny(
                    "generated_graphql_state_invalid",
                    policy_version,
                );
            }
            return AiToolAuthorizationDecision::allow(
                "generated_graphql_exact_target",
                policy_version,
                state_digest,
            );
        }
        self.static_tools
            .authorize(principal, scope, descriptor, variables)
            .await
    }
}

pub(crate) fn canonical_json_digest(value: &serde_json::Value) -> String {
    // One implementation, owned by the operation catalogue: approval bindings
    // and receiver-purpose claims hash the same arguments and must agree.
    crate::canonical_json_hash(value)
}

/// Scope tool policy. Absence always means disabled.
#[derive(Clone, Debug)]
pub struct AiToolPolicySet {
    maximum_maturity: ToolMaturity,
    bindings: BTreeMap<AiToolId, AiToolPolicyBinding>,
}

impl AiToolPolicySet {
    /// Creates an empty, default-deny policy with a deployment/scope maturity
    /// ceiling.
    pub fn new(maximum_maturity: ToolMaturity) -> Self {
        Self {
            maximum_maturity,
            bindings: BTreeMap::new(),
        }
    }

    /// Adds/replaces an explicit policy binding.
    pub fn bind(&mut self, binding: AiToolPolicyBinding) {
        self.bindings.insert(binding.tool_id.clone(), binding);
    }

    /// Returns whether the exact current descriptor is enabled within the
    /// maturity ceiling.
    pub fn allows(&self, descriptor: &AiToolDescriptor) -> bool {
        descriptor.maturity <= self.maximum_maturity
            && self.bindings.get(&descriptor.id).is_some_and(|binding| {
                binding.enabled && binding.fingerprint == descriptor.fingerprint
            })
    }
}

#[cfg(test)]
mod tests {
    use agql_auth::{
        AccessTokenMetadata, AuthPrincipal, AuthUser, ResolvedPrincipal, SessionContext,
    };
    use serde_json::json;
    use time::OffsetDateTime;
    use uuid::Uuid;

    use super::*;

    /// Approval bindings hash arguments with [`canonical_json_digest`], and
    /// receiver-purpose claims hash the same arguments with the operation
    /// catalogue's `canonical_json_hash`. The two must stay byte-identical or
    /// an approved call stops matching its claim.
    #[test]
    fn canonical_digest_matches_the_tool_profiles_canonical_hash() {
        let values = [
            serde_json::json!(null),
            serde_json::json!({}),
            serde_json::json!([]),
            serde_json::json!("plain"),
            serde_json::json!({"b": 2, "a": 1}),
            serde_json::json!({"z": {"y": [3, {"b": null, "a": true}], "x": "\u{e9}\u{1F600}"}}),
            serde_json::json!({"float": 1.5, "negative": -7, "large": 18_446_744_073_709_551_615_u64}),
            serde_json::json!({"": "", "a\"b": "line\nbreak", "A": 1, "a": 2}),
            serde_json::json!([{"k": [[], {}]}, [1, [2, [3]]]]),
        ];
        for value in values {
            assert_eq!(
                canonical_json_digest(&value),
                graphql_orm_ai_tool_profiles::canonical_json_hash(&value),
                "canonical JSON diverged for {value}"
            );
        }
        assert_eq!(
            canonical_json_digest(&serde_json::json!({"b": [1, {"d": 4, "c": 3}], "a": 1})),
            canonical_json_digest(&serde_json::json!({"a": 1, "b": [1, {"c": 3, "d": 4}]})),
        );
        for (left, right) in [
            (
                r#"{"z":{"é":"😀","n":[1.5,0.0]},"a":true}"#,
                r#"{"a":true,"z":{"n":[15e-1,0e0],"\u00e9":"\ud83d\ude00"}}"#,
            ),
            (
                r#"[{"z":18446744073709551615,"a":[[1],-0.0]}]"#,
                r#"[{"a":[[1],-0e0],"z":18446744073709551615}]"#,
            ),
        ] {
            let left = serde_json::from_str(left).unwrap();
            let right = serde_json::from_str(right).unwrap();
            assert_eq!(
                canonical_json_digest(&left),
                graphql_orm_ai_tool_profiles::canonical_json_hash(&right),
            );
        }
        // Integer and float representations remain distinct in the approval digest.
        for (json, encoded) in [("1", "1"), ("1.0", "1.0"), ("-0.0", "-0.0")] {
            use sha2::Digest;
            let value = serde_json::from_str(json).unwrap();
            let expected = hex::encode(sha2::Sha256::digest(encoded.as_bytes()));
            assert_eq!(canonical_json_digest(&value), expected);
            assert_eq!(
                graphql_orm_ai_tool_profiles::canonical_json_hash(&value),
                expected
            );
        }
        // Compact encoding with no added whitespace.
        assert_eq!(canonical_json_digest(&serde_json::json!({})), {
            use sha2::Digest;
            hex::encode(sha2::Sha256::digest(b"{}"))
        });
    }

    #[test]
    fn catalog_retains_its_unwind_traits() {
        fn assert_unwind_safe<T: std::panic::UnwindSafe + std::panic::RefUnwindSafe>() {}
        assert_unwind_safe::<AiToolCatalog>();
    }

    use crate::GraphqlOperationContract;

    const SCHEMA_FINGERPRINT: &str =
        "1111111111111111111111111111111111111111111111111111111111111111";
    const CATALOG_FINGERPRINT: &str =
        "2222222222222222222222222222222222222222222222222222222222222222";

    fn generated_query_descriptor(field: &str) -> AiToolDescriptor {
        let target = GraphqlExecutionTargetId::parse("inventory.graphql")
            .expect("test target should validate");
        let document = format!("query {field} {{ {field} }}");
        let contract = GraphqlOperationContract::new(
            target,
            SCHEMA_FINGERPRINT,
            field,
            &document,
            "projection-v1",
            "disclosure-v1",
        )
        .expect("test contract should validate");
        let mut value = serde_json::to_value(contract).expect("test contract should serialize");
        value["semantic_operation"] = json!({
            "fingerprint_algorithm": "graphql-orm-semantic-canonical-json-sha256-v2",
            "catalog_fingerprint": CATALOG_FINGERPRINT,
            "operation_fingerprint": "3333333333333333333333333333333333333333333333333333333333333333",
            "kind": "query",
            "field_name": field,
        });
        let contract = serde_json::from_value(value).expect("semantic contract should decode");
        AiToolDescriptor::new(
            format!("inventory.query.{}", field.to_ascii_lowercase()),
            format!("Read {field}."),
            AiToolOperationKind::Query,
            document,
            json!({
                "$schema": JSON_SCHEMA_2020_12,
                "type": "object",
                "additionalProperties": false,
            }),
        )
        .expect("test descriptor should validate")
        .with_graphql_contract(contract)
        .with_result_projection(field)
    }

    fn principal() -> ResolvedPrincipal {
        let principal = AuthPrincipal::from(
            AuthUser::new("generated-query-user".to_owned(), Uuid::new_v4())
                .with_session(SessionContext::default())
                .with_token_claims(AccessTokenMetadata {
                    expires_at: Some(
                        time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap(),
                    ),
                    tenant_id: Some("generated-query-tenant".to_owned()),
                    ..AccessTokenMetadata::default()
                }),
        );
        ResolvedPrincipal::new(principal.reference(), principal, OffsetDateTime::now_utc())
            .expect("test principal should resolve")
    }

    fn target_policy(schema: &str, catalog: &str) -> AiGeneratedGraphqlTargetPolicySet {
        let mut policy = AiGeneratedGraphqlTargetPolicySet::new();
        policy
            .bind(
                AiGeneratedGraphqlTargetPolicyBinding::new(
                    GraphqlExecutionTargetId::parse("inventory.graphql")
                        .expect("test target should validate"),
                    schema,
                    catalog,
                )
                .expect("test target binding should validate")
                .allow_queries(),
            )
            .expect("test target should bind once");
        policy
    }

    #[tokio::test]
    async fn one_exact_target_policy_admits_new_query_roots_without_tool_ids() {
        let policy = AiGeneratedGraphqlAuthorizationPolicy::generated_only(target_policy(
            SCHEMA_FINGERPRINT,
            CATALOG_FINGERPRINT,
        ));
        let principal = principal();
        let scope =
            AiScope::new("tenant", "generated-query").with_tenant_id("generated-query-tenant");

        for descriptor in [
            generated_query_descriptor("ReadInventory"),
            generated_query_descriptor("ReadNewPublicRoot"),
        ] {
            let decision = policy
                .authorize(&principal, &scope, &descriptor, &json!({}))
                .await;
            assert!(decision.is_allowed());
            assert!(decision.is_complete_allow());
        }
    }

    #[tokio::test]
    async fn registration_alone_and_stale_target_contracts_remain_denied() {
        let descriptor = generated_query_descriptor("ReadInventory");
        let principal = principal();
        let scope =
            AiScope::new("tenant", "generated-query").with_tenant_id("generated-query-tenant");
        let unbound = AiGeneratedGraphqlAuthorizationPolicy::generated_only(
            AiGeneratedGraphqlTargetPolicySet::new(),
        );
        assert!(
            !unbound
                .authorize(&principal, &scope, &descriptor, &json!({}))
                .await
                .is_allowed()
        );
        let stale = AiGeneratedGraphqlAuthorizationPolicy::generated_only(target_policy(
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            CATALOG_FINGERPRINT,
        ));
        assert!(
            !stale
                .authorize(&principal, &scope, &descriptor, &json!({}))
                .await
                .is_allowed()
        );
        let stale = AiGeneratedGraphqlAuthorizationPolicy::generated_only(target_policy(
            SCHEMA_FINGERPRINT,
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
        ));
        assert!(
            !stale
                .authorize(&principal, &scope, &descriptor, &json!({}))
                .await
                .is_allowed()
        );
    }

    #[test]
    fn registration_and_execution_refuse_tampered_disclosure_schema() {
        const FINISHED_SDL: &str = r#"
            type Query {
                records: [Record!]!
            }
            type Record {
                id: ID!
                secret: String!
            }
        "#;
        let schema_fingerprint =
            graphql_orm_ai_tool_profiles::finished_schema_fingerprint(FINISHED_SDL);
        let exportable = crate::AiDisclosureRule::exportable(crate::DataClassification::Internal);
        let never_export = crate::AiDisclosureRule::never_export(crate::DataClassification::Secret);
        let valid_disclosure = AiDisclosureSchema::new(
            "records-v1",
            crate::AiDisclosureShape::object(
                exportable,
                [(
                    "records".to_owned(),
                    crate::AiDisclosureShape::object(
                        exportable,
                        [
                            (
                                "id".to_owned(),
                                crate::AiDisclosureShape::scalar(exportable),
                            ),
                            (
                                "secret".to_owned(),
                                crate::AiDisclosureShape::scalar(never_export),
                            ),
                        ],
                    ),
                )],
            ),
        )
        .expect("valid disclosure");

        let document = "query ReadRecord { records { id } }";
        let contract = GraphqlOperationContract::new(
            GraphqlExecutionTargetId::parse("inventory.graphql").expect("target"),
            &schema_fingerprint,
            "ReadRecord",
            document,
            "projection-v1",
            valid_disclosure.fingerprint().to_owned(),
        )
        .expect("contract");
        let descriptor = AiToolDescriptor::new(
            "records.read",
            "Read record id",
            AiToolOperationKind::Query,
            document,
            json!({
                "$schema": JSON_SCHEMA_2020_12,
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }),
        )
        .expect("descriptor")
        .with_result_projection("projection-v1")
        .with_graphql_contract(contract.clone())
        .with_output_limits(4096, 10)
        .with_maximum_classification(crate::DataClassification::Internal)
        .with_maturity(ToolMaturity::ReadOnly)
        .with_risk(AiToolRisk::ReadOnly, AiApprovalRule::None)
        .with_idempotent(true);

        // 1. Tampered serialized schema cannot even be deserialized.
        let mut tampered_json = serde_json::to_value(&valid_disclosure).expect("serialize");
        tampered_json["root"]["fields"]["records"]["fields"]["secret"] = json!({
            "shape": "scalar",
            "rule": { "classification": "internal", "disposition": "exportable" }
        });
        assert!(
            serde_json::from_value::<crate::AiDisclosureSchema>(tampered_json).is_err(),
            "tampered disclosure schema JSON must fail deserialization"
        );

        // 2. Registration boundary: mismatched disclosure schema is refused.
        let alternate_disclosure = crate::AiDisclosureSchema::new(
            "records-v2",
            crate::AiDisclosureShape::object(
                exportable,
                [(
                    "records".to_owned(),
                    crate::AiDisclosureShape::object(
                        exportable,
                        [
                            (
                                "id".to_owned(),
                                crate::AiDisclosureShape::scalar(exportable),
                            ),
                            (
                                "secret".to_owned(),
                                crate::AiDisclosureShape::scalar(exportable),
                            ),
                        ],
                    ),
                )],
            ),
        )
        .expect("valid alternate disclosure");
        assert_ne!(
            alternate_disclosure.fingerprint(),
            contract.disclosure_schema_fingerprint
        );
        let mut catalog = AiToolCatalog::new();
        assert!(
            matches!(
                catalog.register_with_disclosure(
                    FINISHED_SDL,
                    descriptor.clone(),
                    alternate_disclosure.clone(),
                ),
                Err(AiError::InvalidConfiguration(_))
            ),
            "register_with_disclosure must refuse a mismatched disclosure schema"
        );

        // 3. Execution boundary: replacing a registered tool's disclosure schema
        // with one whose fingerprint does not match the contract is refused.
        catalog
            .register_with_disclosure(FINISHED_SDL, descriptor.clone(), valid_disclosure)
            .expect("valid disclosure registers");
        let tool_id = descriptor.id.clone();
        if let Some(registered) = catalog.tools.get_mut(&tool_id) {
            registered.disclosure_schema = Some(alternate_disclosure);
        }
        let request = ToolGraphqlRequest {
            document: document.to_owned(),
            operation_name: "ReadRecord".to_owned(),
            variables: json!({}),
            contract,
            invocation: crate::GraphqlInvocationContext {
                run_id: crate::AiRunId::new(),
                tool_call_id: crate::AiToolCallId::new(),
                scope: AiScope::new("tenant", "disclosure-test"),
                correlation_id: "corr-1".to_owned(),
                causation_id: "cause-1".to_owned(),
                delegation_reference: None,
                idempotency_key: None,
            },
        };
        assert!(
            matches!(
                catalog.validate_execution_request(&tool_id, &request, ToolMaturity::ReadOnly),
                Err(AiError::Forbidden)
            ),
            "validate_execution_request must refuse a tampered disclosure schema"
        );
    }
}
