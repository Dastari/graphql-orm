//! Frozen, bounded Fixed Broker reverse-channel codec for Antigravity ACP.
//!
//! Exposes **only** the three canonical Fixed Broker tool definitions
//! (`discover`, `describe`, and `execute`) bound to one per-run channel ID and
//! prompt `response_id`, with an independent broker byte/frame/call budget and
//! strict duplicate-key rejecting JSON parsing.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::registration::MAX_ANTIGRAVITY_BROKER_CALLS;
use crate::provider::ModelToolOffer;
use crate::providers::acp::{is_valid_acp_id, is_valid_rpc_id, parse_strict_json_slice, rejected};
use crate::{
    AI_CAPABILITY_DESCRIBE_TOOL_ID, AI_CAPABILITY_DISCOVER_TOOL_ID, AI_CAPABILITY_EXECUTE_TOOL_ID,
    AiProviderFailureCategory as Failure, ModelToolDefinition, ProviderDynamicToolCall,
    ProviderDynamicToolResult, ProviderError, ProviderInvalidDynamicToolCall,
};

/// Maximum single broker frame size (4 MiB — lower than wire 16 MiB cap).
pub(crate) const BROKER_MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
/// Maximum cumulative broker bytes across both directions per run (16 MiB).
pub(crate) const BROKER_MAX_TOTAL_BYTES: usize = 16 * 1024 * 1024;

/// One admitted Fixed Broker reverse-channel inbound item.
///
/// Intentionally omits `Debug` so serialized tool metadata never enters logs.
pub(crate) enum AntigravityBrokerInbound {
    /// Bounded protocol-only response to `initialize` or `tools/list`.
    Response(Vec<u8>),
    /// Schema-validated application tool call routed into the coordinator.
    ToolCall(ProviderDynamicToolCall),
    /// Offered Fixed Broker tool called with schema-invalid arguments.
    InvalidToolCall(ProviderInvalidDynamicToolCall),
}

/// Unambiguous typed JSON-RPC ID representation for Fixed Broker messages.
#[derive(Clone, Debug, PartialEq, Eq)]
enum BrokerRpcId {
    Number(u64),
    String(String),
}

impl BrokerRpcId {
    fn from_value(value: &Value) -> Option<Self> {
        if let Some(s) = value.as_str().filter(|id| is_valid_acp_id(id)) {
            Some(Self::String(s.to_owned()))
        } else {
            value.as_u64().map(Self::Number)
        }
    }

    /// Canonical string correlation key shared across duplicate detection and
    /// `tool_call` / `tool_call_update` notification correlation so cross-type
    /// collisions (for example numeric `12` vs string `"12"`) are rejected
    /// before invoking any responder.
    fn canonical_correlation_key(&self) -> String {
        match self {
            Self::Number(n) => n.to_string(),
            Self::String(s) => s.clone(),
        }
    }
}

struct PendingCall {
    outer_id: Value,
    inner_id: Value,
    inner_correlation_key: String,
    tool_id: String,
    provider_name: String,
    valid_call: bool,
}

/// Frozen per-run Fixed Broker codec bound to one `channel_id` and `response_id`.
pub(crate) struct AntigravityFixedBroker {
    channel_id: String,
    response_id: String,
    tools: BTreeMap<String, ModelToolOffer>,
    seen_outer: BTreeSet<String>,
    seen_inner: BTreeSet<String>,
    pending: BTreeMap<String, PendingCall>,
    executed_tool_calls: BTreeMap<String, String>,
    maximum_calls: usize,
    maximum_frame_bytes: usize,
    maximum_total_bytes: usize,
    total_bytes: usize,
    calls: usize,
    initialized: bool,
    poisoned: bool,
}

impl AntigravityFixedBroker {
    pub(crate) fn new(
        channel_id: String,
        response_id: String,
        tools: &[ModelToolDefinition],
        maximum_calls: usize,
        maximum_frame_bytes: usize,
        maximum_total_bytes: usize,
    ) -> Result<Self, ProviderError> {
        if !is_valid_acp_id(&channel_id)
            || !is_valid_acp_id(&response_id)
            || tools.len() != 3
            || !(1..=MAX_ANTIGRAVITY_BROKER_CALLS).contains(&maximum_calls)
            || !(256..=BROKER_MAX_FRAME_BYTES).contains(&maximum_frame_bytes)
            || maximum_total_bytes < maximum_frame_bytes
            || maximum_total_bytes > BROKER_MAX_TOTAL_BYTES
        {
            return Err(ProviderError::InvalidRequest);
        }
        let mut frozen = BTreeMap::new();
        let mut ids = BTreeSet::new();
        for tool in tools {
            tool.validate()?;
            if !matches!(
                tool.tool_id.as_str(),
                AI_CAPABILITY_DISCOVER_TOOL_ID
                    | AI_CAPABILITY_DESCRIBE_TOOL_ID
                    | AI_CAPABILITY_EXECUTE_TOOL_ID
            ) {
                return Err(ProviderError::InvalidRequest);
            }
            if !ids.insert(tool.tool_id.clone())
                || frozen
                    .insert(
                        tool.provider_name.clone(),
                        ModelToolOffer::new(tool.clone()),
                    )
                    .is_some()
            {
                return Err(ProviderError::InvalidRequest);
            }
        }
        if ids.len() != 3 {
            return Err(ProviderError::InvalidRequest);
        }
        Ok(Self {
            channel_id,
            response_id,
            tools: frozen,
            seen_outer: BTreeSet::new(),
            seen_inner: BTreeSet::new(),
            pending: BTreeMap::new(),
            executed_tool_calls: BTreeMap::new(),
            maximum_calls,
            maximum_frame_bytes,
            maximum_total_bytes,
            total_bytes: 0,
            calls: 0,
            initialized: false,
            poisoned: false,
        })
    }

