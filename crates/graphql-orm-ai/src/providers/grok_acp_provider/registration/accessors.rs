use std::time::Duration;

use super::super::provider::rejected;
use super::AiGrokAcpRegistration;
use super::types::PROTOCOL;
use crate::{
    ModelReasoningEffort, ModelReasoningEffortProfile, ModelToolDefinition, ProviderError,
};

impl AiGrokAcpRegistration {
    /// The freshness bound of resolved entity-reference delivery, or `None`
    /// when the registration has not opted in and receives markers only.
    pub const fn resolved_entity_reference_delivery(&self) -> Option<Duration> {
        self.resolved_entity_reference_delivery
    }

    /// Host-verified stable retained storage/account namespace, if admitted.
    pub fn retained_namespace(&self) -> Option<&str> {
        self.retained_namespace.as_deref()
    }

    /// Cursor kind binding opaque native IDs to their retained storage namespace.
    pub fn cursor_kind(&self) -> String {
        format!(
            "grok.acp.session.v1.{}",
            self.retained_namespace.as_deref().unwrap_or("unbound")
        )
    }

    /// Exact provider-reported model usage alias frozen by registration.
    pub fn usage_model(&self) -> &str {
        &self.usage_model
    }

    /// Raw registration fingerprint for the selected effort, before binding.
    ///
    /// # Errors
    /// Rejects an effort different from this immutable registration.
    pub fn provider_session_fingerprint(
        &self,
        effort: ModelReasoningEffort,
    ) -> Result<String, ProviderError> {
        if effort != self.effort {
            return Err(rejected());
        }
        Ok(self.identity.clone())
    }

    /// Stable launch identity before the capability-session overlay.
    pub fn identity(&self) -> &str {
        &self.identity
    }

    /// Final descriptor fingerprint; binding a capability overlay changes it.
    pub fn session_fingerprint(&self) -> &str {
        self.capability_binding
            .as_ref()
            .map_or(&self.identity, |b| b.fingerprint())
    }

    /// Stable provider profile; retained cleanup uses this namespace.
    pub fn provider_profile_id(&self) -> &str {
        &self.profile_id
    }

    /// Registered exact model.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// Registered exact executable SHA-256.
    pub fn executable_sha256(&self) -> &str {
        &self.executable_sha256
    }

    /// Reviewed executable version.
    pub fn executable_version(&self) -> &str {
        &self.executable_version
    }

    /// Deployment's reviewed OS sandbox profile.
    pub fn sandbox_profile(&self) -> &str {
        &self.sandbox_profile
    }

    /// Frozen effort; no turn may mutate it.
    pub fn reasoning_effort(&self) -> ModelReasoningEffort {
        self.effort
    }

    /// Static host policy; never populated from model or user content.
    pub fn bootstrap(&self) -> &str {
        &self.bootstrap
    }

    /// Exact frozen broker definitions.
    pub fn tools(&self) -> &[ModelToolDefinition] {
        &self.tools
    }

    /// Protocol request byte bound; not a token estimate or billed-usage ceiling.
    pub fn maximum_input_bytes(&self) -> u64 {
        self.maximum_input_bytes
    }

    /// Maximum admitted requested output estimate; not a native sampler limit.
    pub fn maximum_output_tokens(&self) -> u64 {
        self.maximum_output_tokens
    }

    /// Hard sampler-round ceiling, including rounds hidden inside one prompt.
    pub fn maximum_model_calls(&self) -> u32 {
        self.maximum_model_calls
    }

    /// Versioned protocol identifier for the ordinary durable descriptor.
    pub fn protocol_version(&self) -> &'static str {
        PROTOCOL
    }

    pub(in crate::providers::grok_acp_provider) fn effort_profile(
        &self,
    ) -> &ModelReasoningEffortProfile {
        &self.effort_profile
    }
}
