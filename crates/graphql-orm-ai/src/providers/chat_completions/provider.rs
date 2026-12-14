use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE};
use serde_json::Value;
use url::Url;

use super::config::{ChatCompletionsProviderConfig, validate_config};
use super::normalizer::ChunkNormalizer;
use super::request::dispatch_body as build_dispatch_body;
use crate::providers::endpoint::{ProviderEndpointGuard, normalized_provider_endpoint};
use crate::providers::http::{
    PreparedHttpBody, ProviderProxy, classify_transport_error, provider_client,
    sensitive_bearer_secret, validate_entity_reference_delivery_age,
    validate_literal_endpoint_address,
};
use crate::providers::sse::SseDecoder;
use crate::{
    AiProvider, AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput,
    AiSecretStore, ModelRequest, ProviderCapabilities, ProviderError, ProviderEventStream,
    ProviderKind, ProviderRequestContext,
};

const MAXIMUM_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;

/// Chat Completions provider with immutable endpoint and profile bounds.
///
/// The adapter never probes capabilities, never accepts a runtime URL, follows
/// no redirects and never echoes response bodies in errors.
pub struct ChatCompletionsProvider {
    config: ChatCompletionsProviderConfig,
    secrets: Arc<dyn AiSecretStore>,
    client: reqwest::Client,
    endpoint: Url,
    endpoint_guard: ProviderEndpointGuard,
    capabilities: ProviderCapabilities,
    resolved_entity_reference_delivery: Option<Duration>,
    proxy: ProviderProxy,
    dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
}

