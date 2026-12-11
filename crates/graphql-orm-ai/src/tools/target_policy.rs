use std::collections::BTreeMap;

use graphql_orm::graphql::orm::AiMutationExecutionPolicy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{
    AiApprovalRule, AiError, AiGraphqlMutationCapability, AiGraphqlQueryCapability,
    AiToolDescriptor, AiToolOperationKind, AiToolRisk, GraphqlExecutionTargetId, ToolMaturity,
};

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

    /// Explicitly admits classified one-shot approval mutations for this exact binding.
    pub fn allow_approval_required_mutations(mut self) -> Self {
        self.approval_required_mutations = true;
        self
    }

    /// Explicitly admits bounded replayable subscriptions for this exact binding.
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

    pub(super) fn allows_generated_descriptor(&self, descriptor: &AiToolDescriptor) -> bool {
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
