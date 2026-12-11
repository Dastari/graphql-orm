//! Responses provider construction, transport options, and endpoint binding.

use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "provider-openai-compatible-core")]
use super::config::CompatibleRouteBinding;
use super::config::{OpenAiProviderConfig, ResponsesFlavor};
#[cfg(feature = "provider-openai-core")]
use super::transport::OPENAI_RESPONSES_ENDPOINT;
#[cfg(feature = "provider-xai-core")]
use super::transport::XAI_RESPONSES_ENDPOINT;
use super::transport::{openai_client, validate_optional_header};
use crate::{
    AiProviderDnsResolver, AiSecretStore, ProviderCapabilities, ProviderError, ProviderKind,
};

/// Native OpenAI Responses API provider.
pub struct OpenAiProvider {
    pub(super) config: OpenAiProviderConfig,
    pub(super) secrets: Arc<dyn AiSecretStore>,
    pub(super) client: reqwest::Client,
    pub(super) endpoint: String,
    pub(super) flavor: ResponsesFlavor,
    pub(super) provider_kind: ProviderKind,
    pub(super) require_xai_zero_data_retention: bool,
    pub(super) capabilities: ProviderCapabilities,
    #[cfg(feature = "provider-openai-compatible-core")]
    pub(super) compatible_binding: Option<CompatibleRouteBinding>,
    #[cfg(feature = "provider-openai-compatible-core")]
    endpoint_guard: Option<super::super::endpoint::ProviderEndpointGuard>,
    pub(super) resolved_entity_reference_delivery: Option<Duration>,
    proxy: super::super::http::ProviderProxy,
    pub(super) dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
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

impl OpenAiProvider {
    /// Builds a provider fixed to OpenAI's official HTTPS endpoint with
    /// redirects disabled.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for invalid safe header
    /// metadata or an HTTP client construction failure.
    #[cfg(feature = "provider-openai-core")]
    pub fn new(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
    ) -> Result<Self, ProviderError> {
        Self::build(
            config,
            secrets,
            OPENAI_RESPONSES_ENDPOINT.to_owned(),
            ResponsesFlavor::OpenAi,
            false,
            None,
            #[cfg(feature = "provider-openai-compatible-core")]
            None,
        )
    }

