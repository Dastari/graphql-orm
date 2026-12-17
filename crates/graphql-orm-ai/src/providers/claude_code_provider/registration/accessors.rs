use std::time::Duration;

use super::super::launch_profile::AiClaudeCodeLaunchProfile;
use super::super::version_readiness::AiClaudeCodeSupportedVersions;
use super::AiClaudeCodeRegistration;
use super::types::PROTOCOL;
use crate::{
    AiHarnessInstanceId, ModelReasoningEffort, ModelReasoningEffortProfile, ModelToolDefinition,
};

impl AiClaudeCodeRegistration {
    /// Stable registration identity digest covering executable, argv, model,
    /// effort, bootstrap, tools, launch profile, version policy, and bounds.
    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Stable provider profile ID used for profile-bound adapter routing.
    pub fn provider_profile_id(&self) -> &str {
        &self.profile_id
    }

    /// Registered exact CLI `--model` identifier.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Exact `result.modelUsage` key expected from Claude Code.
    pub fn usage_model(&self) -> &str {
        &self.usage_model
    }

    /// Resolved absolute path to the pinned versioned `claude` binary.
    pub fn executable_path(&self) -> &str {
        &self.executable_path
    }

    /// Registered exact SHA-256 digest of the resolved `claude` executable.
    pub fn executable_sha256(&self) -> &str {
        &self.executable_sha256
    }

    /// Reviewed exact `major.minor.patch` executable version.
    pub fn executable_version(&self) -> &str {
        &self.executable_version
    }

    /// Deployment's reviewed OS sandbox profile identifier.
    pub fn sandbox_profile(&self) -> &str {
        &self.sandbox_profile
    }

    /// Frozen reasoning effort level (`low`..=`max`).
    pub const fn reasoning_effort(&self) -> ModelReasoningEffort {
        self.effort
    }

    /// Static host bootstrap system prompt passed via `--system-prompt`.
    pub fn bootstrap(&self) -> &str {
        &self.bootstrap
    }

    /// Exact frozen broker tool definitions.
    pub fn tools(&self) -> &[ModelToolDefinition] {
        &self.tools
    }

    /// Closed launch profile governing argv, `apiKeySource`, and env denylist.
    pub const fn launch_profile(&self) -> &AiClaudeCodeLaunchProfile {
        &self.launch_profile
    }

    /// Exact canonical CLI argument vector (excluding `argv[0]`) that the
    /// factory must pass verbatim to the attested `executable_path`.
    pub fn launch_arguments(&self) -> &[String] {
        &self.canonical_argv
    }

    /// Optional exact-release allow-list checked against fresh factory
    /// executable evidence before every launch.
    pub const fn supported_versions(&self) -> Option<&AiClaudeCodeSupportedVersions> {
        self.supported_versions.as_ref()
    }

    /// Optional isolated harness instance ID for usage attribution.
    pub const fn provider_instance_id(&self) -> Option<&AiHarnessInstanceId> {
        self.provider_instance_id.as_ref()
    }

    /// Protocol request byte bound; not a token estimate or billing ceiling.
    pub const fn maximum_input_bytes(&self) -> u64 {
        self.maximum_input_bytes
    }

    /// Maximum admitted requested output estimate; not a native sampler limit.
    pub const fn maximum_output_tokens(&self) -> u64 {
        self.maximum_output_tokens
    }

    /// Hard model-round ceiling enforced on `num_turns` and assistant turns.
    pub const fn maximum_model_calls(&self) -> u32 {
        self.maximum_model_calls
    }

    /// Versioned protocol identifier.
    pub const fn protocol_version(&self) -> &'static str {
        PROTOCOL
    }

    /// Freshness bound for resolved entity-reference delivery, or `None` when
    /// markers only are sent.
    pub const fn resolved_entity_reference_delivery(&self) -> Option<Duration> {
        self.resolved_entity_reference_delivery
    }

    pub(in crate::providers::claude_code_provider) const fn effort_profile(
        &self,
    ) -> &ModelReasoningEffortProfile {
        &self.effort_profile
    }
}