    pub(crate) fn channel_id(&self) -> &str {
        &self.channel_id
    }

    pub(crate) fn contains_provider_tool_name(&self, name: &str) -> bool {
        self.tools.contains_key(name)
    }

    /// Returns the offered provider tool name for a recorded `mcp/broker_call`
    /// `tools/call` inner JSON-RPC ID, if that call was actually executed
    /// through this Fixed Broker channel.
    pub(crate) fn recorded_tool_name(&self, rpc_id: &str) -> Option<&str> {
        self.executed_tool_calls.get(rpc_id).map(String::as_str)
    }

    pub(crate) fn has_pending_calls(&self) -> bool {
        !self.pending.is_empty()
    }

    fn account(&mut self, bytes: usize) -> Result<(), ProviderError> {
        self.total_bytes = self
            .total_bytes
            .checked_add(bytes)
            .ok_or(ProviderError::Classified(Failure::ProtocolFrameLimit))?;
        if bytes > self.maximum_frame_bytes || self.total_bytes > self.maximum_total_bytes {
            return Err(ProviderError::Classified(Failure::ProtocolFrameLimit));
        }
        Ok(())
    }

    /// Accepts one `mcp/broker_call` JSON-RPC frame using strict duplicate-key
    /// rejecting JSON parsing and permanently poisons the codec on any error.
    pub(crate) fn accept(
        &mut self,
        frame: &[u8],
    ) -> Result<AntigravityBrokerInbound, ProviderError> {
        if self.poisoned {
            return Err(rejected());
        }
        let result = self.accept_inner(frame);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn accept_inner(&mut self, frame: &[u8]) -> Result<AntigravityBrokerInbound, ProviderError> {
        self.account(frame.len())?;
        let outer = parse_strict_json_slice(frame)?;
        let Some(outer_obj) = outer.as_object() else {
            return Err(rejected());
        };
        if outer_obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || outer_obj.get("method").and_then(Value::as_str) != Some("mcp/broker_call")
            || outer_obj.contains_key("result")
            || outer_obj.contains_key("error")
            || !outer_obj.get("id").is_some_and(is_valid_rpc_id)
        {
            return Err(rejected());
        }
        // Closed outer envelope keys.
        if outer_obj
            .keys()
            .any(|k| !matches!(k.as_str(), "jsonrpc" | "id" | "method" | "params"))
        {
            return Err(rejected());
        }
        let Some(params) = outer_obj.get("params").and_then(Value::as_object) else {
            return Err(rejected());
        };
        if params
            .keys()
            .any(|k| !matches!(k.as_str(), "channelId" | "message"))
            || params.get("channelId").and_then(Value::as_str) != Some(self.channel_id.as_str())
        {
            return Err(rejected());
        }
        let Some(inner) = params.get("message").and_then(Value::as_object) else {
            return Err(rejected());
        };
        if inner.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || inner.contains_key("result")
            || inner.contains_key("error")
            || !inner.get("id").is_some_and(is_valid_rpc_id)
            || inner
                .keys()
                .any(|k| !matches!(k.as_str(), "jsonrpc" | "id" | "method" | "params"))
        {
            return Err(rejected());
        }
        let outer_id = outer_obj["id"].clone();
        let inner_id = inner["id"].clone();
        let outer_key = BrokerRpcId::from_value(&outer_id)
            .ok_or_else(rejected)?
            .canonical_correlation_key();
        let inner_key = BrokerRpcId::from_value(&inner_id)
            .ok_or_else(rejected)?
            .canonical_correlation_key();
        if self.seen_outer.len() >= self.maximum_calls + 4
            || !self.seen_outer.insert(outer_key)
            || !self.seen_inner.insert(inner_key.clone())
        {
            return Err(rejected());
        }

        match inner.get("method").and_then(Value::as_str) {
            Some("initialize") if !self.initialized => {
                let version = inner
                    .get("params")
                    .and_then(|p| p.get("protocolVersion"))
                    .and_then(Value::as_str)
                    .ok_or_else(rejected)?;
                if !matches!(
                    version,
                    "2024-11-05" | "2025-03-26" | "2025-06-18" | "2025-11-25"
                ) {
                    return Err(rejected());
                }
                self.initialized = true;
                let response = self.encode_response(
                    &outer_id,
                    &inner_id,
                    json!({
                        "protocolVersion": version,
                        "capabilities": { "tools": { "listChanged": false } },
                        "serverInfo": {
                            "name": "graphql-orm-ai-antigravity-fixed-broker",
                            "version": "1"
                        }
                    }),
                )?;
                Ok(AntigravityBrokerInbound::Response(response))
            }
            Some("tools/list") if self.initialized => {
                if inner
                    .get("params")
                    .and_then(Value::as_object)
                    .is_some_and(|p| p.contains_key("cursor"))
                {
                    return Err(rejected());
                }
                let tools: Vec<Value> = self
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
                    self.encode_response(&outer_id, &inner_id, json!({ "tools": tools }))?;
                Ok(AntigravityBrokerInbound::Response(response))
            }
            Some("tools/call") if self.initialized => {
                if self.calls >= self.maximum_calls {
                    return Err(ProviderError::Classified(Failure::ExecutionLimit));
                }
                let Some(call_params) = inner.get("params").and_then(Value::as_object) else {
                    return Err(rejected());
                };
                if call_params
                    .keys()
                    .any(|k| !matches!(k.as_str(), "name" | "arguments"))
                {
                    return Err(rejected());
                }
                let name = call_params
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(rejected)?;
                let offer = self
                    .tools
                    .get(name)
                    .ok_or(ProviderError::Classified(Failure::ProtocolNativeTool))?;
                let tool = offer.definition();
                let mut identity = Sha256::new();
                identity.update(b"graphql-orm-ai/antigravity-broker-call/v1\0");
                for part in [&self.response_id, &self.channel_id, &tool.fingerprint] {
                    identity.update((part.len() as u64).to_be_bytes());
                    identity.update(part.as_bytes());
                }
                identity.update((self.calls as u64).to_be_bytes());
                let call_id = format!("agy-broker-{}", hex::encode(identity.finalize()));
                let arguments = call_params.get("arguments").cloned().ok_or_else(rejected)?;
                let validator = offer.validator().map_err(|_| rejected())?;
                let valid_call = arguments.is_object() && validator.is_valid(&arguments);
                let inbound = if !valid_call {
                    AntigravityBrokerInbound::InvalidToolCall(
                        ProviderInvalidDynamicToolCall::from_offer(
                            &self.response_id,
                            &call_id,
                            offer,
                            arguments,
                        )?,
                    )
                } else {
                    AntigravityBrokerInbound::ToolCall(ProviderDynamicToolCall::from_offer(
                        &self.response_id,
                        &call_id,
                        offer,
                        arguments,
                    )?)
                };
                self.pending.insert(
                    call_id,
                    PendingCall {
                        outer_id,
                        inner_id,
                        inner_correlation_key: inner_key,
                        tool_id: tool.tool_id.clone(),
                        provider_name: tool.provider_name.clone(),
                        valid_call,
                    },
                );
                self.calls += 1;
                Ok(inbound)
            }
            _ => Err(rejected()),
        }
    }

    /// Encodes one coordinator-authorized [`ProviderDynamicToolResult`] exactly
    /// once for its pending call, rejecting cross-run, replayed, or mismatched
    /// results.
    pub(crate) fn tool_response(
        &mut self,
        result: &ProviderDynamicToolResult,
    ) -> Result<Vec<u8>, ProviderError> {
        if self.poisoned {
            return Err(rejected());
        }
        let encoded = (|| {
            let pending = self.pending.remove(result.call_id()).ok_or_else(rejected)?;
            if pending.tool_id != result.tool_id() {
                return Err(rejected());
            }
            let frame = self.encode_response(
                &pending.outer_id,
                &pending.inner_id,
                json!({
                    "content": [{ "type": "text", "text": result.output().to_string() }],
                    "isError": false
                }),
            )?;
            // Record executed-call correlation ONLY for schema-valid calls that
            // actually executed through the responder and authorized delivery.
            if pending.valid_call
                && self
                    .executed_tool_calls
                    .insert(pending.inner_correlation_key, pending.provider_name)
                    .is_some()
            {
                return Err(rejected());
            }
            Ok(frame)
        })();
        if encoded.is_err() {
            self.poisoned = true;
        }
        encoded
    }

    fn encode_response(
        &mut self,
        outer_id: &Value,
        inner_id: &Value,
        result: Value,
    ) -> Result<Vec<u8>, ProviderError> {
        let mut bytes = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": outer_id,
            "result": {
                "jsonrpc": "2.0",
                "id": inner_id,
                "result": result
            }
        }))
        .map_err(|_| rejected())?;
        bytes.push(b'\n');
        self.account(bytes.len())?;
        Ok(bytes)
    }
}
