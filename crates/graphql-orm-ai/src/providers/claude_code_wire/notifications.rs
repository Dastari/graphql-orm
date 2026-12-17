//! Init attestation, 3-tier tolerance, assistant/stream_event normalization,
//! and rate-limit / unknown-notification handling for Claude Code stream-json.

use std::collections::BTreeSet;

use serde_json::{Map, Value};

use crate::providers::claude_code::{
    AssistantUsageTracker, BROKER_SERVER_NAME, broker_tool_name, classified, identifier, rejected,
    strip_broker_tool_name,
};
use crate::providers::claude_code_provider::AiClaudeCodeRegistration;
use crate::providers::harness_tolerance::{
    MAXIMUM_UNKNOWN_NOTIFICATIONS, tolerates_unknown_fields, tolerates_unknown_notification,
};
use crate::{AiProviderFailureCategory as Failure, ProviderError};

/// Known informational fields on `initialize` control_response payload.
/// Account, email, and subscription fields are deliberately dropped and never
/// logged or stored.
const KNOWN_INIT_RESPONSE_FIELDS: &[&str] = &[
    "commands",
    "agents",
    "skills",
    "plugins",
    "slash_commands",
    "models",
    "account",
    "email",
    "subscription",
    "subscription_type",
    "organization",
    "output_style",
    "available_output_styles",
    "fast_mode_state",
    "protocol_version",
    "claude_code_version",
    "version",
];

/// Known fields on `system/init`.
const KNOWN_SYSTEM_INIT_FIELDS: &[&str] = &[
    "type",
    "subtype",
    "cwd",
    "session_id",
    "uuid",
    "tools",
    "mcp_servers",
    "model",
    "permissionMode",
    "slash_commands",
    "apiKeySource",
    "claude_code_version",
    "output_style",
    "agents",
    "skills",
    "plugins",
    "betas",
    "fast_mode_state",
    "account",
    "email",
    "subscription",
    "organization",
];

const KNOWN_RATE_LIMIT_FIELDS: &[&str] = &["type", "rate_limit_info", "uuid", "session_id"];
const KNOWN_RATE_LIMIT_INFO_FIELDS: &[&str] = &[
    "status",
    "resetsAt",
    "rateLimitType",
    "overageStatus",
    "isUsingOverage",
    "utilization",
];

const KNOWN_ASSISTANT_ENVELOPE_FIELDS: &[&str] = &[
    "type",
    "message",
    "parent_tool_use_id",
    "session_id",
    "uuid",
    "error",
];

const KNOWN_ASSISTANT_MESSAGE_FIELDS: &[&str] = &[
    "id",
    "type",
    "role",
    "model",
    "content",
    "stop_reason",
    "stop_sequence",
    "usage",
    "context_management",
];

const KNOWN_STOP_REASONS: &[&str] = &[
    "end_turn",
    "tool_use",
    "max_tokens",
    "stop_sequence",
    "pause_turn",
];

pub(super) const KNOWN_RESULT_FIELDS: &[&str] = &[
    "type",
    "subtype",
    "is_error",
    "duration_ms",
    "duration_api_ms",
    "num_turns",
    "result",
    "stop_reason",
    "session_id",
    "total_cost_usd",
    "usage",
    "modelUsage",
    "permission_denials",
    "errors",
    "uuid",
    "fast_mode_state",
];

#[derive(Default)]
pub(super) struct TurnMessageState {
    pub(super) user_replay_seen: bool,
    pub(super) response_started_emitted: bool,
    pub(super) active_stream_message_id: Option<String>,
    pub(super) streamed_text_messages: BTreeSet<String>,
    pub(super) emitted_assistant_text_blocks: BTreeSet<(String, usize)>,
    pub(super) usage_tracker: AssistantUsageTracker,
}

fn require_empty_array_if_present(
    map: &Map<String, Value>,
    key: &str,
) -> Result<(), ProviderError> {
    if let Some(value) = map.get(key)
        && !value.is_null()
        && !value.as_array().is_some_and(Vec::is_empty)
    {
        return Err(rejected());
    }
    Ok(())
}

