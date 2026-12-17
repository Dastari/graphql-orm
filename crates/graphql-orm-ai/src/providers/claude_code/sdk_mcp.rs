use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::provider::ModelToolOffer;
use crate::{
    ModelToolDefinition, ProviderDynamicToolCall, ProviderDynamicToolResult, ProviderError,
    ProviderInvalidDynamicToolCall,
};

use super::protocol::{
    MAX_DEFINITIONS, MAX_FRAME_BYTES, MAX_SDK_CALLS, identifier, rejected, rpc_id,
};

/// One admitted Claude Code SDK MCP request. Tool calls still require the
/// ordinary coordinator's authorization, budgets, persistence, and disclosure
/// checks.
///
/// This type intentionally has no `Debug`: serialized responses may contain
/// protected tool metadata. Never log raw inbound or outbound frames.
pub enum AiClaudeCodeSdkInbound {
    /// Bounded protocol-only `control_response` to `initialize`,
    /// `notifications/initialized`, or `tools/list`.
    Response(Vec<u8>),
    /// Exact schema-validated application-tool request; never execute locally.
    ToolCall(ProviderDynamicToolCall),
    /// Offered call with schema-invalid arguments; only durable rejection is
    /// permitted.
    InvalidToolCall(ProviderInvalidDynamicToolCall),
}

struct Pending {
    outer_request_id: String,
    inner_id: Value,
    tool_id: String,
}

/// Frozen, bounded SDK MCP reverse-channel broker for one Claude Code prompt.
///
/// This is a codec, not an [`crate::AiProvider`] or sandbox proof. The host
/// must bind its `response_id` and definitions to an authorized exact request,
/// install only this SDK server (`--strict-mcp-config`), and terminate
/// transport after any error. It admits no general MCP transport, discovery,
/// resources, prompts, roots, sampling, or shell. Definitions are frozen for
/// the codec lifetime. Completed calls cannot be replayed through the same
/// codec; durable recovery remains the coordinator's responsibility and must
/// never reconstruct this codec to replay callbacks.
pub struct AiClaudeCodeSdkBroker {
    server_name: String,
    response_id: String,
    tools: BTreeMap<String, ModelToolOffer>,
    seen_outer: BTreeSet<String>,
    seen_inner: BTreeSet<String>,
    pending: BTreeMap<String, Pending>,
    maximum_calls: usize,
    maximum_frame_bytes: usize,
    maximum_total_bytes: usize,
    total_bytes: usize,
    calls: usize,
    initialized: bool,
    notified_initialized: bool,
    tools_listed: bool,
    poisoned: bool,
}

impl AiClaudeCodeSdkBroker {
    /// Constructs an immutable SDK MCP protocol broker with hard
    /// request/result bounds. `maximum_total_bytes` includes both directions
    /// and protocol metadata.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidRequest`] for malformed identities,
    /// empty/duplicate/invalid definitions, more than 128 definitions or 4096
    /// callbacks, frames over 16 MiB, or total bytes over 64 MiB.
    pub fn new(
        server_name: String,
        response_id: String,
        tools: Vec<ModelToolDefinition>,
        maximum_calls: usize,
        maximum_frame_bytes: usize,
        maximum_total_bytes: usize,
    ) -> Result<Self, ProviderError> {
        if !identifier(&server_name)
            || !identifier(&response_id)
            || tools.is_empty()
            || tools.len() > MAX_DEFINITIONS
            || !(1..=MAX_SDK_CALLS).contains(&maximum_calls)
            || !(256..=MAX_FRAME_BYTES).contains(&maximum_frame_bytes)
            || maximum_total_bytes < maximum_frame_bytes
            || maximum_total_bytes > 64 * 1024 * 1024
        {
            return Err(ProviderError::InvalidRequest);
        }
        let mut frozen = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for tool in tools {
            tool.validate()?;
            if !ids.insert(tool.tool_id.clone())
                || frozen
                    .insert(tool.provider_name.clone(), ModelToolOffer::new(tool))
                    .is_some()
            {
                return Err(ProviderError::InvalidRequest);
            }
        }
        Ok(Self {
            server_name,
            response_id,
            tools: frozen,
            seen_outer: BTreeSet::new(),
            seen_inner: BTreeSet::new(),
            pending: BTreeMap::new(),
            maximum_calls,
            maximum_frame_bytes,
            maximum_total_bytes,
            total_bytes: 0,
            calls: 0,
            initialized: false,
            notified_initialized: false,
            tools_listed: false,
            poisoned: false,
        })
    }

    pub(in crate::providers) const fn is_discovery_complete(&self) -> bool {
        self.initialized && self.notified_initialized && self.tools_listed && !self.poisoned
    }

    pub(in crate::providers) fn bind_prompt(
        &mut self,
        response_id: String,
    ) -> Result<(), ProviderError> {
        if !identifier(&response_id) || self.has_pending_calls() || self.calls != 0 || self.poisoned
        {
            return Err(rejected());
        }
        self.response_id = response_id;
        Ok(())
    }

