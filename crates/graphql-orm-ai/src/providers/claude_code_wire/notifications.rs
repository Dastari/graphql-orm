//! Init attestation, 3-tier tolerance, assistant/stream_event normalization,
//! and rate-limit / unknown-notification handling for Claude Code stream-json.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value};

use crate::providers::claude_code::{
    AssistantUsageTracker, BROKER_SERVER_NAME, broker_tool_name, classified, identifier, rejected,
    strip_broker_tool_name, validate_stream_usage_object,
};
use crate::providers::claude_code_provider::AiClaudeCodeRegistration;
use crate::providers::harness_tolerance::{
    MAXIMUM_UNKNOWN_NOTIFICATIONS, tolerates_unknown_fields, tolerates_unknown_notification,
};
use crate::{AiProviderFailureCategory as Failure, ProviderError};

/// Closed version-pinned built-in agent descriptors observed on `claude 2.1.351`
/// even under `--tools "" --restricted --safe-mode --setting-sources ""`.
/// Any other agent name or any other CLI version fails closed.
const BUILTIN_AGENTS_2_1_351: &[&str] = &["claude", "Explore", "general-purpose", "Plan"];

/// Closed version-pinned built-in plugin descriptors observed on `claude 2.1.351`
/// even under `--tools "" --restricted --safe-mode --setting-sources ""`.
/// Every entry must carry `path == "builtin"` and `source == "<name>@builtin"`.
const BUILTIN_PLUGINS_2_1_351: &[&str] = &[
    "cc-plugin-agents-md",
    "cc-plugin-privacy",
    "cc-plugin-plugin-authoring",
    "cc-plugin-flag-gate",
    "cc-plugin-flag",
    "cc-plugin-verbs",
];

/// Known informational and reviewed state fields on `initialize`
/// `control_response` payload. Account, email, and subscription fields are
/// deliberately dropped and never logged or stored.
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
    "user_output_styles_dir",
    "fast_mode_state",
    "fast_mode_disabled_reason",
    "protocol_version",
    "claude_code_version",
    "version",
    "pid",
    "current_permission_mode",
    "hook_on_failure_supported",
    "hooks_when_unanswered_kept",
    "other_hook_ask_outranks_host",
    "feedback_mode",
    "analytics_disabled",
    "sandbox_enabled",
    "remote_control_auto_enable",
    "remote_control_auto_connect_default",
    "remote_control_available",
    "remote_control_auto_on_by_default",
    "ide_rc_auto_enable_gate",
    "session_state",
    "capabilities",
    "work_in_flight",
];

/// Known fields on `system/init`.
const KNOWN_SYSTEM_INIT_FIELDS: &[&str] = &[
    "type",
    "subtype",
    "cwd",
    "original_cwd",
    "additional_directories",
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
    "capabilities",
    "analytics_disabled",
    "product_feedback_disabled",
    "served_by_anthropic",
    "sandbox_enabled",
    "fast_mode_state",
    "fast_mode_disabled_reason",
    "per_turn_effort_active",
    "ultrathink_available",
    "ultrathink_typed_raises",
    "view_mode",
    "written_at",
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
    "timestamp",
    "error",
    "is_api_error_message",
    "api_error",
];

