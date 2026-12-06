//! Native Anthropic Messages API adapter.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::CONTENT_TYPE;
use serde_json::{Value, json};

use super::sse::SseDecoder;
use crate::{
    AiProvider, AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput,
    AiSecretStore, ModelContinuation, ModelContinuationMode, ModelConversationMessage,
    ModelInputBlock, ModelRequest, ProviderCapabilities, ProviderError, ProviderEvent,
    ProviderEventStream, ProviderKind, ProviderRequestContext, SecretRef,
};

const ANTHROPIC_MESSAGES_ENDPOINT: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_API_VERSION: &str = "2023-06-01";
const MAXIMUM_REQUEST_BYTES: usize = 32 * 1024 * 1024;
const MAXIMUM_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;
const MAXIMUM_STREAM_EVENTS: usize = 65_536;
const MAXIMUM_TOOL_ARGUMENT_BYTES: usize = 16 * 1024 * 1024;
const MAXIMUM_TOOL_CALLS: usize = 64;
const MAXIMUM_VISIBLE_TEXT_BYTES: usize = 64 * 1024 * 1024;

/// Native Anthropic adapter configuration.
///
/// Credential plaintext is resolved only immediately before transport and is
/// never retained in this value. The API endpoint and version header are fixed
/// by the adapter rather than accepted from GraphQL or model input.
#[derive(Clone, Debug)]
pub struct AnthropicProviderConfig {
    /// Secret-store reference for one Anthropic API key.
    pub credential: SecretRef,
    /// Overall HTTP request and stream timeout.
    pub timeout: Duration,
}

impl AnthropicProviderConfig {
    /// Creates secure defaults for Anthropic's official Messages endpoint.
    pub fn new(credential: SecretRef) -> Self {
        Self {
            credential,
            timeout: Duration::from_secs(120),
        }
    }
}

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
    endpoint: String,
    /// Set for a policy-checked endpoint; every egress manifest must name it.
    bound_destination: Option<String>,
    /// Set for a policy-checked endpoint; rechecked before every request.
    endpoint_guard: Option<super::endpoint::ProviderEndpointGuard>,
    /// Requested model identifier to the one pinned snapshot it may resolve to.
    model_snapshots: BTreeMap<String, String>,
    /// Freshness bound for resolved entity-reference delivery.
    resolved_entity_reference_delivery: Option<Duration>,
    proxy: super::http::ProviderProxy,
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
        let endpoint = super::endpoint::normalized_provider_endpoint(
            endpoint,
            AiProviderKindInput::Anthropic,
        )?;
        let guard = super::endpoint::ProviderEndpointGuard::authorize(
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
        let proxy = super::http::ProviderProxy::Disabled;
        let client = Self::client(&config, &endpoint, proxy, None)?;
        Ok(Self {
            config,
            secrets,
            client,
            endpoint,
            bound_destination,
            endpoint_guard: None,
            model_snapshots: BTreeMap::new(),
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
            super::http::validate_entity_reference_delivery_age(maximum_age)?,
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
        proxy: super::http::ProviderProxy,
        dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
    ) -> Result<reqwest::Client, ProviderError> {
        let endpoint = url::Url::parse(endpoint).ok();
        super::http::provider_client(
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
        self.proxy = super::http::ProviderProxy::Environment;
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

    #[cfg(test)]
    fn request_body(&self, request: &ModelRequest) -> Result<Value, ProviderError> {
        self.dispatch_body(request, &crate::ModelDispatchReferences::withheld())
    }

    fn dispatch_body(
        &self,
        request: &ModelRequest,
        references: &crate::ModelDispatchReferences,
    ) -> Result<Value, ProviderError> {
        request.validate()?;
        if request.input.is_empty()
            || !request.builtin_tools.is_empty()
            || request.tools.iter().any(|tool| !tool.strict)
            || request
                .input
                .iter()
                .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
            || request.maximum_output_tokens.is_none()
        {
            return Err(ProviderError::Unsupported);
        }
        if request.continuation_mode == ModelContinuationMode::ProviderRetained
            && (request.continuation.is_some()
                || !request.tools.is_empty()
                || request
                    .input
                    .iter()
                    .any(|block| matches!(block, ModelInputBlock::ToolResult { .. })))
        {
            return Err(ProviderError::Unsupported);
        }

        let definitions = request
            .tools
            .iter()
            .map(|tool| (tool.tool_id.as_str(), tool))
            .collect::<BTreeMap<_, _>>();
        let (instructions, messages) = match &request.continuation {
            None => (
                request.instructions.as_slice(),
                vec![anthropic_user_message(&request.input, references)?],
            ),
            Some(ModelContinuation::StatelessConversation {
                instructions,
                messages,
            }) => {
                let mut mapped = anthropic_history(messages, &definitions, references)?;
                mapped.push(anthropic_current_tool_results(
                    messages,
                    &request.input,
                    &definitions,
                )?);
                (instructions.as_slice(), mapped)
            }
            Some(ModelContinuation::ProviderResponse { .. }) => {
                return Err(ProviderError::Unsupported);
            }
        };
        if messages.is_empty() {
            return Err(ProviderError::InvalidRequest);
        }

        let mut body = json!({
            "model": request.model,
            "max_tokens": request.maximum_output_tokens,
            "messages": messages,
            "stream": true
        });
        if !instructions.is_empty() {
            body["system"] = Value::String(instructions.join("\n\n"));
        }
        if !request.tools.is_empty() {
            body["tools"] = Value::Array(
                request
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "name": tool.provider_name,
                            "description": tool.description,
                            "input_schema": tool.parameters,
                            "strict": tool.strict
                        })
                    })
                    .collect(),
            );
            body["tool_choice"] = json!({"type": "auto"});
        }
        if let Some(schema) = &request.output_schema {
            body["output_config"] = json!({
                "format": {
                    "type": "json_schema",
                    "schema": schema
                }
            });
        }
        if serde_json::to_vec(&body).map_or(true, |encoded| encoded.len() > MAXIMUM_REQUEST_BYTES) {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(body)
    }

    fn build_stream_request(
        &self,
        body: &Value,
        secret: &secrecy::SecretString,
    ) -> Result<reqwest::Request, ProviderError> {
        let api_key = super::http::sensitive_header_secret(secret)?;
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
        super::http::sensitive_header_secret(&secret)?;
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
        let prepared = super::http::PreparedHttpBody::encode(
            &request,
            references,
            self.resolved_entity_reference_delivery,
            |refs| self.dispatch_body(&request, refs),
        )?;
        if let Some(guard) = &self.endpoint_guard {
            guard.recheck()?;
        }
        super::http::validate_literal_endpoint_str(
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
            .map_err(|error| super::http::classify_transport_error(&error))?;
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

fn anthropic_user_message(
    input: &[ModelInputBlock],
    references: &crate::ModelDispatchReferences,
) -> Result<Value, ProviderError> {
    let content = input
        .iter()
        .map(|block| match block {
            ModelInputBlock::Text { text } => Ok(json!({"type": "text", "text": text})),
            ModelInputBlock::Json { value } => {
                Ok(json!({"type": "text", "text": references.wire_json(value).to_string()}))
            }
            ModelInputBlock::Attachment { .. } | ModelInputBlock::ToolResult { .. } => {
                Err(ProviderError::InvalidRequest)
            }
        })
        .collect::<Result<Vec<_>, _>>()?;
    if content.is_empty() {
        return Err(ProviderError::InvalidRequest);
    }
    Ok(json!({"role": "user", "content": content}))
}

fn anthropic_history(
    history: &[ModelConversationMessage],
    definitions: &BTreeMap<&str, &crate::ModelToolDefinition>,
    references: &crate::ModelDispatchReferences,
) -> Result<Vec<Value>, ProviderError> {
    let mut messages = Vec::new();
    let mut index = 0;
    while index < history.len() {
        match &history[index] {
            ModelConversationMessage::User { content } => {
                messages.push(anthropic_user_message(content, references)?);
                index += 1;
            }
            ModelConversationMessage::Assistant {
                content,
                tool_calls,
            } => {
                let mut blocks =
                    Vec::with_capacity(tool_calls.len() + usize::from(!content.is_empty()));
                if !content.is_empty() {
                    blocks.push(json!({"type": "text", "text": content}));
                }
                for call in tool_calls {
                    let definition = exact_definition(call, definitions)?;
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": call.call_id,
                        "name": definition.provider_name,
                        "input": call.arguments
                    }));
                }
                messages.push(json!({"role": "assistant", "content": blocks}));
                index += 1;
            }
            ModelConversationMessage::Tool { .. } => {
                let mut blocks = Vec::new();
                while let Some(ModelConversationMessage::Tool {
                    call_id,
                    tool_id,
                    provider_name,
                    output,
                }) = history.get(index)
                {
                    let definition = definitions
                        .get(tool_id.as_str())
                        .ok_or(ProviderError::InvalidRequest)?;
                    if definition.provider_name != *provider_name {
                        return Err(ProviderError::InvalidRequest);
                    }
                    blocks.push(json!({
                        "type": "tool_result",
                        "tool_use_id": call_id,
                        "content": output.to_string()
                    }));
                    index += 1;
                }
                if blocks.is_empty() {
                    return Err(ProviderError::InvalidRequest);
                }
                messages.push(json!({"role": "user", "content": blocks}));
            }
        }
    }
    Ok(messages)
}

