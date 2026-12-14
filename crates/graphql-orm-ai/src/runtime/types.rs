//! Core runtime handle and tool execution proof/result value types.

use std::collections::BTreeMap;
use std::sync::Arc;

use agql_auth::ResolvedPrincipal;
use graphql_orm::graphql::orm::AiMutationExecutionPolicy;

#[cfg(doc)]
use crate::AiApprovalBinding;
use crate::{
    AiAccessPolicy, AiApprovalRule, AiContentProtectionPolicyResolver, AiContentProtector,
    AiDeploymentEgressBoundary, AiDisclosureEvaluation, AiEgressPolicy,
    AiGeneratedGraphqlTargetPolicySet, AiProposalCatalog, AiSecretStore, AiToolCatalog,
    AiToolDescriptor, AuthenticatedToolBridge, ProviderAdapterId, ToolGraphqlRequest,
    ToolGraphqlResponse, ToolMaturity,
};

use super::compaction::CompactionProviderAdmission;
use super::provider_registry::ProviderRegistry;
use super::readiness::AiRuntimeStartGate;

/// Built project-agnostic runtime.
pub struct AiRuntime {
    pub(super) principal_resolver: crate::principal_projection::AiCurrentPrincipalResolver,
    pub(super) access_policy: Arc<dyn AiAccessPolicy>,
    pub(super) tool_bridge: AuthenticatedToolBridge,
    pub(super) egress_policy: Arc<dyn AiEgressPolicy>,
    pub(super) deployment_egress: AiDeploymentEgressBoundary,
    pub(super) tool_result_egress_boundaries: Vec<crate::AiToolResultEgressBoundary>,
    pub(super) tool_result_media_resolvers:
        BTreeMap<String, Arc<dyn crate::AiToolResultMediaResolver>>,
    pub(super) maximum_tool_maturity: ToolMaturity,
    pub(super) generated_graphql_target_policy: AiGeneratedGraphqlTargetPolicySet,
    pub(super) dependent_effect_policy: Option<crate::AiDependentEffectPolicy>,
    pub(super) tool_catalog: AiToolCatalog,
    pub(super) active_capability_targets: Arc<crate::capability_delivery::ActiveCapabilityTargets>,
    pub(super) proposal_catalog: AiProposalCatalog,
    pub(super) secret_store: Arc<dyn AiSecretStore>,
    pub(super) content_protection_policy_resolver: Arc<dyn AiContentProtectionPolicyResolver>,
    pub(super) content_protector: Arc<dyn AiContentProtector>,
    pub(super) providers: ProviderRegistry,
    pub(super) compaction_admission: BTreeMap<ProviderAdapterId, CompactionProviderAdmission>,
    pub(super) entity_references: Option<crate::AiEntityReferenceRegistry>,
    pub(super) start_gate: AiRuntimeStartGate,
}

/// Registered, freshly authorized, and statically disclosure-validated tool result.
#[derive(Clone, Debug)]
pub struct AiToolExecutionResult {
    pub(super) response: ToolGraphqlResponse,
    pub(super) disclosure: AiDisclosureEvaluation,
    pub(super) tool_fingerprint: String,
    pub(super) policy_version: String,
    pub(super) authorization_state_digest: String,
}

/// Fresh current-principal host tool-policy proof for one exact registered
/// request.
///
/// This proof is intentionally weaker than resolver authorization and does
/// not prove approval, unchanged application resources, or execution. A
/// consequential workflow binds its version/digest into the canonical action
/// envelope, then recomputes and compares both immediately before invoking the
/// resolver.
#[derive(Clone, Debug)]
pub struct AiToolPreauthorization {
    pub(super) principal: ResolvedPrincipal,
    pub(super) tool_fingerprint: String,
    pub(super) policy_version: String,
    pub(super) authorization_state_digest: String,
    pub(super) approval_requirement: AiApprovalRule,
}

/// Exact compiled mutation plan admitted by deployment target policy.
///
/// This value is crate-constructed and is neither current-user authority nor
/// one-shot approval. A durable coordinator may reconstruct it from the
/// protected provider plan and exact capability fingerprint before each
/// preauthorization or execution boundary.
#[derive(Clone, Debug)]
pub struct AiPreparedGraphqlMutation {
    pub(super) execution_policy: AiMutationExecutionPolicy,
    pub(super) capability_fingerprint: String,
    pub(super) plan_fingerprint: String,
    pub(super) argument_hash: String,
    pub(super) descriptor: AiToolDescriptor,
    pub(super) disclosure_schema: crate::AiDisclosureSchema,
    pub(super) request: ToolGraphqlRequest,
}

impl AiPreparedGraphqlMutation {
    /// Returns the semantic execution classification.
    pub const fn execution_policy(&self) -> AiMutationExecutionPolicy {
        self.execution_policy
    }

    /// Returns the provider-visible capability fingerprint.
    pub fn capability_fingerprint(&self) -> &str {
        &self.capability_fingerprint
    }

    /// Returns the exact closed-plan fingerprint.
    pub fn plan_fingerprint(&self) -> &str {
        &self.plan_fingerprint
    }

    /// Returns the canonical SHA-256 digest of the complete provider plan that
    /// produced this mutation, as defined by [`crate::canonical_json_hash`].
    ///
    /// Use this digest as [`AiApprovalBinding::argument_hash`]. The approval
    /// also binds the exact compiled operation contract, capability and
    /// principal. The runtime derives the variables from the plan during
    /// preparation and exposes the compiled request through a shared reference.
    pub fn argument_hash(&self) -> &str {
        &self.argument_hash
    }

    /// Returns the compiled execution descriptor.
    pub fn descriptor(&self) -> &AiToolDescriptor {
        &self.descriptor
    }

    /// Returns the compiled exact GraphQL request.
    pub fn request(&self) -> &ToolGraphqlRequest {
        &self.request
    }
}

impl AiToolPreauthorization {
    /// Freshly resolved principal used by a server-owned preview builder.
    pub fn principal(&self) -> &ResolvedPrincipal {
        &self.principal
    }

    /// Exact registered descriptor fingerprint that was authorized.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }

    /// Effective immutable-descriptor and exact current host approval requirement.
    /// This is a routing constraint, not approval authority.
    pub const fn approval_requirement(&self) -> AiApprovalRule {
        self.approval_requirement
    }

    /// Current host tool-policy version.
    pub fn policy_version(&self) -> &str {
        &self.policy_version
    }

    /// Safe current authorization-state digest.
    pub fn authorization_state_digest(&self) -> &str {
        &self.authorization_state_digest
    }
}

impl AiToolExecutionResult {
    /// Returns the bounded projected GraphQL response.
    pub fn response(&self) -> &ToolGraphqlResponse {
        &self.response
    }

    /// Returns the static disclosure evaluation required for egress planning.
    pub const fn disclosure(&self) -> AiDisclosureEvaluation {
        self.disclosure
    }

    /// Returns the exact registered tool fingerprint used for execution.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }

    /// Returns the current host tool-policy version used for authorization.
    pub fn policy_version(&self) -> &str {
        &self.policy_version
    }

    /// Returns the safe current authorization-state digest for approval binding.
    pub fn authorization_state_digest(&self) -> &str {
        &self.authorization_state_digest
    }

    /// Builds the bounded provider-facing result. Host audit references remain
    /// local and are deliberately excluded.
    pub fn model_output(&self) -> serde_json::Value {
        serde_json::json!({
            "data": self.response.data,
            "errorCodes": self.response.error_codes,
        })
    }
}