impl std::fmt::Debug for ChatCompletionsProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ChatCompletionsProvider")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl ChatCompletionsProvider {
    /// Builds an adapter only after deployment authorization of the exact
    /// normalized endpoint.
    ///
    /// The endpoint policy must enforce permitted hosts, ports, network zones
    /// and TLS requirements; string authorization alone cannot prevent DNS
    /// rebinding.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an unsafe or denied
    /// endpoint, invalid profile, retention, capability or timeout data, or an
    /// HTTP client construction failure.
    /// Returns [`ProviderError::InvalidEndpointPath`] when the path
    /// does not meet this adapter's requirement.
    pub fn new(
        config: ChatCompletionsProviderConfig,
        endpoint_policy: Arc<dyn AiProviderEndpointPolicy>,
        secrets: Arc<dyn AiSecretStore>,
    ) -> Result<Self, ProviderError> {
        validate_config(&config)?;
        let endpoint =
            normalized_provider_endpoint(&config.endpoint, AiProviderKindInput::ChatCompletions)?;
        let endpoint_guard = ProviderEndpointGuard::authorize(
            endpoint_policy,
            AiProviderKindInput::ChatCompletions,
            endpoint.clone(),
        )
        .ok_or_else(|| {
            ProviderError::InvalidConfiguration(
                "Chat Completions endpoint was not authorized".to_owned(),
            )
        })?;
        let proxy = ProviderProxy::Disabled;
        let client = provider_client(
            "Chat Completions",
            config.timeout,
            Some(&endpoint),
            proxy,
            None,
        )?;
        let capabilities = config.capabilities.provider_capabilities();
        Ok(Self {
            config,
            secrets,
            client,
            endpoint,
            endpoint_guard,
            capabilities,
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
        self.resolved_entity_reference_delivery =
            Some(validate_entity_reference_delivery_age(maximum_age)?);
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
        self.proxy = ProviderProxy::Environment;
        self.client = provider_client(
            "Chat Completions",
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
            "Chat Completions",
            self.config.timeout,
            Some(&self.endpoint),
            self.proxy,
            self.dns_resolver.clone(),
        )?;
        Ok(self)
    }

    fn request_body(&self, request: &ModelRequest) -> Result<Value, ProviderError> {
        self.dispatch_body(request, &crate::ModelDispatchReferences::withheld())
    }

    fn dispatch_body(
        &self,
        request: &ModelRequest,
        references: &crate::ModelDispatchReferences,
    ) -> Result<Value, ProviderError> {
        build_dispatch_body(&self.config.capabilities, request, references)
    }

    fn authorize(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<(), ProviderError> {
        context.validate_request(&ProviderKind::ChatCompletions, request)?;
        if !context.permits_profile_destination_retention(
            &ProviderKind::ChatCompletions,
            request,
            &self.config.profile_id,
            self.endpoint.as_str(),
            &self.config.retention,
        ) {
            return Err(ProviderError::EgressDenied);
        }
        Ok(())
    }
}

#[async_trait]
impl AiProvider for ChatCompletionsProvider {
    fn adapter_id(&self) -> crate::ProviderAdapterId {
        crate::ProviderAdapterId::for_kind(ProviderKind::ChatCompletions)
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities.clone()
    }

    async fn prepare_dispatch(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<(), ProviderError> {
        self.authorize(request, context)?;
        self.request_body(request)?;
        if let Some(credential) = &self.config.credential {
            let secret = self
                .secrets
                .resolve(credential)
                .await
                .map_err(|_| ProviderError::CredentialUnavailable)?;
            sensitive_bearer_secret(&secret)?;
        }
        Ok(())
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, references) = dispatch.into_parts();
        self.authorize(&request, &context)?;
        let prepared = PreparedHttpBody::encode(
            &request,
            references,
            self.resolved_entity_reference_delivery,
            |refs| self.dispatch_body(&request, refs),
        )?;
        self.endpoint_guard.recheck()?;
        validate_literal_endpoint_address(
            self.dns_resolver.as_ref(),
            &self.endpoint,
            self.config.timeout,
        )
        .await?;
        let authorization = match &self.config.credential {
            Some(credential) => {
                let secret = self
                    .secrets
                    .resolve(credential)
                    .await
                    .map_err(|_| ProviderError::CredentialUnavailable)?;
                Some(sensitive_bearer_secret(&secret)?)
            }
            None => None,
        };
        let body =
            prepared.finalize_before_send(&request, |refs| self.dispatch_body(&request, refs))?;
        let mut post = self.client.post(self.endpoint.clone()).json(&body);
        if let Some(authorization) = authorization {
            post = post.header(AUTHORIZATION, authorization);
        }
        let response = post
            .send()
            .await
            .map_err(|error| classify_transport_error(&error))?;
        if let Some(error) = http_error(response.status()) {
            return Err(error);
        }
        if response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_none_or(|value| !value.to_ascii_lowercase().starts_with("text/event-stream"))
        {
            return Err(ProviderError::Rejected);
        }
        let offered_tools = request
            .tools
            .iter()
            .map(|tool| (tool.provider_name.clone(), tool.tool_id.clone()))
            .collect();
        let mut normalizer = ChunkNormalizer::new(
            request.model,
            offered_tools,
            self.config.capabilities.parallel_tool_calls,
        );
        let mut bytes = response.bytes_stream();
        let output = async_stream::try_stream! {
            let mut decoder = SseDecoder::new(MAXIMUM_SSE_EVENT_BYTES);
            while let Some(chunk) = bytes.next().await {
                let chunk = chunk.map_err(|_| ProviderError::Unavailable)?;
                for payload in decoder.push(&chunk)? {
                    let value: Value = serde_json::from_str(&payload)
                        .map_err(|_| ProviderError::Rejected)?;
                    for event in normalizer.normalize(&value)? {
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

fn http_error(status: reqwest::StatusCode) -> Option<ProviderError> {
    if status.is_success() {
        None
    } else if status == reqwest::StatusCode::UNAUTHORIZED
        || status == reqwest::StatusCode::FORBIDDEN
    {
        Some(ProviderError::CredentialUnavailable)
    } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        Some(ProviderError::RateLimited)
    } else if status.is_server_error() {
        Some(ProviderError::Unavailable)
    } else {
        Some(ProviderError::Rejected)
    }
}