fn anthropic_current_tool_results(
    history: &[ModelConversationMessage],
    input: &[ModelInputBlock],
    definitions: &BTreeMap<&str, &crate::ModelToolDefinition>,
) -> Result<Value, ProviderError> {
    let calls = match history.last() {
        Some(ModelConversationMessage::Assistant { tool_calls, .. }) => tool_calls,
        _ => return Err(ProviderError::InvalidRequest),
    };
    if calls.len() != input.len() {
        return Err(ProviderError::InvalidRequest);
    }
    let content = calls
        .iter()
        .zip(input)
        .map(|(call, block)| {
            exact_definition(call, definitions)?;
            let ModelInputBlock::ToolResult {
                call_id,
                tool_id,
                output,
            } = block
            else {
                return Err(ProviderError::InvalidRequest);
            };
            if call_id != &call.call_id || tool_id != &call.tool_id {
                return Err(ProviderError::InvalidRequest);
            }
            Ok(json!({
                "type": "tool_result",
                "tool_use_id": call_id,
                "content": output.to_string()
            }))
        })
        .collect::<Result<Vec<_>, ProviderError>>()?;
    Ok(json!({"role": "user", "content": content}))
}

fn exact_definition<'a>(
    call: &crate::ModelConversationToolCall,
    definitions: &'a BTreeMap<&str, &crate::ModelToolDefinition>,
) -> Result<&'a crate::ModelToolDefinition, ProviderError> {
    let definition = definitions
        .get(call.tool_id.as_str())
        .copied()
        .ok_or(ProviderError::InvalidRequest)?;
    if definition.provider_name != call.provider_name
        || definition.fingerprint != call.tool_fingerprint
    {
        return Err(ProviderError::InvalidRequest);
    }
    Ok(definition)
}

fn classify_status(status: reqwest::StatusCode) -> ProviderError {
    match status.as_u16() {
        401 | 403 => ProviderError::CredentialUnavailable,
        408 | 425 | 429 => ProviderError::RateLimited,
        500..=599 => ProviderError::Unavailable,
        _ => ProviderError::Rejected,
    }
}

struct SseFrame {
    event: String,
    data: String,
}

fn decode_sse_frame(frame: &[u8]) -> Result<Option<SseFrame>, ProviderError> {
    let frame = std::str::from_utf8(frame).map_err(|_| ProviderError::Rejected)?;
    let mut event = None;
    let mut data = String::new();
    for line in frame.lines() {
        if let Some(value) = line.strip_prefix("event:") {
            if event.is_some() {
                return Err(ProviderError::Rejected);
            }
            event = Some(value.strip_prefix(' ').unwrap_or(value).to_owned());
        } else if let Some(value) = line.strip_prefix("data:") {
            if !data.is_empty() {
                data.push('\n');
            }
            data.push_str(value.strip_prefix(' ').unwrap_or(value));
        }
    }
    if event.is_none() && data.is_empty() {
        Ok(None)
    } else {
        let event = event
            .filter(|value| !value.is_empty())
            .ok_or(ProviderError::Rejected)?;
        if data.is_empty() {
            return Err(ProviderError::Rejected);
        }
        Ok(Some(SseFrame { event, data }))
    }
}

enum ContentBlockState {
    Text,
    Tool {
        call_id: String,
        tool_id: String,
        fragments: Vec<String>,
        arguments: String,
    },
}

/// One closed `tool_use` block held back until the stop reason says whether
/// the request is complete. `arguments` is `None` when the accumulated input
/// is not a JSON object, which is what an output-limit cut leaves behind.
struct PendingToolCall {
    call_id: String,
    tool_id: String,
    fragments: Vec<String>,
    arguments: Option<Value>,
}

/// Appended when the turn stopped at the output-token limit.
const OUTPUT_LIMIT_NOTICE: &str =
    "The response stopped at the output limit, so it may be incomplete.";
/// Appended when the turn stopped because the context window was full.
const CONTEXT_WINDOW_NOTICE: &str =
    "The response stopped because the model's context window was full, so it may be incomplete.";
/// Appended when the provider paused the turn before it finished.
const PAUSED_TURN_NOTICE: &str = "The provider paused this turn before it finished, so the \
     response may be incomplete. Send a follow-up to continue.";
/// Appended when such a stop cut off one or more tool requests.
const DROPPED_TOOL_NOTICE: &str = " A tool request was cut off, so no tool was run.";

struct AnthropicEventNormalizer {
    expected_model: String,
    /// The one other identifier the deployment accepts for `expected_model`.
    pinned_snapshot: Option<String>,
    offered_tools: BTreeMap<String, String>,
    blocks: BTreeMap<u64, ContentBlockState>,
    completed_indices: BTreeSet<u64>,
    call_ids: BTreeSet<String>,
    pending_tools: Vec<PendingToolCall>,
    started: bool,
    stop_reason: Option<String>,
    input_tokens: Option<u64>,
    cached_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    maximum_output_tokens: u64,
    maximum_visible_text_bytes: usize,
    visible_text_bytes: usize,
    wire_events: usize,
}

impl AnthropicEventNormalizer {
    fn new(
        expected_model: String,
        offered_tools: BTreeMap<String, String>,
        maximum_output_tokens: u64,
    ) -> Self {
        let maximum_visible_text_bytes = usize::try_from(
            maximum_output_tokens
                .saturating_mul(64)
                .min(MAXIMUM_VISIBLE_TEXT_BYTES as u64),
        )
        .unwrap_or(MAXIMUM_VISIBLE_TEXT_BYTES);
        Self {
            expected_model,
            pinned_snapshot: None,
            offered_tools,
            blocks: BTreeMap::new(),
            completed_indices: BTreeSet::new(),
            call_ids: BTreeSet::new(),
            pending_tools: Vec::new(),
            started: false,
            stop_reason: None,
            input_tokens: None,
            cached_input_tokens: None,
            output_tokens: None,
            maximum_output_tokens,
            maximum_visible_text_bytes,
            visible_text_bytes: 0,
            wire_events: 0,
        }
    }

    fn with_pinned_snapshot(mut self, pinned_snapshot: Option<String>) -> Self {
        self.pinned_snapshot = pinned_snapshot;
        self
    }

    fn accepts_model(&self, model: Option<&str>) -> bool {
        model.is_some_and(|model| match self.pinned_snapshot.as_deref() {
            // A declared pin is exact: the requested identifier or the pinned
            // one, never another snapshot the alias later moves to.
            Some(pinned) => model == self.expected_model || model == pinned,
            None => super::http::echoed_model_matches(&self.expected_model, model),
        })
    }

    fn normalize(&mut self, frame: SseFrame) -> Result<Vec<ProviderEvent>, ProviderError> {
        self.wire_events = self
            .wire_events
            .checked_add(1)
            .filter(|count| *count <= MAXIMUM_STREAM_EVENTS)
            .ok_or(ProviderError::Rejected)?;
        let value: Value =
            serde_json::from_str(&frame.data).map_err(|_| ProviderError::Rejected)?;
        let event_type = value
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        if frame.event != event_type {
            return Err(ProviderError::Rejected);
        }
        match event_type {
            "message_start" => self.message_start(&value),
            "content_block_start" => self.content_start(&value),
            "content_block_delta" => self.content_delta(&value),
            "content_block_stop" => self.content_stop(&value),
            "message_delta" => self.message_delta(&value),
            "message_stop" => self.message_stop(),
            "ping" => Ok(Vec::new()),
            "error" => Err(classify_stream_error(&value)),
            other if self.started && self.stop_reason.is_none() && valid_event_type(other) => {
                Ok(vec![ProviderEvent::Unknown {
                    event_type: other.to_owned(),
                }])
            }
            _ => Err(ProviderError::Rejected),
        }
    }

    fn message_start(&mut self, value: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let message = value.get("message").ok_or(ProviderError::Rejected)?;
        if self.started
            || message.get("role").and_then(Value::as_str) != Some("assistant")
            || !self.accepts_model(message.get("model").and_then(Value::as_str))
            || message
                .get("content")
                .and_then(Value::as_array)
                .is_none_or(|content| !content.is_empty())
        {
            return Err(ProviderError::Rejected);
        }
        let usage = message.get("usage").ok_or(ProviderError::Rejected)?;
        let uncached_input_tokens = required_u64(usage, "input_tokens")?;
        let cache_creation_input_tokens =
            optional_nullable_u64(usage, "cache_creation_input_tokens")?;
        let cache_read_input_tokens = optional_nullable_u64(usage, "cache_read_input_tokens")?;
        // Anthropic prices cache creation as a distinct billable class. The
        // provider-neutral ledger currently has total input plus a cached-read
        // subset, so accepting a cache write would make authoritative pricing
        // inexact. This adapter never emits cache-control directives and fails
        // closed if the provider nevertheless reports a write.
        if cache_creation_input_tokens != 0 {
            return Err(ProviderError::Rejected);
        }
        self.input_tokens = Some(
            uncached_input_tokens
                .checked_add(cache_read_input_tokens)
                .ok_or(ProviderError::Rejected)?,
        );
        self.cached_input_tokens = Some(cache_read_input_tokens);
        self.started = true;
        Ok(vec![ProviderEvent::ResponseStarted { response_id: None }])
    }

