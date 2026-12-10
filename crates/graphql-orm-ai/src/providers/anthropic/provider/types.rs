//! Core state and `Debug` redaction for [`AnthropicProvider`].

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use super::super::config::AnthropicProviderConfig;
use crate::providers::{endpoint, http};
use crate::{AiProviderDnsResolver, AiSecretStore};

/// Native Anthropic Messages API provider.
///
/// The adapter supports text/JSON input, strict custom application tools,
/// parallel tool calls, JSON-schema output, and provider-independent stateless
/// tool continuation. It deliberately rejects attachments, provider built-ins,
/// extended thinking, and provider-retained continuation until their complete
/// retention, billing, and normalization contracts are implemented.
pub struct AnthropicProvider {
    pub(super) config: AnthropicProviderConfig,
    pub(super) secrets: Arc<dyn AiSecretStore>,
    pub(super) client: reqwest::Client,
    pub(in crate::providers::anthropic) endpoint: String,
    /// Set for a policy-checked endpoint; every egress manifest must name it.
    pub(in crate::providers::anthropic) bound_destination: Option<String>,
    /// Set for a policy-checked endpoint; rechecked before every request.
    pub(super) endpoint_guard: Option<endpoint::ProviderEndpointGuard>,
    /// Requested model identifier to the one pinned snapshot it may resolve to.
    pub(in crate::providers::anthropic) model_snapshots: BTreeMap<String, String>,
    /// Freshness bound for resolved entity-reference delivery.
    pub(super) entity_reference_delivery_age: Duration,
    pub(super) proxy: http::ProviderProxy,
    pub(super) dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
}

impl std::fmt::Debug for AnthropicProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AnthropicProvider")
            .field("config", &self.config)
            .field(
                "endpoint",
                &if self.bound_destination.is_some() {
                    "<deployment-authorized>"
                } else {
                    "<official>"
                },
            )
            .finish_non_exhaustive()
    }
}