    fn build(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        endpoint: String,
        flavor: ResponsesFlavor,
        require_xai_zero_data_retention: bool,
        compatible_capabilities: Option<ProviderCapabilities>,
        #[cfg(feature = "provider-openai-compatible-core")] compatible_binding: Option<
            CompatibleRouteBinding,
        >,
    ) -> Result<Self, ProviderError> {
        validate_optional_header(config.organization.as_deref())?;
        validate_optional_header(config.project.as_deref())?;
        if flavor == ResponsesFlavor::XAi
            && (config.organization.is_some() || config.project.is_some())
        {
            return Err(ProviderError::InvalidConfiguration(
                "xAI does not accept OpenAI organization/project headers".to_owned(),
            ));
        }
        if flavor == ResponsesFlavor::Compatible
            && (config.organization.is_some()
                || config.project.is_some()
                || compatible_capabilities.is_none())
        {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI-compatible profile is incomplete".to_owned(),
            ));
        }
        #[cfg(feature = "provider-openai-compatible-core")]
        if flavor == ResponsesFlavor::Compatible && compatible_binding.is_none() {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI-compatible route binding is incomplete".to_owned(),
            ));
        }
        if flavor == ResponsesFlavor::XAi
            && require_xai_zero_data_retention
            && config.store_responses
        {
            return Err(ProviderError::InvalidConfiguration(
                "xAI retained response continuation is unavailable when zero-data-retention verification is required"
                    .to_owned(),
            ));
        }
        if config.timeout.is_zero() || config.timeout > Duration::from_secs(600) {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI timeout must be between one millisecond and ten minutes".to_owned(),
            ));
        }
        if config.native_tool_search_models.len() > 64
            || config.native_tool_search_models.iter().any(|model| {
                model.trim().is_empty() || model.len() > 200 || model.chars().any(char::is_control)
            })
            || (flavor != ResponsesFlavor::OpenAi && !config.native_tool_search_models.is_empty())
        {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI native tool-search models are invalid".to_owned(),
            ));
        }
        let proxy = super::super::http::ProviderProxy::Disabled;
        let client = openai_client(config.timeout, &endpoint, proxy, None)?;
        let provider_kind = match flavor {
            ResponsesFlavor::OpenAi => ProviderKind::OpenAi,
            ResponsesFlavor::XAi => ProviderKind::Xai,
            ResponsesFlavor::Compatible => ProviderKind::OpenAiCompatible,
        };
        let capabilities = compatible_capabilities.unwrap_or_else(|| {
            let mut capabilities = ProviderCapabilities {
                capability_delivery_modes: match flavor {
                    ResponsesFlavor::OpenAi => [
                        crate::AiCapabilityDeliveryMode::EagerExact,
                        crate::AiCapabilityDeliveryMode::ClientDeferred,
                        crate::AiCapabilityDeliveryMode::FixedBroker,
                    ]
                    .into_iter()
                    .chain(
                        (!config.native_tool_search_models.is_empty())
                            .then_some(crate::AiCapabilityDeliveryMode::ProviderDeferred),
                    )
                    .collect(),
                    ResponsesFlavor::XAi | ResponsesFlavor::Compatible => [
                        crate::AiCapabilityDeliveryMode::EagerExact,
                        crate::AiCapabilityDeliveryMode::FixedBroker,
                    ]
                    .into_iter()
                    .collect(),
                },
                streaming: true,
                custom_tools: true,
                parallel_tool_calls: flavor == ResponsesFlavor::XAi,
                structured_output: true,
                provider_retained_continuation: config.store_responses,
                stateless_continuation: flavor == ResponsesFlavor::OpenAi
                    && !config.store_responses,
                reasoning_effort_profiles: if flavor == ResponsesFlavor::OpenAi {
                    config.reasoning_effort_profiles.clone()
                } else {
                    Vec::new()
                },
                ..ProviderCapabilities::default()
            };
            if flavor == ResponsesFlavor::OpenAi {
                capabilities.image_input = true;
                capabilities.file_input = true;
                capabilities.web_search = true;
                capabilities.file_search = true;
                capabilities.code_execution = true;
                capabilities.image_generation = true;
                capabilities.background = true;
                capabilities.visible_reasoning_summaries = true;
            }
            capabilities
        });
        if !capabilities.streaming
            || capabilities.provider_retained_continuation != config.store_responses
        {
            return Err(ProviderError::InvalidConfiguration(
                "Responses capabilities do not match transport configuration".to_owned(),
            ));
        }
        capabilities.validate()?;
        Ok(Self {
            config,
            secrets,
            client,
            endpoint,
            flavor,
            provider_kind,
            require_xai_zero_data_retention,
            capabilities,
            #[cfg(feature = "provider-openai-compatible-core")]
            compatible_binding,
            #[cfg(feature = "provider-openai-compatible-core")]
            endpoint_guard: None,
            resolved_entity_reference_delivery: None,
            proxy,
            dns_resolver: None,
        })
    }

    /// Opts this HTTP provider adapter in to receiving what entity references
    /// resolved to, bounded by `maximum_age`.
    ///
    /// Off by default: without this call every entity reference is sent as its
    /// unavailable marker, matching local-process adapters, regardless of
    /// whether the deployment installed an [`crate::AiEntityReferenceRegistry`].
    ///
    /// `maximum_age` bounds the time from the start of resolution to HTTP
    /// dispatch (checked before encoding and again immediately before sending).
    /// When the bound passes before dispatch begins, entity references degrade
    /// to unavailable markers instead of resolved data.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when `maximum_age` is
    /// zero or exceeds [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    pub fn with_resolved_entity_reference_delivery(
        mut self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        self.resolved_entity_reference_delivery = Some(
            super::super::http::validate_entity_reference_delivery_age(maximum_age)?,
        );
        Ok(self)
    }

    /// Returns the freshness bound for resolved entity-reference delivery, or
    /// `None` when the adapter has not opted in and sends unavailable markers.
    pub const fn resolved_entity_reference_delivery(&self) -> Option<Duration> {
        self.resolved_entity_reference_delivery
    }

    /// Deprecated alias for [`Self::with_resolved_entity_reference_delivery`].
    ///
    /// Preserves existing opt-in freshness configuration for hosts that already
    /// called this method explicitly.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when `maximum_age` is
    /// zero or exceeds [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    #[cfg_attr(not(feature = "provider-openai"), allow(dead_code))]
    #[deprecated(
        since = "0.199.0",
        note = "use `with_resolved_entity_reference_delivery` to opt this HTTP adapter into resolved entity-reference delivery with a freshness bound"
    )]
    pub fn with_entity_reference_delivery_age(
        self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        self.with_resolved_entity_reference_delivery(maximum_age)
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
        self.proxy = super::super::http::ProviderProxy::Environment;
        self.client = openai_client(
            self.config.timeout,
            &self.endpoint,
            self.proxy,
            self.dns_resolver.clone(),
        )?;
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
        self.dns_resolver = Some(resolver);
        self.client = openai_client(
            self.config.timeout,
            &self.endpoint,
            self.proxy,
            self.dns_resolver.clone(),
        )?;
        Ok(self)
    }

    #[cfg(all(test, feature = "provider-openai-compatible-core"))]
    pub(in crate::providers) fn has_dns_resolver_for_test(&self) -> bool {
        self.dns_resolver.is_some()
    }

    #[cfg(all(test, feature = "provider-openai-compatible-core"))]
    pub(in crate::providers) fn uses_environment_proxy_for_test(&self) -> bool {
        self.proxy == super::super::http::ProviderProxy::Environment
    }

    /// Re-applies the deployment endpoint policy for a policy-checked
    /// endpoint immediately before a request. Fixed official endpoints have
    /// no policy to recheck.
    pub(super) fn recheck_endpoint(&self) -> Result<(), ProviderError> {
        #[cfg(feature = "provider-openai-compatible-core")]
        if let Some(guard) = &self.endpoint_guard {
            guard.recheck()?;
        }
        Ok(())
    }

    #[cfg(feature = "provider-xai-core")]
    pub(in crate::providers) fn new_xai(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        require_zero_data_retention: bool,
    ) -> Result<Self, ProviderError> {
        Self::build(
            config,
            secrets,
            XAI_RESPONSES_ENDPOINT.to_owned(),
            ResponsesFlavor::XAi,
            require_zero_data_retention,
            None,
            #[cfg(feature = "provider-openai-compatible-core")]
            None,
        )
    }

    #[cfg(feature = "provider-openai-compatible-core")]
    pub(in crate::providers) fn new_compatible(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        guard: super::super::endpoint::ProviderEndpointGuard,
        capabilities: ProviderCapabilities,
        binding: CompatibleRouteBinding,
    ) -> Result<Self, ProviderError> {
        let mut provider = Self::build(
            config,
            secrets,
            guard.endpoint().as_str().to_owned(),
            ResponsesFlavor::Compatible,
            false,
            Some(capabilities),
            Some(binding),
        )?;
        provider.endpoint_guard = Some(guard);
        Ok(provider)
    }

    #[cfg(all(test, feature = "provider-openai-core"))]
    pub(super) fn for_loopback_test(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        endpoint: String,
    ) -> Result<Self, ProviderError> {
        if !endpoint.starts_with("http://127.0.0.1:") {
            return Err(ProviderError::InvalidConfiguration(
                "test endpoint must use IPv4 loopback".to_owned(),
            ));
        }
        Self::build(
            config,
            secrets,
            endpoint,
            ResponsesFlavor::OpenAi,
            false,
            None,
            #[cfg(feature = "provider-openai-compatible-core")]
            None,
        )
    }

    #[cfg(all(test, feature = "provider-xai-core"))]
    pub(in crate::providers) fn for_xai_loopback_test(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        endpoint: String,
        require_zero_data_retention: bool,
    ) -> Result<Self, ProviderError> {
        if !endpoint.starts_with("http://127.0.0.1:") {
            return Err(ProviderError::InvalidConfiguration(
                "test endpoint must use IPv4 loopback".to_owned(),
            ));
        }
        Self::build(
            config,
            secrets,
            endpoint,
            ResponsesFlavor::XAi,
            require_zero_data_retention,
            None,
            #[cfg(feature = "provider-openai-compatible-core")]
            None,
        )
    }
}
