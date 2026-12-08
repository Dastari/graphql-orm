//! Native OpenAI Responses API provider implementation and streaming dispatch.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName};
use serde_json::Value;

#[cfg(feature = "provider-openai-compatible-core")]
use super::config::CompatibleRouteBinding;
use super::config::{OpenAiProviderConfig, ResponsesFlavor};
use super::constants::MAXIMUM_SSE_EVENT_BYTES;
#[cfg(feature = "provider-openai-core")]
use super::constants::OPENAI_RESPONSES_ENDPOINT;
#[cfg(feature = "provider-xai-core")]
use super::constants::XAI_RESPONSES_ENDPOINT;
use super::normalizer::{OpenAiEventNormalizer, OpenAiToolBinding};
use super::request::model_builtin_kind;
use super::transport::{
    insert_optional_header, openai_client, openai_http_error, validate_optional_header,
};
use crate::providers::sse::SseDecoder;
use crate::{
    AiProvider, AiProviderDnsResolver, AiSecretStore, ModelRequest, OpenAiStrictToolProjection,
    ProviderCapabilities, ProviderError, ProviderEvent, ProviderEventStream, ProviderKind,
    ProviderRequestContext,
};
#[cfg(feature = "provider-openai-core")]
use crate::{
    ProviderBackgroundBinding, ProviderBackgroundObservation, ProviderBackgroundRetrievalBinding,
    ProviderBackgroundRetrievalContext, ProviderBackgroundSubmission,
};

/// Native OpenAI Responses API provider.
pub struct OpenAiProvider {
    pub(super) config: OpenAiProviderConfig,
    pub(super) secrets: Arc<dyn AiSecretStore>,
    pub(super) client: reqwest::Client,
    pub(super) endpoint: String,
    pub(super) flavor: ResponsesFlavor,
    pub(super) provider_kind: ProviderKind,
    require_xai_zero_data_retention: bool,
    pub(super) capabilities: ProviderCapabilities,
    #[cfg(feature = "provider-openai-compatible-core")]
    compatible_binding: Option<CompatibleRouteBinding>,
    #[cfg(feature = "provider-openai-compatible-core")]
    endpoint_guard: Option<crate::providers::endpoint::ProviderEndpointGuard>,
    pub(super) entity_reference_delivery_age: Duration,
    proxy: crate::providers::http::ProviderProxy,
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
        self.entity_reference_delivery_age =
            crate::providers::http::validate_entity_reference_delivery_age(maximum_age)?;
        Ok(self)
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
        self.proxy = crate::providers::http::ProviderProxy::Environment;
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
    pub(in super::super) fn has_dns_resolver_for_test(&self) -> bool {
        self.dns_resolver.is_some()
    }

