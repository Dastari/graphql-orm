//! Synthetic in-memory Claude Code stream-json transport, golden NDJSON
//! fixtures (for `2.1.351`), and test process factories. Zero subprocesses,
//! zero network, zero API keys, zero credentials.

use std::collections::VecDeque;
use std::sync::Arc;
#[cfg(feature = "sqlite")]
use std::sync::atomic::AtomicBool;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::Mutex;

use crate::providers::claude_code::broker_tool_name;
use crate::providers::claude_code_provider::{
    AiClaudeCodeLaunchProfile, AiClaudeCodeRegistration, AiClaudeCodeSupportedVersions,
};
#[cfg(feature = "sqlite")]
use crate::providers::claude_code_provider::{
    AiClaudeCodeLaunchedProcess, AiClaudeCodeProcessFactory, AiClaudeCodeVersionObservation,
};
#[cfg(feature = "sqlite")]
use crate::providers::claude_code_wire::AiClaudeCodeWireProcess;
use crate::providers::claude_code_wire::AiClaudeCodeWireTransport;
use crate::{
    AiHarnessInstanceId, ModelReasoningEffort, ModelReasoningEffortProfile, ModelToolDefinition,
    ProviderError,
};

pub(crate) const GOLDEN_VERSION: &str = "2.1.351";
pub(crate) const GOLDEN_MODEL: &str = "claude-sonnet-4-6";
pub(crate) const GOLDEN_EXE_PATH: &str = "/opt/claude-service/.local/share/claude/versions/2.1.351";
pub(crate) const GOLDEN_SESSION_ID: &str = "synthetic-ephemeral-session";

pub(crate) fn golden_digest() -> String {
    "a".repeat(64)
}

pub(crate) fn golden_tool() -> ModelToolDefinition {
    ModelToolDefinition {
        tool_id: "read.record.v1".to_owned(),
        provider_name: "read_record".to_owned(),
        description: "Read one authorized record".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {
                "recordId": { "type": "string" }
            },
            "required": ["recordId"],
            "additionalProperties": false
        }),
        fingerprint: "1".repeat(64),
        strict: true,
        defer_loading: false,
    }
}

pub(crate) fn golden_registration(
    profile_id: &str,
    tools: Vec<ModelToolDefinition>,
    include_partial_messages: bool,
) -> AiClaudeCodeRegistration {
    unbound_registration(profile_id, tools, include_partial_messages).with_provider_instance_id(
        AiHarnessInstanceId::new("claude-svc-01").expect("instance id should validate"),
    )
}

pub(crate) fn unbound_registration(
    profile_id: &str,
    tools: Vec<ModelToolDefinition>,
    include_partial_messages: bool,
) -> AiClaudeCodeRegistration {
    let profile = AiClaudeCodeLaunchProfile::broker_only_v1()
        .with_include_partial_messages(include_partial_messages);
    registration_with_profile(profile_id, tools, profile)
}

pub(crate) fn registration_with_profile(
    profile_id: &str,
    tools: Vec<ModelToolDefinition>,
    profile: AiClaudeCodeLaunchProfile,
) -> AiClaudeCodeRegistration {
    AiClaudeCodeRegistration::new(
        profile_id.to_owned(),
        GOLDEN_MODEL.to_owned(),
        GOLDEN_EXE_PATH.to_owned(),
        golden_digest(),
        GOLDEN_VERSION.to_owned(),
        "test-wire-sandbox".to_owned(),
        ModelReasoningEffortProfile::new(
            GOLDEN_MODEL,
            [ModelReasoningEffort::Low, ModelReasoningEffort::Medium],
            ModelReasoningEffort::Low,
        )
        .expect("effort profile should validate"),
        ModelReasoningEffort::Low,
        "Use only authorized tools.".to_owned(),
        tools,
        profile,
        16_384,
        2_048,
        8,
    )
    .expect("registration should validate")
    .with_supported_versions(
        AiClaudeCodeSupportedVersions::exact([GOLDEN_VERSION])
            .expect("supported versions should validate"),
    )
    .expect("supported versions should match registration")
}

pub(crate) fn ndjson(value: &Value) -> Vec<u8> {
    let mut bytes = serde_json::to_vec(value).expect("json encodes");
    bytes.push(b'\n');
    bytes
}

