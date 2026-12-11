use std::collections::BTreeMap;
use std::sync::Arc;

use agql_auth::ResolvedPrincipal;
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::target_policy::AiGeneratedGraphqlTargetPolicySet;
use crate::{AiApprovalRule, AiScope, AiToolDescriptor, AiToolId, ToolMaturity};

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