    fn content_start(&mut self, value: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        if !self.started || self.stop_reason.is_some() {
            return Err(ProviderError::Rejected);
        }
        let index = required_u64(value, "index")?;
        if self.blocks.contains_key(&index) || self.completed_indices.contains(&index) {
            return Err(ProviderError::Rejected);
        }
        let block = value.get("content_block").ok_or(ProviderError::Rejected)?;
        match block.get("type").and_then(Value::as_str) {
            Some("text") => {
                let text = block
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or(ProviderError::Rejected)?;
                self.visible_text_bytes = self
                    .visible_text_bytes
                    .checked_add(text.len())
                    .filter(|bytes| *bytes <= self.maximum_visible_text_bytes)
                    .ok_or(ProviderError::Rejected)?;
                self.blocks.insert(index, ContentBlockState::Text);
                if text.is_empty() {
                    Ok(Vec::new())
                } else {
                    Ok(vec![ProviderEvent::TextDelta {
                        text: text.to_owned(),
                    }])
                }
            }
            Some("tool_use") => {
                if self.call_ids.len() >= MAXIMUM_TOOL_CALLS
                    || block
                        .get("input")
                        .is_none_or(|input| input.as_object().is_none_or(|input| !input.is_empty()))
                {
                    return Err(ProviderError::Rejected);
                }
                let call_id = required_string(block, "id")?;
                let provider_name = required_string(block, "name")?;
                let tool_id = self
                    .offered_tools
                    .get(&provider_name)
                    .cloned()
                    .ok_or(ProviderError::Rejected)?;
                if !valid_call_id(&call_id) || !self.call_ids.insert(call_id.clone()) {
                    return Err(ProviderError::Rejected);
                }
                // Tool events are held until the stop reason shows whether the
                // request was cut off; see `message_delta`.
                self.blocks.insert(
                    index,
                    ContentBlockState::Tool {
                        call_id,
                        tool_id,
                        fragments: Vec::new(),
                        arguments: String::new(),
                    },
                );
                Ok(Vec::new())
            }
            _ => Err(ProviderError::Rejected),
        }
    }

    fn content_delta(&mut self, value: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        if !self.started || self.stop_reason.is_some() {
            return Err(ProviderError::Rejected);
        }
        let index = required_u64(value, "index")?;
        let delta = value.get("delta").ok_or(ProviderError::Rejected)?;
        match (
            self.blocks.get_mut(&index),
            delta.get("type").and_then(Value::as_str),
        ) {
            (Some(ContentBlockState::Text), Some("text_delta")) => {
                let text = required_string(delta, "text")?;
                self.visible_text_bytes = self
                    .visible_text_bytes
                    .checked_add(text.len())
                    .filter(|bytes| *bytes <= self.maximum_visible_text_bytes)
                    .ok_or(ProviderError::Rejected)?;
                Ok(vec![ProviderEvent::TextDelta { text }])
            }
            (
                Some(ContentBlockState::Tool {
                    fragments,
                    arguments,
                    ..
                }),
                Some("input_json_delta"),
            ) => {
                let fragment = required_string(delta, "partial_json")?;
                if arguments.len().saturating_add(fragment.len()) > MAXIMUM_TOOL_ARGUMENT_BYTES {
                    return Err(ProviderError::Rejected);
                }
                arguments.push_str(&fragment);
                fragments.push(fragment);
                Ok(Vec::new())
            }
            _ => Err(ProviderError::Rejected),
        }
    }

    fn content_stop(&mut self, value: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        if !self.started || self.stop_reason.is_some() {
            return Err(ProviderError::Rejected);
        }
        let index = required_u64(value, "index")?;
        let block = self.blocks.remove(&index).ok_or(ProviderError::Rejected)?;
        if !self.completed_indices.insert(index) {
            return Err(ProviderError::Rejected);
        }
        if let ContentBlockState::Tool {
            call_id,
            tool_id,
            fragments,
            arguments,
        } = block
        {
            // An output-limit cut closes the block with partial input. Whether
            // that is acceptable depends on the stop reason that follows.
            self.pending_tools.push(PendingToolCall {
                call_id,
                tool_id,
                fragments,
                arguments: serde_json::from_str::<Value>(&arguments)
                    .ok()
                    .filter(Value::is_object),
            });
        }
        Ok(Vec::new())
    }

    fn message_delta(&mut self, value: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        if !self.started || !self.blocks.is_empty() || self.stop_reason.is_some() {
            return Err(ProviderError::Rejected);
        }
        let stop_reason = value
            .pointer("/delta/stop_reason")
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        let notice = match stop_reason {
            "tool_use" => {
                if self.pending_tools.is_empty()
                    || self
                        .pending_tools
                        .iter()
                        .any(|call| call.arguments.is_none())
                {
                    return Err(ProviderError::Rejected);
                }
                None
            }
            "end_turn" | "stop_sequence" | "refusal" => {
                if !self.pending_tools.is_empty() {
                    return Err(ProviderError::Rejected);
                }
                None
            }
            // The provider spent the tokens and ended the turn early. The turn
            // completes metered with what was said and a visible notice; any
            // tool request in it is dropped, never dispatched, because its
            // input may be cut off. `pause_turn` is normally a server-tool
            // pause; this adapter offers none, so the turn cannot be resumed
            // as-is and ends the same way.
            "max_tokens" => Some(OUTPUT_LIMIT_NOTICE),
            "model_context_window_exceeded" => Some(CONTEXT_WINDOW_NOTICE),
            "pause_turn" => Some(PAUSED_TURN_NOTICE),
            _ => return Err(ProviderError::Rejected),
        };
        self.output_tokens = value
            .pointer("/usage/output_tokens")
            .and_then(Value::as_u64);
        if self
            .output_tokens
            .is_none_or(|tokens| tokens > self.maximum_output_tokens)
        {
            return Err(ProviderError::Rejected);
        }
        self.stop_reason = Some(stop_reason.to_owned());
        let pending = std::mem::take(&mut self.pending_tools);
        if let Some(notice) = notice {
            let mut text = String::new();
            if self.visible_text_bytes > 0 {
                text.push_str("\n\n");
            }
            text.push_str(notice);
            if !pending.is_empty() {
                text.push_str(DROPPED_TOOL_NOTICE);
            }
            // The notice is visible text and counts against the same bound.
            self.visible_text_bytes = self
                .visible_text_bytes
                .checked_add(text.len())
                .filter(|bytes| *bytes <= self.maximum_visible_text_bytes)
                .ok_or(ProviderError::Rejected)?;
            return Ok(vec![ProviderEvent::TextDelta { text }]);
        }
        let mut events = Vec::new();
        for call in pending {
            let arguments = call.arguments.ok_or(ProviderError::Rejected)?;
            events.push(ProviderEvent::ToolCallStarted {
                call_id: call.call_id.clone(),
                tool_id: call.tool_id,
            });
            events.extend(call.fragments.into_iter().map(|delta| {
                ProviderEvent::ToolArgumentsDelta {
                    call_id: call.call_id.clone(),
                    delta,
                }
            }));
            events.push(ProviderEvent::ToolCallCompleted {
                call_id: call.call_id,
                arguments,
            });
        }
        Ok(events)
    }

    fn message_stop(&mut self) -> Result<Vec<ProviderEvent>, ProviderError> {
        if !self.started
            || !self.blocks.is_empty()
            || self.stop_reason.is_none()
            || self.input_tokens.is_none()
            || self.cached_input_tokens.is_none()
            || self.output_tokens.is_none()
        {
            return Err(ProviderError::Rejected);
        }
        self.started = false;
        Ok(vec![
            ProviderEvent::Usage {
                input_tokens: self.input_tokens.take().ok_or(ProviderError::Rejected)?,
                output_tokens: self.output_tokens.take().ok_or(ProviderError::Rejected)?,
                cached_input_tokens: self
                    .cached_input_tokens
                    .take()
                    .ok_or(ProviderError::Rejected)?,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ])
    }

    fn finish(&self) -> Result<(), ProviderError> {
        if !self.started && self.stop_reason.is_some() && self.blocks.is_empty() {
            Ok(())
        } else {
            Err(ProviderError::Unavailable)
        }
    }
}

fn normalized_stream(
    response: reqwest::Response,
    expected_model: String,
    pinned_snapshot: Option<String>,
    offered_tools: BTreeMap<String, String>,
    maximum_output_tokens: u64,
) -> ProviderEventStream {
    Box::pin(async_stream::try_stream! {
        let mut bytes = response.bytes_stream();
        let mut decoder = SseDecoder::new(MAXIMUM_SSE_EVENT_BYTES);
        let mut normalizer = AnthropicEventNormalizer::new(
            expected_model,
            offered_tools,
            maximum_output_tokens,
        )
        .with_pinned_snapshot(pinned_snapshot);
        while let Some(chunk) = bytes.next().await {
            let chunk = chunk.map_err(|_| ProviderError::Unavailable)?;
            for frame in decoder.push_frames(&chunk, decode_sse_frame)? {
                for event in normalizer.normalize(frame)? {
                    yield event;
                }
            }
        }
        decoder.finish()?;
        normalizer.finish()?;
    })
}

fn required_string(value: &Value, field: &str) -> Result<String, ProviderError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(ProviderError::Rejected)
}

fn required_u64(value: &Value, field: &str) -> Result<u64, ProviderError> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)
}

fn optional_nullable_u64(value: &Value, field: &str) -> Result<u64, ProviderError> {
    match value.get(field) {
        None | Some(Value::Null) => Ok(0),
        Some(value) => value.as_u64().ok_or(ProviderError::Rejected),
    }
}

fn valid_call_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}