const KNOWN_ASSISTANT_MESSAGE_FIELDS: &[&str] = &[
    "id",
    "type",
    "role",
    "model",
    "content",
    "stop_reason",
    "stop_sequence",
    "stop_details",
    "usage",
    "context_management",
    "diagnostics",
    "container",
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
    "terminal_reason",
    "session_id",
    "total_cost_usd",
    "usage",
    "modelUsage",
    "model_usage_since_last_result",
    "permission_denials",
    "errors",
    "uuid",
    "fast_mode_state",
    "fast_mode_disabled_reason",
    "subagent_stats",
    "safety_stops",
    "api_error_status",
    "api_error",
    "queued_turn_count",
    "result_index",
    "written_at",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StreamBlockKind {
    Text,
    Thinking,
    RedactedThinking,
    ToolUse,
}

#[derive(Debug)]
pub(super) struct StreamBlockState {
    pub(super) kind: StreamBlockKind,
    pub(super) open: bool,
    pub(super) text: String,
    pub(super) tool_name: Option<String>,
    pub(super) tool_use_id: Option<String>,
    pub(super) matched_final: bool,
}

#[derive(Debug)]
pub(super) struct StreamMessageState {
    pub(super) blocks: BTreeMap<usize, StreamBlockState>,
    pub(super) stopped: bool,
}

#[derive(Debug, Default)]
pub(super) struct AssistantMessageState {
    pub(super) next_block_index: usize,
    pub(super) frame_count: usize,
    pub(super) model: Option<String>,
    pub(super) stop_reason: Option<String>,
}

#[derive(Default)]
pub(super) struct TurnMessageState {
    pub(super) user_replay_seen: bool,
    pub(super) response_started_emitted: bool,
    pub(super) expected_user_content: Value,
    pub(super) active_stream_message_id: Option<String>,
    pub(super) stream_messages: BTreeMap<String, StreamMessageState>,
    pub(super) assistant_messages: BTreeMap<String, AssistantMessageState>,
    pub(super) last_assistant_message_id: Option<String>,
    pub(super) seen_assistant_uuids: BTreeSet<String>,
    pub(super) seen_tool_use_ids: BTreeSet<String>,
    pub(super) echoed_tool_result_ids: BTreeSet<String>,
    pub(super) completed_broker_tool_calls: usize,
    pub(super) usage_tracker: AssistantUsageTracker,
}

/// Binds the ephemeral `session_id` on the first frame carrying a non-null
/// `session_id` and rejects any later frame belonging to a different session.
pub(super) fn bind_or_check_session_id(
    bound: &mut Option<String>,
    value: &Value,
    required: bool,
) -> Result<(), ProviderError> {
    match value.get("session_id").filter(|v| !v.is_null()) {
        Some(raw) => {
            let id = raw
                .as_str()
                .filter(|id| identifier(id))
                .ok_or_else(|| classified(Failure::ProtocolSessionMismatch))?;
            if let Some(existing) = bound.as_deref() {
                if existing != id {
                    return Err(classified(Failure::ProtocolSessionMismatch));
                }
            } else {
                *bound = Some(id.to_owned());
            }
            Ok(())
        }
        None if required => Err(classified(Failure::ProtocolSessionMismatch)),
        None => Ok(()),
    }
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

fn validate_initialize_agents(
    map: &Map<String, Value>,
    executable_version: &str,
) -> Result<(), ProviderError> {
    let Some(value) = map.get("agents").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let entries = value
        .as_array()
        .ok_or_else(|| classified(Failure::ProtocolResponse))?;
    if entries.is_empty() {
        return Ok(());
    }
    if executable_version != "2.1.351" {
        return Err(classified(Failure::ProtocolResponse));
    }
    let mut seen = BTreeSet::new();
    for entry in entries {
        let name = if let Some(name) = entry.as_str() {
            name
        } else if let Some(obj) = entry.as_object() {
            if obj
                .keys()
                .any(|k| !matches!(k.as_str(), "name" | "description" | "model"))
            {
                return Err(classified(Failure::ProtocolResponse));
            }
            if let Some(desc) = obj.get("description")
                && !desc.is_string()
            {
                return Err(classified(Failure::ProtocolResponse));
            }
            if let Some(model) = obj.get("model")
                && model.as_str() != Some("inherit")
            {
                return Err(classified(Failure::ProtocolResponse));
            }
            obj.get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| classified(Failure::ProtocolResponse))?
        } else {
            return Err(classified(Failure::ProtocolResponse));
        };
        if !BUILTIN_AGENTS_2_1_351.contains(&name) || !seen.insert(name) {
            return Err(classified(Failure::ProtocolResponse));
        }
    }
    Ok(())
}

fn validate_system_init_agents(
    map: &Map<String, Value>,
    executable_version: &str,
) -> Result<(), ProviderError> {
    let Some(value) = map.get("agents").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let entries = value.as_array().ok_or_else(rejected)?;
    if entries.is_empty() {
        return Ok(());
    }
    if executable_version != "2.1.351" {
        return Err(rejected());
    }
    let mut seen = BTreeSet::new();
    for entry in entries {
        let name = entry.as_str().ok_or_else(rejected)?;
        if !BUILTIN_AGENTS_2_1_351.contains(&name) || !seen.insert(name) {
            return Err(rejected());
        }
    }
    Ok(())
}

fn validate_builtin_plugins(
    map: &Map<String, Value>,
    executable_version: &str,
) -> Result<(), ProviderError> {
    let Some(value) = map.get("plugins").filter(|v| !v.is_null()) else {
        return Ok(());
    };
    let entries = value.as_array().ok_or_else(rejected)?;
    if entries.is_empty() {
        return Ok(());
    }
    if executable_version != "2.1.351" {
        return Err(rejected());
    }
    let mut seen = BTreeSet::new();
    for entry in entries {
        let obj = entry.as_object().ok_or_else(rejected)?;
        if obj.len() != 3 {
            return Err(rejected());
        }
        let name = obj
            .get("name")
            .and_then(Value::as_str)
            .ok_or_else(rejected)?;
        let path = obj
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(rejected)?;
        let source = obj
            .get("source")
            .and_then(Value::as_str)
            .ok_or_else(rejected)?;
        if !BUILTIN_PLUGINS_2_1_351.contains(&name)
            || path != "builtin"
            || source != format!("{name}@builtin")
            || !seen.insert(name)
        {
            return Err(rejected());
        }
    }
    Ok(())
}

/// Validates the `initialize` `control_response` envelope and its required
/// non-empty payload without retaining or logging any account, email, or
/// subscription fields.
pub(super) fn attest_initialize_envelope(
    response: &Map<String, Value>,
    registration: &AiClaudeCodeRegistration,
) -> Result<(), ProviderError> {
    if !tolerates_unknown_fields(
        response,
        &[
            "subtype",
            "request_id",
            "response",
            "pending_permission_requests",
            "pending_user_dialog_requests",
        ],
    ) {
        return Err(classified(Failure::ProtocolResponse));
    }
    require_empty_array_if_present(response, "pending_permission_requests")?;
    require_empty_array_if_present(response, "pending_user_dialog_requests")?;

    let Some(payload) = response.get("response") else {
        return Err(classified(Failure::ProtocolResponse));
    };
    let Some(map) = payload.as_object() else {
        return Err(classified(Failure::ProtocolResponse));
    };
    if map.is_empty() {
        return Err(classified(Failure::ProtocolResponse));
    }
    for key in ["commands", "slash_commands", "skills"] {
        require_empty_array_if_present(map, key)?;
    }
    validate_initialize_agents(map, registration.executable_version())?;
    validate_builtin_plugins(map, registration.executable_version())?;

    if let Some(version) = map.get("claude_code_version").filter(|v| !v.is_null())
        && version.as_str() != Some(registration.executable_version())
    {
        return Err(classified(Failure::ProtocolResponse));
    }
    if let Some(mode) = map.get("current_permission_mode").filter(|v| !v.is_null())
        && mode.as_str() != Some("dontAsk")
    {
        return Err(classified(Failure::ProtocolResponse));
    }
    if let Some(kept) = map
        .get("hooks_when_unanswered_kept")
        .filter(|v| !v.is_null())
        && kept.as_u64() != Some(0)
    {
        return Err(classified(Failure::ProtocolResponse));
    }
    for bool_key in [
        "hook_on_failure_supported",
        "other_hook_ask_outranks_host",
        "remote_control_available",
        "analytics_disabled",
        "sandbox_enabled",
    ] {
        if let Some(val) = map.get(bool_key).filter(|v| !v.is_null())
            && !val.is_boolean()
        {
            return Err(classified(Failure::ProtocolResponse));
        }
    }
    for must_be_false in [
        "remote_control_auto_enable",
        "remote_control_auto_connect_default",
        "remote_control_auto_on_by_default",
        "ide_rc_auto_enable_gate",
    ] {
        if let Some(val) = map.get(must_be_false).filter(|v| !v.is_null())
            && val.as_bool() != Some(false)
        {
            return Err(classified(Failure::ProtocolResponse));
        }
    }
    if let Some(session_state) = map.get("session_state").filter(|v| !v.is_null())
        && session_state.as_str() != Some("idle")
    {
        return Err(classified(Failure::ProtocolResponse));
    }
    if let Some(feedback) = map.get("feedback_mode").filter(|v| !v.is_null()) {
        let fb = feedback
            .as_object()
            .ok_or_else(|| classified(Failure::ProtocolResponse))?;
        if fb.get("kind").and_then(Value::as_str) != Some("disabled")
            || !tolerates_unknown_fields(fb, &["kind"])
        {
            return Err(classified(Failure::ProtocolResponse));
        }
    }
    if let Some(work) = map.get("work_in_flight").filter(|v| !v.is_null()) {
        let work_map = work
            .as_object()
            .ok_or_else(|| classified(Failure::ProtocolResponse))?;
        if work_map.keys().any(|k| {
            !matches!(
                k.as_str(),
                "background_tasks" | "session_crons" | "session_cron_list" | "busy"
            )
        }) || work_map
            .get("background_tasks")
            .is_some_and(|v| v.as_u64() != Some(0))
            || work_map
                .get("session_crons")
                .is_some_and(|v| v.as_u64() != Some(0))
            || work_map
                .get("busy")
                .is_some_and(|v| v.as_bool() != Some(false))
        {
            return Err(classified(Failure::ProtocolBackgroundActivity));
        }
        require_empty_array_if_present(work_map, "session_cron_list")?;
    }
    if !tolerates_unknown_fields(map, KNOWN_INIT_RESPONSE_FIELDS) {
        return Err(classified(Failure::ProtocolResponse));
    }
    Ok(())
}

/// Attests the `system/init` frame against the frozen registration.
///
/// Verifies:
/// - `session_id` is a valid identifier and matches any already-bound session;
/// - `tools` is the exact set of `mcp__broker__*` offered names (empty when no
///   tools are registered); any extra native tool fails closed;
/// - `mcp_servers` is exact `[{"name":"broker","status":"connected"}]` (with
///   optional `"source":"sdk"`) or `[]` when no tools are registered;
/// - `model` matches `registration.model()`;
/// - `permissionMode` is `"dontAsk"`;
/// - `apiKeySource` matches `registration.launch_profile().api_key_source()`;
/// - `skills`, `slash_commands`, `betas`, and `additional_directories` are
///   empty;
/// - `agents` and `plugins` are empty or contain only the closed
///   version-pinned built-in descriptors for `2.1.351`;
/// - `claude_code_version` (if present) matches
///   `registration.executable_version()`;
/// - `served_by_anthropic` (if present) is `true`.
///
/// Account, email, and subscription fields are dropped and never logged or
/// stored.
pub(super) fn attest_system_init(
    value: &Value,
    registration: &AiClaudeCodeRegistration,
    session_id: &mut Option<String>,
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
    bind_or_check_session_id(session_id, value, true)?;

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

    // 4. Optional executable version & endpoint checks
    if let Some(version) = map.get("claude_code_version")
        && !version.is_null()
        && version.as_str() != Some(registration.executable_version())
    {
        return Err(rejected());
    }
    if let Some(served) = map.get("served_by_anthropic").filter(|v| !v.is_null())
        && served.as_bool() != Some(true)
    {
        return Err(rejected());
    }
    if let Some(written_at) = map.get("written_at").filter(|v| !v.is_null())
        && !written_at.is_string()
    {
        return Err(rejected());
    }

    // 5. Empty extensions/skills/slash_commands/betas/additional_directories
    //    and closed version-pinned built-in descriptors for agents/plugins
    for key in [
        "skills",
        "slash_commands",
        "betas",
        "additional_directories",
    ] {
        require_empty_array_if_present(map, key)?;
    }
    validate_system_init_agents(map, registration.executable_version())?;
    validate_builtin_plugins(map, registration.executable_version())?;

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

    // 7. Exact mcp_servers: [{"name": "broker", "status": "connected", optional "source": "sdk"}] or []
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
            || server
                .get("source")
                .filter(|v| !v.is_null())
                .is_some_and(|v| v.as_str() != Some("sdk"))
            || !tolerates_unknown_fields(server, &["name", "status", "source"])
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
    session_id: &mut Option<String>,
) -> Result<(), ProviderError> {
    match value["type"].as_str() {
        Some("system") => {
            handle_system_non_init(value, frame_bytes, unknown_notifications, session_id)
        }
        Some("rate_limit_event") => validate_rate_limit_event(value, session_id),
        Some(
            "assistant" | "user" | "stream_event" | "result" | "control_request"
            | "control_response",
        ) => Err(rejected()),
        Some(other) => ignore_unknown_notification(
            other,
            value,
            frame_bytes,
            unknown_notifications,
            session_id,
        ),
        None => Err(rejected()),
    }
}

pub(super) fn handle_system_non_init(
    value: &Value,
    frame_bytes: usize,
    unknown_notifications: &mut u16,
    session_id: &mut Option<String>,
) -> Result<(), ProviderError> {
    let map = value.as_object().ok_or_else(rejected)?;
    bind_or_check_session_id(session_id, value, false)?;
    let subtype = map.get("subtype").and_then(Value::as_str);
    match subtype {
        Some("compact_boundary") => Err(classified(Failure::ProtocolSideInference)),
        Some(name) if name.starts_with("hook_") => Err(rejected()),
        // Reviewed informational status notification emitted by Claude Code
        // 2.1.351 (including under `--include-partial-messages`) carrying
        // `status` and `written_at`. Handled explicitly here rather than
        // broadening `harness_tolerance` globally.
        Some("status") => {
            if !tolerates_unknown_fields(
                map,
                &[
                    "type",
                    "subtype",
                    "status",
                    "uuid",
                    "session_id",
                    "written_at",
                ],
            ) || map
                .get("written_at")
                .filter(|v| !v.is_null())
                .is_some_and(|v| v.as_str().is_none_or(str::is_empty))
                || map
                    .get("uuid")
                    .filter(|v| !v.is_null())
                    .is_some_and(|v| v.as_str().is_none_or(str::is_empty))
            {
                return Err(rejected());
            }
            if let Some(status) = map.get("status").filter(|v| !v.is_null()) {
                match status.as_str() {
                    Some("requesting") => {}
                    Some("compacting") => {
                        return Err(classified(Failure::ProtocolSideInference));
                    }
                    _ => return Err(rejected()),
                }
            }
            Ok(())
        }
        // Reviewed informational UI notification emitted by Claude Code 2.1.351
        // carrying `event` and `written_at`. Handled explicitly here rather
        // than broadening `harness_tolerance` globally.
        Some("ui_invalidate") => {
            if !tolerates_unknown_fields(
                map,
                &[
                    "type",
                    "subtype",
                    "event",
                    "uuid",
                    "session_id",
                    "written_at",
                ],
            ) || map
                .get("event")
                .filter(|v| !v.is_null())
                .is_some_and(|v| !v.is_string())
                || map
                    .get("written_at")
                    .filter(|v| !v.is_null())
                    .is_some_and(|v| v.as_str().is_none_or(str::is_empty))
                || map
                    .get("uuid")
                    .filter(|v| !v.is_null())
                    .is_some_and(|v| v.as_str().is_none_or(str::is_empty))
            {
                return Err(rejected());
            }
            Ok(())
        }
        Some(other) => ignore_unknown_notification(
            other,
            value,
            frame_bytes,
            unknown_notifications,
            session_id,
        ),
        None => Err(rejected()),
    }
}

pub(super) fn validate_rate_limit_event(
    value: &Value,
    session_id: &mut Option<String>,
) -> Result<(), ProviderError> {
    let map = value.as_object().ok_or_else(rejected)?;
    bind_or_check_session_id(session_id, value, false)?;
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
    session_id: &mut Option<String>,
) -> Result<(), ProviderError> {
    let Some(map) = value.as_object() else {
        return Err(classified(Failure::ProtocolUnknownNotification));
    };
    bind_or_check_session_id(session_id, value, false)?;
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
    system_init_verified: bool,
    session_id: &mut Option<String>,
    turn: &mut TurnMessageState,
) -> Result<bool, ProviderError> {
    let map = value.as_object().ok_or_else(rejected)?;
    bind_or_check_session_id(session_id, value, false)?;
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
            "timestamp",
            "tool_use_result",
        ],
    ) {
        return Err(rejected());
    }
    if map.get("parent_tool_use_id").is_some_and(|v| !v.is_null()) {
        return Err(classified(Failure::ProtocolBackgroundActivity));
    }
    if map.get("isReplay").and_then(Value::as_bool) == Some(true) {
        if !system_init_verified || turn.user_replay_seen {
            return Err(rejected());
        }
        if map
            .get("isSynthetic")
            .filter(|v| !v.is_null())
            .is_some_and(|v| v.as_bool() != Some(false))
        {
            return Err(rejected());
        }
        let message = map
            .get("message")
            .and_then(Value::as_object)
            .ok_or_else(rejected)?;
        if message.get("role").and_then(Value::as_str) != Some("user") {
            return Err(rejected());
        }
        if message.get("content") != Some(&turn.expected_user_content) {
            return Err(rejected());
        }
        turn.user_replay_seen = true;
        return Ok(true);
    }
    // Otherwise only a correlated brokered tool_result echo is admissible
    // after system/init attestation and user replay.
    if !has_broker || !system_init_verified || !turn.user_replay_seen {
        return Err(rejected());
    }
    let content = map
        .get("message")
        .and_then(|m| m.get("content"))
        .and_then(Value::as_array)
        .ok_or_else(rejected)?;
    if content.is_empty() {
        return Err(rejected());
    }
    for block in content {
        let block_map = block.as_object().ok_or_else(rejected)?;
        if block_map.get("type").and_then(Value::as_str) != Some("tool_result") {
            return Err(rejected());
        }
        let tool_use_id = block_map
            .get("tool_use_id")
            .and_then(Value::as_str)
            .filter(|id| identifier(id))
            .ok_or_else(rejected)?;
        if !turn.seen_tool_use_ids.contains(tool_use_id)
            || !turn.echoed_tool_result_ids.insert(tool_use_id.to_owned())
            || turn.echoed_tool_result_ids.len() > turn.completed_broker_tool_calls
        {
            return Err(rejected());
        }
    }
    Ok(false)
}

