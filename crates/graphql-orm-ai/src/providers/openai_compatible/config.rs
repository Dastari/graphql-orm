//! Capabilities, profile configuration, and validation for the
//! OpenAI-compatible Responses adapter.

use std::time::Duration;

use crate::{
    AiOpenAiCompatibleProfileView, AiProviderKindInput, AiProviderProfileView,
    ProviderCapabilities, ProviderError, SecretRef,
};

/// Immutable capabilities declared for one OpenAI-compatible endpoint.
///
/// These flags are deployment-reviewed assertions, not capabilities discovered
/// from the endpoint or model. Streaming text is always required. Attachments,
/// provider built-ins, background work, and local authority are structurally
/// unavailable from this profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenAiCompatibleCapabilities {
    /// Permit strict custom application tools.
    pub custom_tools: bool,
    /// Permit more than one custom tool call in a response.
    pub parallel_tool_calls: bool,
    /// Permit JSON-schema structured output.
    pub structured_output: bool,
    /// Permit provider-retained response-ID continuation.
    pub provider_retained_continuation: bool,
}

impl OpenAiCompatibleCapabilities {
    pub(super) fn validate(&self) -> Result<(), ProviderError> {
        if self.parallel_tool_calls && !self.custom_tools {
            return Err(ProviderError::InvalidConfiguration(
                "parallel compatible tools require custom-tool capability".to_owned(),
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
            provider_retained_continuation: self.provider_retained_continuation,
            // Standard Responses input replay; never combined with retention.
            stateless_continuation: self.custom_tools && !self.provider_retained_continuation,
            ..ProviderCapabilities::default()
        }
    }
}

impl From<&AiOpenAiCompatibleProfileView> for OpenAiCompatibleCapabilities {
    fn from(profile: &AiOpenAiCompatibleProfileView) -> Self {
        Self {
            custom_tools: profile.custom_tools,
            parallel_tool_calls: profile.parallel_tool_calls,
            structured_output: profile.structured_output,
            provider_retained_continuation: profile.provider_retained_continuation,
        }
    }
}

/// Deployment-owned immutable OpenAI-compatible profile.
///
/// The exact profile ID, normalized endpoint, and retention declaration are
/// re-bound to every inference/tool-result egress manifest. Credential
/// plaintext is resolved only immediately before transport.
#[derive(Clone)]
pub struct OpenAiCompatibleProviderConfig {
    /// Stable GraphQL-managed provider-profile ID.
    pub profile_id: String,
    /// Exact deployment-configured Responses endpoint.
    pub responses_endpoint: String,
    /// Secret-store reference for the endpoint's Bearer credential.
    pub credential: SecretRef,
    /// Exact provider retention label expected in every egress manifest.
    pub retention: String,
    /// Overall HTTP request and stream timeout.
    pub timeout: Duration,
    /// Reviewed endpoint capabilities.
    pub capabilities: OpenAiCompatibleCapabilities,
}

impl OpenAiCompatibleProviderConfig {
    /// Creates a text-only, non-retaining compatible profile.
    pub fn new(
        profile_id: impl Into<String>,
        responses_endpoint: impl Into<String>,
        credential: SecretRef,
        retention: impl Into<String>,
    ) -> Self {
        Self {
            profile_id: profile_id.into(),
            responses_endpoint: responses_endpoint.into(),
            credential,
            retention: retention.into(),
            timeout: Duration::from_secs(120),
            capabilities: OpenAiCompatibleCapabilities::default(),
        }
    }

    /// Creates a transport profile from one redacted GraphQL-managed view and
    /// its separately loaded secret reference.
    ///
    /// The view does not prove endpoint authorization, credential
    /// availability, or egress permission. [`OpenAiCompatibleProvider::new`](super::OpenAiCompatibleProvider::new)
    /// still validates the exact endpoint through the deployment policy, and
    /// each request must carry exact egress and budget proofs.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] unless the view is an
    /// enabled, fully configured `openai_compatible` profile with an endpoint.
    pub fn from_profile(
        profile: &AiProviderProfileView,
        credential: SecretRef,
    ) -> Result<Self, ProviderError> {
        let compatible = profile.openai_compatible.as_ref().ok_or_else(|| {
            ProviderError::InvalidConfiguration(
                "OpenAI-compatible profile has no reviewed capability contract".to_owned(),
            )
        })?;
        let endpoint = profile.base_url.clone().ok_or_else(|| {
            ProviderError::InvalidConfiguration(
                "OpenAI-compatible profile has no endpoint".to_owned(),
            )
        })?;
        if profile.provider_kind != AiProviderKindInput::OpenAiCompatible.as_str()
            || !profile.enabled
            || !profile.credential_configured
        {
            return Err(ProviderError::InvalidConfiguration(
                "provider profile is not an enabled OpenAI-compatible route".to_owned(),
            ));
        }
        let mut config = Self::new(
            profile.id.to_string(),
            endpoint,
            credential,
            compatible.retention.clone(),
        );
        config.capabilities = compatible.into();
        Ok(config)
    }
}

impl std::fmt::Debug for OpenAiCompatibleProviderConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenAiCompatibleProviderConfig")
            .field("profile_id", &self.profile_id)
            .field("responses_endpoint", &"<deployment-authorized>")
            .field("credential", &"<secret-reference>")
            .field("retention", &self.retention)
            .field("timeout", &self.timeout)
            .field("capabilities", &self.capabilities)
            .finish()
    }
}

pub(super) fn validate_config(
    config: &OpenAiCompatibleProviderConfig,
) -> Result<(), ProviderError> {
    if config.profile_id.is_empty()
        || config.profile_id.len() > 200
        || config.retention.is_empty()
        || config.retention.len() > 200
        || config.timeout.is_zero()
        || config.timeout > Duration::from_secs(600)
        || !config
            .profile_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
        || !config
            .retention
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        return Err(ProviderError::InvalidConfiguration(
            "invalid OpenAI-compatible profile binding".to_owned(),
        ));
    }
    config.capabilities.validate()
}