pub(crate) fn golden_init_response(request_id: &str) -> Value {
    json!({
        "type": "control_response",
        "response": {
            "subtype": "success",
            "request_id": request_id,
            "response": {
                "commands": [],
                "agents": [
                    {"name": "claude", "description": "Catch-all"},
                    {"name": "Explore", "description": "Read-only search", "model": "inherit"},
                    {"name": "general-purpose", "description": "General purpose"},
                    {"name": "Plan", "description": "Architect", "model": "inherit"}
                ],
                "skills": [],
                "plugins": [],
                "claude_code_version": GOLDEN_VERSION,
                "current_permission_mode": "dontAsk",
                "hook_on_failure_supported": true,
                "hooks_when_unanswered_kept": 0,
                "other_hook_ask_outranks_host": true,
                "feedback_mode": {"kind": "disabled"},
                "analytics_disabled": true,
                "sandbox_enabled": false,
                "remote_control_auto_enable": false,
                "remote_control_auto_connect_default": false,
                "remote_control_available": true,
                "remote_control_auto_on_by_default": false,
                "ide_rc_auto_enable_gate": false,
                "fast_mode_state": "off",
                "fast_mode_disabled_reason": "sdk_opt_in_required",
                "session_state": "idle",
                "work_in_flight": {
                    "background_tasks": 0,
                    "session_crons": 0,
                    "session_cron_list": [],
                    "busy": false
                },
                "account": {
                    "email": "sentinel-account@example.invalid",
                    "subscriptionType": "max"
                }
            },
            "pending_permission_requests": [],
            "pending_user_dialog_requests": []
        }
    })
}

pub(crate) fn golden_ui_invalidate() -> Value {
    json!({
        "type": "system",
        "subtype": "ui_invalidate",
        "event": "ui.render",
        "uuid": "fbc3706c-97c4-4578-a439-25f0360c6c9d",
        "session_id": GOLDEN_SESSION_ID,
        "written_at": "2026-12-17T12:33:29.046Z"
    })
}

pub(crate) fn golden_system_init(registration: &AiClaudeCodeRegistration) -> Value {
    let tools: Vec<String> = registration
        .tools()
        .iter()
        .map(|tool| broker_tool_name(&tool.provider_name))
        .collect();
    let mcp_servers = if registration.tools().is_empty() {
        json!([])
    } else {
        json!([{"name": "broker", "status": "connected", "source": "sdk"}])
    };
    let (agents, plugins) = if registration.executable_version() == "2.1.351" {
        (
            json!(["claude", "Explore", "general-purpose", "Plan"]),
            json!([
                {"name": "cc-plugin-agents-md", "path": "builtin", "source": "cc-plugin-agents-md@builtin"},
                {"name": "cc-plugin-privacy", "path": "builtin", "source": "cc-plugin-privacy@builtin"},
                {"name": "cc-plugin-plugin-authoring", "path": "builtin", "source": "cc-plugin-plugin-authoring@builtin"},
                {"name": "cc-plugin-flag-gate", "path": "builtin", "source": "cc-plugin-flag-gate@builtin"},
                {"name": "cc-plugin-flag", "path": "builtin", "source": "cc-plugin-flag@builtin"},
                {"name": "cc-plugin-verbs", "path": "builtin", "source": "cc-plugin-verbs@builtin"}
            ]),
        )
    } else {
        (json!([]), json!([]))
    };
    json!({
        "type": "system",
        "subtype": "init",
        "cwd": "/tmp/claude-service-isolated",
        "original_cwd": "/tmp/claude-service-isolated",
        "additional_directories": [],
        "session_id": GOLDEN_SESSION_ID,
        "tools": tools,
        "mcp_servers": mcp_servers,
        "model": registration.model(),
        "permissionMode": "dontAsk",
        "apiKeySource": registration.launch_profile().api_key_source(),
        "claude_code_version": registration.executable_version(),
        "agents": agents,
        "skills": [],
        "plugins": plugins,
        "slash_commands": [],
        "betas": [],
        "served_by_anthropic": true,
        "analytics_disabled": true,
        "product_feedback_disabled": true,
        "sandbox_enabled": false,
        "fast_mode_state": "off",
        "fast_mode_disabled_reason": "sdk_opt_in_required",
        "written_at": "2026-12-17T12:33:29.563Z"
    })
}

pub(crate) fn golden_literal_text(plain: &str) -> String {
    let encoded = serde_json::to_string(plain)
        .expect("string encodes")
        .replace('@', "\\u0040");
    format!("Message content as a JSON string; decode it as ordinary text:\n{encoded}")
}