pub(super) fn handle_stream_event(
    value: &Value,
    registration: &AiClaudeCodeRegistration,
    session_id: &mut Option<String>,
    turn: &mut TurnMessageState,
) -> Result<Option<String>, ProviderError> {
    if !registration.launch_profile().include_partial_messages() {
        return Err(rejected());
    }
    let map = value.as_object().ok_or_else(rejected)?;
    bind_or_check_session_id(session_id, value, false)?;
    if !tolerates_unknown_fields(
        map,
        &[
            "type",
            "event",
            "parent_tool_use_id",
            "session_id",
            "uuid",
            "timestamp",
        ],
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
            if turn.active_stream_message_id.is_some() {
                return Err(rejected());
            }
            validate_stream_reconciliation(turn)?;
            let msg = event
                .get("message")
                .and_then(Value::as_object)
                .ok_or_else(rejected)?;
            if let Some(role) = msg.get("role").filter(|v| !v.is_null())
                && role.as_str() != Some("assistant")
            {
                return Err(rejected());
            }
            if let Some(model) = msg.get("model").and_then(Value::as_str)
                && model != registration.model()
                && model != registration.usage_model()
            {
                return Err(classified(Failure::ProtocolModelMismatch));
            }
            let id = msg
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| identifier(id))
                .ok_or_else(rejected)?;
            if let Some(usage) = msg.get("usage").filter(|v| !v.is_null()) {
                validate_stream_usage_object(usage, false)?;
            }
            if turn.stream_messages.contains_key(id) || turn.assistant_messages.contains_key(id) {
                return Err(rejected());
            }
            turn.usage_tracker
                .observe_message(id, registration.maximum_model_calls() as usize)?;
            turn.stream_messages.insert(
                id.to_owned(),
                StreamMessageState {
                    blocks: BTreeMap::new(),
                    stopped: false,
                },
            );
            turn.active_stream_message_id = Some(id.to_owned());
            Ok(None)
        }
        Some("content_block_start") => {
            let active_id = turn
                .active_stream_message_id
                .as_ref()
                .ok_or_else(rejected)?
                .clone();
            let index = event
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .filter(|&i| i <= 1024)
                .ok_or_else(rejected)?;
            if turn
                .assistant_messages
                .get(&active_id)
                .is_some_and(|assistant| index < assistant.next_block_index)
            {
                return Err(rejected());
            }
            let block = event
                .get("content_block")
                .and_then(Value::as_object)
                .ok_or_else(rejected)?;
            let (kind, initial_text, tool_name, tool_use_id) =
                match block.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        let text = block
                            .get("text")
                            .and_then(Value::as_str)
                            .ok_or_else(rejected)?;
                        (StreamBlockKind::Text, text.to_owned(), None, None)
                    }
                    Some("thinking") => (StreamBlockKind::Thinking, String::new(), None, None),
                    Some("redacted_thinking") => {
                        (StreamBlockKind::RedactedThinking, String::new(), None, None)
                    }
                    Some("tool_use") => {
                        let name = block
                            .get("name")
                            .and_then(Value::as_str)
                            .ok_or_else(|| classified(Failure::ProtocolNativeTool))?;
                        validate_broker_tool_use_name(name, registration)?;
                        let tool_use_id = if let Some(id) = block.get("id").and_then(Value::as_str)
                        {
                            if !identifier(id) {
                                return Err(rejected());
                            }
                            turn.seen_tool_use_ids.insert(id.to_owned());
                            Some(id.to_owned())
                        } else {
                            None
                        };
                        (
                            StreamBlockKind::ToolUse,
                            String::new(),
                            Some(name.to_owned()),
                            tool_use_id,
                        )
                    }
                    _ => return Err(rejected()),
                };
            let msg_state = turn
                .stream_messages
                .get_mut(&active_id)
                .filter(|m| !m.stopped)
                .ok_or_else(rejected)?;
            if msg_state.blocks.contains_key(&index) {
                return Err(rejected());
            }
            msg_state.blocks.insert(
                index,
                StreamBlockState {
                    kind,
                    open: true,
                    text: initial_text.clone(),
                    tool_name,
                    tool_use_id,
                    matched_final: false,
                },
            );
            if kind == StreamBlockKind::Text && !initial_text.is_empty() {
                Ok(Some(initial_text))
            } else {
                Ok(None)
            }
        }
        Some("content_block_delta") => {
            let active_id = turn
                .active_stream_message_id
                .as_ref()
                .ok_or_else(rejected)?
                .clone();
            let index = event
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(rejected)?;
            let delta = event
                .get("delta")
                .and_then(Value::as_object)
                .ok_or_else(rejected)?;
            let msg_state = turn
                .stream_messages
                .get_mut(&active_id)
                .filter(|m| !m.stopped)
                .ok_or_else(rejected)?;
            let block_state = msg_state
                .blocks
                .get_mut(&index)
                .filter(|b| b.open)
                .ok_or_else(rejected)?;
            match (block_state.kind, delta.get("type").and_then(Value::as_str)) {
                (StreamBlockKind::Text, Some("text_delta")) => {
                    let text = delta
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or_else(rejected)?;
                    block_state.text.push_str(text);
                    Ok(Some(text.to_owned()))
                }
                // Raw thinking is NEVER mapped to ReasoningSummaryDelta.
                (StreamBlockKind::Thinking, Some("thinking_delta" | "signature_delta"))
                | (StreamBlockKind::ToolUse, Some("input_json_delta")) => Ok(None),
                _ => Err(rejected()),
            }
        }
        Some("content_block_stop") => {
            let active_id = turn
                .active_stream_message_id
                .as_ref()
                .ok_or_else(rejected)?
                .clone();
            let index = event
                .get("index")
                .and_then(Value::as_u64)
                .and_then(|v| usize::try_from(v).ok())
                .ok_or_else(rejected)?;
            let msg_state = turn
                .stream_messages
                .get_mut(&active_id)
                .filter(|m| !m.stopped)
                .ok_or_else(rejected)?;
            let block_state = msg_state
                .blocks
                .get_mut(&index)
                .filter(|b| b.open)
                .ok_or_else(rejected)?;
            block_state.open = false;
            Ok(None)
        }
        Some("message_delta") => {
            let active_id = turn
                .active_stream_message_id
                .as_ref()
                .ok_or_else(rejected)?;
            if turn
                .stream_messages
                .get(active_id)
                .is_none_or(|m| m.stopped)
            {
                return Err(rejected());
            }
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
            if let Some(usage) = event.get("usage").filter(|v| !v.is_null()) {
                validate_stream_usage_object(usage, false)?;
            }
            Ok(None)
        }
        Some("message_stop") => {
            let active_id = turn.active_stream_message_id.take().ok_or_else(rejected)?;
            let msg_state = turn
                .stream_messages
                .get_mut(&active_id)
                .filter(|m| !m.stopped)
                .ok_or_else(rejected)?;
            if msg_state.blocks.values().any(|b| b.open) {
                return Err(rejected());
            }
            msg_state.stopped = true;
            Ok(None)
        }
        Some("ping") => Ok(None),
        _ => Err(rejected()),
    }
}