    #[cfg(all(test, feature = "provider-openai-compatible-core"))]
    pub(in super::super) fn uses_environment_proxy_for_test(&self) -> bool {
        self.proxy == crate::providers::http::ProviderProxy::Environment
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
    pub(in super::super) fn new_xai(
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
    pub(in super::super) fn new_compatible(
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
    pub(in super::super) fn for_xai_loopback_test(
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

    pub(super) fn request_headers(&self) -> Result<HeaderMap, ProviderError> {
        let mut headers = HeaderMap::new();
        if self.flavor != ResponsesFlavor::OpenAi {
            return Ok(headers);
        }
        insert_optional_header(
            &mut headers,
            HeaderName::from_static("openai-organization"),
            self.config.organization.as_deref(),
        )?;
        insert_optional_header(
            &mut headers,
            HeaderName::from_static("openai-project"),
            self.config.project.as_deref(),
        )?;
        Ok(headers)
    }
}

#[async_trait]
impl AiProvider for OpenAiProvider {
    fn provider_kind(&self) -> ProviderKind {
        self.provider_kind.clone()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities.clone()
    }

    async fn prepare_dispatch(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<(), ProviderError> {
        context.validate_request(&self.provider_kind, request)?;
        #[cfg(feature = "provider-openai-compatible-core")]
        if let Some(binding) = &self.compatible_binding
            && !context.permits_profile_destination_retention(
                &self.provider_kind,
                request,
                &binding.profile_id,
                &binding.destination,
                &binding.retention,
            )
        {
            return Err(ProviderError::EgressDenied);
        }
        if self.flavor != ResponsesFlavor::Compatible
            && self.config.store_responses
            && !context.permits_retained_response(&self.provider_kind, request)
        {
            return Err(ProviderError::EgressDenied);
        }
        self.request_body(request, context)?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        crate::providers::http::sensitive_bearer_secret(&secret)?;
        Ok(())
    }

    #[cfg(feature = "provider-openai-core")]
    async fn submit_background(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        binding: ProviderBackgroundBinding,
    ) -> Result<ProviderBackgroundSubmission, ProviderError> {
        self.submit_background_inner(dispatch, context, binding)
            .await
    }

    #[cfg(feature = "provider-openai-core")]
    async fn retrieve_background(
        &self,
        binding: ProviderBackgroundRetrievalBinding,
        context: ProviderBackgroundRetrievalContext,
    ) -> Result<ProviderBackgroundObservation, ProviderError> {
        self.retrieve_background_inner(binding, context).await
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, references) = dispatch.into_parts();
        context.validate_request(&self.provider_kind, &request)?;
        #[cfg(feature = "provider-openai-compatible-core")]
        if let Some(binding) = &self.compatible_binding
            && !context.permits_profile_destination_retention(
                &self.provider_kind,
                &request,
                &binding.profile_id,
                &binding.destination,
                &binding.retention,
            )
        {
            return Err(ProviderError::EgressDenied);
        }
        if self.flavor != ResponsesFlavor::Compatible
            && self.config.store_responses
            && !context.permits_retained_response(&self.provider_kind, &request)
        {
            return Err(ProviderError::EgressDenied);
        }
        let prepared = crate::providers::http::PreparedHttpBody::encode(
            &request,
            references,
            self.entity_reference_delivery_age,
            |refs| self.dispatch_body(&request, &context, refs),
        )?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        let authorization = crate::providers::http::sensitive_bearer_secret(&secret)?;
        self.recheck_endpoint()?;
        crate::providers::http::validate_literal_endpoint_str(
            self.dns_resolver.as_ref(),
            &self.endpoint,
            self.config.timeout,
        )
        .await?;
        let body = prepared.finalize_before_send(&request, |refs| {
            self.dispatch_body(&request, &context, refs)
        })?;
        let response = self
            .client
            .post(&self.endpoint)
            .headers(self.request_headers()?)
            .header(AUTHORIZATION, authorization)
            .json(&body)
            .send()
            .await
            .map_err(|error| crate::providers::http::classify_transport_error(&error))?;
        let status = response.status();
        if let Some(error) = openai_http_error(status) {
            return Err(error);
        }
        if self.flavor == ResponsesFlavor::XAi
            && self.require_xai_zero_data_retention
            && response
                .headers()
                .get("x-zero-data-retention")
                .is_none_or(|value| !value.as_bytes().eq_ignore_ascii_case(b"true"))
        {
            return Err(ProviderError::Rejected);
        }
        if response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_none_or(|value| !value.to_ascii_lowercase().starts_with("text/event-stream"))
        {
            return Err(ProviderError::Rejected);
        }

        let mut bytes = response.bytes_stream();
        let tool_bindings = request
            .tools
            .iter()
            .map(|tool| {
                let projection = (self.flavor == ResponsesFlavor::OpenAi && tool.strict)
                    .then(|| OpenAiStrictToolProjection::compile(&tool.parameters))
                    .transpose()?;
                Ok((
                    tool.provider_name.clone(),
                    OpenAiToolBinding {
                        tool_id: tool.tool_id.clone(),
                        projection,
                    },
                ))
            })
            .collect::<Result<BTreeMap<_, _>, ProviderError>>()?;
        let allowed_builtin_kinds = request
            .builtin_tools
            .iter()
            .map(model_builtin_kind)
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let maximum_reasoning_summary_bytes = request.reasoning_summary.maximum_bytes();
        // A stateless turn never surfaces a provider response reference, so no
        // later turn can continue from provider-retained state.
        let surface_response_id =
            request.continuation_mode != crate::ModelContinuationMode::StatelessReplay;
        let output = async_stream::try_stream! {
            let mut decoder = SseDecoder::new(MAXIMUM_SSE_EVENT_BYTES);
            let mut normalizer = OpenAiEventNormalizer::new(
                request.model,
                request.maximum_output_tokens,
                tool_bindings,
                allowed_builtin_kinds,
                maximum_reasoning_summary_bytes,
            );
            while let Some(chunk) = bytes.next().await {
                let chunk = chunk.map_err(|_| ProviderError::Unavailable)?;
                for payload in decoder.push(&chunk)? {
                    let value: Value = serde_json::from_str(&payload)
                        .map_err(|_| ProviderError::Rejected)?;
                    for mut event in normalizer.normalize(&value)? {
                        if !surface_response_id
                            && let ProviderEvent::ResponseStarted { response_id }
                            | ProviderEvent::ResponseCompleted { response_id } = &mut event
                        {
                            *response_id = None;
                        }
                        yield event;
                    }
                }
            }
            decoder.finish()?;
            normalizer.finish()?;
        };
        Ok(Box::pin(output))
    }
}
