use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::provider::ModelToolOffer;
use crate::{
    ModelToolDefinition, ProviderDynamicToolCall, ProviderDynamicToolResult, ProviderError,
};

use super::protocol::{
    MAX_DEFINITIONS, MAX_FRAME_BYTES, MAX_SDK_CALLS, identifier, rejected, rpc_id,
};

/// One admitted SDK MCP request. Tool calls still require the ordinary
/// coordinator's authorization, budgets, persistence and disclosure checks.
///
/// This type intentionally has no `Debug`: serialized responses may contain
/// protected tool metadata. Never log raw inbound or outbound frames.
pub enum AiGrokAcpSdkInbound {
    /// Bounded protocol-only response to `initialize` or `tools/list`.
    Response(Vec<u8>),
    /// Exact schema-validated application-tool request; never execute locally.
    ToolCall(ProviderDynamicToolCall),
    /// Offered call with schema-invalid arguments; only durable rejection is permitted.
    InvalidToolCall(crate::ProviderInvalidDynamicToolCall),
}

pub(super) struct Pending {
    outer_id: Value,
    inner_id: Value,
    pub(super) tool_id: String,
}

/// Frozen, bounded SDK MCP reverse-channel broker for one provider prompt.
///
/// This is a codec, not an [`crate::AiProvider`] or sandbox proof. The host
/// must bind its `response_id` and definitions to an authorized exact request,
/// install only this SDK server, and terminate transport after any error.
/// It admits no general MCP transport, discovery, roots, sampling or shell.
/// Definitions are frozen for the codec lifetime. Completed calls cannot be
/// replayed through the same codec; durable recovery remains the coordinator's
/// responsibility and must never reconstruct this codec to replay callbacks.
pub struct AiGrokAcpSdkBroker {
    server_id: String,
    response_id: String,
    pub(super) tools: BTreeMap<String, ModelToolOffer>,
    seen_outer: BTreeSet<String>,
    seen_inner: BTreeSet<String>,
    pub(super) pending: BTreeMap<String, Pending>,
    maximum_calls: usize,
    maximum_frame_bytes: usize,
    maximum_total_bytes: usize,
    total_bytes: usize,
    calls: usize,
    initialized: bool,
    discovery_rejected: bool,
    poisoned: bool,
}