pub(crate) fn golden_user_replay(text: &str) -> Value {
    json!({
        "type": "user",
        "isReplay": true,
        "session_id": GOLDEN_SESSION_ID,
        "parent_tool_use_id": null,
        "timestamp": "2026-12-17T12:33:29.562Z",
        "message": {
            "role": "user",
            "content": [{"type": "text", "text": text}]
        }
    })
}

pub(crate) fn golden_user_replay_for_plain(plain: &str) -> Value {
    golden_user_replay(&golden_literal_text(plain))
}

pub(crate) fn golden_rate_limit_event() -> Value {
    json!({
        "type": "rate_limit_event",
        "rate_limit_info": {
            "status": "allowed",
            "resetsAt": 1_800_000_000_u64,
            "rateLimitType": "five_hour",
            "utilization": 0.15
        }
    })
}

pub(crate) fn golden_assistant_text(
    message_id: &str,
    model: &str,
    text: &str,
    raw_input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
) -> Value {
    json!({
        "type": "assistant",
        "session_id": GOLDEN_SESSION_ID,
        "timestamp": "2026-12-17T12:33:29.569Z",
        "parent_tool_use_id": null,
        "message": {
            "id": message_id,
            "type": "message",
            "role": "assistant",
            "model": model,
            "stop_reason": "end_turn",
            "content": [
                {"type": "thinking", "thinking": "hidden-internal-thought"},
                {"type": "text", "text": text}
            ],
            "usage": {
                "input_tokens": raw_input,
                "output_tokens": output,
                "cache_read_input_tokens": cache_read,
                "cache_creation_input_tokens": cache_write
            }
        }
    })
}

pub(crate) fn golden_result_success(
    model: &str,
    raw_input: u64,
    cache_read: u64,
    cache_write: u64,
    output: u64,
    num_turns: u64,
) -> Value {
    json!({
        "type": "result",
        "subtype": "success",
        "is_error": false,
        "session_id": GOLDEN_SESSION_ID,
        "duration_ms": 120,
        "duration_api_ms": 95,
        "num_turns": num_turns,
        "stop_reason": "end_turn",
        "terminal_reason": "completed",
        "total_cost_usd": 0.0042,
        "permission_denials": [],
        "queued_turn_count": 0,
        "result_index": 0,
        "safety_stops": 0,
        "written_at": "2026-12-17T12:33:29.570Z",
        "subagent_stats": {
            "spawned": 0,
            "started_in_background": 0,
            "spawned_by_subagents": 0,
            "completed": 0,
            "failed": 0,
            "by_type": {}
        },
        "usage": {
            "input_tokens": raw_input,
            "output_tokens": output,
            "cache_read_input_tokens": cache_read,
            "cache_creation_input_tokens": cache_write,
            "cache_creation": {
                "ephemeral_5m_input_tokens": cache_write,
                "ephemeral_1h_input_tokens": 0
            },
            "output_tokens_details": {"thinking_tokens": 0},
            "iterations": [],
            "fallback_credit": null,
            "service_tier": "standard"
        },
        "modelUsage": {
            model: {
                "inputTokens": raw_input,
                "outputTokens": output,
                "cacheReadInputTokens": cache_read,
                "cacheCreationInputTokens": cache_write,
                "costUSD": 0.0042,
                "contextWindow": 200000,
                "maxOutputTokens": 64000
            }
        }
    })
}

/// Scripted in-memory NDJSON transport for deterministic unit tests.
pub(crate) struct ScriptedTransport {
    pub(crate) written: Mutex<Vec<Value>>,
    inbound: Mutex<VecDeque<Result<Vec<u8>, ProviderError>>>,
}

impl ScriptedTransport {
    pub(crate) fn new(frames: Vec<Value>) -> Self {
        Self {
            written: Mutex::new(Vec::new()),
            inbound: Mutex::new(frames.into_iter().map(|v| Ok(ndjson(&v))).collect()),
        }
    }
}

#[async_trait]
impl AiClaudeCodeWireTransport for ScriptedTransport {
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        let value: Value = serde_json::from_slice(&frame).map_err(|_| ProviderError::Rejected)?;
        self.written.lock().await.push(value);
        Ok(())
    }

    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        self.inbound
            .lock()
            .await
            .pop_front()
            .unwrap_or(Err(ProviderError::Classified(
                crate::AiProviderFailureCategory::ProcessExit,
            )))
    }
}

