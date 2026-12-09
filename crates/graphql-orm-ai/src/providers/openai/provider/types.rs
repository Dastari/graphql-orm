//! Core state and `Debug` redaction for [`OpenAiProvider`].

use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "provider-openai-compatible-core")]
use super::super::config::CompatibleRouteBinding;
use super::super::config::{OpenAiProviderConfig, ResponsesFlavor};
use crate::{AiProviderDnsResolver, AiSecretStore, ProviderCapabilities, ProviderKind};

/// Native OpenAI Responses API provider.
pub struct OpenAiProvider {
    pub(in crate::providers::openai) config: OpenAiProviderConfig,
    pub(in crate::providers::openai) secrets: Arc<dyn AiSecretStore>,
    pub(in crate::providers::openai) client: reqwest::Client,
    pub(in crate::providers::openai) endpoint: String,
    pub(in crate::providers::openai) flavor: ResponsesFlavor,
    pub(in crate::providers::openai) provider_kind: ProviderKind,
    pub(super) require_xai_zero_data_retention: bool,
    pub(in crate::providers::openai) capabilities: ProviderCapabilities,
    #[cfg(feature = "provider-openai-compatible-core")]
    pub(super) compatible_binding: Option<CompatibleRouteBinding>,
    #[cfg(feature = "provider-openai-compatible-core")]
    pub(super) endpoint_guard: Option<crate::providers::endpoint::ProviderEndpointGuard>,
    pub(in crate::providers::openai) entity_reference_delivery_age: Duration,
    pub(super) proxy: crate::providers::http::ProviderProxy,
    pub(in crate::providers::openai) dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
}

impl std::fmt::Debug for OpenAiProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenAiProvider")
            .field("config", &self.config)
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}