fn valid_event_type(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn classify_stream_error(value: &Value) -> ProviderError {
    match value.pointer("/error/type").and_then(Value::as_str) {
        Some("authentication_error" | "permission_error") => ProviderError::CredentialUnavailable,
        Some("rate_limit_error") => ProviderError::RateLimited,
        Some("api_error" | "overloaded_error" | "timeout_error") => ProviderError::Unavailable,
        _ => ProviderError::Rejected,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use futures::TryStreamExt;
    use secrecy::SecretString;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    use super::*;
    use crate::{
        AiBudgetAmounts, AiBudgetReservation, AiBudgetReservationId, AiDataSourceRef,
        AiDestinationTrust, AiEgressCapability, AiEgressDecision, AiEgressManifest, AiRunId,
        AiScope, AiSessionId, AiSourceTrust, DataClassification, ModelConversationToolCall,
        ModelToolDefinition, SecretError,
    };

    struct TestSecrets(SecretRef, String);

    #[async_trait]
    impl AiSecretStore for TestSecrets {
        async fn resolve(&self, reference: &SecretRef) -> Result<SecretString, SecretError> {
            if reference == &self.0 {
                Ok(SecretString::from(self.1.clone()))
            } else {
                Err(SecretError::Unavailable)
            }
        }

        async fn put(
            &self,
            _reference: Option<&SecretRef>,
            _value: SecretString,
        ) -> Result<SecretRef, SecretError> {
            Err(SecretError::ReadOnly)
        }

        async fn delete(&self, _reference: &SecretRef) -> Result<(), SecretError> {
            Err(SecretError::ReadOnly)
        }
    }

    struct LoopbackPolicy(String);

    impl AiProviderEndpointPolicy for LoopbackPolicy {
        fn authorize_endpoint(&self, kind: AiProviderKindInput, normalized_url: &str) -> bool {
            kind == AiProviderKindInput::Anthropic && normalized_url == self.0
        }
    }

    fn test_provider(endpoint: &str) -> AnthropicProvider {
        let reference =
            SecretRef::parse("anthropic/test").expect("test secret reference should parse");
        AnthropicProvider::with_endpoint(
            AnthropicProviderConfig::new(reference.clone()),
            Arc::new(LoopbackPolicy(endpoint.to_owned())),
            Arc::new(TestSecrets(reference, "synthetic-anthropic-key".to_owned())),
            endpoint,
        )
        .expect("loopback Anthropic provider should build")
    }

    fn definition() -> ModelToolDefinition {
        ModelToolDefinition {
            tool_id: "records.read".to_owned(),
            provider_name: "records_read".to_owned(),
            fingerprint: "records-read-v1".to_owned(),
            description: "Read one authorized record".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"recordId": {"type": "string"}},
                "required": ["recordId"],
                "additionalProperties": false
            }),
            strict: true,
            defer_loading: false,
        }
    }

    fn initial_request() -> ModelRequest {
        ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Use only authorized records.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "Read record 54".to_owned(),
            }],
            continuation: None,
            continuation_mode: ModelContinuationMode::StatelessReplay,
            tools: vec![definition()],
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(128),
        }
    }

    fn context(request: &ModelRequest, destination: &str) -> ProviderRequestContext {
        let session_id = AiSessionId::new();
        let run_id = AiRunId::new();
        let attempt_id = uuid::Uuid::new_v4();
        let manifest = AiEgressManifest {
            provider_profile_id: "anthropic-profile".to_owned(),
            provider_kind: ProviderKind::Anthropic.as_str().to_owned(),
            model: request.model.clone(),
            destination: destination.to_owned(),
            destination_trust: AiDestinationTrust::ManagedProvider,
            capability: AiEgressCapability::ModelInference,
            scope: AiScope::new("project", "anthropic-test"),
            session_id: Some(session_id),
            run_id: Some(run_id),
            sources: vec![AiDataSourceRef {
                kind: "message".to_owned(),
                reference: "synthetic".to_owned(),
                classification: DataClassification::Public,
                trust: AiSourceTrust::UserProvided,
            }],
            estimated_bytes: request.conservative_egress_bytes(),
            estimated_tokens: 100,
            attachment_count: 0,
            purpose: "test".to_owned(),
            retention: "none".to_owned(),
            residency: None,
            policy_version: "test".to_owned(),
            consent_reference: None,
        };
        let proof = AiEgressDecision::allow(&manifest, "test", "test-user")
            .authorize(&manifest)
            .expect("manifest should authorize");
        let budget = AiBudgetReservation::new_reserved(
            AiBudgetReservationId::new(),
            run_id,
            attempt_id,
            1,
            ProviderKind::Anthropic,
            &request.model,
            "test-pricing-v1",
            AiBudgetAmounts {
                input_tokens: 1_000,
                output_tokens: 1_000,
                runs: 1,
                ..AiBudgetAmounts::default()
            },
            time::OffsetDateTime::now_utc() + time::Duration::hours(1),
        )
        .expect("budget should validate")
        .authorize_provider_call(
            run_id,
            attempt_id,
            1,
            &ProviderKind::Anthropic,
            &request.model,
            request
                .maximum_output_tokens
                .expect("test request should have output bound"),
            0,
            time::OffsetDateTime::now_utc(),
        )
        .expect("budget should authorize");
        ProviderRequestContext::new(session_id, run_id, "test", budget, manifest, proof)
            .expect("context should validate")
    }

    async fn mock_server(
        status: &'static str,
        content_type: &'static str,
        body: String,
    ) -> (
        String,
        oneshot::Receiver<Vec<u8>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener should bind");
        let address = listener.local_addr().expect("listener should have address");
        let (request_tx, request_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("request should connect");
            let mut request = vec![0_u8; 128 * 1024];
            let count = socket
                .read(&mut request)
                .await
                .expect("request should read");
            request.truncate(count);
            let _ = request_tx.send(request);
            let headers = format!(
                "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            socket
                .write_all(headers.as_bytes())
                .await
                .expect("headers should write");
            socket
                .write_all(body.as_bytes())
                .await
                .expect("body should write");
        });
        (format!("http://{address}/v1/messages"), request_rx, task)
    }

    #[test]
    fn stateless_history_tools_and_structured_output_map_exactly() {
        let provider = test_provider("http://127.0.0.1:1/v1/messages");
        let tool = definition();
        let first = ModelConversationToolCall {
            call_id: "toolu-first".to_owned(),
            tool_id: tool.tool_id.clone(),
            provider_name: tool.provider_name.clone(),
            tool_fingerprint: tool.fingerprint.clone(),
            arguments: json!({"recordId": "54"}),
        };
        let second = ModelConversationToolCall {
            call_id: "toolu-second".to_owned(),
            tool_id: tool.tool_id.clone(),
            provider_name: tool.provider_name.clone(),
            tool_fingerprint: tool.fingerprint.clone(),
            arguments: json!({"recordId": "55"}),
        };
        let current = ModelConversationToolCall {
            call_id: "toolu-current".to_owned(),
            tool_id: tool.tool_id.clone(),
            provider_name: tool.provider_name.clone(),
            tool_fingerprint: tool.fingerprint.clone(),
            arguments: json!({"recordId": "56"}),
        };
        let request = ModelRequest {
            model: "test-model".to_owned(),
            instructions: Vec::new(),
            input: vec![ModelInputBlock::ToolResult {
                call_id: current.call_id.clone(),
                tool_id: current.tool_id.clone(),
                output: json!({"recordId": "56", "subject": "current"}),
            }],
            continuation: Some(ModelContinuation::StatelessConversation {
                instructions: vec!["Use only authorized records.".to_owned()],
                messages: vec![
                    ModelConversationMessage::User {
                        content: vec![ModelInputBlock::Text {
                            text: "Read three records".to_owned(),
                        }],
                    },
                    ModelConversationMessage::Assistant {
                        content: "I will read the first two.".to_owned(),
                        tool_calls: vec![first.clone(), second.clone()],
                    },
                    ModelConversationMessage::Tool {
                        call_id: first.call_id.clone(),
                        tool_id: first.tool_id.clone(),
                        provider_name: first.provider_name.clone(),
                        output: json!({"recordId": "54"}),
                    },
                    ModelConversationMessage::Tool {
                        call_id: second.call_id.clone(),
                        tool_id: second.tool_id.clone(),
                        provider_name: second.provider_name.clone(),
                        output: json!({"recordId": "55"}),
                    },
                    ModelConversationMessage::Assistant {
                        content: String::new(),
                        tool_calls: vec![current.clone()],
                    },
                ],
            }),
            continuation_mode: ModelContinuationMode::StatelessReplay,
            tools: vec![tool],
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(256),
        };
        let body = provider
            .request_body(&request)
            .expect("exact stateless history should map");
        assert_eq!(body["system"], "Use only authorized records.");
        assert_eq!(body["tools"][0]["name"], "records_read");
        assert_eq!(body["tools"][0]["strict"], true);
        assert_eq!(body["messages"].as_array().map(Vec::len), Some(5));
        assert_eq!(body["messages"][1]["content"][1]["id"], "toolu-first");
        assert_eq!(body["messages"][2]["role"], "user");
        assert_eq!(
            body["messages"][2]["content"].as_array().map(Vec::len),
            Some(2)
        );
        assert_eq!(
            body["messages"][4]["content"][0]["tool_use_id"],
            "toolu-current"
        );

        let structured = ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Return the requested structure.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "Summarize this synthetic record.".to_owned(),
            }],
            continuation: None,
            continuation_mode: ModelContinuationMode::ProviderRetained,
            tools: Vec::new(),
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: Some(json!({
                "type": "object",
                "properties": {"summary": {"type": "string"}},
                "required": ["summary"],
                "additionalProperties": false
            })),
            maximum_output_tokens: Some(128),
        };
        let structured_body = provider
            .request_body(&structured)
            .expect("structured text request should map");
        assert_eq!(
            structured_body["output_config"]["format"]["type"],
            "json_schema"
        );

        let mut non_strict = initial_request();
        non_strict.tools[0].strict = false;
        assert!(matches!(
            provider.request_body(&non_strict),
            Err(ProviderError::Unsupported)
        ));
    }

    #[tokio::test]
    async fn messages_sse_normalizes_text_tools_and_cumulative_usage() {
        let body = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-test\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"usage\":{\"input_tokens\":12,\"output_tokens\":1,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":2}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Checking.\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu-test\",\"name\":\"records_read\",\"input\":{}}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"recordId\\\":\\\"54\\\"}\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":7}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        )
        .to_owned();
        let (endpoint, request_rx, server) = mock_server("200 OK", "text/event-stream", body).await;
        let provider = test_provider(&endpoint);
        let request = initial_request();
        let events = provider
            .stream(request.clone().into(), context(&request, &endpoint))
            .await
            .expect("Anthropic stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("Anthropic stream should normalize");
        assert_eq!(
            events,
            vec![
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::TextDelta {
                    text: "Checking.".to_owned(),
                },
                ProviderEvent::ToolCallStarted {
                    call_id: "toolu-test".to_owned(),
                    tool_id: "records.read".to_owned(),
                },
                ProviderEvent::ToolArgumentsDelta {
                    call_id: "toolu-test".to_owned(),
                    delta: "{\"recordId\":\"54\"}".to_owned(),
                },
                ProviderEvent::ToolCallCompleted {
                    call_id: "toolu-test".to_owned(),
                    arguments: json!({"recordId": "54"}),
                },
                ProviderEvent::Usage {
                    input_tokens: 14,
                    output_tokens: 7,
                    cached_input_tokens: 2,
                },
                ProviderEvent::ResponseCompleted { response_id: None },
            ]
        );
        let request_bytes = request_rx.await.expect("request should be captured");
        let request_text = String::from_utf8(request_bytes).expect("request should be UTF-8");
        let request_lower = request_text.to_ascii_lowercase();
        assert!(request_lower.contains("x-api-key: synthetic-anthropic-key"));
        assert!(request_lower.contains("anthropic-version: 2023-06-01"));
        assert!(request_text.contains("\"name\":\"records_read\""));
        server.await.expect("mock server should finish");
    }

    #[tokio::test]
    async fn custom_endpoints_are_policy_checked_and_bind_the_egress_destination() {
        let reference = SecretRef::parse("anthropic/test").expect("reference should parse");
        let secrets: Arc<dyn AiSecretStore> = Arc::new(TestSecrets(
            reference.clone(),
            "synthetic-anthropic-key".to_owned(),
        ));
        let gateway = "https://gateway.example/anthropic/v1/messages";
        assert!(matches!(
            AnthropicProvider::with_endpoint(
                AnthropicProviderConfig::new(reference.clone()),
                Arc::new(LoopbackPolicy(
                    "https://other.example/v1/messages".to_owned()
                )),
                secrets.clone(),
                gateway,
            ),
            Err(ProviderError::InvalidConfiguration(_))
        ));
        for unsafe_endpoint in [
            "ftp://gateway.example/v1/messages",
            "https://user:pass@gateway.example/v1/messages",
            "https://gateway.example/v1/messages?key=1",
            "https://gateway.example/v1/messages#fragment",
            "https://gateway.example/",
            "https:///v1/messages",
        ] {
            assert!(
                AnthropicProvider::with_endpoint(
                    AnthropicProviderConfig::new(reference.clone()),
                    Arc::new(LoopbackPolicy(unsafe_endpoint.to_owned())),
                    secrets.clone(),
                    unsafe_endpoint,
                )
                .is_err(),
                "{unsafe_endpoint}"
            );
        }
        let provider = AnthropicProvider::with_endpoint(
            AnthropicProviderConfig::new(reference.clone()),
            Arc::new(LoopbackPolicy(gateway.to_owned())),
            secrets.clone(),
            gateway,
        )
        .expect("approved gateway should build");
        assert!(format!("{provider:?}").contains("<deployment-authorized>"));
        assert!(!format!("{provider:?}").contains("gateway.example"));
        // A manifest approved for the default destination cannot reach a gateway.
        let request = initial_request();
        assert!(matches!(
            provider
                .stream(request.clone().into(), context(&request, "anthropic"))
                .await,
            Err(ProviderError::EgressDenied)
        ));

        // The default constructor keeps the fixed official endpoint and checks.
        let official = AnthropicProvider::new(AnthropicProviderConfig::new(reference), secrets)
            .expect("default provider should build");
        assert_eq!(official.endpoint, ANTHROPIC_MESSAGES_ENDPOINT);
        assert!(official.bound_destination.is_none());
        assert!(format!("{official:?}").contains("<official>"));
    }

    #[tokio::test]
    async fn http_and_stream_failures_are_safely_classified() {
        let request = initial_request();
        let (endpoint, _request_rx, server) =
            mock_server("401 Unauthorized", "application/json", "{}".to_owned()).await;
        let provider = test_provider(&endpoint);
        assert!(matches!(
            provider
                .stream(request.clone().into(), context(&request, &endpoint))
                .await,
            Err(ProviderError::CredentialUnavailable)
        ));
        server.await.expect("401 server should finish");

        let (endpoint, _request_rx, server) =
            mock_server("529 Overloaded", "application/json", "{}".to_owned()).await;
        let provider = test_provider(&endpoint);
        assert!(matches!(
            provider
                .stream(request.clone().into(), context(&request, &endpoint))
                .await,
            Err(ProviderError::Unavailable)
        ));
        server.await.expect("529 server should finish");

        let mut normalizer = AnthropicEventNormalizer::new(
            "test-model".to_owned(),
            [("records_read".to_owned(), "records.read".to_owned())]
                .into_iter()
                .collect(),
            128,
        );
        normalizer
            .normalize(SseFrame {
                event: "message_start".to_owned(),
                data: json!({
                    "type": "message_start",
                    "message": {
                        "role": "assistant",
                        "model": "test-model",
                        "content": [],
                        "usage": {"input_tokens": 1}
                    }
                })
                .to_string(),
            })
            .expect("message should start");
        assert!(matches!(
            normalizer.normalize(SseFrame {
                event: "content_block_start".to_owned(),
                data: json!({
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": {"type": "thinking", "thinking": "hidden"}
                })
                .to_string(),
            }),
            Err(ProviderError::Rejected)
        ));

        let mut cache_write =
            AnthropicEventNormalizer::new("test-model".to_owned(), BTreeMap::new(), 128);
        assert!(matches!(
            cache_write.normalize(SseFrame {
                event: "message_start".to_owned(),
                data: json!({
                    "type": "message_start",
                    "message": {
                        "role": "assistant",
                        "model": "test-model",
                        "content": [],
                        "usage": {
                            "input_tokens": 1,
                            "cache_creation_input_tokens": 2,
                            "cache_read_input_tokens": 0
                        }
                    }
                })
                .to_string(),
            }),
            Err(ProviderError::Rejected)
        ));
    }

    fn start_with_model(
        normalizer: &mut AnthropicEventNormalizer,
        model: &str,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        normalizer.message_start(&json!({"message": {
            "role": "assistant",
            "model": model,
            "content": [],
            "usage": {"input_tokens": 1}
        }}))
    }

    #[test]
    fn a_dated_snapshot_of_the_requested_model_or_a_declared_pin_is_accepted() {
        let exact = || AnthropicEventNormalizer::new("model-alias".into(), BTreeMap::new(), 128);
        // Anthropic answers an alias with the dated snapshot it resolves to.
        assert!(start_with_model(&mut exact(), "model-alias").is_ok());
        assert!(start_with_model(&mut exact(), "model-alias-20250101").is_ok());
        let latest = || AnthropicEventNormalizer::new("model-latest".into(), BTreeMap::new(), 128);
        assert!(start_with_model(&mut latest(), "model-20250101").is_ok());
        assert!(start_with_model(&mut latest(), "model-latest").is_ok());

        // A declared pin is exact: only the requested identifier or the pinned
        // one, never another dated snapshot the alias moves to.
        let pinned = || exact().with_pinned_snapshot(Some("model-alias-20250101".to_owned()));
        assert!(start_with_model(&mut pinned(), "model-alias").is_ok());
        assert!(start_with_model(&mut pinned(), "model-alias-20250101").is_ok());
        assert!(matches!(
            start_with_model(&mut pinned(), "model-alias-20260101"),
            Err(ProviderError::Rejected)
        ));
        // Unpinned, the same newer snapshot is accepted.
        assert!(start_with_model(&mut exact(), "model-alias-20260101").is_ok());
        // Another family, a prefix-sharing model or a malformed date is refused.
        for other in [
            "model-alias-2025010",
            "model-alias-202501011",
            "model-alias-20250101-extra",
            "model-alias-x-20250101",
            "model-alias20250101",
            "model-alias-2025a101",
            "model-20250101",
            "another-model",
            "",
        ] {
            assert!(
                matches!(
                    start_with_model(&mut pinned(), other),
                    Err(ProviderError::Rejected)
                ),
                "{other:?} must be refused"
            );
        }
        assert!(matches!(
            start_with_model(&mut latest(), "model-latest-20250101-x"),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn snapshot_mappings_are_validated_and_single_valued() {
        let provider = || test_provider("http://127.0.0.1:9/v1/messages");
        let mapped = provider()
            .with_model_snapshot("model-alias", "model-alias-20250101")
            .expect("a pinned snapshot is accepted");
        assert_eq!(
            mapped
                .model_snapshots
                .get("model-alias")
                .map(String::as_str),
            Some("model-alias-20250101")
        );
        assert!(
            mapped
                .with_model_snapshot("model-alias", "model-alias-20260101")
                .is_err(),
            "one requested identifier pins one snapshot"
        );
        for (requested, snapshot) in [
            ("", "model-alias-20250101"),
            ("model-alias", ""),
            ("model-alias", "model-alias"),
            ("model alias", "model-alias-20250101"),
            ("model-alias", "model/alias"),
        ] {
            assert!(provider().with_model_snapshot(requested, snapshot).is_err());
        }
        let long = "m".repeat(129);
        assert!(provider().with_model_snapshot(long, "model-alias").is_err());
    }

    fn frames(
        normalizer: &mut AnthropicEventNormalizer,
        values: Vec<Value>,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let mut events = Vec::new();
        for value in values {
            let event = value["type"].as_str().expect("frame type").to_owned();
            events.extend(normalizer.normalize(SseFrame {
                event,
                data: value.to_string(),
            })?);
        }
        Ok(events)
    }

    fn tool_normalizer() -> AnthropicEventNormalizer {
        AnthropicEventNormalizer::new(
            "test-model".into(),
            [("records_read".to_owned(), "records.read".to_owned())]
                .into_iter()
                .collect(),
            128,
        )
    }

    fn started() -> Value {
        json!({"type": "message_start", "message": {
            "role": "assistant", "model": "test-model", "content": [],
            "usage": {"input_tokens": 3}
        }})
    }

    fn text_block(index: u64, text: &str) -> Vec<Value> {
        vec![
            json!({"type": "content_block_start", "index": index,
                "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": index,
                "delta": {"type": "text_delta", "text": text}}),
            json!({"type": "content_block_stop", "index": index}),
        ]
    }

    fn tool_block(index: u64, call_id: &str, partial_json: &str) -> Vec<Value> {
        vec![
            json!({"type": "content_block_start", "index": index,
                "content_block": {"type": "tool_use", "id": call_id, "name": "records_read", "input": {}}}),
            json!({"type": "content_block_delta", "index": index,
                "delta": {"type": "input_json_delta", "partial_json": partial_json}}),
            json!({"type": "content_block_stop", "index": index}),
        ]
    }

    fn stopped(reason: &str) -> Vec<Value> {
        vec![
            json!({"type": "message_delta",
                "delta": {"stop_reason": reason, "stop_sequence": null},
                "usage": {"output_tokens": 5}}),
            json!({"type": "message_stop"}),
        ]
    }

    fn visible_text(events: &[ProviderEvent]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn assert_metered_completion(events: &[ProviderEvent]) {
        assert!(
            events.iter().any(|event| matches!(
                event,
                ProviderEvent::Usage {
                    input_tokens: 3,
                    output_tokens: 5,
                    cached_input_tokens: 0
                }
            )),
            "usage must be reported: {events:?}"
        );
        assert!(matches!(
            events.last(),
            Some(ProviderEvent::ResponseCompleted { response_id: None })
        ));
    }

    fn has_tool_events(events: &[ProviderEvent]) -> bool {
        events.iter().any(|event| {
            matches!(
                event,
                ProviderEvent::ToolCallStarted { .. }
                    | ProviderEvent::ToolArgumentsDelta { .. }
                    | ProviderEvent::ToolCallCompleted { .. }
            )
        })
    }

    #[test]
    fn a_paused_turn_completes_metered_with_a_visible_notice() {
        let mut values = vec![started()];
        values.extend(text_block(0, "partial answer"));
        values.extend(stopped("pause_turn"));
        let events = frames(&mut tool_normalizer(), values).expect("pause_turn is accepted");
        let text = visible_text(&events);
        assert!(text.starts_with("partial answer\n\n"), "{text:?}");
        assert!(text.contains("paused"), "{text:?}");
        assert_metered_completion(&events);
    }

    #[test]
    fn output_limit_stops_complete_metered_and_say_the_answer_may_be_incomplete() {
        for reason in ["max_tokens", "model_context_window_exceeded"] {
            let mut values = vec![started()];
            values.extend(text_block(0, "partial answer"));
            values.extend(stopped(reason));
            let events = frames(&mut tool_normalizer(), values).expect("text stop is accepted");
            let text = visible_text(&events);
            assert!(text.starts_with("partial answer\n\n"), "{reason}: {text:?}");
            assert!(text.contains("may be incomplete"), "{reason}: {text:?}");
            assert_metered_completion(&events);
        }
        // A configured stop sequence ends a complete answer: no notice.
        let mut values = vec![started()];
        values.extend(text_block(0, "answer"));
        values.extend(stopped("stop_sequence"));
        let events = frames(&mut tool_normalizer(), values).expect("stop_sequence is accepted");
        assert_eq!(visible_text(&events), "answer");
        assert_metered_completion(&events);
    }

    #[test]
    fn a_tool_request_cut_off_by_the_output_limit_is_dropped_not_dispatched() {
        for reason in ["max_tokens", "pause_turn", "model_context_window_exceeded"] {
            let mut values = vec![started()];
            values.extend(text_block(0, "looking"));
            values.extend(tool_block(1, "toolu_complete", r#"{"id":"1"}"#));
            values.extend(tool_block(2, "toolu_cut", r#"{"id":"#));
            values.extend(stopped(reason));
            let events =
                frames(&mut tool_normalizer(), values).expect("a truncated tool turn is accepted");
            assert!(!has_tool_events(&events), "{reason}: {events:?}");
            let text = visible_text(&events);
            assert!(text.contains("no tool was run"), "{reason}: {text:?}");
            assert_metered_completion(&events);
        }
        // Without any visible text the notice carries no leading separator.
        let mut values = vec![started()];
        values.extend(tool_block(0, "toolu_cut", r#"{"id":"#));
        values.extend(stopped("max_tokens"));
        let events = frames(&mut tool_normalizer(), values).expect("accepted");
        assert!(!visible_text(&events).starts_with('\n'));
    }

    #[test]
    fn the_notice_counts_against_the_visible_text_bound() {
        // One output token allows 64 visible bytes; the notice is longer.
        let mut tight = AnthropicEventNormalizer::new("test-model".into(), BTreeMap::new(), 1);
        let mut values = vec![started()];
        values.extend(stopped("max_tokens"));
        // `stopped` reports five output tokens, above this bound, so use one.
        values[1]["usage"]["output_tokens"] = json!(1);
        assert!(matches!(
            frames(&mut tight, values),
            Err(ProviderError::Rejected)
        ));
        let mut roomy = tool_normalizer();
        let mut values = vec![started()];
        values.extend(stopped("max_tokens"));
        let events = frames(&mut roomy, values).expect("the notice fits");
        assert_eq!(roomy.visible_text_bytes, visible_text(&events).len());
    }

    #[test]
    fn complete_tool_requests_are_released_in_order_only_on_tool_use() {
        let mut values = vec![started()];
        values.extend(tool_block(0, "toolu_a", r#"{"id":"1"}"#));
        values.extend(tool_block(1, "toolu_b", r#"{"id":"2"}"#));
        values.extend(stopped("tool_use"));
        let events = frames(&mut tool_normalizer(), values).expect("tool_use is accepted");
        let calls = events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::ToolCallStarted { call_id, tool_id } => {
                    Some(format!("start:{call_id}:{tool_id}"))
                }
                ProviderEvent::ToolArgumentsDelta { call_id, delta } => {
                    Some(format!("delta:{call_id}:{delta}"))
                }
                ProviderEvent::ToolCallCompleted { call_id, arguments } => {
                    Some(format!("done:{call_id}:{arguments}"))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            calls,
            [
                "start:toolu_a:records.read",
                r#"delta:toolu_a:{"id":"1"}"#,
                r#"done:toolu_a:{"id":"1"}"#,
                "start:toolu_b:records.read",
                r#"delta:toolu_b:{"id":"2"}"#,
                r#"done:toolu_b:{"id":"2"}"#,
            ]
        );
        assert_eq!(visible_text(&events), "");
        assert_metered_completion(&events);

        // Truncated arguments are never released as a finished request.
        for reason in ["tool_use", "end_turn", "stop_sequence", "refusal"] {
            let mut values = vec![started()];
            values.extend(tool_block(0, "toolu_cut", r#"{"id":"#));
            values.extend(stopped(reason));
            assert!(
                matches!(
                    frames(&mut tool_normalizer(), values),
                    Err(ProviderError::Rejected)
                ),
                "{reason}"
            );
        }
        // A finished answer cannot carry a tool request.
        let mut values = vec![started()];
        values.extend(tool_block(0, "toolu_a", r#"{"id":"1"}"#));
        values.extend(stopped("end_turn"));
        assert!(matches!(
            frames(&mut tool_normalizer(), values),
            Err(ProviderError::Rejected)
        ));
        // An unknown stop reason stays refused.
        let mut values = vec![started()];
        values.extend(text_block(0, "answer"));
        values.extend(stopped("something_new"));
        assert!(matches!(
            frames(&mut tool_normalizer(), values),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn stream_output_and_forward_compatibility_are_bounded() {
        let start = |normalizer: &mut AnthropicEventNormalizer| {
            normalizer.normalize(SseFrame {
                event: "message_start".to_owned(),
                data: json!({
                    "type": "message_start",
                    "message": {
                        "role": "assistant",
                        "model": "test-model",
                        "content": [],
                        "usage": {"input_tokens": 1}
                    }
                })
                .to_string(),
            })
        };

        let mut oversized_text =
            AnthropicEventNormalizer::new("test-model".to_owned(), BTreeMap::new(), 1);
        start(&mut oversized_text).expect("bounded response should start");
        assert!(matches!(
            oversized_text.normalize(SseFrame {
                event: "content_block_start".to_owned(),
                data: json!({
                    "type": "content_block_start",
                    "index": 0,
                    "content_block": {"type": "text", "text": "x".repeat(65)}
                })
                .to_string(),
            }),
            Err(ProviderError::Rejected)
        ));

        let mut oversized_usage =
            AnthropicEventNormalizer::new("test-model".to_owned(), BTreeMap::new(), 1);
        start(&mut oversized_usage).expect("bounded response should start");
        assert!(matches!(
            oversized_usage.normalize(SseFrame {
                event: "message_delta".to_owned(),
                data: json!({
                    "type": "message_delta",
                    "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                    "usage": {"output_tokens": 2}
                })
                .to_string(),
            }),
            Err(ProviderError::Rejected)
        ));

        let mut unknown =
            AnthropicEventNormalizer::new("test-model".to_owned(), BTreeMap::new(), 1);
        start(&mut unknown).expect("bounded response should start");
        let event_type = "x".repeat(201);
        assert!(matches!(
            unknown.normalize(SseFrame {
                event: event_type.clone(),
                data: json!({"type": event_type}).to_string(),
            }),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn debug_formatted_request_does_not_reveal_api_key() {
        let provider = test_provider("http://127.0.0.1:1/v1/messages");
        let body = provider
            .request_body(&initial_request())
            .expect("request body should build");
        let sentinel = "sk-ant-synthetic-secret-value-never-log";
        let secret = SecretString::from(sentinel.to_owned());
        let built = provider
            .build_stream_request(&body, &secret)
            .expect("stream request should build");
        let header = built
            .headers()
            .get("x-api-key")
            .expect("x-api-key header should be present");
        assert!(header.is_sensitive(), "x-api-key must be marked sensitive");
        let debug_request = format!("{built:?}");
        let debug_headers = format!("{:?}", built.headers());
        assert!(
            !debug_request.contains(sentinel),
            "Debug output of Anthropic request must not reveal API key: {debug_request}"
        );
        assert!(
            !debug_headers.contains(sentinel),
            "Debug output of Anthropic headers must not reveal API key: {debug_headers}"
        );
    }

    #[tokio::test]
    async fn empty_and_whitespace_secrets_are_refused() {
        let request = initial_request();
        let reference = SecretRef::parse("anthropic/empty-test").expect("reference should parse");
        for bad_secret in ["", "   ", "\t  "] {
            let (endpoint, _request_rx, server) =
                mock_server("200 OK", "text/event-stream", String::new()).await;
            let provider = AnthropicProvider::with_endpoint(
                AnthropicProviderConfig::new(reference.clone()),
                Arc::new(LoopbackPolicy(endpoint.clone())),
                Arc::new(TestSecrets(reference.clone(), bad_secret.to_owned())),
                &endpoint,
            )
            .expect("provider should build");
            let result = provider
                .stream(request.clone().into(), context(&request, &endpoint))
                .await;
            server.abort();
            assert!(
                matches!(result, Err(ProviderError::InvalidConfiguration(_))),
                "empty or whitespace secret {bad_secret:?} must be refused"
            );
        }
    }

    #[tokio::test]
    async fn prepare_dispatch_refuses_empty_and_whitespace_secrets() {
        let request = initial_request();
        let reference =
            SecretRef::parse("anthropic/prepare-empty-test").expect("reference should parse");
        let endpoint = "http://127.0.0.1:1/v1/messages";
        for bad_secret in ["", "   ", "\t  ", "bad\r\nkey"] {
            let provider = AnthropicProvider::with_endpoint(
                AnthropicProviderConfig::new(reference.clone()),
                Arc::new(LoopbackPolicy(endpoint.to_owned())),
                Arc::new(TestSecrets(reference.clone(), bad_secret.to_owned())),
                endpoint,
            )
            .expect("provider should build");
            let ctx = context(&request, endpoint);
            assert!(
                matches!(
                    provider.prepare_dispatch(&request, &ctx).await,
                    Err(ProviderError::InvalidConfiguration(_))
                ),
                "prepare_dispatch must refuse invalid secret {bad_secret:?}"
            );
            assert!(
                matches!(
                    provider.dispatch(request.clone().into(), ctx).await,
                    crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(
                        ProviderError::InvalidConfiguration(_)
                    )
                ),
                "dispatch must report RejectedBeforeDispatch for invalid secret {bad_secret:?}"
            );
        }
    }

    #[tokio::test]
    async fn expired_entity_reference_deadline_sends_unavailable_marker() {
        let sse_body = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-ref\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        )
        .to_owned();
        let mut dispatch = crate::ModelDispatchRequest::resolved_for_test(
            initial_request(),
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-1".to_owned(),
            },
            json!({"secret_note": "anthropic-resolved-sentinel"}),
        )
        .await;
        dispatch.expire_for_test();
        let (endpoint, request_rx, server) =
            mock_server("200 OK", "text/event-stream", sse_body.clone()).await;
        let provider = test_provider(&endpoint)
            .with_resolved_entity_reference_delivery(Duration::from_secs(30))
            .expect("opt-in delivery age validates");
        let ctx = context(dispatch.request(), &endpoint);
        let _events = provider
            .stream(dispatch, ctx)
            .await
            .expect("expired reference falls back to unavailable marker")
            .try_collect::<Vec<_>>()
            .await
            .expect("stream completes");
        let captured = String::from_utf8(request_rx.await.expect("captured")).expect("utf8");
        server.await.expect("server completes");
        assert!(
            !captured.contains("anthropic-resolved-sentinel"),
            "expired entity reference data must not be sent: {captured}"
        );
        assert!(
            captured.contains("unavailable"),
            "expired entity reference must degrade to unavailable marker: {captured}"
        );
        assert!(
            captured.contains("rec-1"),
            "expired Anthropic unavailable marker must preserve reference id: {captured}"
        );
        assert!(
            captured.contains("Do not guess"),
            "expired Anthropic unavailable marker must include handling instruction: {captured}"
        );

        // Opted-in adapter delivers fresh resolved data.
        let fresh_dispatch = crate::ModelDispatchRequest::resolved_for_test(
            initial_request(),
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-fresh".to_owned(),
            },
            json!({"secret_note": "anthropic-fresh-sentinel"}),
        )
        .await;
        let (fresh_endpoint, fresh_rx, fresh_server) =
            mock_server("200 OK", "text/event-stream", sse_body).await;
        let fresh_provider = test_provider(&fresh_endpoint)
            .with_resolved_entity_reference_delivery(Duration::from_secs(30))
            .expect("opt-in delivery age validates");
        let fresh_ctx = context(fresh_dispatch.request(), &fresh_endpoint);
        let _events = fresh_provider
            .stream(fresh_dispatch, fresh_ctx)
            .await
            .expect("opted-in fresh reference streams")
            .try_collect::<Vec<_>>()
            .await
            .expect("stream completes");
        let fresh_captured = String::from_utf8(fresh_rx.await.expect("captured")).expect("utf8");
        fresh_server.await.expect("server completes");
        assert!(
            fresh_captured.contains("anthropic-fresh-sentinel"),
            "opted-in Anthropic provider must send fresh resolved entity reference: {fresh_captured}"
        );
    }

    #[tokio::test]
    async fn default_http_provider_withholds_resolved_entity_references() {
        let sse_body = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-default-off\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        )
        .to_owned();
        let dispatch = crate::ModelDispatchRequest::resolved_for_test(
            initial_request(),
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-default".to_owned(),
            },
            json!({"secret_note": "anthropic-default-off-sentinel"}),
        )
        .await;
        let (endpoint, request_rx, server) =
            mock_server("200 OK", "text/event-stream", sse_body).await;
        let provider = test_provider(&endpoint);
        let ctx = context(dispatch.request(), &endpoint);
        let _events = provider
            .stream(dispatch, ctx)
            .await
            .expect("default provider sends unavailable markers")
            .try_collect::<Vec<_>>()
            .await
            .expect("stream completes");
        let captured = String::from_utf8(request_rx.await.expect("captured")).expect("utf8");
        server.await.expect("server completes");
        assert!(
            !captured.contains("anthropic-default-off-sentinel"),
            "default HTTP provider must withhold resolved entity references: {captured}"
        );
        assert!(
            captured.contains("unavailable"),
            "default HTTP provider must send unavailable marker: {captured}"
        );
        assert!(
            captured.contains("rec-default"),
            "default Anthropic unavailable marker must preserve reference id: {captured}"
        );
        assert!(
            captured.contains("Do not guess"),
            "default Anthropic unavailable marker must include handling instruction: {captured}"
        );
    }

    #[tokio::test]
    async fn prepare_dispatch_and_dispatch_refuse_empty_key_without_connecting_to_server() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let address = listener.local_addr().expect("listener address");
        let endpoint = format!("http://{address}/v1/messages");
        let request = initial_request();
        let reference =
            SecretRef::parse("anthropic/live-empty-test").expect("reference should parse");

        for bad_secret in ["", "   ", "\t\n"] {
            let provider = AnthropicProvider::with_endpoint(
                AnthropicProviderConfig::new(reference.clone()),
                Arc::new(LoopbackPolicy(endpoint.clone())),
                Arc::new(TestSecrets(reference.clone(), bad_secret.to_owned())),
                &endpoint,
            )
            .expect("provider should build");
            let ctx = context(&request, &endpoint);
            assert!(
                matches!(
                    provider.prepare_dispatch(&request, &ctx).await,
                    Err(ProviderError::InvalidConfiguration(_))
                ),
                "prepare_dispatch must refuse empty/invalid secret {bad_secret:?}"
            );
            assert!(
                matches!(
                    provider.dispatch(request.clone().into(), ctx).await,
                    crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(
                        ProviderError::InvalidConfiguration(_)
                    )
                ),
                "dispatch must report RejectedBeforeDispatch for {bad_secret:?}"
            );
        }

        assert!(
            tokio::time::timeout(Duration::from_millis(50), listener.accept())
                .await
                .is_err(),
            "empty Anthropic key must be refused before any network connection is opened"
        );
    }

    #[tokio::test]
    async fn dns_resolver_pins_and_refuses_anthropic_outbound_connections() {
        struct PlaintextAnthropicPolicy(String);

        impl AiProviderEndpointPolicy for PlaintextAnthropicPolicy {
            fn authorize_endpoint(&self, kind: AiProviderKindInput, normalized_url: &str) -> bool {
                kind == AiProviderKindInput::Anthropic && normalized_url == self.0
            }

            fn authorize_plaintext_endpoint(
                &self,
                kind: AiProviderKindInput,
                normalized_url: &str,
            ) -> bool {
                kind == AiProviderKindInput::Anthropic && normalized_url == self.0
            }
        }

        struct TestDnsResolver {
            calls: tokio::sync::Mutex<Vec<String>>,
            target: Option<std::net::SocketAddr>,
        }

        #[async_trait]
        impl AiProviderDnsResolver for TestDnsResolver {
            async fn resolve_host(
                &self,
                host: &str,
            ) -> Result<Vec<std::net::SocketAddr>, ProviderError> {
                self.calls.lock().await.push(host.to_owned());
                self.target
                    .map(|addr| vec![addr])
                    .ok_or(ProviderError::EgressDenied)
            }
        }

        let sse_body = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-dns\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"usage\":{\"input_tokens\":4,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"pinned\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        )
        .to_owned();
        let (loopback_endpoint, _rx, server) =
            mock_server("200 OK", "text/event-stream", sse_body).await;
        let parsed = url::Url::parse(&loopback_endpoint).expect("loopback url parses");
        let port = parsed.port().expect("port");
        let target_addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));

        let hostname_endpoint = format!("http://anthropic-gateway.invalid:{port}/v1/messages");
        let reference = SecretRef::parse("anthropic/dns-test").expect("reference should parse");
        let allow_resolver = Arc::new(TestDnsResolver {
            calls: tokio::sync::Mutex::new(Vec::new()),
            target: Some(target_addr),
        });
        let provider = AnthropicProvider::with_endpoint(
            AnthropicProviderConfig::new(reference.clone()),
            Arc::new(PlaintextAnthropicPolicy(hostname_endpoint.clone())),
            Arc::new(TestSecrets(
                reference.clone(),
                "synthetic-anthropic-key".to_owned(),
            )),
            &hostname_endpoint,
        )
        .expect("provider should build")
        .with_dns_resolver(Arc::clone(&allow_resolver) as Arc<dyn AiProviderDnsResolver>)
        .expect("dns resolver should attach");

        let request = initial_request();
        let events = provider
            .stream(
                request.clone().into(),
                context(&request, &hostname_endpoint),
            )
            .await
            .expect("pinned Anthropic stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("pinned Anthropic stream should normalize");
        server.await.expect("server completes");
        assert!(events.iter().any(|event| matches!(
            event,
            ProviderEvent::TextDelta { text } if text == "pinned"
        )));
        assert_eq!(
            *allow_resolver.calls.lock().await,
            vec!["anthropic-gateway.invalid"]
        );

        // Refused host and refused IP literal both fail with EgressDenied without connecting.
        let blocked_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("blocked listener binds");
        let blocked_addr = blocked_listener.local_addr().expect("blocked addr");
        let blocked_endpoint = format!("http://{blocked_addr}/v1/messages");
        let deny_resolver = Arc::new(TestDnsResolver {
            calls: tokio::sync::Mutex::new(Vec::new()),
            target: None,
        });
        let denied_provider = AnthropicProvider::with_endpoint(
            AnthropicProviderConfig::new(reference.clone()),
            Arc::new(LoopbackPolicy(blocked_endpoint.clone())),
            Arc::new(TestSecrets(reference, "synthetic-anthropic-key".to_owned())),
            &blocked_endpoint,
        )
        .expect("provider should build")
        .with_dns_resolver(Arc::clone(&deny_resolver) as Arc<dyn AiProviderDnsResolver>)
        .expect("dns resolver should attach");
        assert!(matches!(
            denied_provider
                .stream(request.clone().into(), context(&request, &blocked_endpoint))
                .await,
            Err(ProviderError::EgressDenied)
        ));
        assert_eq!(*deny_resolver.calls.lock().await, vec!["127.0.0.1"]);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), blocked_listener.accept())
                .await
                .is_err(),
            "refused Anthropic address must not connect"
        );
    }

    #[tokio::test]
    async fn literal_endpoint_resolver_is_bounded_by_connect_timeout_and_runs_before_freshness_check()
     {
        struct DelayedLiteralResolver {
            delay: Duration,
            target: std::net::SocketAddr,
        }

        #[async_trait]
        impl AiProviderDnsResolver for DelayedLiteralResolver {
            async fn resolve_host(
                &self,
                _host: &str,
            ) -> Result<Vec<std::net::SocketAddr>, ProviderError> {
                tokio::time::sleep(self.delay).await;
                Ok(vec![self.target])
            }
        }

        let sse_body = concat!(
            "event: message_start\n",
            "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-lit\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"usage\":{\"input_tokens\":4,\"output_tokens\":1}}}\n\n",
            "event: content_block_start\n",
            "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\n",
            "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
            "event: content_block_stop\n",
            "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\n",
            "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
            "event: message_stop\n",
            "data: {\"type\":\"message_stop\"}\n\n"
        )
        .to_owned();

        // (a) Slow resolver on an IP-literal endpoint must fail within the
        // connect timeout instead of waiting past config.timeout.
        let (slow_endpoint, _rx, slow_server) =
            mock_server("200 OK", "text/event-stream", sse_body.clone()).await;
        let slow_port = url::Url::parse(&slow_endpoint)
            .expect("url parses")
            .port()
            .expect("port");
        let reference = SecretRef::parse("anthropic/literal-m1").expect("reference parses");
        let mut slow_config = AnthropicProviderConfig::new(reference.clone());
        slow_config.timeout = Duration::from_millis(250);
        let slow_provider = AnthropicProvider::with_endpoint(
            slow_config,
            Arc::new(LoopbackPolicy(slow_endpoint.clone())),
            Arc::new(TestSecrets(
                reference.clone(),
                "synthetic-anthropic-key".to_owned(),
            )),
            &slow_endpoint,
        )
        .expect("provider builds")
        .with_dns_resolver(Arc::new(DelayedLiteralResolver {
            delay: Duration::from_secs(2),
            target: std::net::SocketAddr::from(([127, 0, 0, 1], slow_port)),
        }))
        .expect("resolver attaches");

        let req = initial_request();
        let started = std::time::Instant::now();
        let timed_out = slow_provider
            .stream(req.clone().into(), context(&req, &slow_endpoint))
            .await;
        let elapsed = started.elapsed();
        slow_server.abort();
        assert!(
            matches!(timed_out, Err(ProviderError::Unavailable)),
            "slow literal resolver must fail with Unavailable"
        );
        assert!(
            elapsed < Duration::from_secs(1),
            "literal resolver must be bounded by connect timeout; elapsed={elapsed:?}"
        );

        // (b) Literal validation must run before finalize_before_send so an
        // entity-reference delivery deadline that elapses during resolver I/O
        // degrades resolved data to unavailable markers.
        let (fresh_endpoint, fresh_rx, fresh_server) =
            mock_server("200 OK", "text/event-stream", sse_body).await;
        let fresh_port = url::Url::parse(&fresh_endpoint)
            .expect("url parses")
            .port()
            .expect("port");
        let fresh_provider = AnthropicProvider::with_endpoint(
            AnthropicProviderConfig::new(reference.clone()),
            Arc::new(LoopbackPolicy(fresh_endpoint.clone())),
            Arc::new(TestSecrets(reference, "synthetic-anthropic-key".to_owned())),
            &fresh_endpoint,
        )
        .expect("provider builds")
        .with_resolved_entity_reference_delivery(Duration::from_millis(80))
        .expect("delivery age valid")
        .with_dns_resolver(Arc::new(DelayedLiteralResolver {
            delay: Duration::from_millis(160),
            target: std::net::SocketAddr::from(([127, 0, 0, 1], fresh_port)),
        }))
        .expect("resolver attaches");

        let dispatch = crate::ModelDispatchRequest::resolved_for_test(
            initial_request(),
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-m1".to_owned(),
            },
            json!({"secret_note": "anthropic-literal-freshness-sentinel"}),
        )
        .await;
        let ctx = context(dispatch.request(), &fresh_endpoint);
        let _events = fresh_provider
            .stream(dispatch, ctx)
            .await
            .expect("stream completes with degraded marker")
            .try_collect::<Vec<_>>()
            .await
            .expect("events normalize");
        let captured = String::from_utf8(fresh_rx.await.expect("captured")).expect("utf8");
        fresh_server.await.expect("server completes");
        assert!(
            !captured.contains("anthropic-literal-freshness-sentinel"),
            "resolved entity reference must not be sent after deadline elapsed during literal resolver check: {captured}"
        );
        assert!(
            captured.contains("unavailable"),
            "stale entity reference must degrade to unavailable marker: {captured}"
        );
        assert!(
            captured.contains("rec-m1"),
            "post-delay Anthropic unavailable marker must preserve reference id: {captured}"
        );
        assert!(
            captured.contains("Do not guess"),
            "post-delay Anthropic unavailable marker must include handling instruction: {captured}"
        );
    }
}