pub(super) fn handle_assistant_frame(
    value: &Value,
    registration: &AiClaudeCodeRegistration,
    session_id: &mut Option<String>,
    turn: &mut TurnMessageState,
) -> Result<Vec<String>, ProviderError> {
    let map = value.as_object().ok_or_else(rejected)?;
    bind_or_check_session_id(session_id, value, false)?;
    if !tolerates_unknown_fields(map, KNOWN_ASSISTANT_ENVELOPE_FIELDS) {
        return Err(rejected());
    }
    if map.get("parent_tool_use_id").is_some_and(|v| !v.is_null()) {
        return Err(classified(Failure::ProtocolBackgroundActivity));
    }
    if map.get("error").is_some_and(|v| !v.is_null())
        || map.get("is_api_error_message").and_then(Value::as_bool) == Some(true)
        || map.get("api_error").is_some_and(|v| !v.is_null())
    {
        return Err(ProviderError::Rejected);
    }
    if let Some(uuid_val) = map.get("uuid").filter(|v| !v.is_null()) {
        let uuid = uuid_val
            .as_str()
            .filter(|id| identifier(id))
            .ok_or_else(rejected)?;
        if !turn.seen_assistant_uuids.insert(uuid.to_owned()) {
            return Err(rejected());
        }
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
    let model = if let Some(model_val) = message.get("model").filter(|v| !v.is_null()) {
        let model = model_val
            .as_str()
            .ok_or_else(|| classified(Failure::ProtocolModelMismatch))?;
        if model != registration.model() && model != registration.usage_model() {
            return Err(classified(Failure::ProtocolModelMismatch));
        }
        Some(model)
    } else {
        None
    };
    let stop_reason = if let Some(stop_val) = message.get("stop_reason").filter(|v| !v.is_null()) {
        let stop_reason = stop_val
            .as_str()
            .ok_or_else(|| classified(Failure::ProtocolResponse))?;
        if !KNOWN_STOP_REASONS.contains(&stop_reason) {
            return Err(classified(Failure::ProtocolResponse));
        }
        Some(stop_reason)
    } else {
        None
    };

    // Reject out-of-order re-opening of an earlier assistant message.id after
    // another message.id has arrived, and verify any prior streamed message
    // was completely reconciled before moving on.
    if let Some(prev_id) = turn.last_assistant_message_id.as_deref()
        && prev_id != message_id
    {
        if turn.assistant_messages.contains_key(message_id) {
            return Err(rejected());
        }
        if let Some(prev_stream) = turn.stream_messages.get(prev_id)
            && (!prev_stream.stopped
                || prev_stream
                    .blocks
                    .values()
                    .any(|b| b.open || !b.matched_final))
        {
            return Err(rejected());
        }
    }

    // Track EVERY distinct assistant message.id BEFORE emitting any content,
    // enforcing the round ceiling even when no usage snapshot is present.
    turn.usage_tracker
        .observe_message(message_id, registration.maximum_model_calls() as usize)?;

    // Refuse any extra assistant frame for a streamed message that has already
    // stopped and matched all of its streamed blocks in earlier frame(s).
    if let Some(stream_msg) = turn.stream_messages.get(message_id)
        && let Some(existing_assistant) = turn.assistant_messages.get(message_id)
        && existing_assistant.frame_count > 0
        && stream_msg.stopped
        && stream_msg
            .blocks
            .values()
            .all(|b| !b.open && b.matched_final)
    {
        return Err(rejected());
    }

    let content = message
        .get("content")
        .and_then(Value::as_array)
        .ok_or_else(rejected)?;
    let assistant_state = turn
        .assistant_messages
        .entry(message_id.to_owned())
        .or_default();
    if let Some(model) = model {
        if let Some(prev_model) = assistant_state.model.as_deref() {
            if prev_model != model {
                return Err(classified(Failure::ProtocolModelMismatch));
            }
        } else {
            assistant_state.model = Some(model.to_owned());
        }
    }
    if let Some(stop_reason) = stop_reason {
        if let Some(prev_stop) = assistant_state.stop_reason.as_deref() {
            if prev_stop != stop_reason {
                return Err(classified(Failure::ProtocolResponse));
            }
        } else {
            assistant_state.stop_reason = Some(stop_reason.to_owned());
        }
    }
    if content.is_empty() && assistant_state.next_block_index > 0 {
        return Err(rejected());
    }
    if assistant_state
        .next_block_index
        .checked_add(content.len())
        .is_none_or(|total| total > 1025)
    {
        return Err(rejected());
    }

    let mut streamed_msg = turn.stream_messages.get_mut(message_id);
    let mut deltas = Vec::new();
    for block in content {
        let block_index = assistant_state.next_block_index;
        assistant_state.next_block_index += 1;
        let block_map = block.as_object().ok_or_else(rejected)?;
        let streamed_at_index = streamed_msg
            .as_deref_mut()
            .and_then(|msg| msg.blocks.get_mut(&block_index));
        if let Some(streamed) = streamed_at_index {
            if streamed.open || streamed.matched_final {
                return Err(rejected());
            }
            match block_map.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = block_map
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or_else(rejected)?;
                    if streamed.kind != StreamBlockKind::Text || streamed.text != text {
                        return Err(rejected());
                    }
                    streamed.matched_final = true;
                }
                // Raw thinking is never mapped to ReasoningSummaryDelta.
                Some("thinking") => {
                    if streamed.kind != StreamBlockKind::Thinking {
                        return Err(rejected());
                    }
                    streamed.matched_final = true;
                }
                Some("redacted_thinking") => {
                    if streamed.kind != StreamBlockKind::RedactedThinking {
                        return Err(rejected());
                    }
                    streamed.matched_final = true;
                }
                Some("tool_use") => {
                    if streamed.kind != StreamBlockKind::ToolUse {
                        return Err(rejected());
                    }
                    let name = block_map
                        .get("name")
                        .and_then(Value::as_str)
                        .ok_or_else(|| classified(Failure::ProtocolNativeTool))?;
                    validate_broker_tool_use_name(name, registration)?;
                    let id = if let Some(id) = block_map.get("id").and_then(Value::as_str) {
                        if !identifier(id) {
                            return Err(rejected());
                        }
                        turn.seen_tool_use_ids.insert(id.to_owned());
                        Some(id)
                    } else {
                        None
                    };
                    if streamed.tool_name.as_deref() != Some(name)
                        || streamed.tool_use_id.as_deref() != id
                    {
                        return Err(rejected());
                    }
                    streamed.matched_final = true;
                }
                // Unknown content block type is a hard refusal.
                _ => return Err(rejected()),
            }
        } else {
            match block_map.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let text = block_map
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or_else(rejected)?;
                    if !text.is_empty() {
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
                    if let Some(id) = block_map.get("id").and_then(Value::as_str) {
                        if !identifier(id) {
                            return Err(rejected());
                        }
                        turn.seen_tool_use_ids.insert(id.to_owned());
                    }
                }
                // Unknown content block type is a hard refusal.
                _ => return Err(rejected()),
            }
        }
    }
    assistant_state.frame_count += 1;
    turn.last_assistant_message_id = Some(message_id.to_owned());

    if let Some(usage) = message.get("usage").filter(|v| !v.is_null()) {
        turn.usage_tracker.record(
            message_id,
            usage,
            registration.maximum_model_calls() as usize,
        )?;
    }

    Ok(deltas)
}