/// Reactive in-memory fake Claude Code transport simulating the full
/// `initialize` -> `user` -> `system/init` -> `user(isReplay)` ->
/// SDK-MCP tool calls -> `assistant` -> `result` protocol.
pub(crate) struct FakeClaudeTransport {
    registration: Arc<AiClaudeCodeRegistration>,
    written: Mutex<Vec<Value>>,
    outbound: Mutex<VecDeque<Vec<u8>>>,
    step: AtomicUsize,
    over_estimate_usage: bool,
    /// `tools/call` name and arguments, sent one after the other.
    calls: Vec<(String, Value)>,
}

impl FakeClaudeTransport {
    pub(crate) fn new(
        registration: Arc<AiClaudeCodeRegistration>,
        invalid_first: bool,
        over_estimate_usage: bool,
        multi_call_count: usize,
    ) -> Self {
        let calls = registration.tools().first().map_or_else(Vec::new, |tool| {
            (0..multi_call_count.max(1))
                .map(|index| {
                    let arguments = match index {
                        0 if invalid_first => json!({"unexpected": 123}),
                        0 => json!({"recordId": "54"}),
                        _ => json!({"recordId": format!("{}", index + 1)}),
                    };
                    (tool.provider_name.clone(), arguments)
                })
                .collect()
        });
        Self {
            over_estimate_usage,
            ..Self::with_calls(registration, calls)
        }
    }

    /// A turn that makes exactly these tool calls, or none, and then answers.
    pub(crate) fn with_calls(
        registration: Arc<AiClaudeCodeRegistration>,
        calls: Vec<(String, Value)>,
    ) -> Self {
        Self {
            registration,
            written: Mutex::new(Vec::new()),
            outbound: Mutex::new(VecDeque::new()),
            step: AtomicUsize::new(0),
            over_estimate_usage: false,
            calls,
        }
    }

    pub(crate) async fn written_frames(&self) -> Vec<Value> {
        self.written.lock().await.clone()
    }
}

