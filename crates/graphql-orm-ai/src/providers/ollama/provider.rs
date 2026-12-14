//! Ollama provider configuration, client construction, and [`AiProvider`] impl.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use url::Url;

use super::stream::{normalized_stream, stream_chunk_limit};
use crate::{
    AiProvider, AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput,
    ProviderCapabilities, ProviderError, ProviderEventStream, ProviderKind, ProviderRequestContext,
};

pub(super) const DEFAULT_MAXIMUM_STREAM_CHUNKS: usize = 1_048_576;
const MAXIMUM_KEEP_ALIVE: Duration = Duration::from_secs(24 * 60 * 60);

/// Native Ollama adapter configuration.
///
/// The endpoint is deployment configuration, not model input. Construction
/// still requires an [`AiProviderEndpointPolicy`] decision; this value alone
/// proves neither SSRF safety nor network isolation.
#[derive(Clone)]
pub struct OllamaProviderConfig {
    /// Deployment-configured Ollama origin. Only a root `http`/`https` origin
    /// with no credentials, query, or fragment is accepted.
    pub base_url: String,
    /// Overall HTTP request/stream timeout.
    pub timeout: Duration,
    /// How long Ollama may retain the loaded model in memory after a request.
    /// This is not provider response retention.
    pub keep_alive: Duration,
    /// Deployment ceiling on transport chunks. Each request allows four chunks
    /// per maximum output token plus 1,024 framing chunks, up to this ceiling.
    /// Unbounded-token requests use the ceiling. Default: 1,048,576.
    pub maximum_stream_chunks: usize,
}

impl OllamaProviderConfig {
    /// Creates local-provider defaults with a two-minute request timeout and
    /// five-minute model keep-alive.
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            timeout: Duration::from_secs(120),
            keep_alive: Duration::from_secs(300),
            maximum_stream_chunks: DEFAULT_MAXIMUM_STREAM_CHUNKS,
        }
    }
}

impl std::fmt::Debug for OllamaProviderConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OllamaProviderConfig")
            .field("base_url", &"<deployment-configured>")
            .field("timeout", &self.timeout)
            .field("keep_alive", &self.keep_alive)
            .field("maximum_stream_chunks", &self.maximum_stream_chunks)
            .finish()
    }
}

/// Native Ollama `/api/chat` provider.
///
/// The adapter supports bounded streaming text, exact inline image input,
/// JSON-schema output, and custom application tools through the runtime's exact
/// provider-independent stateless conversation contract. Provider built-ins,
/// file inputs, provider-retained continuation, and hidden thinking remain
/// unsupported.
pub struct OllamaProvider {
    pub(super) config: OllamaProviderConfig,
    client: reqwest::Client,
    endpoint: Url,
    endpoint_guard: super::super::endpoint::ProviderEndpointGuard,
    resolved_entity_reference_delivery: Option<Duration>,
    proxy: super::super::http::ProviderProxy,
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
        let base_url = super::super::endpoint::normalized_provider_endpoint(
            &config.base_url,
            AiProviderKindInput::Ollama,
        )?;
        let endpoint_guard = super::super::endpoint::ProviderEndpointGuard::authorize(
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
        let proxy = super::super::http::ProviderProxy::Disabled;
        let client = super::super::http::provider_client(
            "Ollama",
            config.timeout,
            Some(&endpoint),
            proxy,
            None,
        )?;
        Ok(Self {
            config,
            client,
            endpoint,
            endpoint_guard,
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
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when `maximum_age` is
    /// zero or exceeds [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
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
        self.client = super::super::http::provider_client(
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
        self.client = super::super::http::provider_client(
            "Ollama",
            self.config.timeout,
            Some(&self.endpoint),
            self.proxy,
            self.dns_resolver.clone(),
        )?;
        Ok(self)
    }
}

#[async_trait]
impl AiProvider for OllamaProvider {
    fn adapter_id(&self) -> crate::ProviderAdapterId {
        crate::ProviderAdapterId::for_kind(ProviderKind::Ollama)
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
        let prepared = super::super::http::PreparedHttpBody::encode(
            &request,
            references,
            self.resolved_entity_reference_delivery,
            |refs| self.dispatch_body(&request, &context, refs),
        )?;
        let expected_model = request.model.clone();
        let offered_tools = request
            .tools
            .iter()
            .map(|tool| (tool.provider_name.clone(), tool.tool_id.clone()))
            .collect();
        self.endpoint_guard.recheck()?;
        super::super::http::validate_literal_endpoint_address(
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
            .map_err(|error| super::super::http::classify_transport_error(&error))?;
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
