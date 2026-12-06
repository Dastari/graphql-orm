//! Native deployment-authorized Ollama chat adapter.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use futures::StreamExt;
use serde_json::{Value, json};
use url::Url;

use crate::{
    AiProvider, AiProviderAttachmentRequest, AiProviderDnsResolver, AiProviderEndpointPolicy,
    AiProviderKindInput, ModelContinuation, ModelContinuationMode, ModelConversationMessage,
    ModelInputBlock, ModelRequest, ProviderCapabilities, ProviderError, ProviderEvent,
    ProviderEventStream, ProviderKind, ProviderRequestContext,
};

const MAXIMUM_NDJSON_LINE_BYTES: usize = 2 * 1024 * 1024;
const MAXIMUM_STREAM_BYTES: usize = 16 * 1024 * 1024;
/// Visible text, including an incomplete-answer notice. Text decoded from the
/// stream can never exceed the stream's own bound, so only a notice can reach
/// this one.
const MAXIMUM_VISIBLE_TEXT_BYTES: usize = MAXIMUM_STREAM_BYTES;
/// Appended when a turn stopped at the output-token limit.
const OUTPUT_LIMIT_NOTICE: &str =
    "The response stopped at the output limit, so it may be incomplete.";
/// Appended when that stop cut off one or more tool requests.
const DROPPED_TOOL_NOTICE: &str = " A tool request was cut off, so no tool was run.";
const DEFAULT_MAXIMUM_STREAM_CHUNKS: usize = 1_048_576;
const MAXIMUM_SCHEMA_BYTES: usize = 1024 * 1024;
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
    config: OllamaProviderConfig,
    client: reqwest::Client,
    endpoint: Url,
    endpoint_guard: super::endpoint::ProviderEndpointGuard,
    resolved_entity_reference_delivery: Option<Duration>,
    proxy: super::http::ProviderProxy,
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
        let base_url = super::endpoint::normalized_provider_endpoint(
            &config.base_url,
            AiProviderKindInput::Ollama,
        )?;
        let endpoint_guard = super::endpoint::ProviderEndpointGuard::authorize(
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
        let proxy = super::http::ProviderProxy::Disabled;
        let client =
            super::http::provider_client("Ollama", config.timeout, Some(&endpoint), proxy, None)?;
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
        self.client = super::http::provider_client(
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
        self.client = super::http::provider_client(
            "Ollama",
            self.config.timeout,
            Some(&self.endpoint),
            self.proxy,
            self.dns_resolver.clone(),
        )?;
        Ok(self)
    }

    #[cfg(test)]
    fn request_body(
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
        request.validate()?;
        if request.input.is_empty() || !request.builtin_tools.is_empty() {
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
        let mut messages = Vec::new();
        let instructions = match &request.continuation {
            Some(ModelContinuation::StatelessConversation { instructions, .. }) => instructions,
            Some(ModelContinuation::ProviderResponse { .. }) => {
                return Err(ProviderError::Unsupported);
            }
            None => &request.instructions,
        };
        if !instructions.is_empty() {
            messages.push(json!({
                "role": "system",
                "content": instructions.join("\n\n")
            }));
        }

        match &request.continuation {
            None => messages.push(user_message(&request.input, context, references)?),
            Some(ModelContinuation::StatelessConversation {
                messages: history, ..
            }) => {
                for message in history {
                    messages.push(conversation_message(message, &definitions, references)?);
                }
                let calls = match history.last() {
                    Some(ModelConversationMessage::Assistant { tool_calls, .. }) => tool_calls,
                    _ => return Err(ProviderError::InvalidRequest),
                };
                if calls.len() != request.input.len() {
                    return Err(ProviderError::InvalidRequest);
                }
                for (call, input) in calls.iter().zip(&request.input) {
                    let ModelInputBlock::ToolResult {
                        call_id,
                        tool_id,
                        output,
                    } = input
                    else {
                        return Err(ProviderError::InvalidRequest);
                    };
                    if call_id != &call.call_id || tool_id != &call.tool_id {
                        return Err(ProviderError::InvalidRequest);
                    }
                    messages.push(json!({
                        "role": "tool",
                        "tool_name": call.provider_name,
                        "content": output.to_string()
                    }));
                }
            }
            Some(ModelContinuation::ProviderResponse { .. }) => {
                return Err(ProviderError::Unsupported);
            }
        }

        let mut body = json!({
            "model": request.model,
            "messages": messages,
            "stream": true,
            "think": false,
            "keep_alive": format!("{}s", self.config.keep_alive.as_secs())
        });
        if !request.tools.is_empty() {
            body["tools"] = Value::Array(
                request
                    .tools
                    .iter()
                    .map(|tool| {
                        json!({
                            "type": "function",
                            "function": {
                                "name": tool.provider_name,
                                "description": tool.description,
                                "parameters": tool.parameters
                            }
                        })
                    })
                    .collect(),
            );
        }
        if let Some(schema) = &request.output_schema {
            if !schema.is_object()
                || serde_json::to_vec(schema)
                    .map_or(true, |encoded| encoded.len() > MAXIMUM_SCHEMA_BYTES)
            {
                return Err(ProviderError::InvalidRequest);
            }
            body["format"] = schema.clone();
        }
        if let Some(maximum_output_tokens) = request.maximum_output_tokens {
            let maximum_output_tokens = i64::try_from(maximum_output_tokens)
                .ok()
                .filter(|value| *value > 0 && *value <= i64::from(i32::MAX))
                .ok_or(ProviderError::InvalidRequest)?;
            body["options"] = json!({"num_predict": maximum_output_tokens});
        }
        Ok(body)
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
        let prepared = super::http::PreparedHttpBody::encode(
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
        super::http::validate_literal_endpoint_address(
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
            .map_err(|error| super::http::classify_transport_error(&error))?;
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

fn user_message(
    input: &[ModelInputBlock],
    context: &ProviderRequestContext,
    references: &crate::ModelDispatchReferences,
) -> Result<Value, ProviderError> {
    let mut content = Vec::new();
    let mut images = Vec::new();
    for block in input {
        match block {
            ModelInputBlock::Text { text } => content.push(text.clone()),
            ModelInputBlock::Json { value } => {
                content.push(references.wire_json(value).to_string());
            }
            ModelInputBlock::Attachment { mime, .. } => {
                if !matches!(mime.as_str(), "image/png" | "image/jpeg" | "image/webp") {
                    return Err(ProviderError::Unsupported);
                }
                let attachment_request = AiProviderAttachmentRequest::try_from(block)
                    .map_err(|_| ProviderError::InvalidRequest)?;
                let attachment = context.resolved_attachment(&attachment_request)?;
                images.push(base64::engine::general_purpose::STANDARD.encode(attachment.bytes()));
            }
            ModelInputBlock::ToolResult { .. } => return Err(ProviderError::InvalidRequest),
        }
    }
    let mut message = json!({
        "role": "user",
        "content": content.join("\n\n")
    });
    if !images.is_empty() {
        message["images"] = Value::Array(images.into_iter().map(Value::String).collect());
    }
    Ok(message)
}

fn conversation_message(
    message: &ModelConversationMessage,
    definitions: &BTreeMap<&str, &crate::ModelToolDefinition>,
    references: &crate::ModelDispatchReferences,
) -> Result<Value, ProviderError> {
    match message {
        ModelConversationMessage::User { content } => {
            let content = content
                .iter()
                .map(|block| match block {
                    ModelInputBlock::Text { text } => Ok(text.clone()),
                    ModelInputBlock::Json { value } => Ok(references.wire_json(value).to_string()),
                    ModelInputBlock::Attachment { .. } | ModelInputBlock::ToolResult { .. } => {
                        Err(ProviderError::InvalidRequest)
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            Ok(json!({"role": "user", "content": content.join("\n\n")}))
        }
        ModelConversationMessage::Assistant {
            content,
            tool_calls,
        } => {
            let calls = tool_calls
                .iter()
                .map(|call| {
                    let definition = definitions
                        .get(call.tool_id.as_str())
                        .ok_or(ProviderError::InvalidRequest)?;
                    if definition.provider_name != call.provider_name
                        || definition.fingerprint != call.tool_fingerprint
                    {
                        return Err(ProviderError::InvalidRequest);
                    }
                    Ok(json!({
                        "type": "function",
                        "function": {
                            "name": call.provider_name,
                            "arguments": call.arguments
                        }
                    }))
                })
                .collect::<Result<Vec<_>, ProviderError>>()?;
            Ok(json!({
                "role": "assistant",
                "content": content,
                "tool_calls": calls
            }))
        }
        ModelConversationMessage::Tool {
            tool_id,
            provider_name,
            output,
            ..
        } => {
            let definition = definitions
                .get(tool_id.as_str())
                .ok_or(ProviderError::InvalidRequest)?;
            if definition.provider_name != *provider_name {
                return Err(ProviderError::InvalidRequest);
            }
            Ok(json!({
                "role": "tool",
                "tool_name": provider_name,
                "content": output.to_string()
            }))
        }
    }
}

fn normalized_stream(
    response: reqwest::Response,
    expected_model: String,
    offered_tools: BTreeMap<String, String>,
    maximum_chunks: usize,
) -> ProviderEventStream {
    normalized_chunks(
        response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|_| ProviderError::Unavailable)),
        expected_model,
        offered_tools,
        maximum_chunks,
    )
}

fn stream_chunk_limit(maximum_output_tokens: Option<u64>, ceiling: usize) -> usize {
    maximum_output_tokens
        .map(|tokens| {
            usize::try_from(tokens)
                .unwrap_or(usize::MAX)
                .saturating_mul(4)
                .saturating_add(1_024)
        })
        .unwrap_or(ceiling)
        .min(ceiling)
}

fn normalized_chunks<S, B>(
    chunks: S,
    expected_model: String,
    offered_tools: BTreeMap<String, String>,
    maximum_chunks: usize,
) -> ProviderEventStream
where
    S: futures::Stream<Item = Result<B, ProviderError>> + Send + 'static,
    B: AsRef<[u8]> + Send + 'static,
{
    Box::pin(async_stream::try_stream! {
        let mut chunks = Box::pin(chunks);
        let mut buffer = Vec::new();
        let mut state = ChunkState::default();
        let mut stream_bytes = 0usize;
        let mut stream_chunks = 0usize;
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            let chunk = chunk.as_ref();
            stream_bytes = stream_bytes.checked_add(chunk.len()).ok_or(ProviderError::Rejected)?;
            stream_chunks = stream_chunks.checked_add(1).ok_or(ProviderError::Rejected)?;
            if stream_bytes > MAXIMUM_STREAM_BYTES || stream_chunks > maximum_chunks {
                Err(ProviderError::Rejected)?;
            }
            buffer.extend_from_slice(chunk);
            loop {
                let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') else {
                    if buffer.len() > MAXIMUM_NDJSON_LINE_BYTES {
                        Err(ProviderError::Rejected)?;
                    }
                    break;
                };
                let mut line = buffer.drain(..=newline).collect::<Vec<_>>();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.is_empty() {
                    continue;
                }
                if line.len() > MAXIMUM_NDJSON_LINE_BYTES || state.completed {
                    Err(ProviderError::Rejected)?;
                }
                let value: Value = serde_json::from_slice(&line)
                    .map_err(|_| ProviderError::Rejected)?;
                for event in normalize_chunk(&value, &expected_model, &offered_tools, &mut state)? {
                    yield event;
                }
            }
        }
        if !buffer.is_empty() {
            if buffer.last() == Some(&b'\r') {
                buffer.pop();
            }
            if buffer.len() > MAXIMUM_NDJSON_LINE_BYTES || state.completed {
                Err(ProviderError::Rejected)?;
            }
            let value: Value = serde_json::from_slice(&buffer)
                .map_err(|_| ProviderError::Rejected)?;
            for event in normalize_chunk(&value, &expected_model, &offered_tools, &mut state)? {
                yield event;
            }
        }
        if !state.completed {
            Err(ProviderError::Unavailable)?;
        }
    })
}

/// Normalization state carried across one NDJSON stream.
#[derive(Default)]
struct ChunkState {
    started: bool,
    completed: bool,
    tool_call_count: usize,
    visible_bytes: usize,
    /// Tool events held until the final chunk shows the turn finished: a
    /// `length` stop can cut a request off, and a started call cannot be
    /// withdrawn once it reaches the executor.
    held_tool_events: Vec<ProviderEvent>,
}

fn normalize_chunk(
    value: &Value,
    expected_model: &str,
    offered_tools: &BTreeMap<String, String>,
    state: &mut ChunkState,
) -> Result<Vec<ProviderEvent>, ProviderError> {
    if value.get("error").is_some() || state.completed {
        return Err(ProviderError::Rejected);
    }
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .ok_or(ProviderError::Rejected)?;
    if model != expected_model {
        return Err(ProviderError::Rejected);
    }
    let message = value
        .get("message")
        .and_then(Value::as_object)
        .ok_or(ProviderError::Rejected)?;
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return Err(ProviderError::Rejected);
    }
    let tool_calls = match message.get("tool_calls") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(calls)) => calls.as_slice(),
        Some(_) => return Err(ProviderError::Rejected),
    };
    if message
        .get("thinking")
        .is_some_and(|thinking| !thinking.is_string())
    {
        return Err(ProviderError::Rejected);
    }
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .ok_or(ProviderError::Rejected)?;
    let done = value
        .get("done")
        .and_then(Value::as_bool)
        .ok_or(ProviderError::Rejected)?;
    let done_reason = match value.get("done_reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(reason)) => Some(reason.as_str()),
        Some(_) => return Err(ProviderError::Rejected),
    };
    let mut events = Vec::new();
    if !state.started {
        state.started = true;
        events.push(ProviderEvent::ResponseStarted { response_id: None });
    }
    if !content.is_empty() {
        state.visible_bytes = state
            .visible_bytes
            .checked_add(content.len())
            .filter(|bytes| *bytes <= MAXIMUM_VISIBLE_TEXT_BYTES)
            .ok_or(ProviderError::Rejected)?;
        events.push(ProviderEvent::TextDelta {
            text: content.to_owned(),
        });
    }
    for call in tool_calls {
        state.tool_call_count = state
            .tool_call_count
            .checked_add(1)
            .ok_or(ProviderError::Rejected)?;
        if state.tool_call_count > 64 {
            return Err(ProviderError::Rejected);
        }
        let function = call
            .get("function")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        let provider_name = function
            .get("name")
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        let tool_id = offered_tools
            .get(provider_name)
            .ok_or(ProviderError::Rejected)?;
        let arguments = function
            .get("arguments")
            .filter(|value| value.is_object())
            .cloned()
            .ok_or(ProviderError::Rejected)?;
        let call_id = format!("ollama-{}", uuid::Uuid::new_v4());
        state.held_tool_events.push(ProviderEvent::ToolCallStarted {
            call_id: call_id.clone(),
            tool_id: tool_id.clone(),
        });
        state
            .held_tool_events
            .push(ProviderEvent::ToolCallCompleted { call_id, arguments });
    }
    if done {
        let input_tokens = value
            .get("prompt_eval_count")
            .and_then(Value::as_u64)
            .ok_or(ProviderError::Rejected)?;
        let output_tokens = value
            .get("eval_count")
            .and_then(Value::as_u64)
            .ok_or(ProviderError::Rejected)?;
        if done_reason == Some("length") {
            // The model spent the tokens and stopped early. The turn completes
            // metered with what was said and a visible notice; a tool request
            // in it is dropped, never dispatched, because the stop can cut it
            // off.
            let dropped = !state.held_tool_events.is_empty();
            state.held_tool_events.clear();
            let mut text = String::new();
            if state.visible_bytes > 0 {
                text.push_str("\n\n");
            }
            text.push_str(OUTPUT_LIMIT_NOTICE);
            if dropped {
                text.push_str(DROPPED_TOOL_NOTICE);
            }
            // The notice is visible text and counts against the same bound.
            state.visible_bytes = state
                .visible_bytes
                .checked_add(text.len())
                .filter(|bytes| *bytes <= MAXIMUM_VISIBLE_TEXT_BYTES)
                .ok_or(ProviderError::Rejected)?;
            events.push(ProviderEvent::TextDelta { text });
        } else {
            events.append(&mut state.held_tool_events);
        }
        events.push(ProviderEvent::Usage {
            input_tokens,
            output_tokens,
            cached_input_tokens: 0,
        });
        events.push(ProviderEvent::ResponseCompleted { response_id: None });
        state.completed = true;
    }
    Ok(events)
}

fn classify_status(status: reqwest::StatusCode) -> ProviderError {
    match status.as_u16() {
        408 | 425 | 429 => ProviderError::RateLimited,
        500..=599 => ProviderError::Unavailable,
        _ => ProviderError::Rejected,
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use futures::TryStreamExt;
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    use super::*;
    use crate::{
        AiBudgetAmounts, AiBudgetReservation, AiBudgetReservationId, AiDataSourceRef,
        AiDestinationTrust, AiEgressCapability, AiEgressDecision, AiEgressManifest,
        AiResolvedProviderAttachment, AiRunId, AiScope, AiSessionId, AiSourceTrust,
        DataClassification, ModelToolDefinition,
    };

    struct ExactEndpointPolicy(String);

    impl AiProviderEndpointPolicy for ExactEndpointPolicy {
        fn authorize_endpoint(
            &self,
            provider_kind: AiProviderKindInput,
            normalized_url: &str,
        ) -> bool {
            provider_kind == AiProviderKindInput::Ollama && normalized_url == self.0
        }
    }

    fn provider(base_url: &str) -> OllamaProvider {
        OllamaProvider::new(
            OllamaProviderConfig::new(base_url),
            Arc::new(ExactEndpointPolicy(
                super::super::endpoint::normalized_provider_endpoint(
                    base_url,
                    AiProviderKindInput::Ollama,
                )
                .expect("test endpoint should normalize")
                .to_string(),
            )),
        )
        .expect("test provider should build")
    }

    fn request(model: &str) -> ModelRequest {
        ModelRequest {
            model: model.to_owned(),
            instructions: vec!["Respond briefly.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic hello".to_owned(),
            }],
            continuation: None,
            continuation_mode: crate::ModelContinuationMode::ProviderRetained,
            tools: vec![],
            builtin_tools: vec![],
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(64),
        }
    }

    fn context(
        model: &str,
        request: &ModelRequest,
        attachment: Option<AiResolvedProviderAttachment>,
        destination: &str,
    ) -> ProviderRequestContext {
        let session_id = AiSessionId::new();
        let run_id = AiRunId::new();
        let attempt_id = uuid::Uuid::new_v4();
        let mut inference_manifest = manifest(
            model,
            session_id,
            run_id,
            AiEgressCapability::ModelInference,
            request,
        );
        inference_manifest.destination = format!("{}/", destination.trim_end_matches('/'));
        let proof = AiEgressDecision::allow(&inference_manifest, "test", "test-user")
            .authorize(&inference_manifest)
            .expect("manifest should authorize");
        let budget = AiBudgetReservation::new_reserved(
            AiBudgetReservationId::new(),
            run_id,
            attempt_id,
            1,
            ProviderKind::Ollama,
            model,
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
            &ProviderKind::Ollama,
            model,
            64,
            0,
            time::OffsetDateTime::now_utc(),
        )
        .expect("budget should authorize");
        let mut context = ProviderRequestContext::new(
            session_id,
            run_id,
            "test",
            budget,
            inference_manifest,
            proof,
        )
        .expect("context should validate");
        if let Some(attachment) = attachment {
            let mut image_manifest = manifest(
                model,
                session_id,
                run_id,
                AiEgressCapability::ImageAnalysis,
                request,
            );
            image_manifest.destination = format!("{}/", destination.trim_end_matches('/'));
            let image_proof = AiEgressDecision::allow(&image_manifest, "test", "test-user")
                .authorize(&image_manifest)
                .expect("image manifest should authorize");
            context = context
                .with_authorized_transfer(image_manifest, image_proof)
                .expect("image transfer should bind")
                .with_resolved_attachments(request, vec![attachment])
                .expect("image bytes should bind");
        }
        let historical_tool_results = request
            .continuation
            .as_ref()
            .into_iter()
            .flat_map(|continuation| match continuation {
                ModelContinuation::StatelessConversation { messages, .. } => messages.as_slice(),
                ModelContinuation::ProviderResponse { .. } => &[],
            })
            .filter(|message| matches!(message, ModelConversationMessage::Tool { .. }))
            .count();
        let current_tool_results = request
            .input
            .iter()
            .filter(|block| matches!(block, ModelInputBlock::ToolResult { .. }))
            .count();
        for index in 0..historical_tool_results + current_tool_results {
            let mut tool_manifest = manifest(
                model,
                session_id,
                run_id,
                AiEgressCapability::ToolResult,
                request,
            );
            tool_manifest.destination = format!("{}/", destination.trim_end_matches('/'));
            tool_manifest.sources = vec![AiDataSourceRef {
                kind: "application_tool_result".to_owned(),
                reference: uuid::Uuid::new_v4().to_string(),
                classification: DataClassification::Internal,
                trust: AiSourceTrust::ResolverResult,
            }];
            tool_manifest.purpose = format!("test-tool-result-{index}");
            let tool_proof = AiEgressDecision::allow(&tool_manifest, "test", "test-user")
                .authorize(&tool_manifest)
                .expect("tool manifest should authorize");
            context = context
                .with_authorized_transfer(tool_manifest, tool_proof)
                .expect("tool transfer should bind");
        }
        context
    }

    fn tool_definition() -> ModelToolDefinition {
        ModelToolDefinition {
            tool_id: "records.read".to_owned(),
            provider_name: "records_read".to_owned(),
            fingerprint: "records-read-v1".to_owned(),
            description: "Read one authorized record".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"id": {"type": "integer"}},
                "required": ["id"],
                "additionalProperties": false
            }),
            strict: true,
            defer_loading: false,
        }
    }

    fn stateless_tool_request(model: &str) -> ModelRequest {
        ModelRequest {
            model: model.to_owned(),
            instructions: Vec::new(),
            input: vec![ModelInputBlock::ToolResult {
                call_id: "call-1".to_owned(),
                tool_id: "records.read".to_owned(),
                output: json!({"records": [54]}),
            }],
            continuation: Some(ModelContinuation::StatelessConversation {
                instructions: vec!["Use only offered tools.".to_owned()],
                messages: vec![
                    ModelConversationMessage::User {
                        content: vec![ModelInputBlock::Text {
                            text: "Find record 54".to_owned(),
                        }],
                    },
                    ModelConversationMessage::Assistant {
                        content: String::new(),
                        tool_calls: vec![crate::ModelConversationToolCall {
                            call_id: "call-1".to_owned(),
                            tool_id: "records.read".to_owned(),
                            provider_name: "records_read".to_owned(),
                            tool_fingerprint: "records-read-v1".to_owned(),
                            arguments: json!({"id": 54}),
                        }],
                    },
                ],
            }),
            continuation_mode: ModelContinuationMode::StatelessReplay,
            tools: vec![tool_definition()],
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(64),
        }
    }

    fn manifest(
        model: &str,
        session_id: AiSessionId,
        run_id: AiRunId,
        capability: AiEgressCapability,
        request: &ModelRequest,
    ) -> AiEgressManifest {
        AiEgressManifest {
            provider_profile_id: "profile-local".to_owned(),
            provider_kind: "ollama".to_owned(),
            model: model.to_owned(),
            destination: "http://127.0.0.1:11434/".to_owned(),
            destination_trust: AiDestinationTrust::Local,
            capability,
            scope: AiScope::new("project", "test"),
            session_id: Some(session_id),
            run_id: Some(run_id),
            sources: request
                .input
                .iter()
                .filter_map(|block| {
                    block
                        .attachment_egress_reference()
                        .map(|reference| AiDataSourceRef {
                            kind: "attachment".to_owned(),
                            reference,
                            classification: DataClassification::Public,
                            trust: AiSourceTrust::UserProvided,
                        })
                })
                .chain(std::iter::once(AiDataSourceRef {
                    kind: "message".to_owned(),
                    reference: "synthetic".to_owned(),
                    classification: DataClassification::Public,
                    trust: AiSourceTrust::UserProvided,
                }))
                .collect(),
            estimated_bytes: 1_000_000,
            estimated_tokens: 1_000,
            attachment_count: request
                .input
                .iter()
                .filter(|block| matches!(block, ModelInputBlock::Attachment { .. }))
                .count() as u32,
            purpose: "test".to_owned(),
            retention: "none".to_owned(),
            residency: Some("local".to_owned()),
            policy_version: "test-v1".to_owned(),
            consent_reference: None,
        }
    }

    async fn mock_server(
        response_body: &str,
    ) -> (
        String,
        oneshot::Receiver<Vec<u8>>,
        tokio::task::JoinHandle<()>,
    ) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("loopback listener should bind");
        let address = listener.local_addr().expect("listener should have address");
        let (sender, receiver) = oneshot::channel();
        let response_body = response_body.to_owned();
        let task = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("request should connect");
            let mut request = Vec::new();
            let mut temporary = [0_u8; 4_096];
            let expected_length = loop {
                let read = socket
                    .read(&mut temporary)
                    .await
                    .expect("request should read");
                assert!(read > 0, "request should contain headers");
                request.extend_from_slice(&temporary[..read]);
                if let Some(header_end) = request.windows(4).position(|item| item == b"\r\n\r\n") {
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let content_length = headers
                        .lines()
                        .find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("content-length")
                                .then(|| value.trim().parse::<usize>().ok())
                                .flatten()
                        })
                        .expect("request should have content length");
                    break (header_end + 4, content_length);
                }
            };
            while request.len() < expected_length.0 + expected_length.1 {
                let read = socket
                    .read(&mut temporary)
                    .await
                    .expect("request body should read");
                assert!(read > 0, "request body should complete");
                request.extend_from_slice(&temporary[..read]);
            }
            sender
                .send(request)
                .expect("request receiver should remain");
            let headers = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                response_body.len()
            );
            socket
                .write_all(headers.as_bytes())
                .await
                .expect("headers should write");
            for part in response_body.as_bytes().chunks(17) {
                if socket.write_all(part).await.is_err() {
                    break;
                }
                tokio::task::yield_now().await;
            }
        });
        (format!("http://{address}/"), receiver, task)
    }

    #[test]
    fn endpoint_and_capability_contract_is_explicit_and_redacted() {
        let provider = provider("http://127.0.0.1:11434");
        assert_eq!(provider.provider_kind(), ProviderKind::Ollama);
        let capabilities = provider.capabilities();
        assert!(capabilities.streaming);
        assert!(capabilities.image_input);
        assert!(capabilities.custom_tools);
        assert!(capabilities.parallel_tool_calls);
        assert!(capabilities.structured_output);
        assert!(capabilities.stateless_continuation);
        assert!(capabilities.local);
        assert!(!capabilities.provider_retained_continuation);
        assert!(!format!("{provider:?}").contains("127.0.0.1"));

        assert!(matches!(
            OllamaProvider::new(
                OllamaProviderConfig::new("http://127.0.0.1:11434/private"),
                Arc::new(ExactEndpointPolicy("unused".to_owned())),
            ),
            Err(ProviderError::InvalidEndpointPath(
                crate::AiProviderEndpointPathError::OriginRequired
            ))
        ));
        for unsafe_endpoint in [
            "ftp://127.0.0.1:11434",
            "http://user@127.0.0.1:11434",
            "http://127.0.0.1:11434?profile=other",
            "http://127.0.0.1:11434#other",
        ] {
            assert!(matches!(
                OllamaProvider::new(
                    OllamaProviderConfig::new(unsafe_endpoint),
                    Arc::new(ExactEndpointPolicy("unused".to_owned())),
                ),
                Err(ProviderError::InvalidConfiguration(_))
            ));
        }
        assert!(matches!(
            OllamaProvider::new(
                OllamaProviderConfig::new("http://127.0.0.1:11434"),
                Arc::new(ExactEndpointPolicy("http://127.0.0.1:9999/".to_owned())),
            ),
            Err(ProviderError::InvalidConfiguration(_))
        ));
    }

    #[test]
    fn request_mapping_supports_schema_and_exact_images_but_rejects_stateful_tools() {
        let provider = provider("http://127.0.0.1:11434");
        let image_bytes = b"synthetic-png".to_vec();
        let image_block = ModelInputBlock::Attachment {
            attachment_id: uuid::Uuid::new_v4().to_string(),
            mime: "image/png".to_owned(),
            byte_count: image_bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(&image_bytes)),
        };
        let mut model_request = request("local-test");
        model_request.input.push(image_block.clone());
        model_request.output_schema = Some(json!({
            "type": "object",
            "additionalProperties": false,
            "properties": {"answer": {"type": "string"}},
            "required": ["answer"]
        }));
        let resolved = AiResolvedProviderAttachment::new(
            AiProviderAttachmentRequest::try_from(&image_block)
                .expect("image attachment should parse"),
            "image.png",
            image_bytes.clone(),
        )
        .expect("image bytes should bind");
        let provider_context = context(
            "local-test",
            &model_request,
            Some(resolved),
            "http://127.0.0.1:11434",
        );
        let body = provider
            .request_body(&model_request, &provider_context)
            .expect("supported request should map");
        assert_eq!(body["think"], false);
        assert_eq!(body["stream"], true);
        assert_eq!(body["keep_alive"], "300s");
        assert_eq!(body["options"]["num_predict"], 64);
        assert_eq!(body["format"]["additionalProperties"], false);
        assert_eq!(
            body["messages"][1]["images"][0],
            base64::engine::general_purpose::STANDARD.encode(image_bytes)
        );

        let missing_image_proof =
            context("local-test", &model_request, None, "http://127.0.0.1:11434");
        assert!(matches!(
            provider.request_body(&model_request, &missing_image_proof),
            Err(ProviderError::EgressDenied)
        ));

        model_request.tools.push(tool_definition());
        assert!(matches!(
            provider.request_body(&model_request, &provider_context),
            Err(ProviderError::Unsupported)
        ));
    }

    #[test]
    fn stateless_request_maps_exact_native_tool_history() {
        let provider = provider("http://127.0.0.1:11434");
        let model_request = stateless_tool_request("local-test");
        let provider_context =
            context("local-test", &model_request, None, "http://127.0.0.1:11434");
        let body = provider
            .request_body(&model_request, &provider_context)
            .expect("stateless request should map");
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["role"], "user");
        assert_eq!(
            body["messages"][2]["tool_calls"][0]["function"]["name"],
            "records_read"
        );
        assert_eq!(body["messages"][3]["role"], "tool");
        assert_eq!(body["messages"][3]["tool_name"], "records_read");
        assert_eq!(body["tools"][0]["function"]["name"], "records_read");
        assert!(body.get("format").is_none());
    }

    #[tokio::test]
    async fn deployment_authorization_does_not_replace_exact_destination_proof() {
        let provider = provider("http://127.0.0.1:9");
        let request = request("local-test");
        let context = context("local-test", &request, None, "http://127.0.0.1:11434");
        assert!(matches!(
            provider.stream(request.into(), context).await,
            Err(ProviderError::EgressDenied)
        ));
    }

    #[tokio::test]
    async fn total_ndjson_bytes_are_bounded_even_with_small_lines() {
        let line = "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"x\"},\"done\":false}\n";
        let body = line.repeat(MAXIMUM_STREAM_BYTES / line.len() + 1);
        let (base_url, _request, server) = mock_server(&body).await;
        let provider = provider(&base_url);
        let request = request("local-test");
        let context = context("local-test", &request, None, &base_url);
        let result = provider
            .stream(request.into(), context)
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await;
        assert!(matches!(result, Err(ProviderError::Rejected)));
        server.abort();
    }

    #[tokio::test]
    async fn long_generation_uses_token_headroom_and_enforces_the_chunk_ceiling() {
        let line = b"{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"x\"},\"done\":false}\n";
        let done = b"{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"eval_count\":20000,\"prompt_eval_count\":1}\n";
        let chunks = futures::stream::iter(
            (0..20_000)
                .map(move |_| Ok(line.as_slice()))
                .chain(std::iter::once(Ok(done.as_slice()))),
        );
        let limit = stream_chunk_limit(Some(20_001), DEFAULT_MAXIMUM_STREAM_CHUNKS);
        let events = normalized_chunks(chunks, "local-test".to_owned(), BTreeMap::new(), limit)
            .try_collect::<Vec<_>>()
            .await
            .expect("a token-flushed 20k generation is within its token bound");
        assert!(matches!(
            events.last(),
            Some(ProviderEvent::ResponseCompleted { .. })
        ));
        let chunks = futures::stream::iter((0..33).map(move |_| Ok(line.as_slice())));
        let error = normalized_chunks(
            chunks,
            "local-test".to_owned(),
            BTreeMap::new(),
            stream_chunk_limit(Some(20_001), 32),
        )
        .try_collect::<Vec<_>>()
        .await
        .unwrap_err();
        assert!(matches!(error, ProviderError::Rejected));
        assert_eq!(stream_chunk_limit(None, 32), 32);
        assert_eq!(stream_chunk_limit(Some(u64::MAX), 32), 32);
    }

    #[tokio::test]
    async fn ndjson_stream_rejects_wrong_model_and_truncation() {
        let wrong_model = concat!(
            "{\"model\":\"swapped-model\",\"message\":{\"role\":\"assistant\",\"content\":\"unsafe\"},\"done\":false}\n",
            "{\"model\":\"swapped-model\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"prompt_eval_count\":1,\"eval_count\":1}\n"
        );
        let (base_url, request_receiver, server) = mock_server(wrong_model).await;
        let wrong_model_provider = provider(&base_url);
        let model_request = request("local-test");
        let error = wrong_model_provider
            .stream(
                model_request.clone().into(),
                context("local-test", &model_request, None, &base_url),
            )
            .await
            .expect("HTTP stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect_err("a model-swapped stream must fail");
        assert!(matches!(error, ProviderError::Rejected));
        request_receiver.await.expect("request should be captured");
        server.await.expect("server should finish");

        let truncated = "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"partial\"},\"done\":false}\n";
        let (base_url, request_receiver, server) = mock_server(truncated).await;
        let provider = provider(&base_url);
        let error = provider
            .stream(
                model_request.clone().into(),
                context("local-test", &model_request, None, &base_url),
            )
            .await
            .expect("HTTP stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect_err("a stream without a terminal event must fail");
        assert!(matches!(error, ProviderError::Unavailable));
        request_receiver.await.expect("request should be captured");
        server.await.expect("server should finish");
    }

    #[tokio::test]
    async fn ndjson_stream_is_bounded_normalized_and_request_is_native_chat() {
        let ndjson = concat!(
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"hel\"},\"done\":false}\n",
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"lo\"},\"done\":false}\r\n",
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":3,\"eval_count\":2}\n"
        );
        let (base_url, request_receiver, server) = mock_server(ndjson).await;
        let provider = provider(&base_url);
        let model_request = request("local-test");
        let events = provider
            .stream(
                model_request.clone().into(),
                context("local-test", &model_request, None, &base_url),
            )
            .await
            .expect("stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("stream should normalize");
        let raw_request = request_receiver.await.expect("request should be captured");
        server.await.expect("server should finish");
        let raw_request = String::from_utf8(raw_request).expect("request should be UTF-8");
        assert!(raw_request.starts_with("POST /api/chat HTTP/1.1\r\n"));
        assert!(raw_request.contains("\"think\":false"));
        assert!(!raw_request.contains("synthetic-test-secret"));
        assert_eq!(
            events,
            vec![
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::TextDelta {
                    text: "hel".to_owned()
                },
                ProviderEvent::TextDelta {
                    text: "lo".to_owned()
                },
                ProviderEvent::Usage {
                    input_tokens: 3,
                    output_tokens: 2,
                    cached_input_tokens: 0
                },
                ProviderEvent::ResponseCompleted { response_id: None }
            ]
        );
    }

    #[tokio::test]
    async fn ndjson_native_tool_call_is_bounded_and_mapped_to_local_tool_id() {
        let ndjson = concat!(
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"type\":\"function\",\"function\":{\"name\":\"records_read\",\"arguments\":{\"id\":55}}}]},\"done\":false}\n",
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":12,\"eval_count\":4}\n"
        );
        let (base_url, request_receiver, server) = mock_server(ndjson).await;
        let provider = provider(&base_url);
        let mut model_request = request("local-test");
        model_request.continuation_mode = ModelContinuationMode::StatelessReplay;
        model_request.tools = vec![tool_definition()];
        let events = provider
            .stream(
                model_request.clone().into(),
                context("local-test", &model_request, None, &base_url),
            )
            .await
            .expect("tool stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("tool stream should normalize");
        request_receiver.await.expect("request should be captured");
        server.await.expect("server should finish");
        assert!(matches!(
            events.as_slice(),
            [
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::ToolCallStarted { call_id: started, tool_id },
                ProviderEvent::ToolCallCompleted { call_id: completed, arguments },
                ProviderEvent::Usage { input_tokens: 12, output_tokens: 4, cached_input_tokens: 0 },
                ProviderEvent::ResponseCompleted { response_id: None }
            ] if started == completed
                && started.starts_with("ollama-")
                && tool_id == "records.read"
                && arguments == &json!({"id": 55})
        ));
    }

    async fn normalize_lines(
        lines: &'static [&'static str],
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let chunks = futures::stream::iter(lines.iter().map(|line| Ok(line.as_bytes())));
        normalized_chunks(
            chunks,
            "local-test".to_owned(),
            BTreeMap::from([("records_read".to_owned(), "records.read".to_owned())]),
            DEFAULT_MAXIMUM_STREAM_CHUNKS,
        )
        .try_collect::<Vec<_>>()
        .await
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

    /// #749: a `length` stop completes metered and says the answer may be
    /// incomplete, and a tool request in that turn never runs.
    #[tokio::test]
    async fn a_length_stop_completes_metered_with_a_notice_and_drops_tool_requests() {
        let events = normalize_lines(&[
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"partial\"},\"done\":false}\n",
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"length\",\"prompt_eval_count\":3,\"eval_count\":16}\n",
        ])
        .await
        .expect("a length stop completes the turn");
        let text = visible_text(&events);
        assert!(text.starts_with("partial\n\n"), "{text:?}");
        assert!(text.contains("may be incomplete"), "{text:?}");
        assert!(!text.contains("no tool was run"), "{text:?}");
        assert_eq!(
            events[events.len() - 2..],
            [
                ProviderEvent::Usage {
                    input_tokens: 3,
                    output_tokens: 16,
                    cached_input_tokens: 0,
                },
                ProviderEvent::ResponseCompleted { response_id: None },
            ]
        );

        let events = normalize_lines(&[
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"type\":\"function\",\"function\":{\"name\":\"records_read\",\"arguments\":{\"id\":55}}}]},\"done\":false}\n",
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"length\",\"prompt_eval_count\":3,\"eval_count\":16}\n",
        ])
        .await
        .expect("a cut-off tool turn completes without the tool");
        assert!(
            !events.iter().any(|event| matches!(
                event,
                ProviderEvent::ToolCallStarted { .. } | ProviderEvent::ToolCallCompleted { .. }
            )),
            "{events:?}"
        );
        let text = visible_text(&events);
        assert!(text.starts_with("The response stopped"), "{text:?}");
        assert!(text.contains("no tool was run"), "{text:?}");
    }

    #[tokio::test]
    async fn tool_requests_are_released_only_by_a_finished_turn() {
        let events = normalize_lines(&[
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"type\":\"function\",\"function\":{\"name\":\"records_read\",\"arguments\":{\"id\":55}}}]},\"done\":false}\n",
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"prompt_eval_count\":3,\"eval_count\":4}\n",
        ])
        .await
        .expect("a finished tool turn without a reason keeps working");
        assert!(matches!(
            events.as_slice(),
            [
                ProviderEvent::ResponseStarted { response_id: None },
                ProviderEvent::ToolCallStarted { call_id: started, tool_id },
                ProviderEvent::ToolCallCompleted { call_id: completed, .. },
                ProviderEvent::Usage { .. },
                ProviderEvent::ResponseCompleted { response_id: None }
            ] if started == completed && tool_id == "records.read"
        ));
        assert!(!visible_text(&events).contains("may be incomplete"));
    }

    #[test]
    fn the_length_notice_counts_against_the_visible_text_bound() {
        let mut state = ChunkState {
            visible_bytes: MAXIMUM_VISIBLE_TEXT_BYTES - 8,
            ..ChunkState::default()
        };
        let done = json!({
            "model": "local-test",
            "message": {"role": "assistant", "content": ""},
            "done": true,
            "done_reason": "length",
            "prompt_eval_count": 1,
            "eval_count": 1
        });
        assert!(matches!(
            normalize_chunk(&done, "local-test", &BTreeMap::new(), &mut state),
            Err(ProviderError::Rejected)
        ));
    }

    #[tokio::test]
    async fn expired_entity_reference_deadline_sends_unavailable_marker() {
        let base_request = ModelRequest {
            model: "local-test".to_owned(),
            instructions: vec!["Respond briefly.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic hello".to_owned(),
            }],
            continuation: None,
            continuation_mode: ModelContinuationMode::StatelessReplay,
            tools: Vec::new(),
            builtin_tools: Vec::new(),
            maximum_builtin_tool_calls: None,
            reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(64),
        };
        // 1. Default Ollama provider withholds fresh resolved entity references.
        let default_dispatch = crate::ModelDispatchRequest::resolved_for_test(
            base_request.clone(),
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-default".to_owned(),
            },
            json!({"secret_note": "ollama-default-off-sentinel"}),
        )
        .await;
        let response = concat!(
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"ok\"},\"done\":false}\n",
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":3,\"eval_count\":2}\n"
        );
        let (default_base_url, default_rx, default_server) = mock_server(response).await;
        let default_provider = provider(&default_base_url);
        assert_eq!(default_provider.resolved_entity_reference_delivery(), None);
        let default_ctx = context(
            "local-test",
            default_dispatch.request(),
            None,
            &default_base_url,
        );
        let _events = default_provider
            .stream(default_dispatch, default_ctx)
            .await
            .expect("default provider sends unavailable marker")
            .try_collect::<Vec<_>>()
            .await
            .expect("stream completes");
        let default_captured =
            String::from_utf8(default_rx.await.expect("captured")).expect("utf8");
        default_server.await.expect("server completes");
        assert!(
            !default_captured.contains("ollama-default-off-sentinel"),
            "default Ollama provider must withhold resolved data: {default_captured}"
        );
        assert!(
            default_captured.contains("unavailable"),
            "default Ollama provider must send unavailable marker: {default_captured}"
        );
        assert!(
            default_captured.contains("rec-default"),
            "default Ollama unavailable marker must preserve reference id: {default_captured}"
        );
        assert!(
            default_captured.contains("Do not guess"),
            "default Ollama unavailable marker must include handling instruction: {default_captured}"
        );

        // 2. Opted-in adapter degrades expired references to unavailable markers.
        let mut dispatch = crate::ModelDispatchRequest::resolved_for_test(
            base_request.clone(),
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-1".to_owned(),
            },
            json!({"secret_note": "ollama-resolved-sentinel"}),
        )
        .await;
        dispatch.expire_for_test();
        let (base_url, rx, server) = mock_server(response).await;
        let opted_in_provider = provider(&base_url)
            .with_resolved_entity_reference_delivery(Duration::from_secs(30))
            .expect("opt-in delivery age validates");
        let ctx = context("local-test", dispatch.request(), None, &base_url);
        let _events = opted_in_provider
            .stream(dispatch, ctx)
            .await
            .expect("expired reference falls back to unavailable marker")
            .try_collect::<Vec<_>>()
            .await
            .expect("stream completes");
        let captured = String::from_utf8(rx.await.expect("captured")).expect("utf8");
        server.await.expect("server completes");
        assert!(
            !captured.contains("ollama-resolved-sentinel"),
            "expired entity reference data must not be sent: {captured}"
        );
        assert!(
            captured.contains("unavailable"),
            "expired entity reference must degrade to unavailable marker: {captured}"
        );
        assert!(
            captured.contains("rec-1"),
            "expired Ollama unavailable marker must preserve reference id: {captured}"
        );
        assert!(
            captured.contains("Do not guess"),
            "expired Ollama unavailable marker must include handling instruction: {captured}"
        );

        // 3. Opted-in adapter delivers fresh resolved data.
        let fresh_dispatch = crate::ModelDispatchRequest::resolved_for_test(
            base_request,
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-fresh".to_owned(),
            },
            json!({"secret_note": "ollama-fresh-sentinel"}),
        )
        .await;
        let (fresh_base_url, fresh_rx, fresh_server) = mock_server(response).await;
        let fresh_provider = provider(&fresh_base_url)
            .with_resolved_entity_reference_delivery(Duration::from_secs(30))
            .expect("opt-in delivery age validates");
        let fresh_ctx = context(
            "local-test",
            fresh_dispatch.request(),
            None,
            &fresh_base_url,
        );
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
            fresh_captured.contains("ollama-fresh-sentinel"),
            "opted-in Ollama provider must deliver fresh resolved data: {fresh_captured}"
        );
    }

    #[tokio::test]
    async fn dns_resolver_pins_and_refuses_ollama_connections() {
        struct PlaintextOllamaPolicy(String);

        impl AiProviderEndpointPolicy for PlaintextOllamaPolicy {
            fn authorize_endpoint(
                &self,
                provider_kind: AiProviderKindInput,
                normalized_url: &str,
            ) -> bool {
                provider_kind == AiProviderKindInput::Ollama && normalized_url == self.0
            }

            fn authorize_plaintext_endpoint(
                &self,
                provider_kind: AiProviderKindInput,
                normalized_url: &str,
            ) -> bool {
                provider_kind == AiProviderKindInput::Ollama && normalized_url == self.0
            }
        }

        struct TestResolver {
            calls: tokio::sync::Mutex<Vec<String>>,
            target: Option<std::net::SocketAddr>,
        }

        #[async_trait]
        impl AiProviderDnsResolver for TestResolver {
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

        let response = concat!(
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"pinned\"},\"done\":false}\n",
            "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":3,\"eval_count\":2}\n"
        );
        let (loopback_base, _rx, server) = mock_server(response).await;
        let port = Url::parse(&loopback_base)
            .expect("loopback url parses")
            .port()
            .expect("port");
        let hostname_base = format!("http://ollama-gateway.invalid:{port}/");
        let allow_resolver = Arc::new(TestResolver {
            calls: tokio::sync::Mutex::new(Vec::new()),
            target: Some(std::net::SocketAddr::from(([127, 0, 0, 1], port))),
        });
        let provider = OllamaProvider::new(
            OllamaProviderConfig::new(&hostname_base),
            Arc::new(PlaintextOllamaPolicy(hostname_base.clone())),
        )
        .expect("ollama provider should build")
        .with_dns_resolver(Arc::clone(&allow_resolver) as Arc<dyn AiProviderDnsResolver>)
        .expect("dns resolver should attach");

        let model_request = request("local-test");
        let events = provider
            .stream(
                model_request.clone().into(),
                context("local-test", &model_request, None, &hostname_base),
            )
            .await
            .expect("pinned ollama stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("pinned ollama stream should normalize");
        server.await.expect("server completes");
        assert!(events.iter().any(|event| matches!(
            event,
            ProviderEvent::TextDelta { text } if text == "pinned"
        )));
        assert_eq!(
            *allow_resolver.calls.lock().await,
            vec!["ollama-gateway.invalid"]
        );

        let deny_resolver = Arc::new(TestResolver {
            calls: tokio::sync::Mutex::new(Vec::new()),
            target: None,
        });
        let denied = OllamaProvider::new(
            OllamaProviderConfig::new(&hostname_base),
            Arc::new(PlaintextOllamaPolicy(hostname_base.clone())),
        )
        .expect("ollama provider should build")
        .with_dns_resolver(Arc::clone(&deny_resolver) as Arc<dyn AiProviderDnsResolver>)
        .expect("dns resolver should attach");
        assert!(matches!(
            denied
                .stream(
                    model_request.clone().into(),
                    context("local-test", &model_request, None, &hostname_base),
                )
                .await,
            Err(ProviderError::EgressDenied)
        ));
        assert_eq!(
            *deny_resolver.calls.lock().await,
            vec!["ollama-gateway.invalid"]
        );
    }
}
