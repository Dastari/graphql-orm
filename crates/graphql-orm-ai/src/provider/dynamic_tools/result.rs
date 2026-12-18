use crate::provider::{ProviderError, valid_provider_reference};

#[cfg(all(
    test,
    any(
        feature = "provider-codex-app-server",
        feature = "provider-grok-acp",
        feature = "provider-claude-code",
        feature = "provider-antigravity-acp"
    )
))]
use super::ProviderDynamicToolCall;

/// Disclosure-approved response to one exact dynamic application-tool call.
///
/// Fields are private so an adapter cannot swap the call/tool identity after
/// the coordinator has persisted and authorized the result.
#[derive(Clone, PartialEq)]
pub struct ProviderDynamicToolResult {
    call_id: String,
    tool_id: String,
    output: serde_json::Value,
    images: Vec<crate::AiResolvedToolImage>,
    requires_source_delivery: bool,
}

impl std::fmt::Debug for ProviderDynamicToolResult {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ProviderDynamicToolResult")
            .field("call_id", &self.call_id)
            .field("tool_id", &self.tool_id)
            .field("output", &"<protected>")
            .finish()
    }
}

impl ProviderDynamicToolResult {
    #[cfg(feature = "provider-codex-app-server")]
    pub(crate) fn readiness_probe(call_id: String, tool_id: String) -> Self {
        Self {
            call_id,
            tool_id,
            output: serde_json::json!({"ready": true}),
            images: Vec::new(),
            requires_source_delivery: false,
        }
    }

    #[cfg(all(
        test,
        any(
            feature = "provider-codex-app-server",
            feature = "provider-grok-acp",
            feature = "provider-claude-code",
            feature = "provider-antigravity-acp"
        )
    ))]
    pub(crate) fn new(
        call: &ProviderDynamicToolCall,
        output: serde_json::Value,
    ) -> Result<Self, ProviderError> {
        if serde_json::to_vec(&output).map_or(true, |encoded| encoded.len() > 16 * 1024 * 1024) {
            return Err(ProviderError::Rejected);
        }
        Ok(Self {
            call_id: call.call_id().to_owned(),
            tool_id: call.tool_id().to_owned(),
            output,
            images: Vec::new(),
            requires_source_delivery: false,
        })
    }

    pub(crate) fn persisted(
        call_id: String,
        tool_id: String,
        output: serde_json::Value,
    ) -> Result<Self, ProviderError> {
        if !valid_provider_reference(&call_id)
            || serde_json::to_vec(&output).map_or(true, |v| v.len() > 16 * 1024 * 1024)
        {
            return Err(ProviderError::Rejected);
        }
        Ok(Self {
            call_id,
            tool_id,
            output,
            images: Vec::new(),
            requires_source_delivery: false,
        })
    }

    /// Opaque provider call identifier.
    pub fn call_id(&self) -> &str {
        &self.call_id
    }

    /// Stable registered tool identifier.
    pub fn tool_id(&self) -> &str {
        &self.tool_id
    }

    /// Separately egress-authorized model-visible result.
    pub fn output(&self) -> &serde_json::Value {
        &self.output
    }

    /// Actual currently authorized typed image content for this exact call. Output reference JSON
    /// alone supplies no image. Adapters must use real image parts, never serialize these bytes
    /// into the result text or fetch a source URL/path.
    pub fn images(&self) -> &[crate::AiResolvedToolImage] {
        &self.images
    }

    pub(crate) fn require_source_delivery(mut self, required: bool) -> Self {
        self.requires_source_delivery = required;
        self
    }

    pub(super) fn requires_source_delivery(&self) -> bool {
        self.requires_source_delivery
    }

    pub(crate) fn with_images(
        mut self,
        images: Vec<crate::AiResolvedToolImage>,
    ) -> Result<Self, ProviderError> {
        if images.len() > 4
            || images
                .iter()
                .map(crate::AiResolvedToolImage::byte_count)
                .sum::<u64>()
                > 16 * 1024 * 1024
        {
            return Err(ProviderError::Rejected);
        }
        self.images = images;
        Ok(self)
    }
}