/// Validates the `initialize` control_response payload without retaining or
/// logging any account, email, or subscription fields.
pub(super) fn attest_initialize_response(payload: &Value) -> Result<(), ProviderError> {
    let Some(map) = payload.as_object() else {
        return Err(classified(Failure::ProtocolResponse));
    };
    for key in ["commands", "slash_commands", "agents", "skills", "plugins"] {
        require_empty_array_if_present(map, key)?;
    }
    if !tolerates_unknown_fields(map, KNOWN_INIT_RESPONSE_FIELDS) {
        return Err(classified(Failure::ProtocolResponse));
    }
    Ok(())
}

/// Attests the `system/init` frame against the frozen registration.
///
/// Verifies:
/// - `tools` is the exact set of `mcp__broker__*` offered names (empty when no
///   tools are registered); any extra native tool fails closed;
/// - `mcp_servers` is exact `[{"name":"broker","status":"connected"}]` (or
///   `[]` when no tools are registered);
/// - `model` matches `registration.model()`;
/// - `permissionMode` is `"dontAsk"`;
/// - `apiKeySource` matches `registration.launch_profile().api_key_source()`;
/// - `agents`, `skills`, `plugins`, `slash_commands`, and `betas` are empty;
/// - `claude_code_version` (if present) matches
///   `registration.executable_version()`.
///
/// Account, email, and subscription fields are dropped and never logged or
/// stored.
pub(super) fn attest_system_init(
    value: &Value,
    registration: &AiClaudeCodeRegistration,
) -> Result<(), ProviderError> {
    let map = value.as_object().ok_or_else(rejected)?;
    if map.get("type").and_then(Value::as_str) != Some("system")
        || map.get("subtype").and_then(Value::as_str) != Some("init")
    {
        return Err(rejected());
    }
    if !tolerates_unknown_fields(map, KNOWN_SYSTEM_INIT_FIELDS) {
        return Err(rejected());
    }

    // 1. Model attestation
    if map.get("model").and_then(Value::as_str) != Some(registration.model()) {
        return Err(classified(Failure::ProtocolModelMismatch));
    }

    // 2. Permission mode attestation
    if map.get("permissionMode").and_then(Value::as_str) != Some("dontAsk") {
        return Err(rejected());
    }

    // 3. apiKeySource attestation (D1(a): "none" for OAuth sign-in)
    if map.get("apiKeySource").and_then(Value::as_str)
        != Some(registration.launch_profile().api_key_source())
    {
        return Err(rejected());
    }

    // 4. Optional executable version check
    if let Some(version) = map.get("claude_code_version")
        && !version.is_null()
        && version.as_str() != Some(registration.executable_version())
    {
        return Err(rejected());
    }

    // 5. Empty extensions/agents/skills/plugins/slash_commands/betas
    for key in ["agents", "skills", "plugins", "slash_commands", "betas"] {
        require_empty_array_if_present(map, key)?;
    }

    // 6. Exact tools set: only mcp__broker__<offered>
    let observed_tools = map
        .get("tools")
        .and_then(Value::as_array)
        .ok_or_else(|| classified(Failure::ProtocolNativeTool))?;
    let mut observed_set = BTreeSet::new();
    for entry in observed_tools {
        let name = entry
            .as_str()
            .ok_or_else(|| classified(Failure::ProtocolNativeTool))?;
        if !observed_set.insert(name.to_owned()) {
            return Err(classified(Failure::ProtocolNativeTool));
        }
    }
    let expected_tools: BTreeSet<String> = registration
        .tools()
        .iter()
        .map(|tool| broker_tool_name(&tool.provider_name))
        .collect();
    if observed_set != expected_tools {
        return Err(classified(Failure::ProtocolNativeTool));
    }

    // 7. Exact mcp_servers: [{"name": "broker", "status": "connected"}] or []
    let servers = map
        .get("mcp_servers")
        .and_then(Value::as_array)
        .ok_or_else(|| classified(Failure::ProtocolSdk))?;
    if registration.tools().is_empty() {
        if !servers.is_empty() {
            return Err(classified(Failure::ProtocolSdk));
        }
    } else {
        if servers.len() != 1 {
            return Err(classified(Failure::ProtocolSdk));
        }
        let server = servers[0]
            .as_object()
            .ok_or_else(|| classified(Failure::ProtocolSdk))?;
        if server.get("name").and_then(Value::as_str) != Some(BROKER_SERVER_NAME)
            || server.get("status").and_then(Value::as_str) != Some("connected")
            || !tolerates_unknown_fields(server, &["name", "status"])
        {
            return Err(classified(Failure::ProtocolSdk));
        }
    }

    Ok(())
}

