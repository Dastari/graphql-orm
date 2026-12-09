//! Constructors and capability validation for [`OpenAiProvider`].

use std::sync::Arc;
use std::time::Duration;

#[cfg(feature = "provider-openai-compatible-core")]
use super::super::config::CompatibleRouteBinding;
use super::super::config::{OpenAiProviderConfig, ResponsesFlavor};
#[cfg(feature = "provider-openai-core")]
use super::super::constants::OPENAI_RESPONSES_ENDPOINT;
#[cfg(feature = "provider-xai-core")]
use super::super::constants::XAI_RESPONSES_ENDPOINT;
use super::super::transport::{openai_client, validate_optional_header};
use super::OpenAiProvider;
use crate::{AiSecretStore, ProviderCapabilities, ProviderError, ProviderKind};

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
        let proxy = crate::providers::http::ProviderProxy::Disabled;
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
            entity_reference_delivery_age:
                crate::providers::http::HTTP_ENTITY_REFERENCE_DELIVERY_AGE,
            proxy,
            dns_resolver: None,
        })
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
        guard: crate::providers::endpoint::ProviderEndpointGuard,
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
    pub(in crate::providers::openai) fn for_loopback_test(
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
