//! Native Anthropic Messages API provider implementation and streaming
//! dispatch.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use reqwest::header::CONTENT_TYPE;
use serde_json::Value;

use super::config::AnthropicProviderConfig;
use super::constants::{ANTHROPIC_API_VERSION, ANTHROPIC_MESSAGES_ENDPOINT};
use super::transport::{classify_status, normalized_stream};
use crate::providers::{endpoint, http};
use crate::{
    AiProvider, AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput,
    AiSecretStore, ModelRequest, ProviderCapabilities, ProviderError, ProviderEventStream,
    ProviderKind, ProviderRequestContext,
};

/// Native Anthropic Messages API provider.
///
/// The adapter supports text/JSON input, strict custom application tools,
/// parallel tool calls, JSON-schema output, and provider-independent stateless
/// tool continuation. It deliberately rejects attachments, provider built-ins,
/// extended thinking, and provider-retained continuation until their complete
/// retention, billing, and normalization contracts are implemented.
pub struct AnthropicProvider {
    config: AnthropicProviderConfig,
    secrets: Arc<dyn AiSecretStore>,
    client: reqwest::Client,
    pub(super) endpoint: String,
    /// Set for a policy-checked endpoint; every egress manifest must name it.
    pub(super) bound_destination: Option<String>,
    /// Set for a policy-checked endpoint; rechecked before every request.
    endpoint_guard: Option<endpoint::ProviderEndpointGuard>,
    /// Requested model identifier to the one pinned snapshot it may resolve to.
    pub(super) model_snapshots: BTreeMap<String, String>,
    /// Freshness bound for resolved entity-reference delivery.
    entity_reference_delivery_age: Duration,
    proxy: http::ProviderProxy,
    dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
}

impl std::fmt::Debug for AnthropicProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AnthropicProvider")
            .field("config", &self.config)
            .field(
                "endpoint",
                &if self.bound_destination.is_some() {
                    "<deployment-authorized>"
                } else {
                    "<official>"
                },
            )
            .finish_non_exhaustive()
    }
}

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
            http::validate_entity_reference_delivery_age(maximum_age)?;
        Ok(self)
    }

    /// Declares the one pinned snapshot a requested model identifier may
    /// resolve to.
    ///
    /// Without a pin, a response may name the requested identifier or a dated
    /// snapshot of it (`-YYYYMMDD` or `-YYYY-MM-DD`, or the base of a
    /// `-latest` alias followed by such a date). Declaring a pin replaces that
    /// rule for this requested identifier: a response must then name exactly
    /// the requested identifier or the pinned one. Any other returned model is
    /// refused, including a newer dated snapshot the alias moved to.
    ///
    /// Budget reservations, pricing and usage stay keyed by the requested
    /// identifier. Declaring a mapping asserts that the host prices the
    /// requested identifier at the pinned snapshot's rate; the adapter cannot
    /// check that.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when either identifier
    /// is empty, longer than 128 bytes or not ASCII letters, digits, `-`, `_`,
    /// `.` or `:`, when both are equal, or when the requested identifier is
    /// already mapped.
    pub fn with_model_snapshot(
        mut self,
        requested_model: impl Into<String>,
        pinned_snapshot: impl Into<String>,
    ) -> Result<Self, ProviderError> {
        let requested_model = requested_model.into();
        let pinned_snapshot = pinned_snapshot.into();
        let valid = |model: &str| {
            !model.is_empty()
                && model.len() <= 128
                && model.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
                })
        };
        if !valid(&requested_model)
            || !valid(&pinned_snapshot)
            || requested_model == pinned_snapshot
            || self.model_snapshots.contains_key(&requested_model)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Anthropic model snapshot mapping".to_owned(),
            ));
        }
        self.model_snapshots
            .insert(requested_model, pinned_snapshot);
        Ok(self)
    }

    fn client(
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
        self.proxy = http::ProviderProxy::Environment;
        self.client = Self::client(
            &self.config,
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
        self.client = Self::client(
            &self.config,
            &self.endpoint,
            self.proxy,
            self.dns_resolver.clone(),
        )?;
        Ok(self)
    }

    pub(super) fn build_stream_request(
        &self,
        body: &Value,
        secret: &secrecy::SecretString,
    ) -> Result<reqwest::Request, ProviderError> {
        let api_key = http::sensitive_header_secret(secret)?;
        self.client
            .post(&self.endpoint)
            .header("x-api-key", api_key)
            .header("anthropic-version", ANTHROPIC_API_VERSION)
            .json(body)
            .build()
            .map_err(|_| ProviderError::InvalidRequest)
    }
}

#[async_trait]
impl AiProvider for AnthropicProvider {
    fn provider_kind(&self) -> ProviderKind {
        ProviderKind::Anthropic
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
            custom_tools: true,
            parallel_tool_calls: true,
            structured_output: true,
            stateless_continuation: true,
            ..ProviderCapabilities::default()
        }
    }

    async fn prepare_dispatch(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<(), ProviderError> {
        context.validate_request(&ProviderKind::Anthropic, request)?;
        if let Some(destination) = &self.bound_destination
            && !context.permits_destination(&ProviderKind::Anthropic, request, destination)
        {
            return Err(ProviderError::EgressDenied);
        }
        if request.reasoning_summary.maximum_bytes().is_some() {
            return Err(ProviderError::Unsupported);
        }
        self.dispatch_body(request, &crate::ModelDispatchReferences::withheld())?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        http::sensitive_header_secret(&secret)?;
        Ok(())
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, references) = dispatch.into_parts();
        context.validate_request(&ProviderKind::Anthropic, &request)?;
        if let Some(destination) = &self.bound_destination
            && !context.permits_destination(&ProviderKind::Anthropic, &request, destination)
        {
            return Err(ProviderError::EgressDenied);
        }
        if request.reasoning_summary.maximum_bytes().is_some() {
            return Err(ProviderError::Unsupported);
        }
        let prepared = http::PreparedHttpBody::encode(
            &request,
            references,
            self.entity_reference_delivery_age,
            |refs| self.dispatch_body(&request, refs),
        )?;
        if let Some(guard) = &self.endpoint_guard {
            guard.recheck()?;
        }
        http::validate_literal_endpoint_str(
            self.dns_resolver.as_ref(),
            &self.endpoint,
            self.config.timeout,
        )
        .await?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        let body =
            prepared.finalize_before_send(&request, |refs| self.dispatch_body(&request, refs))?;
        let http_request = self.build_stream_request(&body, &secret)?;
        let response = self
            .client
            .execute(http_request)
            .await
            .map_err(|error| http::classify_transport_error(&error))?;
        if !response.status().is_success() {
            return Err(classify_status(response.status()));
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
            .into_iter()
            .map(|tool| (tool.provider_name, tool.tool_id))
            .collect();
        let pinned_snapshot = self.model_snapshots.get(&request.model).cloned();
        Ok(normalized_stream(
            response,
            request.model,
            pinned_snapshot,
            offered_tools,
            request
                .maximum_output_tokens
                .ok_or(ProviderError::InvalidRequest)?,
        ))
    }
}
