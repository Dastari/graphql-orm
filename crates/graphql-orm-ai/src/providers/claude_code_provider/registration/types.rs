use std::time::Duration;

use sha2::{Digest, Sha256};

use super::super::launch_profile::AiClaudeCodeLaunchProfile;
use super::super::retained::AiClaudeCodeRetainedSessions;
use super::super::version_readiness::{AiClaudeCodeSupportedVersions, is_exact_release};
use crate::{
    AiHarnessInstanceId, AiProviderCapabilitySessionBinding, ModelReasoningEffort,
    ModelReasoningEffortProfile, ModelToolDefinition, ProviderError,
};

pub(super) const PROTOCOL: &str = "claude-code-stream-json-v1";

/// Immutable deployment registration for the `BrokerOnly` Claude Code local
/// harness profile.
///
/// Run-scoped (`--no-session-persistence`) unless
/// [`Self::with_retained_sessions`] opts in to keeping sessions between runs.
///
/// This configuration is not sandbox, login, budget, or provider admission
/// proof. The trusted factory must attest the resolved versioned regular
/// executable image, isolated `CLAUDE_CONFIG_DIR` sign-in, absence of
/// managed-policy settings/hooks, and OS sandbox before use.
///
/// `Debug` deliberately redacts executable paths, argv, environment allowlists,
/// SHA-256 digests, and static bootstrap instructions.
#[derive(Clone)]
pub struct AiClaudeCodeRegistration {
    pub(super) profile_id: String,
    pub(in crate::providers::claude_code_provider) model: String,
    pub(super) usage_model: String,
    pub(super) executable_path: String,
    pub(super) executable_sha256: String,
    pub(super) executable_version: String,
    pub(super) sandbox_profile: String,
    pub(super) effort_profile: ModelReasoningEffortProfile,
    pub(in crate::providers::claude_code_provider) effort: ModelReasoningEffort,
    pub(super) bootstrap: String,
    pub(in crate::providers::claude_code_provider) tools: Vec<ModelToolDefinition>,
    pub(super) launch_profile: AiClaudeCodeLaunchProfile,
    pub(super) supported_versions: Option<AiClaudeCodeSupportedVersions>,
    pub(super) provider_instance_id: Option<AiHarnessInstanceId>,
    pub(super) maximum_input_bytes: u64,
    pub(super) maximum_output_tokens: u64,
    pub(super) maximum_model_calls: u32,
    pub(super) canonical_argv: Vec<String>,
    pub(super) base_identity: String,
    pub(super) identity: String,
    pub(super) resolved_entity_reference_delivery: Option<Duration>,
    pub(super) retained_sessions: Option<AiClaudeCodeRetainedSessions>,
    pub(super) capability_binding: Option<AiProviderCapabilitySessionBinding>,
}

impl std::fmt::Debug for AiClaudeCodeRegistration {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AiClaudeCodeRegistration")
            .field("tool_count", &self.tools.len())
            .field("has_supported_versions", &self.supported_versions.is_some())
            .field(
                "has_provider_instance_id",
                &self.provider_instance_id.is_some(),
            )
            .field("has_retained_sessions", &self.retained_sessions.is_some())
            .finish_non_exhaustive()
    }
}