    fn account(&mut self, bytes: usize) -> Result<(), ProviderError> {
        self.total_bytes = self.total_bytes.checked_add(bytes).ok_or_else(rejected)?;
        if bytes > self.maximum_frame_bytes || self.total_bytes > self.maximum_total_bytes {
            return Err(rejected());
        }
        Ok(())
    }

    /// Accepts one complete Claude Code `control_request` frame carrying
    /// `request.subtype == "mcp_message"`.
    ///
    /// # Errors
    ///
    /// Permanently poisons this codec on malformed, duplicate, unknown,
    /// unoffered, or over-budget input. Raw provider payloads never enter
    /// errors.
    pub fn accept(&mut self, frame: &[u8]) -> Result<AiClaudeCodeSdkInbound, ProviderError> {
        if self.poisoned {
            return Err(rejected());
        }
        let result = self.accept_inner(frame);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn accept_inner(&mut self, frame: &[u8]) -> Result<AiClaudeCodeSdkInbound, ProviderError> {
        self.account(frame.len())?;
        let outer: Value = serde_json::from_slice(frame).map_err(|_| rejected())?;
        let outer_obj = outer.as_object().ok_or_else(rejected)?;
        if outer_obj.get("type").and_then(Value::as_str) != Some("control_request")
            || !outer_obj.contains_key("request_id")
            || !outer_obj.contains_key("request")
            || outer_obj
                .keys()
                .any(|key| !matches!(key.as_str(), "type" | "request_id" | "request" | "flush"))
            || outer_obj.get("flush").is_some_and(|v| !v.is_boolean())
        {
            return Err(rejected());
        }
        let outer_request_id = outer["request_id"]
            .as_str()
            .filter(|id| identifier(id))
            .ok_or_else(rejected)?
            .to_owned();
        let request = outer["request"].as_object().ok_or_else(rejected)?;
        if request.len() != 3
            || request.get("subtype").and_then(Value::as_str) != Some("mcp_message")
            || request.get("server_name").and_then(Value::as_str) != Some(self.server_name.as_str())
        {
            return Err(rejected());
        }
        let inner = request.get("message").ok_or_else(rejected)?;
        let inner_obj = inner.as_object().ok_or_else(rejected)?;
        if inner_obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || inner_obj.contains_key("result")
            || inner_obj.contains_key("error")
        {
            return Err(rejected());
        }
        // Bound outer tracking to handshake (initialize + notifications/initialized + tools/list)
        // plus maximum_calls.
        if self.seen_outer.len() >= self.maximum_calls.saturating_add(4)
            || !self.seen_outer.insert(outer_request_id.clone())
        {
            return Err(rejected());
        }

        let method = inner_obj
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(rejected)?;
        match method {
            "notifications/initialized" if self.initialized && !self.notified_initialized => {
                if inner_obj.contains_key("id")
                    || inner_obj
                        .keys()
                        .any(|key| !matches!(key.as_str(), "jsonrpc" | "method" | "params"))
                {
                    return Err(rejected());
                }
                self.notified_initialized = true;
                let response = self.control_response(&outer_request_id, json!({}))?;
                Ok(AiClaudeCodeSdkInbound::Response(response))
            }
            "initialize" if !self.initialized => {
                let inner_id = inner_obj.get("id").ok_or_else(rejected)?;
                if !rpc_id(inner_id) || !self.seen_inner.insert(inner_id.to_string()) {
                    return Err(rejected());
                }
                if inner_obj
                    .keys()
                    .any(|key| !matches!(key.as_str(), "jsonrpc" | "id" | "method" | "params"))
                {
                    return Err(rejected());
                }
                let version = inner["params"]["protocolVersion"]
                    .as_str()
                    .ok_or_else(rejected)?;
                if !matches!(
                    version,
                    "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25"
                ) {
                    return Err(rejected());
                }
                self.initialized = true;
                let response = self.mcp_response(
                    &outer_request_id,
                    inner_id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": {"tools": {"listChanged": false}},
                        "serverInfo": {"name": "graphql-orm-ai-fixed-broker", "version": "1"}
                    }),
                )?;
                Ok(AiClaudeCodeSdkInbound::Response(response))
            }
            "tools/list" if self.initialized && self.notified_initialized => {
                let inner_id = inner_obj.get("id").ok_or_else(rejected)?;
                if !rpc_id(inner_id) || !self.seen_inner.insert(inner_id.to_string()) {
                    return Err(rejected());
                }
                if inner_obj
                    .keys()
                    .any(|key| !matches!(key.as_str(), "jsonrpc" | "id" | "method" | "params"))
                    || inner["params"].get("cursor").is_some()
                {
                    return Err(rejected());
                }
                self.tools_listed = true;
                let tools: Vec<_> = self
                    .tools
                    .values()
                    .map(|offer| {
                        let tool = offer.definition();
                        json!({
                            "name": tool.provider_name,
                            "description": tool.description,
                            "inputSchema": tool.parameters
                        })
                    })
                    .collect();
                let response =
                    self.mcp_response(&outer_request_id, inner_id, json!({"tools": tools}))?;
                Ok(AiClaudeCodeSdkInbound::Response(response))
            }
            "tools/call" if self.is_discovery_complete() && self.calls < self.maximum_calls => {
                let inner_id = inner_obj.get("id").ok_or_else(rejected)?;
                if !rpc_id(inner_id) || !self.seen_inner.insert(inner_id.to_string()) {
                    return Err(rejected());
                }
                if inner_obj
                    .keys()
                    .any(|key| !matches!(key.as_str(), "jsonrpc" | "id" | "method" | "params"))
                {
                    return Err(rejected());
                }
                let params = inner_obj
                    .get("params")
                    .and_then(Value::as_object)
                    .ok_or_else(rejected)?;
                if params
                    .keys()
                    .any(|key| !matches!(key.as_str(), "name" | "arguments" | "_meta"))
                {
                    return Err(rejected());
                }
                let name = params
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(rejected)?;
                let offer = self.tools.get(name).ok_or_else(rejected)?;
                let tool = offer.definition();
                let mut identity = Sha256::new();
                identity.update(b"graphql-orm-ai/claude-code-sdk-call/v1\0");
                for value in [&self.response_id, &self.server_name, &tool.fingerprint] {
                    identity.update((value.len() as u64).to_be_bytes());
                    identity.update(value.as_bytes());
                }
                identity.update((self.calls as u64).to_be_bytes());
                let call_id = format!("claude-sdk-{}", hex::encode(identity.finalize()));
                let arguments = params.get("arguments").cloned().ok_or_else(rejected)?;
                let validator = offer.validator().map_err(|_| rejected())?;
                let inbound = if !arguments.is_object() || !validator.is_valid(&arguments) {
                    AiClaudeCodeSdkInbound::InvalidToolCall(
                        ProviderInvalidDynamicToolCall::from_offer(
                            &self.response_id,
                            &call_id,
                            offer,
                            arguments,
                        )?,
                    )
                } else {
                    AiClaudeCodeSdkInbound::ToolCall(ProviderDynamicToolCall::from_offer(
                        &self.response_id,
                        &call_id,
                        offer,
                        arguments,
                    )?)
                };
                self.pending.insert(
                    call_id,
                    Pending {
                        outer_request_id,
                        inner_id: inner_id.clone(),
                        tool_id: tool.tool_id.clone(),
                    },
                );
                self.calls += 1;
                Ok(inbound)
            }
            _ => Err(rejected()),
        }
    }

    fn control_response(
        &mut self,
        outer_request_id: &str,
        response_payload: Value,
    ) -> Result<Vec<u8>, ProviderError> {
        let mut encoded = serde_json::to_vec(&json!({
            "type": "control_response",
            "response": {
                "subtype": "success",
                "request_id": outer_request_id,
                "response": response_payload,
            }
        }))
        .map_err(|_| rejected())?;
        encoded.push(b'\n');
        self.account(encoded.len())?;
        Ok(encoded)
    }

    fn mcp_response(
        &mut self,
        outer_request_id: &str,
        inner_id: &Value,
        result: Value,
    ) -> Result<Vec<u8>, ProviderError> {
        self.control_response(
            outer_request_id,
            json!({
                "mcp_response": {
                    "jsonrpc": "2.0",
                    "id": inner_id,
                    "result": result,
                }
            }),
        )
    }

    /// Encodes only the coordinator's separately authorized result, exactly
    /// once, for its pending call. Never accepts arbitrary model-visible JSON.
    ///
    /// # Errors
    ///
    /// Permanently poisons the codec on result swaps, replay, or output limits.
    pub fn tool_response(
        &mut self,
        result: &ProviderDynamicToolResult,
    ) -> Result<Vec<u8>, ProviderError> {
        if self.poisoned {
            return Err(rejected());
        }
        let response = (|| {
            let pending = self.pending.remove(result.call_id()).ok_or_else(rejected)?;
            if pending.tool_id != result.tool_id() {
                return Err(rejected());
            }
            self.mcp_response(
                &pending.outer_request_id,
                &pending.inner_id,
                json!({
                    "content": [{"type": "text", "text": result.output().to_string()}],
                    "isError": false
                }),
            )
        })();
        if response.is_err() {
            self.poisoned = true;
        }
        response
    }

    /// Whether every admitted callback has a successfully encoded result.
    /// This is not durable persistence or cancellation-settlement proof.
    pub fn has_pending_calls(&self) -> bool {
        !self.pending.is_empty()
    }
}