pub(super) fn handle_preamble_frame(
    value: &Value,
    frame_bytes: usize,
    unknown_notifications: &mut u16,
) -> Result<(), ProviderError> {
    match value["type"].as_str() {
        Some("system") => handle_system_non_init(value, frame_bytes, unknown_notifications),
        Some("rate_limit_event") => validate_rate_limit_event(value),
        Some(
            "assistant" | "user" | "stream_event" | "result" | "control_request"
            | "control_response",
        ) => Err(rejected()),
        Some(other) => {
            ignore_unknown_notification(other, value, frame_bytes, unknown_notifications)
        }
        None => Err(rejected()),
    }
}

pub(super) fn handle_system_non_init(
    value: &Value,
    frame_bytes: usize,
    unknown_notifications: &mut u16,
) -> Result<(), ProviderError> {
    let map = value.as_object().ok_or_else(rejected)?;
    let subtype = map.get("subtype").and_then(Value::as_str);
    match subtype {
        Some("compact_boundary") => Err(classified(Failure::ProtocolSideInference)),
        Some(name) if name.starts_with("hook_") => Err(rejected()),
        Some("status") => {
            if !tolerates_unknown_fields(map, &["type", "subtype", "status", "uuid", "session_id"])
            {
                return Err(rejected());
            }
            Ok(())
        }
        Some(other) => {
            ignore_unknown_notification(other, value, frame_bytes, unknown_notifications)
        }
        None => Err(rejected()),
    }
}

pub(super) fn validate_rate_limit_event(value: &Value) -> Result<(), ProviderError> {
    let map = value.as_object().ok_or_else(rejected)?;
    if !tolerates_unknown_fields(map, KNOWN_RATE_LIMIT_FIELDS) {
        return Err(rejected());
    }
    if let Some(info) = map.get("rate_limit_info") {
        let info_map = info.as_object().ok_or_else(rejected)?;
        if !tolerates_unknown_fields(info_map, KNOWN_RATE_LIMIT_INFO_FIELDS) {
            return Err(rejected());
        }
    }
    Ok(())
}

pub(super) fn ignore_unknown_notification(
    name: &str,
    value: &Value,
    frame_bytes: usize,
    unknown_notifications: &mut u16,
) -> Result<(), ProviderError> {
    let Some(map) = value.as_object() else {
        return Err(classified(Failure::ProtocolUnknownNotification));
    };
    // Tier 1: anything carrying a request_id or response is never tolerated.
    if map.contains_key("request_id")
        || map.contains_key("response")
        || map.contains_key("error")
        || *unknown_notifications >= MAXIMUM_UNKNOWN_NOTIFICATIONS
        || !tolerates_unknown_notification(
            name,
            map,
            &["type", "subtype", "uuid", "session_id"],
            frame_bytes,
        )
    {
        return Err(classified(Failure::ProtocolUnknownNotification));
    }
    *unknown_notifications += 1;
    Ok(())
}

pub(super) fn handle_user_frame(
    value: &Value,
    has_broker: bool,
    turn: &mut TurnMessageState,
) -> Result<bool, ProviderError> {
    let map = value.as_object().ok_or_else(rejected)?;
    if !tolerates_unknown_fields(
        map,
        &[
            "type",
            "message",
            "isReplay",
            "isSynthetic",
            "parent_tool_use_id",
            "session_id",
            "uuid",
            "tool_use_result",
        ],
    ) {
        return Err(rejected());
    }
    if map.get("parent_tool_use_id").is_some_and(|v| !v.is_null()) {
        return Err(classified(Failure::ProtocolBackgroundActivity));
    }
    if map.get("isReplay").and_then(Value::as_bool) == Some(true) {
        if turn.user_replay_seen {
            return Err(rejected());
        }
        let role = map
            .get("message")
            .and_then(|m| m.get("role"))
            .and_then(Value::as_str);
        if role != Some("user") {
            return Err(rejected());
        }
        turn.user_replay_seen = true;
        return Ok(true);
    }
    // Otherwise only a brokered tool_result echo is admissible after replay.
    if !has_broker || !turn.user_replay_seen {
        return Err(rejected());
    }
    let content = map
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .ok_or_else(rejected)?;
    if content.is_empty()
        || content
            .iter()
            .any(|block| block.get("type").and_then(Value::as_str) != Some("tool_result"))
    {
        return Err(rejected());
    }
    Ok(false)
}

