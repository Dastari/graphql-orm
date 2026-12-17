#[cfg(all(test, any(feature = "sqlite", feature = "provider-codex-app-server")))]
use crate::provider::ModelToolDefinition;
#[cfg(any(
    all(test, feature = "sqlite"),
    feature = "provider-codex-app-server",
    feature = "provider-grok-acp",
    feature = "provider-claude-code",
    feature = "provider-antigravity-acp"
))]
use crate::provider::{ModelToolOffer, ProviderError, valid_provider_reference};

/// One exact provider-originated application-tool request awaiting a
/// coordinator-owned response.
///
/// Construction is crate-owned. A provider adapter may create this value only
/// after matching the provider-facing name to one exact tool definition in the
/// current validated [`ModelRequest`]. The value is a request, not execution,
/// resolver, egress, or delegation authority.
///
/// [`ModelRequest`]: crate::provider::ModelRequest
#[derive(Clone, PartialEq)]
pub struct ProviderDynamicToolCall {
    response_id: String,
    call_id: String,
    tool_id: String,
    provider_name: String,
    tool_fingerprint: String,
    arguments: serde_json::Value,
}

impl std::fmt::Debug for ProviderDynamicToolCall {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderDynamicToolCall")
            .field("response_id", &self.response_id)
            .field("call_id", &self.call_id)
            .field("tool_id", &self.tool_id)
            .field("provider_name", &self.provider_name)
            .field("tool_fingerprint", &self.tool_fingerprint)
            .field("arguments", &"<provider-content>")
            .finish()
    }
}

impl ProviderDynamicToolCall {
    #[cfg(any(
        all(test, feature = "sqlite"),
        feature = "provider-codex-app-server",
        feature = "provider-grok-acp",
        feature = "provider-claude-code",
        feature = "provider-antigravity-acp"
    ))]
    pub(crate) fn from_offer(
        response_id: impl Into<String>,
        call_id: impl Into<String>,
        offer: &ModelToolOffer,
        arguments: serde_json::Value,
    ) -> Result<Self, ProviderError> {
        let definition = offer.definition();
        let call = Self {
            response_id: response_id.into(),
            call_id: call_id.into(),
            tool_id: definition.tool_id.clone(),
            provider_name: definition.provider_name.clone(),
            tool_fingerprint: definition.fingerprint.clone(),
            arguments,
        };
        if !valid_provider_reference(&call.response_id)
            || !valid_provider_reference(&call.call_id)
            || !call.arguments.is_object()
            || serde_json::to_vec(&call.arguments)
                .map_or(true, |encoded| encoded.len() > 16 * 1024 * 1024)
        {
            return Err(ProviderError::Rejected);
        }
        let validator = offer.validator()?;
        if !validator.is_valid(&call.arguments) {
            return Err(ProviderError::Rejected);
        }
        Ok(call)
    }

    #[cfg(all(test, any(feature = "sqlite", feature = "provider-codex-app-server")))]
    pub(crate) fn from_definition(
        response_id: impl Into<String>,
        call_id: impl Into<String>,
        definition: &ModelToolDefinition,
        arguments: serde_json::Value,
    ) -> Result<Self, ProviderError> {
        definition.validate()?;
        Self::from_offer(
            response_id,
            call_id,
            &ModelToolOffer::new(definition.clone()),
            arguments,
        )
    }

    /// Opaque provider response or turn identifier containing this call.
    pub fn response_id(&self) -> &str {
        &self.response_id
    }

    /// Opaque provider call identifier.
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// Stable registered tool identifier.
    pub fn tool_id(&self) -> &str {
        &self.tool_id
    }

    /// Exact provider-facing name offered in this request.
    pub fn provider_name(&self) -> &str {
        &self.provider_name
    }

    /// Exact registered descriptor fingerprint offered in this request.
    pub fn tool_fingerprint(&self) -> &str {
        &self.tool_fingerprint
    }

    /// Complete schema-validated provider arguments.
    pub fn arguments(&self) -> &serde_json::Value {
        &self.arguments
    }
}
