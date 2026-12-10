//! Constructors and HTTP client construction for [`AnthropicProvider`].

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use super::super::config::AnthropicProviderConfig;
use super::super::constants::ANTHROPIC_MESSAGES_ENDPOINT;
use super::AnthropicProvider;
use crate::providers::{endpoint, http};
use crate::{
    AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput, AiSecretStore,
    ProviderError,
};

impl AnthropicProvider {
    /// Builds a provider fixed to Anthropic's official HTTPS endpoint with
    /// redirects disabled.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an invalid timeout
    /// or HTTP-client construction failure.
    pub fn new(
        config: AnthropicProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
    ) -> Result<Self, ProviderError> {
        Self::build(
            config,
            secrets,
            ANTHROPIC_MESSAGES_ENDPOINT.to_owned(),
            None,
        )
    }

    /// Builds a provider for an exact deployment-approved Messages endpoint,
    /// such as an approved gateway, a regional endpoint or a local fake server.
    ///
    /// The endpoint must be `http` or `https` with a host, no user
    /// information, query or fragment, and a non-root path of at most 2048 bytes. The
    /// deployment policy must approve its normalized form for
    /// [`AiProviderKindInput::Anthropic`]. Redirects stay disabled and the
    /// request shape and version header are unchanged. Every egress manifest
    /// for a request must name the normalized endpoint as its destination.
    /// The endpoint is never taken from GraphQL or model input.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an unsafe or denied
    /// endpoint, an invalid timeout or HTTP-client construction failure.
    /// Returns [`ProviderError::InvalidEndpointPath`] when the path
    /// does not meet this adapter's requirement.
    pub fn with_endpoint(
        config: AnthropicProviderConfig,
        endpoint_policy: Arc<dyn AiProviderEndpointPolicy>,
        secrets: Arc<dyn AiSecretStore>,
        endpoint: &str,
    ) -> Result<Self, ProviderError> {
        let endpoint =
            endpoint::normalized_provider_endpoint(endpoint, AiProviderKindInput::Anthropic)?;
        let guard = endpoint::ProviderEndpointGuard::authorize(
            endpoint_policy,
            AiProviderKindInput::Anthropic,
            endpoint,
        )
        .ok_or_else(|| {
            ProviderError::InvalidConfiguration("Anthropic endpoint was not authorized".to_owned())
        })?;
        let endpoint = guard.endpoint().as_str().to_owned();
        let mut provider = Self::build(config, secrets, endpoint.clone(), Some(endpoint))?;
        provider.endpoint_guard = Some(guard);
        Ok(provider)
    }

    fn build(
        config: AnthropicProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        endpoint: String,
        bound_destination: Option<String>,
    ) -> Result<Self, ProviderError> {
        if config.timeout.is_zero() || config.timeout > Duration::from_secs(600) {
            return Err(ProviderError::InvalidConfiguration(
                "Anthropic timeout must be between one millisecond and ten minutes".to_owned(),
            ));
        }
        let proxy = http::ProviderProxy::Disabled;
        let client = Self::client(&config, &endpoint, proxy, None)?;
        Ok(Self {
            config,
            secrets,
            client,
            endpoint,
            bound_destination,
            endpoint_guard: None,
            model_snapshots: BTreeMap::new(),
            entity_reference_delivery_age: http::HTTP_ENTITY_REFERENCE_DELIVERY_AGE,
            proxy,
            dns_resolver: None,
        })
    }

    pub(super) fn client(
        config: &AnthropicProviderConfig,
        endpoint: &str,
        proxy: http::ProviderProxy,
        dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
    ) -> Result<reqwest::Client, ProviderError> {
        let endpoint = url::Url::parse(endpoint).ok();
        http::provider_client(
            "Anthropic",
            config.timeout,
            endpoint.as_ref(),
            proxy,
            dns_resolver,
        )
    }
}