impl AiClaudeCodeRegistration {
    /// Freezes the resolved executable path, SHA-256 digest, exact version,
    /// sandbox profile, model, effort, static host bootstrap, broker tool
    /// definitions, launch profile, request admission bounds, and model-round
    /// ceiling.
    ///
    /// Output tokens bound the requested reservation estimate, not the native
    /// sampler or final usage. Full metered actual usage (including cache
    /// writes via D3(a)) is reconciled truthfully by the existing budget
    /// service, including amounts exceeding the reservation.
    ///
    /// # Errors
    ///
    /// Rejects malformed or relative executable paths, invalid SHA-256
    /// digests, non-exact executable versions, unsupported Claude Code effort
    /// levels (only `low`, `medium`, `high`, `xhigh`, `max` are accepted by
    /// `claude --effort`), oversized/control-bearing bootstrap, invalid or
    /// duplicate tool definitions, and unbounded token/round ceilings.
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        profile_id: String,
        model: String,
        executable_path: String,
        executable_sha256: String,
        executable_version: String,
        sandbox_profile: String,
        effort_profile: ModelReasoningEffortProfile,
        effort: ModelReasoningEffort,
        bootstrap: String,
        tools: Vec<ModelToolDefinition>,
        launch_profile: AiClaudeCodeLaunchProfile,
        maximum_input_bytes: u64,
        maximum_output_tokens: u64,
        maximum_model_calls: u32,
    ) -> Result<Self, ProviderError> {
        if [&profile_id, &model, &sandbox_profile]
            .iter()
            .any(|v| v.trim().is_empty() || v.len() > 200 || v.chars().any(char::is_control))
            || !std::path::Path::new(&executable_path).is_absolute()
            || executable_path.len() > 4096
            || executable_path.chars().any(char::is_control)
            || !crate::valid_sha256(&executable_sha256)
            || !is_exact_release(&executable_version)
            || effort_profile.model() != model
            || !matches!(
                effort,
                ModelReasoningEffort::Low
                    | ModelReasoningEffort::Medium
                    | ModelReasoningEffort::High
                    | ModelReasoningEffort::XHigh
                    | ModelReasoningEffort::Max
            )
            || !effort_profile.supports(effort)
            || bootstrap.trim().is_empty()
            || bootstrap.len() > 64 * 1024
            || bootstrap
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\n' | '\t'))
            || !(1..=16 * 1024 * 1024).contains(&maximum_input_bytes)
            || !(1..=1_000_000).contains(&maximum_output_tokens)
            || !(1..=1_024).contains(&maximum_model_calls)
        {
            return Err(ProviderError::InvalidRequest);
        }
        if !tools.is_empty() {
            crate::providers::claude_code::AiClaudeCodeSdkBroker::new(
                crate::providers::claude_code::BROKER_SERVER_NAME.to_owned(),
                "validation".to_owned(),
                tools.clone(),
                64,
                16 * 1024 * 1024,
                64 * 1024 * 1024,
            )?;
        }
        let canonical_argv = launch_profile.build_arguments(&model, effort, &bootstrap, &tools)?;
        let canonical = serde_json::to_vec(&serde_json::json!({
            "protocol": PROTOCOL,
            "profile": profile_id,
            "model": model,
            "executable_path": executable_path,
            "executable_sha256": executable_sha256,
            "version": executable_version,
            "sandbox": sandbox_profile,
            "effort": effort,
            "effort_profile": effort_profile,
            "bootstrap": bootstrap,
            "tools": tools,
            "launch_profile": launch_profile.fingerprint(),
            "argv": canonical_argv,
            "input": maximum_input_bytes,
            "output": maximum_output_tokens,
            "rounds": maximum_model_calls,
        }))
        .map_err(|_| ProviderError::InvalidRequest)?;
        let base_identity = hex::encode(Sha256::digest(canonical));
        let mut registration = Self {
            profile_id,
            usage_model: model.clone(),
            model,
            executable_path,
            executable_sha256,
            executable_version,
            sandbox_profile,
            effort_profile,
            effort,
            bootstrap,
            tools,
            launch_profile,
            supported_versions: None,
            provider_instance_id: None,
            maximum_input_bytes,
            maximum_output_tokens,
            maximum_model_calls,
            canonical_argv,
            identity: base_identity.clone(),
            base_identity,
            resolved_entity_reference_delivery: None,
            retained_sessions: None,
            capability_binding: None,
        };
        registration.refresh_identity();
        Ok(registration)
    }

    pub(super) fn refresh_identity(&mut self) {
        let mut hasher = Sha256::new();
        hasher.update(b"graphql-orm-ai/claude-code-registration-identity/v1\0");
        hasher.update(self.base_identity.as_bytes());
        hasher.update(b"\0");
        hasher.update(self.usage_model.as_bytes());
        hasher.update(b"\0");
        if let Some(versions) = &self.supported_versions {
            for version in versions.versions() {
                hasher.update(version.as_bytes());
                hasher.update(b",");
            }
        }
        hasher.update(b"\0");
        if let Some(instance_id) = &self.provider_instance_id {
            hasher.update(instance_id.as_str().as_bytes());
        }
        // Appended only when opted in, so run-scoped identities never change.
        if let Some(retained) = &self.retained_sessions {
            hasher.update(b"\0retained-session/v1\0");
            hasher.update(retained.namespace().as_bytes());
        }
        // A capability binding covers the identity it was issued for.
        self.capability_binding = None;
        self.identity = hex::encode(hasher.finalize());
    }
}
