//! Capabilities, profile configuration, and validation for the Chat Completions
//! adapter.

use std::time::Duration;

use crate::{
    AiOpenAiCompatibleProfileView, AiProviderKindInput, AiProviderProfileView,
    ProviderCapabilities, ProviderError, SecretRef,
};

/// Immutable capabilities declared for one Chat Completions endpoint.
///
/// These flags are deployment-reviewed assertions, never probed from the
/// endpoint or model. Streaming text is always required. Attachments,
/// provider built-ins, background work and provider-retained continuation are
/// structurally unavailable.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ChatCompletionsCapabilities {
    /// Permit strict function tools; tool turns use stateless replay.
    pub custom_tools: bool,
    /// Permit more than one tool call in one response.
    pub parallel_tool_calls: bool,
    /// Permit JSON-schema structured output (`response_format`).
    pub structured_output: bool,
}

impl ChatCompletionsCapabilities {
    pub(super) fn validate(&self) -> Result<(), ProviderError> {
        if self.parallel_tool_calls && !self.custom_tools {
            return Err(ProviderError::InvalidConfiguration(
                "parallel Chat Completions tools require custom-tool capability".to_owned(),
            ));
        }
        Ok(())
    }

    pub(super) fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            capability_delivery_modes: if self.custom_tools {
                [
                    crate::AiCapabilityDeliveryMode::EagerExact,
                    crate::AiCapabilityDeliveryMode::FixedBroker,
                ]
                .into_iter()
                .collect()
            } else {
                Default::default()
            },
            streaming: true,
            custom_tools: self.custom_tools,
            parallel_tool_calls: self.parallel_tool_calls,
            structured_output: self.structured_output,
            stateless_continuation: self.custom_tools,
            ..ProviderCapabilities::default()
        }
    }
}

impl From<&AiOpenAiCompatibleProfileView> for ChatCompletionsCapabilities {
    fn from(profile: &AiOpenAiCompatibleProfileView) -> Self {
        Self {
            custom_tools: profile.custom_tools,
            parallel_tool_calls: profile.parallel_tool_calls,
            structured_output: profile.structured_output,
        }
    }
}

/// Deployment-owned immutable Chat Completions profile.
///
/// The exact profile ID, normalized endpoint and retention label are bound to
/// every inference and tool-result egress manifest. A credential is optional,
/// because local servers often need none; its plaintext is resolved only
/// immediately before transport.
#[derive(Clone)]
pub struct ChatCompletionsProviderConfig {
    /// Stable GraphQL-managed provider-profile ID.
    pub profile_id: String,
    /// Exact deployment-configured `/chat/completions` endpoint.
    pub endpoint: String,
    /// Optional secret-store reference for a Bearer credential.
    pub credential: Option<SecretRef>,
    /// Exact provider retention label expected in every egress manifest.
    pub retention: String,
    /// Overall HTTP request and stream timeout.
    pub timeout: Duration,
    /// Reviewed endpoint capabilities.
    pub capabilities: ChatCompletionsCapabilities,
}

impl ChatCompletionsProviderConfig {
    /// Creates a text-only profile.
    pub fn new(
        profile_id: impl Into<String>,
        endpoint: impl Into<String>,
        credential: Option<SecretRef>,
        retention: impl Into<String>,
    ) -> Self {
        Self {
            profile_id: profile_id.into(),
            endpoint: endpoint.into(),
            credential,
            retention: retention.into(),
            timeout: Duration::from_secs(120),
            capabilities: ChatCompletionsCapabilities::default(),
        }
    }

    /// Creates a transport profile from one redacted GraphQL-managed view and
    /// its separately loaded secret reference, if the profile has a credential.
    ///
    /// The view does not prove endpoint authorization, credential availability
    /// or egress permission; [`ChatCompletionsProvider::new`](super::ChatCompletionsProvider::new)
    /// still validates the endpoint and every request needs exact egress and
    /// budget proofs.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] unless the view is an
    /// enabled, fully configured `chat_completions` profile with an endpoint,
    /// and `credential` is present exactly when the profile has one.
    pub fn from_profile(
        profile: &AiProviderProfileView,
        credential: Option<SecretRef>,
    ) -> Result<Self, ProviderError> {
        let invalid = || {
            ProviderError::InvalidConfiguration(
                "provider profile is not an enabled Chat Completions route".to_owned(),
            )
        };
        let contract = profile.openai_compatible.as_ref().ok_or_else(invalid)?;
        let endpoint = profile.base_url.clone().ok_or_else(invalid)?;
        if profile.provider_kind != AiProviderKindInput::ChatCompletions.as_str()
            || !profile.enabled
            || contract.provider_retained_continuation
            || profile.credential_configured != credential.is_some()
        {
            return Err(invalid());
        }
        let mut config = Self::new(
            profile.id.to_string(),
            endpoint,
            credential,
            contract.retention.clone(),
        );
        config.capabilities = contract.into();
        Ok(config)
    }
}

impl std::fmt::Debug for ChatCompletionsProviderConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ChatCompletionsProviderConfig")
            .field("profile_id", &self.profile_id)
            .field("endpoint", &"<deployment-authorized>")
            .field(
                "credential",
                &self.credential.as_ref().map(|_| "<secret-reference>"),
            )
            .field("retention", &self.retention)
            .field("timeout", &self.timeout)
            .field("capabilities", &self.capabilities)
            .finish()
    }
}

pub(super) fn validate_config(config: &ChatCompletionsProviderConfig) -> Result<(), ProviderError> {
    let reference = |value: &str| {
        !value.is_empty()
            && value.len() <= 200
            && value.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
            })
    };
    if !reference(&config.profile_id)
        || !reference(&config.retention)
        || config.timeout.is_zero()
        || config.timeout > Duration::from_secs(600)
    {
        return Err(ProviderError::InvalidConfiguration(
            "invalid Chat Completions profile binding".to_owned(),
        ));
    }
    config.capabilities.validate()
}