/// Verifies bidirectional streamed-to-final reconciliation before a turn can
/// complete or start a subsequent streamed message: every streamed message must
/// have reached `message_stop` (no open stream message or block) and every
/// streamed `(index, kind, text/tool)` block must have been matched in final
/// `assistant` frame(s) for that `message.id`.
pub(super) fn validate_stream_reconciliation(turn: &TurnMessageState) -> Result<(), ProviderError> {
    if turn.active_stream_message_id.is_some() {
        return Err(rejected());
    }
    for (message_id, msg_state) in &turn.stream_messages {
        if !msg_state.stopped || !turn.assistant_messages.contains_key(message_id) {
            return Err(rejected());
        }
        if msg_state
            .blocks
            .values()
            .any(|block| block.open || !block.matched_final)
        {
            return Err(rejected());
        }
    }
    Ok(())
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

pub(super) fn validate_result_envelope(
    value: &Value,
    expected_model: &str,
    session_id: &mut Option<String>,
) -> Result<(), ProviderError> {
    let map = value.as_object().ok_or_else(rejected)?;
    bind_or_check_session_id(session_id, value, false)?;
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
    if let Some(stats) = map.get("subagent_stats").filter(|v| !v.is_null()) {
        let stats_map = stats
            .as_object()
            .ok_or_else(|| classified(Failure::ProtocolBackgroundActivity))?;
        for zero_field in [
            "spawned",
            "started_in_background",
            "spawned_by_subagents",
            "completed",
            "failed",
        ] {
            if stats_map
                .get(zero_field)
                .is_some_and(|v| v.as_u64() != Some(0))
            {
                return Err(classified(Failure::ProtocolBackgroundActivity));
            }
        }
        if let Some(by_type) = stats_map.get("by_type").filter(|v| !v.is_null())
            && !by_type.as_object().is_some_and(Map::is_empty)
        {
            return Err(classified(Failure::ProtocolBackgroundActivity));
        }
    }
    for zero_field in ["queued_turn_count", "result_index", "safety_stops"] {
        if let Some(val) = map.get(zero_field).filter(|v| !v.is_null())
            && val.as_u64() != Some(0)
        {
            return Err(classified(Failure::ProtocolResponse));
        }
    }
    if let Some(since_last) = map
        .get("model_usage_since_last_result")
        .filter(|v| !v.is_null())
    {
        let obj = since_last
            .as_object()
            .ok_or_else(|| classified(Failure::ProtocolResponse))?;
        if obj.keys().any(|key| key != expected_model) {
            return Err(classified(Failure::ProtocolModelMismatch));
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
        ("success", false) => {
            if map.get("api_error").is_some_and(|v| !v.is_null())
                || map.get("api_error_status").is_some_and(|v| !v.is_null())
            {
                return Err(ProviderError::Rejected);
            }
            Ok(())
        }
        ("error_max_turns" | "error_max_budget_usd", _) => Err(classified(Failure::ExecutionLimit)),
        ("error_during_execution", _) | ("success", true) => Err(ProviderError::Rejected),
        ("error_max_structured_output_retries", _) => Err(classified(Failure::ProtocolResponse)),
        _ => Err(classified(Failure::ProtocolResponse)),
    }
}