pub(super) fn handle_stream_event(
    value: &Value,
    registration: &AiClaudeCodeRegistration,
    turn: &mut TurnMessageState,
) -> Result<Option<String>, ProviderError> {
    if !registration.launch_profile().include_partial_messages() {
        return Err(rejected());
    }
    let map = value.as_object().ok_or_else(rejected)?;
    if !tolerates_unknown_fields(
        map,
        &["type", "event", "parent_tool_use_id", "session_id", "uuid"],
    ) {
        return Err(rejected());
    }
    if map.get("parent_tool_use_id").is_some_and(|v| !v.is_null()) {
        return Err(classified(Failure::ProtocolBackgroundActivity));
    }
    let event = map
        .get("event")
        .and_then(Value::as_object)
        .ok_or_else(rejected)?;
    match event.get("type").and_then(Value::as_str) {
        Some("message_start") => {
            if let Some(msg) = event.get("message").and_then(Value::as_object) {
                if let Some(model) = msg.get("model").and_then(Value::as_str)
                    && model != registration.model()
                    && model != registration.usage_model()
                {
                    return Err(classified(Failure::ProtocolModelMismatch));
                }
                if let Some(id) = msg.get("id").and_then(Value::as_str) {
                    if !identifier(id) {
                        return Err(rejected());
                    }
                    turn.active_stream_message_id = Some(id.to_owned());
                }
            }
            Ok(None)
        }
        Some("content_block_start") => {
            let block = event
                .get("content_block")
                .and_then(Value::as_object)
                .ok_or_else(rejected)?;
            match block.get("type").and_then(Value::as_str) {
                Some("text" | "thinking" | "redacted_thinking") => Ok(None),
                Some("tool_use") => {
                    let name = block
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| classified(Failure::ProtocolNativeTool))?;
                    validate_broker_tool_use_name(name, registration)?;
                    Ok(None)
                }
                _ => Err(rejected()),
            }
        }
        Some("content_block_delta") => {
            let delta = event
                .get("delta")
                .and_then(Value::as_object)
                .ok_or_else(rejected)?;
            match delta.get("type").and_then(Value::as_str) {
                Some("text_delta") => {
                    let text = delta
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or_else(rejected)?;
                    if let Some(id) = &turn.active_stream_message_id {
                        turn.streamed_text_messages.insert(id.clone());
                    }
                    Ok(Some(text.to_owned()))
                }
                // Raw thinking is NEVER mapped to ReasoningSummaryDelta.
                Some("thinking_delta" | "signature_delta" | "input_json_delta") => Ok(None),
                _ => Err(rejected()),
            }
        }
        Some("message_delta") => {
            if let Some(reason) = event
                .get("delta")
                .and_then(|d| d.get("stop_reason"))
                .filter(|v| !v.is_null())
            {
                let reason = reason
                    .as_str()
                    .ok_or_else(|| classified(Failure::ProtocolResponse))?;
                if !KNOWN_STOP_REASONS.contains(&reason) {
                    return Err(classified(Failure::ProtocolResponse));
                }
            }
            Ok(None)
        }
        Some("content_block_stop" | "message_stop" | "ping") => Ok(None),
        _ => Err(rejected()),
    }
}