impl AiGrokAcpSdkBroker {
    /// Constructs an immutable protocol broker with hard request/result bounds.
    /// `maximum_total_bytes` includes both directions and protocol metadata.
    ///
    /// # Errors
    /// Rejects malformed identities, duplicate or invalid definitions, more
    /// than 128 definitions or 4096 callbacks, frames over 16 MiB, or total
    /// bytes over 64 MiB.
    pub fn new(
        server_id: String,
        response_id: String,
        tools: Vec<ModelToolDefinition>,
        maximum_calls: usize,
        maximum_frame_bytes: usize,
        maximum_total_bytes: usize,
    ) -> Result<Self, ProviderError> {
        if !identifier(&server_id)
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
            server_id,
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
            discovery_rejected: false,
            poisoned: false,
        })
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

    /// Accepts one complete `_x.ai/mcp/sdk_call` JSON-RPC frame.
    ///
    /// # Errors
    /// Permanently poisons this codec on malformed, duplicate, unknown,
    /// unoffered or over-budget input. Raw provider payloads never enter errors.
    pub fn accept(&mut self, frame: &[u8]) -> Result<AiGrokAcpSdkInbound, ProviderError> {
        if self.poisoned {
            return Err(rejected());
        }
        let result = self.accept_inner(frame);
        if result.is_err() {
            self.poisoned = true;
        }
        result
    }

    fn accept_inner(&mut self, frame: &[u8]) -> Result<AiGrokAcpSdkInbound, ProviderError> {
        self.account(frame.len())?;
        let outer: Value = serde_json::from_slice(frame).map_err(|_| rejected())?;
        let inner = &outer["params"]["message"];
        if outer["jsonrpc"] != "2.0"
            || outer["method"] != "_x.ai/mcp/sdk_call"
            || outer.get("result").is_some()
            || outer.get("error").is_some()
            || outer["params"]["serverId"] != self.server_id
            || !rpc_id(&outer["id"])
            || inner["jsonrpc"] != "2.0"
            || !rpc_id(&inner["id"])
            || inner.get("result").is_some()
            || inner.get("error").is_some()
            || self.seen_outer.len() >= self.maximum_calls + 3
            || !self.seen_outer.insert(outer["id"].to_string())
            || (inner["method"] != "server/discover"
                && !self.seen_inner.insert(inner["id"].to_string()))
        {
            return Err(rejected());
        }
        match inner["method"].as_str() {
            Some("server/discover") if !self.initialized && !self.discovery_rejected => {
                self.discovery_rejected = true;
                let mut response = serde_json::to_vec(&json!({
                    "jsonrpc":"2.0", "id":outer["id"],
                    "result":{"jsonrpc":"2.0","id":inner["id"],
                        "error":{"code":-32601,"message":"unsupported method"}}
                }))
                .map_err(|_| rejected())?;
                response.push(b'\n');
                self.account(response.len())?;
                Ok(AiGrokAcpSdkInbound::Response(response))
            }
            Some("initialize") if !self.initialized => {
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
                let response = self.response(
                    &outer["id"],
                    &inner["id"],
                    json!({
                        "protocolVersion":version,"capabilities":{"tools":{"listChanged":false}},
                        "serverInfo":{"name":"graphql-orm-ai-fixed-broker","version":"1"}
                    }),
                )?;
                Ok(AiGrokAcpSdkInbound::Response(response))
            }
            Some("tools/list") if self.initialized => {
                if inner["params"].get("cursor").is_some() {
                    return Err(rejected());
                }
                let tools: Vec<_> = self
                    .tools
                    .values()
                    .map(|offer| {
                        let tool = offer.definition();
                        json!({
                            "name":tool.provider_name,"description":tool.description,
                            "inputSchema":tool.parameters
                        })
                    })
                    .collect();
                let response = self.response(&outer["id"], &inner["id"], json!({"tools":tools}))?;
                Ok(AiGrokAcpSdkInbound::Response(response))
            }
            Some("tools/call") if self.initialized && self.calls < self.maximum_calls => {
                let name = inner["params"]["name"].as_str().ok_or_else(rejected)?;
                let offer = self.tools.get(name).ok_or_else(rejected)?;
                let tool = offer.definition();
                let mut identity = Sha256::new();
                identity.update(b"graphql-orm-ai/grok-sdk-call/v1\0");
                for value in [&self.response_id, &self.server_id, &tool.fingerprint] {
                    identity.update((value.len() as u64).to_be_bytes());
                    identity.update(value.as_bytes());
                }
                identity.update((self.calls as u64).to_be_bytes());
                let call_id = format!("grok-sdk-{}", hex::encode(identity.finalize()));
                let arguments = inner["params"]
                    .get("arguments")
                    .cloned()
                    .ok_or_else(rejected)?;
                let validator = offer.validator().map_err(|_| rejected())?;
                let inbound = if !arguments.is_object() || !validator.is_valid(&arguments) {
                    AiGrokAcpSdkInbound::InvalidToolCall(
                        crate::ProviderInvalidDynamicToolCall::from_offer(
                            &self.response_id,
                            &call_id,
                            offer,
                            arguments,
                        )?,
                    )
                } else {
                    AiGrokAcpSdkInbound::ToolCall(ProviderDynamicToolCall::from_offer(
                        &self.response_id,
                        &call_id,
                        offer,
                        arguments,
                    )?)
                };
                self.pending.insert(
                    call_id,
                    Pending {
                        outer_id: outer["id"].clone(),
                        inner_id: inner["id"].clone(),
                        tool_id: tool.tool_id.clone(),
                    },
                );
                self.calls += 1;
                Ok(inbound)
            }
            _ => Err(rejected()),
        }
    }

    fn response(
        &mut self,
        outer_id: &Value,
        inner_id: &Value,
        result: Value,
    ) -> Result<Vec<u8>, ProviderError> {
        let mut encoded = serde_json::to_vec(&json!({
            "jsonrpc":"2.0","id":outer_id,
            "result":{"jsonrpc":"2.0","id":inner_id,"result":result}
        }))
        .map_err(|_| rejected())?;
        encoded.push(b'\n');
        self.account(encoded.len())?;
        Ok(encoded)
    }

    /// Encodes only the coordinator's separately authorized result, exactly
    /// once, for its pending call. Never accepts arbitrary model-visible JSON.
    ///
    /// # Errors
    /// Permanently poisons the codec on result swaps, replay or output limits.
    pub fn tool_response(
        &mut self,
        result: &ProviderDynamicToolResult,
    ) -> Result<Vec<u8>, ProviderError> {
        if self.poisoned {
            return Err(rejected());
        }
        let response =
            (|| {
                let pending = self.pending.remove(result.call_id()).ok_or_else(rejected)?;
                if pending.tool_id != result.tool_id() {
                    return Err(rejected());
                }
                self.response(&pending.outer_id, &pending.inner_id, json!({
                "content":[{"type":"text","text":result.output().to_string()}],"isError":false
            }))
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
