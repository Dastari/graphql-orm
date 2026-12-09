//! Native xAI/Grok Responses API provider adapter and [`AiProvider`]
//! implementation.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::config::{XAiProviderConfig, core_config};
use crate::providers::openai::OpenAiProvider;
use crate::{
    AiProvider, AiProviderDnsResolver, AiSecretStore, ProviderCapabilities, ProviderError,
    ProviderEventStream, ProviderKind, ProviderRequestContext,
};

/// Native xAI/Grok Responses API provider.
///
/// The initial contract supports bounded text/JSON, JSON-schema structured
/// output, and strict custom/parallel application tools. Attachments, xAI
/// server tools, encrypted reasoning replay, and arbitrary endpoints remain
/// disabled. Stateful response-ID continuation is available only when both
/// deployment configuration and an exact egress-retention proof permit it.
pub struct XAiProvider {
    config: XAiProviderConfig,
    inner: OpenAiProvider,
}

impl std::fmt::Debug for XAiProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("XAiProvider")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl XAiProvider {
    /// Builds a provider fixed to xAI's official HTTPS Responses endpoint with
    /// redirects disabled.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an invalid timeout
    /// or HTTP-client construction failure.
    pub fn new(
        config: XAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
    ) -> Result<Self, ProviderError> {
        let inner = OpenAiProvider::new_xai(
            core_config(&config),
            secrets,
            config.require_zero_data_retention,
        )?;
        Ok(Self { config, inner })
    }

    /// Lets this provider's client use the process proxy environment
    /// (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`).
    ///
    /// By default provider clients ignore it. When a proxy applies alongside
    /// [`Self::with_dns_resolver`], the resolver checks only the proxy
    /// hostname (and is not consulted at all if the proxy address is an IP
    /// literal), while the proxy resolves the target host.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when the HTTP client
    /// cannot be rebuilt.
    pub fn with_environment_proxy(mut self) -> Result<Self, ProviderError> {
        self.inner = self.inner.with_environment_proxy()?;
        Ok(self)
    }

    /// Installs a host-owned DNS resolver and outbound socket-address policy
    /// for this provider's HTTP client.
    ///
    /// The HTTP connector consults `resolver` per new connection and dials
    /// only the returned socket addresses, without a second system DNS lookup.
    /// Idle pooled connections are capped at 60 seconds and may still be
    /// reused after an address is revoked; IP-literal endpoints are checked
    /// before every request. Redirects stay disabled and proxies stay ignored
    /// unless [`Self::with_environment_proxy`] is also called; when an
    /// environment proxy applies, `resolver` checks only the proxy hostname
    /// (and is not consulted at all if the proxy is an IP literal), while the
    /// proxy resolves the target host.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when the HTTP client
    /// cannot be rebuilt.
    pub fn with_dns_resolver(
        mut self,
        resolver: Arc<dyn AiProviderDnsResolver>,
    ) -> Result<Self, ProviderError> {
        self.inner = self.inner.with_dns_resolver(resolver)?;
        Ok(self)
    }

    /// Tightens the freshness bound for resolved entity-reference delivery on
    /// this adapter.
    ///
    /// By default HTTP adapters enforce
    /// [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`] (60 seconds).
    /// When the bound passes before HTTP dispatch begins, entity references
    /// are sent as unavailable markers instead of resolved data.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when `maximum_age` is
    /// zero or exceeds [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    pub fn with_entity_reference_delivery_age(
        mut self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        self.inner = self.inner.with_entity_reference_delivery_age(maximum_age)?;
        Ok(self)
    }

    #[cfg(test)]
    pub(super) fn for_loopback_test(
        config: XAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        endpoint: String,
    ) -> Result<Self, ProviderError> {
        let inner = OpenAiProvider::for_xai_loopback_test(
            core_config(&config),
            secrets,
            endpoint,
            config.require_zero_data_retention,
        )?;
        Ok(Self { config, inner })
    }
}

#[async_trait]
impl AiProvider for XAiProvider {
    fn provider_kind(&self) -> ProviderKind {
        ProviderKind::Xai
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.inner.capabilities()
    }

    async fn stream(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.inner.stream(request, context).await
    }
}