pub(super) fn handle_assistant_frame(
    value: &Value,
    registration: &AiClaudeCodeRegistration,
    turn: &mut TurnMessageState,
) -> Result<Vec<String>, ProviderError> {
    let map = value.as_object().ok_or_else(rejected)?;
    if !tolerates_unknown_fields(map, KNOWN_ASSISTANT_ENVELOPE_FIELDS) {
        return Err(rejected());
    }
    if map.get("parent_tool_use_id").is_some_and(|v| !v.is_null()) {
        return Err(classified(Failure::ProtocolBackgroundActivity));
    }
    if map.get("error").is_some_and(|v| !v.is_null()) {
        return Err(ProviderError::Rejected);
    }
    let message = map
        .get("message")
        .and_then(Value::as_object)
        .ok_or_else(rejected)?;
    if !tolerates_unknown_fields(message, KNOWN_ASSISTANT_MESSAGE_FIELDS) {
        return Err(rejected());
    }
    let message_id = message
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| identifier(id))
        .ok_or_else(rejected)?;
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return Err(rejected());
    }
    if let Some(model) = message.get("model").and_then(Value::as_str)
        && model != registration.model()
        && model != registration.usage_model()
    {
        return Err(classified(Failure::ProtocolModelMismatch));
    }
    if let Some(stop_reason) = message.get("stop_reason").filter(|v| !v.is_null()) {
        let stop_reason = stop_reason
            .as_str()
            .ok_or_else(|| classified(Failure::ProtocolResponse))?;
        if !KNOWN_STOP_REASONS.contains(&stop_reason) {
            return Err(classified(Failure::ProtocolResponse));
        }
    }

    let content = message
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(rejected)?;
    let already_streamed = turn.streamed_text_messages.contains(message_id);
    let mut deltas = Vec::new();
    for (index, block) in content.iter().enumerate() {
        let block_map = block.as_object().ok_or_else(rejected)?;
        match block_map.get("type").and_then(Value::as_str) {
            Some("text") => {
                let text = block_map
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(rejected)?;
                if !already_streamed
                    && !text.is_empty()
                    && turn
                        .emitted_assistant_text_blocks
                        .insert((message_id.to_owned(), index))
                {
                    deltas.push(text.to_owned());
                }
            }
            // Raw thinking is never mapped to ReasoningSummaryDelta.
            Some("thinking" | "redacted_thinking") => {}
            Some("tool_use") => {
                let name = block_map
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| classified(Failure::ProtocolNativeTool))?;
                validate_broker_tool_use_name(name, registration)?;
            }
            // Unknown content block type is a hard refusal.
            _ => return Err(rejected()),
        }
    }

    if let Some(usage) = message.get("usage").filter(|v| !v.is_null()) {
        turn.usage_tracker.record(
            message_id,
            usage,
            registration.maximum_model_calls() as usize,
        )?;
    }

    Ok(deltas)
}

fn validate_broker_tool_use_name(
    name: &str,
    registration: &AiClaudeCodeRegistration,
) -> Result<(), ProviderError> {
    let Some(stripped) = strip_broker_tool_name(name) else {
        return Err(classified(Failure::ProtocolNativeTool));
    };
    if !registration
        .tools()
        .iter()
        .any(|tool| tool.provider_name == stripped)
    {
        return Err(classified(Failure::ProtocolNativeTool));
    }
    Ok(())
}

pub(super) fn validate_result_envelope(value: &Value) -> Result<&str, ProviderError> {
    let map = value.as_object().ok_or_else(rejected)?;
    if !tolerates_unknown_fields(map, KNOWN_RESULT_FIELDS) {
        return Err(classified(Failure::ProtocolResponse));
    }
    if let Some(denials) = map.get("permission_denials")
        && !denials.is_null()
        && !denials.as_array().is_some_and(Vec::is_empty)
    {
        return Err(rejected());
    }
    if let Some(stop_reason) = map.get("stop_reason").filter(|v| !v.is_null()) {
        let stop_reason = stop_reason
            .as_str()
            .ok_or_else(|| classified(Failure::ProtocolResponse))?;
        if !KNOWN_STOP_REASONS.contains(&stop_reason) {
            return Err(classified(Failure::ProtocolResponse));
        }
    }
    let subtype = map
        .get("subtype")
        .and_then(Value::as_str)
        .ok_or_else(|| classified(Failure::ProtocolResponse))?;
    let is_error = map
        .get("is_error")
        .and_then(Value::as_bool)
        .ok_or_else(|| classified(Failure::ProtocolResponse))?;
    match (subtype, is_error) {
        ("success", false) => Ok("success"),
        ("error_max_turns" | "error_max_budget_usd", _) => Err(classified(Failure::ExecutionLimit)),
        ("error_during_execution", _) | ("success", true) => Err(ProviderError::Rejected),
        ("error_max_structured_output_retries", _) => Err(classified(Failure::ProtocolResponse)),
        _ => Err(classified(Failure::ProtocolResponse)),
    }
}
