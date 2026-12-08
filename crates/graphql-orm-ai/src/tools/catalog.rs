use std::collections::BTreeMap;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use crate::{
    AiDisclosureSchema, AiGraphqlMutationCapability, AiGraphqlQueryCapability,
    AiGraphqlSubscriptionCapability, AiToolDescriptor, AiToolId,
};

/// Registered tool catalog. Registration does not enable tools.
#[derive(Clone, Debug, Default)]
pub struct AiToolCatalog {
    pub(super) tools: BTreeMap<AiToolId, RegisteredAiTool>,
    pub(super) query_capabilities: BTreeMap<AiToolId, AiGraphqlQueryCapability>,
    pub(super) mutation_capabilities: BTreeMap<AiToolId, AiGraphqlMutationCapability>,
    pub(super) subscription_capabilities: BTreeMap<AiToolId, AiGraphqlSubscriptionCapability>,
}

#[derive(Clone, Debug)]
pub(super) struct RegisteredAiTool {
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_schema: Option<AiDisclosureSchema>,
    // The built-in validator has no host callbacks and leaves the
    // registered descriptor immutable. Preserve the catalog's unwind traits.
    pub(super) argument_validator: Arc<AssertUnwindSafe<jsonschema::Validator>>,
}

impl AiToolCatalog {
    /// Creates an empty catalog.
    pub fn new() -> Self {
        Self::default()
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
}
