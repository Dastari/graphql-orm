//! OpenAI-compatible Responses provider adapter and [`AiProvider`]
//! implementation.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::config::{OpenAiCompatibleProviderConfig, validate_config};
use crate::providers::endpoint::{ProviderEndpointGuard, normalized_provider_endpoint};
use crate::providers::openai::{CompatibleRouteBinding, OpenAiProvider, OpenAiProviderConfig};
use crate::{
    AiProvider, AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput,
    AiSecretStore, ProviderCapabilities, ProviderError, ProviderEventStream, ProviderKind,
    ProviderRequestContext,
};

/// OpenAI-compatible Responses provider with immutable endpoint/profile bounds.
///
/// Compatibility is deliberately narrow: exact Responses SSE, bounded
/// text/JSON, optional strict application tools, optional structured output,
/// and optional explicitly retained response IDs. The adapter never probes
/// capabilities or accepts a runtime URL.
pub struct OpenAiCompatibleProvider {
    config: OpenAiCompatibleProviderConfig,
    inner: OpenAiProvider,
}

impl std::fmt::Debug for OpenAiCompatibleProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenAiCompatibleProvider")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl OpenAiCompatibleProvider {
    /// Builds an adapter only after deployment authorization of the exact
    /// normalized endpoint.
    ///
    /// Redirects are disabled. The endpoint policy must enforce permitted
    /// hosts, ports, DNS/network zones, TLS requirements, and local/container
    /// rules. String authorization cannot by itself prevent DNS rebinding;
    /// install an [`AiProviderDnsResolver`] with [`Self::with_dns_resolver`]
    /// to pin and validate resolved addresses at connect time.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an unsafe or denied
    /// endpoint, invalid profile/retention/capability/timeout data, or HTTP
    /// client construction failure.
    /// Returns [`ProviderError::InvalidEndpointPath`] when the path
    /// does not meet this adapter's requirement.
    pub fn new(
        config: OpenAiCompatibleProviderConfig,
        endpoint_policy: Arc<dyn AiProviderEndpointPolicy>,
        secrets: Arc<dyn AiSecretStore>,
    ) -> Result<Self, ProviderError> {
        validate_config(&config)?;
        let endpoint = normalized_provider_endpoint(
            &config.responses_endpoint,
            AiProviderKindInput::OpenAiCompatible,
        )?;
        let guard = ProviderEndpointGuard::authorize(
            endpoint_policy,
            AiProviderKindInput::OpenAiCompatible,
            endpoint.clone(),
        )
        .ok_or_else(|| {
            ProviderError::InvalidConfiguration(
                "OpenAI-compatible endpoint was not authorized".to_owned(),
            )
        })?;
        let capabilities = config.capabilities.provider_capabilities();
        let core = OpenAiProviderConfig {
            credential: config.credential.clone(),
            organization: None,
            project: None,
            timeout: config.timeout,
            store_responses: config.capabilities.provider_retained_continuation,
            native_tool_search_models: std::collections::BTreeSet::new(),
            reasoning_effort_profiles: Vec::new(),
        };
        let binding = CompatibleRouteBinding {
            profile_id: config.profile_id.clone(),
            destination: endpoint.as_str().to_owned(),
            retention: config.retention.clone(),
        };
        let inner = OpenAiProvider::new_compatible(core, secrets, guard, capabilities, binding)?;
        Ok(Self { config, inner })
    }

    /// Lets this provider's client use the process proxy environment
    /// (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`).
    ///
    /// By default provider clients ignore it. A loopback endpoint never uses a
    /// proxy. When a proxy applies alongside [`Self::with_dns_resolver`], the
    /// resolver checks only the proxy hostname (and is not consulted at all if
    /// the proxy address is an IP literal), while the proxy resolves the
    /// target host.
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
    pub(super) fn has_dns_resolver_for_test(&self) -> bool {
        self.inner.has_dns_resolver_for_test()
    }

    #[cfg(test)]
    pub(super) fn uses_environment_proxy_for_test(&self) -> bool {
        self.inner.uses_environment_proxy_for_test()
    }
}

#[async_trait]
impl AiProvider for OpenAiCompatibleProvider {
    fn provider_kind(&self) -> ProviderKind {
        ProviderKind::OpenAiCompatible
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
