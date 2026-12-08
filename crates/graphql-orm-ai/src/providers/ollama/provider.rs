//! Native Ollama `/api/chat` provider implementation and HTTP status
//! classification.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::Value;
use url::Url;

use super::config::OllamaProviderConfig;
use super::constants::MAXIMUM_KEEP_ALIVE;
use super::normalizer::{normalized_stream, stream_chunk_limit};
use super::request::dispatch_body;
use crate::providers::endpoint::{ProviderEndpointGuard, normalized_provider_endpoint};
use crate::providers::http::{
    HTTP_ENTITY_REFERENCE_DELIVERY_AGE, PreparedHttpBody, ProviderProxy, classify_transport_error,
    provider_client, validate_entity_reference_delivery_age, validate_literal_endpoint_address,
};
use crate::{
    AiProvider, AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput, ModelRequest,
    ProviderCapabilities, ProviderError, ProviderEventStream, ProviderKind, ProviderRequestContext,
};

/// Native Ollama `/api/chat` provider.
///
/// The adapter supports bounded streaming text, exact inline image input,
/// JSON-schema output, and custom application tools through the runtime's exact
/// provider-independent stateless conversation contract. Provider built-ins,
/// file inputs, provider-retained continuation, and hidden thinking remain
/// unsupported.
pub struct OllamaProvider {
    config: OllamaProviderConfig,
    client: reqwest::Client,
    endpoint: Url,
    endpoint_guard: ProviderEndpointGuard,
    entity_reference_delivery_age: Duration,
    proxy: ProviderProxy,
    dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
}

impl std::fmt::Debug for OllamaProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OllamaProvider")
            .field("config", &self.config)
            .field("endpoint", &"<deployment-authorized>/api/chat")
            .finish_non_exhaustive()
    }
}

impl OllamaProvider {
    /// Builds an Ollama provider after deployment endpoint authorization.
    ///
    /// Redirects are disabled. The endpoint policy must additionally enforce
    /// permitted hosts, ports, DNS/network zones, and any loopback/container
    /// rules; this constructor cannot prove those deployment properties.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an unsafe URL,
    /// invalid timeout/keep-alive, denied endpoint, or HTTP client failure.
    /// Returns [`ProviderError::InvalidEndpointPath`] when the path
    /// does not meet this adapter's requirement.
    pub fn new(
        config: OllamaProviderConfig,
        endpoint_policy: Arc<dyn AiProviderEndpointPolicy>,
    ) -> Result<Self, ProviderError> {
        if !(1..=4_194_304).contains(&config.maximum_stream_chunks)
            || config.timeout.is_zero()
            || config.timeout > Duration::from_secs(600)
            || config.keep_alive > MAXIMUM_KEEP_ALIVE
            || config.keep_alive.subsec_nanos() != 0
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Ollama timeout, keep-alive or chunk ceiling".to_owned(),
            ));
        }
        let base_url = normalized_provider_endpoint(&config.base_url, AiProviderKindInput::Ollama)?;
        let endpoint_guard = ProviderEndpointGuard::authorize(
            endpoint_policy,
            AiProviderKindInput::Ollama,
            base_url,
        )
        .ok_or_else(|| {
            ProviderError::InvalidConfiguration("Ollama endpoint was not authorized".to_owned())
        })?;
        let endpoint = endpoint_guard.endpoint().join("api/chat").map_err(|_| {
            ProviderError::InvalidConfiguration("invalid Ollama endpoint".to_owned())
        })?;
        let proxy = ProviderProxy::Disabled;
        let client = provider_client("Ollama", config.timeout, Some(&endpoint), proxy, None)?;
        Ok(Self {
            config,
            client,
            endpoint,
            endpoint_guard,
            entity_reference_delivery_age: HTTP_ENTITY_REFERENCE_DELIVERY_AGE,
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
        self.entity_reference_delivery_age = validate_entity_reference_delivery_age(maximum_age)?;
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
        self.proxy = ProviderProxy::Environment;
        self.client = provider_client(
            "Ollama",
            self.config.timeout,
            Some(&self.endpoint),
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
        self.client = provider_client(
            "Ollama",
            self.config.timeout,
            Some(&self.endpoint),
            self.proxy,
            self.dns_resolver.clone(),
        )?;
        Ok(self)
    }

    #[cfg(test)]
    pub(super) fn request_body(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<Value, ProviderError> {
        self.dispatch_body(
            request,
            context,
            &crate::ModelDispatchReferences::withheld(),
        )
    }

    fn dispatch_body(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
        references: &crate::ModelDispatchReferences,
    ) -> Result<Value, ProviderError> {
        dispatch_body(self.config.keep_alive, request, context, references)
    }
}

#[async_trait]
impl AiProvider for OllamaProvider {
    fn provider_kind(&self) -> ProviderKind {
        ProviderKind::Ollama
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            capability_delivery_modes: [
                crate::AiCapabilityDeliveryMode::EagerExact,
                crate::AiCapabilityDeliveryMode::ClientDeferred,
                crate::AiCapabilityDeliveryMode::FixedBroker,
            ]
            .into_iter()
            .collect(),
            streaming: true,
            image_input: true,
            custom_tools: true,
            parallel_tool_calls: true,
            structured_output: true,
            stateless_continuation: true,
            local: true,
            ..ProviderCapabilities::default()
        }
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, references) = dispatch.into_parts();
        context.validate_request(&ProviderKind::Ollama, &request)?;
        if !context.permits_destination(
            &ProviderKind::Ollama,
            &request,
            self.endpoint_guard.endpoint().as_str(),
        ) {
            return Err(ProviderError::EgressDenied);
        }
        if request.reasoning_summary.maximum_bytes().is_some() {
            return Err(ProviderError::Unsupported);
        }
        let maximum_chunks = stream_chunk_limit(
            request.maximum_output_tokens,
            self.config.maximum_stream_chunks,
        );
        let prepared = PreparedHttpBody::encode(
            &request,
            references,
            self.entity_reference_delivery_age,
            |refs| self.dispatch_body(&request, &context, refs),
        )?;
        let expected_model = request.model.clone();
        let offered_tools = request
            .tools
            .iter()
            .map(|tool| (tool.provider_name.clone(), tool.tool_id.clone()))
            .collect();
        self.endpoint_guard.recheck()?;
        validate_literal_endpoint_address(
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
            .post(self.endpoint.clone())
            .json(&body)
            .send()
            .await
            .map_err(|error| classify_transport_error(&error))?;
        if !response.status().is_success() {
            return Err(classify_status(response.status()));
        }
        Ok(normalized_stream(
            response,
            expected_model,
            offered_tools,
            maximum_chunks,
        ))
    }
}

fn classify_status(status: reqwest::StatusCode) -> ProviderError {
    match status.as_u16() {
        408 | 425 | 429 => ProviderError::RateLimited,
        500..=599 => ProviderError::Unavailable,
        _ => ProviderError::Rejected,
    }
}