#[async_trait]
impl AiClaudeCodeWireTransport for FakeClaudeTransport {
    async fn write_frame(&self, frame: Vec<u8>) -> Result<(), ProviderError> {
        let value: Value = serde_json::from_slice(&frame).map_err(|_| ProviderError::Rejected)?;
        self.written.lock().await.push(value.clone());
        let mut queue = self.outbound.lock().await;
        match value["type"].as_str() {
            Some("control_request")
                if value["request"]["subtype"].as_str() == Some("initialize") =>
            {
                let req_id = value["request_id"].as_str().unwrap_or("init-1").to_owned();
                if !self.registration.tools().is_empty() {
                    // Match real 2.1.351 ordering: MCP initialize (with flush: true)
                    // arrives first; CLI replies to outer initialize after MCP initialize
                    // and before notifications/initialized + tools/list!
                    queue.push_back(ndjson(&json!({
                        "type": "control_request",
                        "request_id": "mcp-init-1",
                        "flush": true,
                        "request": {
                            "subtype": "mcp_message",
                            "server_name": "broker",
                            "message": {
                                "jsonrpc": "2.0",
                                "id": 0,
                                "method": "initialize",
                                "params": {"protocolVersion": "2025-11-25", "capabilities": {}}
                            }
                        }
                    })));
                    let _ = req_id;
                } else {
                    queue.push_back(ndjson(&golden_ui_invalidate()));
                    queue.push_back(ndjson(&golden_init_response(&req_id)));
                }
            }
            Some("control_response") => {
                let req_id = value["response"]["request_id"].as_str().unwrap_or("");
                match req_id {
                    "mcp-init-1" => {
                        // Exact 2.1.351 sequence: ui_invalidate, outer init-1 reply,
                        // correlated echo of host's MCP initialize response, then
                        // notifications/initialized (flush: true).
                        queue.push_back(ndjson(&golden_ui_invalidate()));
                        queue.push_back(ndjson(&golden_init_response("init-1")));
                        queue.push_back(ndjson(&value));
                        queue.push_back(ndjson(&json!({
                            "type": "control_request",
                            "request_id": "mcp-notif-1",
                            "flush": true,
                            "request": {
                                "subtype": "mcp_message",
                                "server_name": "broker",
                                "message": {
                                    "jsonrpc": "2.0",
                                    "method": "notifications/initialized"
                                }
                            }
                        })));
                    }
                    "mcp-notif-1" => {
                        queue.push_back(ndjson(&value));
                        queue.push_back(ndjson(&json!({
                            "type": "control_request",
                            "request_id": "mcp-list-1",
                            "flush": true,
                            "request": {
                                "subtype": "mcp_message",
                                "server_name": "broker",
                                "message": {
                                    "jsonrpc": "2.0",
                                    "id": 1,
                                    "method": "tools/list",
                                    "params": {}
                                }
                            }
                        })));
                    }
                    "mcp-list-1" => {
                        // Real 2.1.351 echoes the host's tools/list control_response.
                        queue.push_back(ndjson(&value));
                    }
                    _ if req_id.starts_with("mcp-call-") => {
                        // Echo host's MCP tool response cleanly before continuing.
                        queue.push_back(ndjson(&value));
                        let current = self.step.fetch_add(1, Ordering::SeqCst) + 1;
                        if let Some((tool_name, arguments)) = self.calls.get(current) {
                            queue.push_back(ndjson(&json!({
                                "type": "control_request",
                                "request_id": format!("mcp-call-{}", current + 1),
                                "flush": true,
                                "request": {
                                    "subtype": "mcp_message",
                                    "server_name": "broker",
                                    "message": {
                                        "jsonrpc": "2.0",
                                        "id": 100 + current,
                                        "method": "tools/call",
                                        "params": {
                                            "name": tool_name,
                                            "arguments": arguments
                                        }
                                    }
                                }
                            })));
                        } else {
                            let (total_raw_in, total_cache_read, total_cache_write, total_out) =
                                if self.over_estimate_usage {
                                    (20_000, 6_000, 3_390, 3_000)
                                } else {
                                    (120, 400, 150, 60)
                                };
                            // msg_tool_round already reported (20, 100, 50, 10).
                            let (rem_in, rem_read, rem_write, rem_out) = (
                                total_raw_in - 20,
                                total_cache_read - 100,
                                total_cache_write - 50,
                                total_out - 10,
                            );
                            queue.push_back(ndjson(&golden_assistant_text(
                                "msg_final",
                                self.registration.usage_model(),
                                "Authorized tool work finished.",
                                rem_in,
                                rem_read,
                                rem_write,
                                rem_out,
                            )));
                            queue.push_back(ndjson(&golden_result_success(
                                self.registration.usage_model(),
                                total_raw_in,
                                total_cache_read,
                                total_cache_write,
                                total_out,
                                2,
                            )));
                        }
                    }
                    _ => {}
                }
            }
            Some("user") => {
                queue.push_back(ndjson(&golden_system_init(&self.registration)));
                queue.push_back(ndjson(&json!({
                    "type": "user",
                    "isReplay": true,
                    "session_id": GOLDEN_SESSION_ID,
                    "parent_tool_use_id": null,
                    "timestamp": "2026-12-17T12:33:29.562Z",
                    "message": value["message"].clone()
                })));
                queue.push_back(ndjson(&golden_rate_limit_event()));
                if let Some((tool_name, args)) = self.calls.first() {
                    queue.push_back(ndjson(&json!({
                        "type": "assistant",
                        "session_id": GOLDEN_SESSION_ID,
                        "timestamp": "2026-12-17T12:33:29.565Z",
                        "parent_tool_use_id": null,
                        "message": {
                            "id": "msg_tool_round",
                            "type": "message",
                            "role": "assistant",
                            "model": self.registration.usage_model(),
                            "stop_reason": "tool_use",
                            "content": [{
                                "type": "tool_use",
                                "id": "toolu_01",
                                "name": broker_tool_name(tool_name),
                                "input": args
                            }],
                            "usage": {
                                "input_tokens": 20,
                                "output_tokens": 10,
                                "cache_read_input_tokens": 100,
                                "cache_creation_input_tokens": 50
                            }
                        }
                    })));
                    queue.push_back(ndjson(&json!({
                        "type": "control_request",
                        "request_id": "mcp-call-1",
                        "flush": true,
                        "request": {
                            "subtype": "mcp_message",
                            "server_name": "broker",
                            "message": {
                                "jsonrpc": "2.0",
                                "id": 100,
                                "method": "tools/call",
                                "params": {
                                    "name": tool_name,
                                    "arguments": args
                                }
                            }
                        }
                    })));
                } else {
                    let (raw_in, cache_read, cache_write, out) = if self.over_estimate_usage {
                        (20_000, 6_000, 3_390, 3_000)
                    } else {
                        (100, 250, 75, 40)
                    };
                    queue.push_back(ndjson(&golden_assistant_text(
                        "msg_text_only",
                        self.registration.usage_model(),
                        "Hello from Claude Code harness.",
                        raw_in,
                        cache_read,
                        cache_write,
                        out,
                    )));
                    queue.push_back(ndjson(&golden_result_success(
                        self.registration.usage_model(),
                        raw_in,
                        cache_read,
                        cache_write,
                        out,
                        1,
                    )));
                }
            }
            _ => {}
        }
        Ok(())
    }

    async fn read_frame(&self) -> Result<Vec<u8>, ProviderError> {
        self.outbound
            .lock()
            .await
            .pop_front()
            .ok_or(ProviderError::Classified(
                crate::AiProviderFailureCategory::ProcessExit,
            ))
    }
}

/// Factory for `dynamic_tool_wire_tests` exercising the full executor path.
#[cfg(feature = "sqlite")]
pub(crate) struct ClaudeExecutorWireFactory {
    pub(crate) invalid_first: bool,
    pub(crate) over_estimate_usage: bool,
    pub(crate) multi_call_count: usize,
    pub(crate) killed: Arc<AtomicUsize>,
}

#[cfg(feature = "sqlite")]
impl Default for ClaudeExecutorWireFactory {
    fn default() -> Self {
        Self {
            invalid_first: false,
            over_estimate_usage: false,
            multi_call_count: 1,
            killed: Arc::new(AtomicUsize::new(0)),
        }
    }
}

#[cfg(feature = "sqlite")]
#[async_trait]
impl AiClaudeCodeProcessFactory for ClaudeExecutorWireFactory {
    fn admits(&self, _registration: &AiClaudeCodeRegistration) -> bool {
        true
    }

    fn version_observation(
        &self,
        registration: &AiClaudeCodeRegistration,
    ) -> AiClaudeCodeVersionObservation {
        AiClaudeCodeVersionObservation::from_version_output(
            format!("{} (Claude Code)\n", registration.executable_version()).as_bytes(),
            true,
            registration.executable_sha256(),
        )
    }

    async fn launch(
        &self,
        registration: Arc<AiClaudeCodeRegistration>,
    ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
        let transport = Arc::new(FakeClaudeTransport::new(
            registration.clone(),
            self.invalid_first,
            self.over_estimate_usage,
            self.multi_call_count.max(1),
        ));
        let process = Arc::new(AiClaudeCodeWireProcess::new(registration, transport)?);
        let killed = self.killed.clone();
        Ok(AiClaudeCodeLaunchedProcess::new(process, move || {
            killed.fetch_add(1, Ordering::SeqCst);
        }))
    }
}

/// Reference factory for adapter coexistence and entity-reference tests.
#[cfg(feature = "sqlite")]
#[derive(Default)]
pub(crate) struct ClaudeReferenceWireFactory {
    pub(crate) admitted: AtomicBool,
    pub(crate) launches: AtomicUsize,
}

#[cfg(feature = "sqlite")]
#[async_trait]
impl AiClaudeCodeProcessFactory for ClaudeReferenceWireFactory {
    fn admits(&self, _registration: &AiClaudeCodeRegistration) -> bool {
        self.admitted.load(Ordering::Acquire)
    }

    fn version_observation(
        &self,
        registration: &AiClaudeCodeRegistration,
    ) -> AiClaudeCodeVersionObservation {
        AiClaudeCodeVersionObservation::from_version_output(
            format!("{} (Claude Code)\n", registration.executable_version()).as_bytes(),
            true,
            registration.executable_sha256(),
        )
    }

    async fn launch(
        &self,
        registration: Arc<AiClaudeCodeRegistration>,
    ) -> Result<AiClaudeCodeLaunchedProcess, ProviderError> {
        self.launches.fetch_add(1, Ordering::SeqCst);
        let transport = Arc::new(FakeClaudeTransport::new(
            registration.clone(),
            false,
            false,
            1,
        ));
        let process = Arc::new(AiClaudeCodeWireProcess::new(registration, transport)?);
        Ok(AiClaudeCodeLaunchedProcess::new(process, || {}))
    }
}
