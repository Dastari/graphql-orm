//! Sealed Antigravity ACP protocol profile, single-prompt wire session actor,
//! strict 3-tier notification handling, and fenced termination.

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::Mutex;

use super::broker::{
    AntigravityBrokerInbound, AntigravityFixedBroker, BROKER_MAX_FRAME_BYTES,
    BROKER_MAX_TOTAL_BYTES,
};
use super::launch::{AntigravityKillHandle, LaunchedAntigravityProcess};
use super::registration::{AiAntigravityAcpRegistration, AiAntigravityAcpReleaseManifestEntry};
use super::usage::{AiAntigravityAcpUsage, AntigravityUsageTracker};
use crate::providers::acp::profile::{
    AcpHarnessProfile, sealed, send_initialize_request, send_session_cancel,
};
use crate::providers::acp::{
    ACP_MAX_FRAME_BYTES, AcpWireCounters, AcpWireTransport, FencedTransport, classified,
    classify_protocol, encode_literal_prompt, is_valid_acp_id, rejected, send_json_frame,
};
use crate::providers::harness_tolerance::{
    MAXIMUM_UNKNOWN_NOTIFICATIONS, tolerates_unknown_fields, tolerates_unknown_notification,
};
use crate::{
    AiNativeToolControlKind, AiProviderFailureCategory as Failure, ModelInputBlock, ModelRequest,
    ProviderDynamicToolResponder, ProviderError, ProviderEvent, ProviderEventStream,
};

/// Single-use prompt input carrying unavailable-marker text plus optional
/// freshly resolved entity-reference payloads bounded by a write deadline.
///
/// Intentionally neither `Clone` nor `Serialize`; `Debug` prints only a block
/// count so resolved reference content never enters logs.
pub(crate) struct AntigravityPromptInput {
    blocks: Vec<(String, Option<String>)>,
    write_deadline: Option<std::time::Instant>,
}

impl std::fmt::Debug for AntigravityPromptInput {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AntigravityPromptInput")
            .field("blocks", &self.blocks.len())
            .finish_non_exhaustive()
    }
}

impl AntigravityPromptInput {
    pub(crate) fn from_parts(
        request: ModelRequest,
        references: &crate::ModelDispatchReferences,
        delivery: Option<Duration>,
    ) -> Self {
        let write_deadline =
            delivery.and_then(|maximum_age| references.write_deadline(maximum_age));
        let blocks = request
            .input
            .into_iter()
            .map(|block| match block {
                ModelInputBlock::Text { text } => (text, None),
                ModelInputBlock::Json { value } => {
                    let wire = references.wire_json(&value);
                    let resolved = (write_deadline.is_some() && !std::ptr::eq(wire, &value))
                        .then(|| wire.to_string());
                    (value.to_string(), resolved)
                }
                _ => unreachable!("validated text/json input only"),
            })
            .collect();
        Self {
            blocks,
            write_deadline,
        }
    }

    #[cfg(test)]
    pub(crate) fn for_test(
        blocks: Vec<(String, Option<String>)>,
        write_deadline: Option<std::time::Instant>,
    ) -> Self {
        Self {
            blocks,
            write_deadline,
        }
    }

    pub(crate) fn unavailable_text(&self) -> Vec<String> {
        self.blocks.iter().map(|(text, _)| text.clone()).collect()
    }

    pub(crate) fn into_wire_text(
        self,
        fits: impl FnOnce(&[String]) -> bool,
    ) -> (Vec<String>, Option<std::time::Instant>) {
        let deadline = self
            .write_deadline
            .filter(|deadline| std::time::Instant::now() < *deadline)
            .filter(|_| self.blocks.iter().any(|(_, resolved)| resolved.is_some()));
        let Some(deadline) = deadline else {
            return (
                self.blocks.into_iter().map(|(text, _)| text).collect(),
                None,
            );
        };
        let (unavailable, wire): (Vec<String>, Vec<String>) = self
            .blocks
            .into_iter()
            .map(|(text, resolved)| match resolved {
                Some(resolved) => (text, resolved),
                None => (text.clone(), text),
            })
            .unzip();
        if fits(&wire) {
            (wire, Some(deadline))
        } else {
            (unavailable, None)
        }
    }
}

/// Sealed Antigravity ACP harness profile pinned to one reviewed release
/// manifest and frozen registration.
pub(crate) struct AntigravityAcpProfile {
    pinned_protocol_versions: &'static [u64],
    model: String,
    bootstrap: String,
    channel_id: String,
}

impl sealed::Sealed for AntigravityAcpProfile {}

impl AntigravityAcpProfile {
    pub(crate) fn new(
        registration: &AiAntigravityAcpRegistration,
        manifest: &AiAntigravityAcpReleaseManifestEntry,
        channel_id: String,
    ) -> Result<Self, ProviderError> {
        let pinned_protocol_versions: &'static [u64] = match manifest.acp_protocol_version {
            1 => &[1],
            _ => return Err(ProviderError::Unsupported),
        };
        Ok(Self {
            pinned_protocol_versions,
            model: registration.model().to_owned(),
            bootstrap: registration.bootstrap().to_owned(),
            channel_id,
        })
    }
}

impl AcpHarnessProfile for AntigravityAcpProfile {
    fn supported_protocol_versions(&self) -> &'static [u64] {
        self.pinned_protocol_versions
    }

    fn validate_initialize(&self, response: &Value) -> Result<(), ProviderError> {
        let Some(obj) = response.as_object() else {
            return Err(ProviderError::Unsupported);
        };
        if !tolerates_unknown_fields(
            obj,
            &[
                "protocolVersion",
                "agentCapabilities",
                "agentInfo",
                "authMethods",
                "_meta",
            ],
        ) {
            return Err(rejected());
        }
        // Exact protocol version match (no optimistic downgrade).
        let Some(version) = obj.get("protocolVersion").and_then(Value::as_u64) else {
            return Err(ProviderError::Unsupported);
        };
        if !self.pinned_protocol_versions.contains(&version) {
            return Err(ProviderError::Unsupported);
        }

        // Verify native `oauth-personal` ONLY: must be advertised and must not
        // contain credential/callback/token/URL relay fields or ambiguous fallback.
        let Some(auth_methods) = obj.get("authMethods").and_then(Value::as_array) else {
            return Err(ProviderError::Unsupported);
        };
        let mut saw_oauth_personal = false;
        for method in auth_methods {
            let Some(m) = method.as_object() else {
                return Err(rejected());
            };
            if !tolerates_unknown_fields(m, &["id", "name", "description"]) {
                return Err(rejected());
            }
            if m.get("id").and_then(Value::as_str) == Some("oauth-personal") {
                saw_oauth_personal = true;
            }
        }
        if !saw_oauth_personal {
            return Err(ProviderError::Unsupported);
        }

        // Require explicit BrokerOnly native isolation attestation BEFORE session creation.
        let Some(caps) = obj.get("agentCapabilities").and_then(Value::as_object) else {
            return Err(ProviderError::Unsupported);
        };
        if !tolerates_unknown_fields(
            caps,
            &[
                "loadSession",
                "promptCapabilities",
                "mcpCapabilities",
                "isolation",
                "sessionClose",
            ],
        ) {
            return Err(rejected());
        }
        let Some(isolation) = caps.get("isolation").and_then(Value::as_object) else {
            return Err(ProviderError::Unsupported);
        };
        let required_flags = [
            "nativeToolsDisabled",
            "ambientMcpDisabled",
            "hooksDisabled",
            "pluginsDisabled",
            "skillsDisabled",
            "subagentsDisabled",
            "backgroundWorkDisabled",
        ];
        if !tolerates_unknown_fields(
            isolation,
            &[
                "nativeToolsDisabled",
                "ambientMcpDisabled",
                "hooksDisabled",
                "pluginsDisabled",
                "skillsDisabled",
                "subagentsDisabled",
                "backgroundWorkDisabled",
                "brokerChannel",
            ],
        ) {
            return Err(rejected());
        }
        if required_flags
            .iter()
            .any(|flag| isolation.get(*flag) != Some(&Value::Bool(true)))
            || isolation.get("brokerChannel").and_then(Value::as_str) != Some("acp_mcp_v1")
        {
            return Err(ProviderError::Unsupported);
        }

        // Refuse any credential/token/callback metadata in `_meta`.
        if let Some(meta) = obj.get("_meta") {
            let Some(meta_obj) = meta.as_object() else {
                return Err(rejected());
            };
            if !tolerates_unknown_fields(meta_obj, &[]) {
                return Err(rejected());
            }
        }
        Ok(())
    }

    fn authenticate_params(&self) -> Value {
        json!({
            "methodId": "oauth-personal"
        })
    }

    fn validate_authenticate(&self, response: &Value) -> Result<(), ProviderError> {
        let Some(obj) = response.as_object() else {
            return Err(rejected());
        };
        if obj.get("authenticated") != Some(&Value::Bool(true))
            || obj.get("methodId").and_then(Value::as_str) != Some("oauth-personal")
            || !tolerates_unknown_fields(obj, &["authenticated", "methodId"])
        {
            return Err(ProviderError::Rejected);
        }
        Ok(())
    }

    fn session_new_params(&self, cwd: &str) -> Value {
        json!({
            "cwd": cwd,
            "model": self.model,
            "isolationMode": "broker_only",
            "mcpServers": [],
            "brokerChannel": {
                "channelId": self.channel_id,
                "mode": "fixed_broker_v1"
            },
            "bootstrapInstructions": self.bootstrap
        })
    }

    fn validate_session_new(&self, response: &Value) -> Result<String, ProviderError> {
        let Some(obj) = response.as_object() else {
            return Err(rejected());
        };
        if !tolerates_unknown_fields(
            obj,
            &["sessionId", "model", "isolationMode", "nativeToolsDisabled"],
        ) {
            return Err(rejected());
        }
        let Some(session_id) = obj.get("sessionId").and_then(Value::as_str) else {
            return Err(rejected());
        };
        if !is_valid_acp_id(session_id) {
            return Err(rejected());
        }
        if obj.get("model").and_then(Value::as_str) != Some(self.model.as_str()) {
            return Err(classified(Failure::ProtocolModelMismatch));
        }
        if obj.get("isolationMode").and_then(Value::as_str) != Some("broker_only")
            || obj.get("nativeToolsDisabled") != Some(&Value::Bool(true))
        {
            return Err(ProviderError::Unsupported);
        }
        Ok(session_id.to_owned())
    }
}

struct WireState {
    counters: AcpWireCounters,
    broker: AntigravityFixedBroker,
    usage_tracker: AntigravityUsageTracker,
    initialized: bool,
    prompted: bool,
    supports_close: bool,
    seen_tool_calls: BTreeSet<String>,
    unknown_notifications: u16,
    dropped_informational_count: u32,
}

/// Validated per-run ACP profile, Fixed Broker codec, and usage tracker built
/// **before** launching a child process so post-launch attachment is infallible.
pub(in crate::providers) struct PreparedAntigravitySession {
    registration: Arc<AiAntigravityAcpRegistration>,
    profile: Arc<AntigravityAcpProfile>,
    broker: AntigravityFixedBroker,
    usage_tracker: AntigravityUsageTracker,
    cwd: String,
    response_id: String,
}

impl PreparedAntigravitySession {
    pub(in crate::providers) fn prepare(
        registration: Arc<AiAntigravityAcpRegistration>,
        manifest: &AiAntigravityAcpReleaseManifestEntry,
    ) -> Result<Self, ProviderError> {
        let cwd = registration
            .empty_cwd()
            .to_str()
            .ok_or(ProviderError::InvalidRequest)?
            .to_owned();
        let channel_id = format!("agy-ch-{}", uuid::Uuid::new_v4().simple());
        let response_id = format!("antigravity-{}", uuid::Uuid::new_v4().simple());
        let profile = Arc::new(AntigravityAcpProfile::new(
            &registration,
            manifest,
            channel_id.clone(),
        )?);
        let broker = AntigravityFixedBroker::new(
            channel_id,
            response_id.clone(),
            registration.tools(),
            registration.maximum_broker_calls(),
            BROKER_MAX_FRAME_BYTES,
            BROKER_MAX_TOTAL_BYTES,
        )?;
        let usage_tracker = AntigravityUsageTracker::new(
            registration.model().to_owned(),
            u64::from(registration.maximum_model_calls()),
        );
        Ok(Self {
            registration,
            profile,
            broker,
            usage_tracker,
            cwd,
            response_id,
        })
    }

    /// Infallibly attaches a launched process to this pre-validated session.
    pub(in crate::providers) fn attach(
        self,
        launched: LaunchedAntigravityProcess,
    ) -> AntigravityWireSession {
        let fence = Arc::new(FencedTransport::new(launched.transport));
        AntigravityWireSession {
            registration: self.registration,
            profile: self.profile,
            fence,
            kill: launched.kill,
            cwd: self.cwd,
            response_id: self.response_id,
            state: Arc::new(Mutex::new(WireState {
                counters: AcpWireCounters::default(),
                broker: self.broker,
                usage_tracker: self.usage_tracker,
                initialized: false,
                prompted: false,
                supports_close: false,
                seen_tool_calls: BTreeSet::new(),
                unknown_notifications: 0,
                dropped_informational_count: 0,
            })),
            session_id: Arc::new(SyncMutex::new(None)),
            prompt_write_started: Arc::new(AtomicBool::new(false)),
            final_usage: Arc::new(SyncMutex::new(None)),
        }
    }
}

/// Active run-scoped Antigravity ACP wire session.
pub(crate) struct AntigravityWireSession {
    registration: Arc<AiAntigravityAcpRegistration>,
    profile: Arc<AntigravityAcpProfile>,
    fence: Arc<FencedTransport>,
    kill: Arc<dyn AntigravityKillHandle>,
    cwd: String,
    response_id: String,
    state: Arc<Mutex<WireState>>,
    session_id: Arc<SyncMutex<Option<String>>>,
    prompt_write_started: Arc<AtomicBool>,
    final_usage: Arc<SyncMutex<Option<AiAntigravityAcpUsage>>>,
}

impl Drop for AntigravityWireSession {
    fn drop(&mut self) {
        self.terminate_sync();
    }
}

impl AntigravityWireSession {
    #[cfg(test)]
    pub(in crate::providers) fn new(
        registration: Arc<AiAntigravityAcpRegistration>,
        manifest: &AiAntigravityAcpReleaseManifestEntry,
        launched: LaunchedAntigravityProcess,
    ) -> Result<Self, ProviderError> {
        match PreparedAntigravitySession::prepare(registration, manifest) {
            Ok(prepared) => Ok(prepared.attach(launched)),
            Err(error) => {
                // Never drop a launched process without synchronously killing it.
                launched.kill.terminate();
                Err(error)
            }
        }
    }

    /// Synchronously terminates the launched process group without requiring a
    /// Tokio runtime. Safe to call repeatedly.
    pub(crate) fn terminate_sync(&self) {
        if !self.kill.is_killed() {
            self.kill.terminate();
        }
    }

    pub(crate) fn kill_handle(&self) -> Arc<dyn AntigravityKillHandle> {
        self.kill.clone()
    }

    /// Classifies possible prompt disclosure only. The run binding is already
    /// consumed when the launcher is invoked, before the wire handshake.
    pub(crate) fn prompt_write_started(&self) -> bool {
        self.prompt_write_started.load(Ordering::Acquire)
    }

    pub(crate) fn take_final_usage(&self) -> Option<AiAntigravityAcpUsage> {
        self.final_usage
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    pub(crate) fn is_killed(&self) -> bool {
        self.kill.is_killed()
    }

    #[cfg(test)]
    pub(crate) fn is_fence_poisoned(&self) -> bool {
        self.fence.is_poisoned()
    }

    #[cfg(test)]
    pub(crate) async fn dropped_informational_count(&self) -> u32 {
        self.state.lock().await.dropped_informational_count
    }

    /// Runs `initialize`, `authenticate` (`oauth-personal`), and `session/new`
    /// (empty private cwd, `BrokerOnly`, fixed broker channel) BEFORE any user
    /// prompt content is disclosed.
    pub(crate) async fn initialize_and_open_session(&self) -> Result<(), ProviderError> {
        let mut state = self.state.lock().await;
        if state.initialized {
            return Ok(());
        }
        let init_id = send_initialize_request(
            self.profile.as_ref(),
            &mut state.counters,
            self.fence.as_ref(),
        )
        .await?;
        let init_result =
            Self::await_rpc_result(self.fence.as_ref(), &mut state, init_id, None).await?;
        self.profile.validate_initialize(&init_result)?;
        state.supports_close = init_result["agentCapabilities"]
            .get("sessionClose")
            .and_then(Value::as_bool)
            .unwrap_or(false);

        let auth_id = state.counters.next_id()?;
        send_json_frame(
            self.fence.as_ref(),
            &json!({
                "jsonrpc": "2.0",
                "id": auth_id,
                "method": "authenticate",
                "params": self.profile.authenticate_params()
            }),
        )
        .await?;
        let auth_result =
            Self::await_rpc_result(self.fence.as_ref(), &mut state, auth_id, None).await?;
        self.profile.validate_authenticate(&auth_result)?;

        let session_req_id = state.counters.next_id()?;
        send_json_frame(
            self.fence.as_ref(),
            &json!({
                "jsonrpc": "2.0",
                "id": session_req_id,
                "method": "session/new",
                "params": self.profile.session_new_params(&self.cwd)
            }),
        )
        .await?;
        let session_result =
            Self::await_rpc_result(self.fence.as_ref(), &mut state, session_req_id, None).await?;
        let session_id = self.profile.validate_session_new(&session_result)?;
        *self.session_id.lock().map_err(|_| rejected())? = Some(session_id);
        state.initialized = true;
        Ok(())
    }

    /// Sends strictly one `session/prompt` frame through the resolved-write
    /// fence and returns the validated normalized [`ProviderEventStream`].
    pub(crate) async fn send_single_prompt(
        &self,
        input: AntigravityPromptInput,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let maximum = self.registration.maximum_input_bytes();
        // Validate marker form before mutating protocol state.
        encode_literal_prompt(input.unavailable_text(), maximum)?;

        let mut state = self.state.clone().lock_owned().await;
        if !state.initialized || state.prompted {
            return Err(rejected());
        }
        let session_id = self
            .session_id
            .lock()
            .map_err(|_| rejected())?
            .clone()
            .ok_or_else(rejected)?;
        let prompt_id = state.counters.next_id()?;

        let encode_frame = |texts: Vec<String>| -> Result<Vec<u8>, ProviderError> {
            let prompt = encode_literal_prompt(texts, maximum)?;
            let mut bytes = serde_json::to_vec(&json!({
                "jsonrpc": "2.0",
                "id": prompt_id,
                "method": "session/prompt",
                "params": {
                    "sessionId": session_id,
                    "prompt": prompt
                }
            }))
            .map_err(|_| rejected())?;
            bytes.push(b'\n');
            if bytes.len() > ACP_MAX_FRAME_BYTES {
                return Err(ProviderError::InvalidRequest);
            }
            Ok(bytes)
        };

        let markers = encode_frame(input.unavailable_text())?;
        let (wire_texts, deadline) =
            input.into_wire_text(|candidate| encode_frame(candidate.to_vec()).is_ok());
        let resolved_frame = deadline.and_then(|dl| Some((encode_frame(wire_texts).ok()?, dl)));

        state.prompted = true;
        self.prompt_write_started.store(true, Ordering::Release);

        let mut written = false;
        if let Some((frame, dl)) = resolved_frame {
            match self.fence.write_resolved_frame(frame, dl).await {
                crate::entity_references::ResolvedWrite::Completed(result) => {
                    result?;
                    written = true;
                }
                crate::entity_references::ResolvedWrite::NotStarted => {}
                crate::entity_references::ResolvedWrite::Abandoned => {
                    // Fence is poisoned: never send cancel/close; kill tree immediately.
                    self.fence.poison();
                    self.kill.terminate();
                    return Err(classified(Failure::Timeout));
                }
            }
        }
        if !written && let Err(err) = self.fence.write_fenced(markers).await {
            self.kill.terminate();
            return Err(err);
        }

        let fence = self.fence.clone();
        let kill = self.kill.clone();
        let registration = self.registration.clone();
        let response_id = self.response_id.clone();
        let final_usage = self.final_usage.clone();

        Ok(Box::pin(async_stream::try_stream! {
            yield ProviderEvent::ResponseStarted {
                response_id: Some(response_id.clone()),
            };
            let mut completed_prompt = false;
            loop {
                let (bytes, value) = state
                    .counters
                    .read_strict_rpc_frame(fence.as_ref())
                    .await?;
                let obj = value.as_object().ok_or_else(rejected)?;
                let has_method = obj.contains_key("method");
                let has_id = obj.contains_key("id");

                if !has_method {
                    // JSON-RPC response.
                    if completed_prompt
                        || obj.get("id").and_then(Value::as_u64) != Some(prompt_id)
                        || obj.contains_key("error")
                    {
                        Err(classified(Failure::ProtocolResponse))?;
                    }
                    let Some(result) = obj.get("result").and_then(Value::as_object) else {
                        Err(classified(Failure::ProtocolResponse))?;
                        unreachable!();
                    };
                    if !tolerates_unknown_fields(result, &["stopReason", "_meta"]) {
                        Err(classified(Failure::ProtocolResponse))?;
                    }
                    if state.broker.has_pending_calls() {
                        Err(classified(Failure::ProtocolToolLifecycle))?;
                    }
                    completed_prompt = true;
                    let stop_reason = result
                        .get("stopReason")
                        .and_then(Value::as_str)
                        .ok_or_else(|| classified(Failure::ProtocolResponse))?;
                    match stop_reason {
                        "cancelled" => {
                            // Cancelled turn: stay uncertain, never emit fabricated usage.
                            Err(ProviderError::Cancelled)?;
                        }
                        "rate_limited" => {
                            // Stop for manual review; never retry or rotate profile.
                            Err(ProviderError::RateLimited)?;
                        }
                        "auth_required" => {
                            Err(ProviderError::Rejected)?;
                        }
                        "end_turn" => {
                            let meta = result
                                .get("_meta")
                                .and_then(Value::as_object)
                                .ok_or_else(|| classified(Failure::UsageIncomplete))?;
                            if !tolerates_unknown_fields(meta, &["usage"]) {
                                Err(classified(Failure::UsageInvalid))?;
                            }
                            let usage_val = meta
                                .get("usage")
                                .ok_or_else(|| classified(Failure::UsageIncomplete))?;
                            let usage = state.usage_tracker.finalize_authoritative(usage_val)?;
                            if let Ok(mut slot) = final_usage.lock() {
                                *slot = Some(usage);
                            }
                            yield ProviderEvent::Usage {
                                input_tokens: usage.input_tokens,
                                output_tokens: usage.output_tokens,
                                cached_input_tokens: usage.cached_input_tokens,
                            };
                            // Best-effort bounded session/close if supported (never claims
                            // erasure of vendor history) before completing.
                            if state.supports_close
                                && !fence.is_poisoned()
                                && let Ok(close_id) = state.counters.next_id()
                            {
                                let _ = tokio::time::timeout(
                                    Duration::from_millis(500),
                                    send_json_frame(
                                        fence.as_ref(),
                                        &json!({
                                            "jsonrpc": "2.0",
                                            "id": close_id,
                                            "method": "session/close",
                                            "params": { "sessionId": session_id }
                                        }),
                                    ),
                                )
                                .await;
                            }
                            yield ProviderEvent::ResponseCompleted {
                                response_id: Some(response_id),
                            };
                            break;
                        }
                        _ => {
                            Err(classified(Failure::ProtocolResponse))?;
                        }
                    }
                } else if has_id {
                    // Server-initiated RPC request: ONLY the per-run Fixed Broker
                    // channel is allowed. All permissions, sampling, fs, terminal,
                    // and unoffered methods are hard-denied.
                    let method = obj
                        .get("method")
                        .and_then(Value::as_str)
                        .ok_or_else(rejected)?;
                    if method != "mcp/broker_call" {
                        kill.terminate();
                        if matches!(
                            method,
                            "session/request_permission"
                                | "sampling/createMessage"
                                | "fs/read_text_file"
                                | "fs/write_text_file"
                                | "terminal/create"
                                | "terminal/output"
                        ) {
                            Err(classified(Failure::ProtocolNativeTool))?;
                        } else {
                            Err(rejected())?;
                        }
                    }
                    let response = match state
                        .broker
                        .accept(&bytes)
                        .map_err(|e| classify_protocol(e, Failure::ProtocolSdk))?
                    {
                        AntigravityBrokerInbound::Response(resp) => resp,
                        AntigravityBrokerInbound::InvalidToolCall(call) => {
                            let call_id = call.call_id().to_owned();
                            let arguments = call.rejected_arguments().clone();
                            yield ProviderEvent::ToolCallStarted {
                                call_id: call_id.clone(),
                                tool_id: call.tool_id().to_owned(),
                            };
                            let result = responder.reject_invalid_arguments(call).await?;
                            // This adapter cannot hold a turn for an approval.
                            if AiNativeToolControlKind::is_control_reply(result.output()) {
                                kill.terminate();
                                Err(ProviderError::Unsupported)?;
                            }
                            let encoded = state
                                .broker
                                .tool_response(&result)
                                .map_err(|e| classify_protocol(e, Failure::ProtocolSdk))?;
                            yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                            encoded
                        }
                        AntigravityBrokerInbound::ToolCall(call) => {
                            let call_id = call.call_id().to_owned();
                            let arguments = call.arguments().clone();
                            yield ProviderEvent::ToolCallStarted {
                                call_id: call_id.clone(),
                                tool_id: call.tool_id().to_owned(),
                            };
                            let result = responder.respond(call).await?;
                            if AiNativeToolControlKind::is_control_reply(result.output()) {
                                kill.terminate();
                                Err(ProviderError::Unsupported)?;
                            }
                            responder.authorize_delivery(&result).await?;
                            let encoded = state
                                .broker
                                .tool_response(&result)
                                .map_err(|e| classify_protocol(e, Failure::ProtocolSdk))?;
                            yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                            encoded
                        }
                    };
                    fence.write_fenced(response).await?;
                } else {
                    // Notification (method present, no id).
                    if let Some(delta) = Self::handle_notification(
                        &value,
                        &bytes,
                        Some(&session_id),
                        registration.model(),
                        &mut state,
                    )? {
                        yield ProviderEvent::TextDelta { text: delta };
                    }
                }
            }
        }))
    }

    /// Cancels an active session (only when the write fence is NOT poisoned)
    /// and unconditionally terminates and reaps the process group.
    pub(crate) async fn cancel_and_reap(&self, cancel_timeout: Duration) {
        if !self.fence.is_poisoned() {
            let session = self.session_id.lock().ok().and_then(|s| s.clone());
            if let Some(session_id) = session {
                let _ = tokio::time::timeout(
                    cancel_timeout,
                    send_session_cancel(self.fence.as_ref(), &session_id),
                )
                .await;
            }
        }
        self.terminate_sync();
    }

    async fn await_rpc_result(
        transport: &dyn AcpWireTransport,
        state: &mut WireState,
        expected_id: u64,
        session_id: Option<&str>,
    ) -> Result<Value, ProviderError> {
        loop {
            let (bytes, value) = state.counters.read_strict_rpc_frame(transport).await?;
            let obj = value.as_object().ok_or_else(rejected)?;
            if !obj.contains_key("method") {
                if obj.get("id").and_then(Value::as_u64) != Some(expected_id)
                    || obj.contains_key("error")
                {
                    return Err(rejected());
                }
                let result = obj.get("result").cloned().ok_or_else(rejected)?;
                if !result.is_object() {
                    return Err(rejected());
                }
                return Ok(result);
            }
            if obj.contains_key("id") {
                // Allow only broker initialize/tools_list during handshake if needed;
                // refuse all other server-initiated requests.
                if obj.get("method").and_then(Value::as_str) == Some("mcp/broker_call") {
                    match state
                        .broker
                        .accept(&bytes)
                        .map_err(|e| classify_protocol(e, Failure::ProtocolSdk))?
                    {
                        AntigravityBrokerInbound::Response(resp) => {
                            transport.write_frame(resp).await?;
                            continue;
                        }
                        AntigravityBrokerInbound::ToolCall(_)
                        | AntigravityBrokerInbound::InvalidToolCall(_) => {
                            return Err(rejected());
                        }
                    }
                }
                return Err(rejected());
            }
            let _ = Self::handle_notification(&value, &bytes, session_id, "", state)?;
        }
    }

    fn handle_notification(
        value: &Value,
        raw_bytes: &[u8],
        expected_session: Option<&str>,
        expected_model: &str,
        state: &mut WireState,
    ) -> Result<Option<String>, ProviderError> {
        let obj = value.as_object().ok_or_else(rejected)?;
        if obj.contains_key("id") || obj.contains_key("result") || obj.contains_key("error") {
            return Err(rejected());
        }
        let method = obj
            .get("method")
            .and_then(Value::as_str)
            .ok_or_else(rejected)?;

        if let Some(params) = obj.get("params") {
            if let Some(actual_session) = params.get("sessionId").and_then(Value::as_str) {
                match expected_session {
                    Some(expected) if expected == actual_session => {}
                    _ => return Err(classified(Failure::ProtocolSessionMismatch)),
                }
            } else if params.get("sessionId").is_some() {
                return Err(classified(Failure::ProtocolSessionMismatch));
            }
        }

        if method == "session/update" {
            let Some(params) = obj.get("params").and_then(Value::as_object) else {
                return Err(rejected());
            };
            if expected_session.is_none()
                || params.get("sessionId").and_then(Value::as_str) != expected_session
            {
                return Err(classified(Failure::ProtocolSessionMismatch));
            }
            let Some(update) = params.get("update").and_then(Value::as_object) else {
                return Err(rejected());
            };
            let kind = update.get("sessionUpdate").and_then(Value::as_str);
            match kind {
                Some("agent_message_chunk") => {
                    if !tolerates_unknown_fields(obj, &["jsonrpc", "method", "params"])
                        || !tolerates_unknown_fields(params, &["sessionId", "update"])
                        || !tolerates_unknown_fields(update, &["sessionUpdate", "content"])
                    {
                        return Err(rejected());
                    }
                    let content = update
                        .get("content")
                        .and_then(Value::as_object)
                        .ok_or_else(rejected)?;
                    if content.get("type").and_then(Value::as_str) != Some("text")
                        || !tolerates_unknown_fields(content, &["type", "text"])
                    {
                        return Err(rejected());
                    }
                    let text = content
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or_else(rejected)?;
                    return Ok(Some(text.to_owned()));
                }
                Some("agent_thought_chunk") => {
                    if !tolerates_unknown_fields(obj, &["jsonrpc", "method", "params"])
                        || !tolerates_unknown_fields(params, &["sessionId", "update"])
                        || !tolerates_unknown_fields(update, &["sessionUpdate", "content"])
                    {
                        return Err(rejected());
                    }
                    return Ok(None);
                }
                Some("usage_update") => {
                    if !tolerates_unknown_fields(obj, &["jsonrpc", "method", "params"])
                        || !tolerates_unknown_fields(params, &["sessionId", "update"])
                        || !tolerates_unknown_fields(update, &["sessionUpdate", "usage"])
                    {
                        return Err(classified(Failure::UsageInvalid));
                    }
                    let usage_val = update
                        .get("usage")
                        .ok_or_else(|| classified(Failure::UsageIncomplete))?;
                    state.usage_tracker.observe_cumulative(usage_val)?;
                    return Ok(None);
                }
                Some("tool_call") => {
                    // Only Fixed Broker tool calls bound to this run's channel AND
                    // correlated with an actual valid executed `mcp/broker_call` are
                    // permitted; enforce exact closed key allowlists at ALL THREE
                    // levels (outer notification envelope, `params`, and nested
                    // `update`) so neither effect-bearing nor informational extra
                    // fields are accepted.
                    if !has_only_exact_keys(obj, &["jsonrpc", "method", "params"]) {
                        return Err(rejected());
                    }
                    if !has_only_exact_keys(params, &["sessionId", "update"])
                        || !has_only_exact_keys(
                            update,
                            &[
                                "sessionUpdate",
                                "toolCallId",
                                "toolName",
                                "channelId",
                                "status",
                            ],
                        )
                    {
                        return Err(classified(Failure::ProtocolNativeTool));
                    }
                    if let Some(status) = update.get("status")
                        && !status.as_str().is_some_and(|s| {
                            matches!(s, "pending" | "in_progress" | "completed" | "failed")
                        })
                    {
                        return Err(classified(Failure::ProtocolToolLifecycle));
                    }
                    let tool_name = update
                        .get("toolName")
                        .and_then(Value::as_str)
                        .ok_or_else(|| classified(Failure::ProtocolNativeTool))?;
                    let channel_id = update
                        .get("channelId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| classified(Failure::ProtocolNativeTool))?;
                    if channel_id != state.broker.channel_id()
                        || !state.broker.contains_provider_tool_name(tool_name)
                    {
                        return Err(classified(Failure::ProtocolNativeTool));
                    }
                    let call_id = update
                        .get("toolCallId")
                        .and_then(Value::as_str)
                        .filter(|id| is_valid_acp_id(id))
                        .ok_or_else(|| classified(Failure::ProtocolToolLifecycle))?;
                    if state.broker.recorded_tool_name(call_id) != Some(tool_name) {
                        return Err(classified(Failure::ProtocolNativeTool));
                    }
                    if state.seen_tool_calls.len() >= 1024
                        || !state.seen_tool_calls.insert(call_id.to_owned())
                    {
                        return Err(classified(Failure::ProtocolToolLifecycle));
                    }
                    return Ok(None);
                }
                Some("tool_call_update") => {
                    if !has_only_exact_keys(obj, &["jsonrpc", "method", "params"]) {
                        return Err(rejected());
                    }
                    if !has_only_exact_keys(params, &["sessionId", "update"])
                        || !has_only_exact_keys(
                            update,
                            &["sessionUpdate", "toolCallId", "channelId", "status"],
                        )
                    {
                        return Err(classified(Failure::ProtocolNativeTool));
                    }
                    if let Some(status) = update.get("status")
                        && !status.as_str().is_some_and(|s| {
                            matches!(s, "pending" | "in_progress" | "completed" | "failed")
                        })
                    {
                        return Err(classified(Failure::ProtocolToolLifecycle));
                    }
                    let channel_id = update
                        .get("channelId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| classified(Failure::ProtocolNativeTool))?;
                    if channel_id != state.broker.channel_id() {
                        return Err(classified(Failure::ProtocolNativeTool));
                    }
                    let call_id = update
                        .get("toolCallId")
                        .and_then(Value::as_str)
                        .ok_or_else(|| classified(Failure::ProtocolToolLifecycle))?;
                    if !state.seen_tool_calls.contains(call_id)
                        || state.broker.recorded_tool_name(call_id).is_none()
                    {
                        return Err(classified(Failure::ProtocolToolLifecycle));
                    }
                    return Ok(None);
                }
                Some("config_option_update" | "model_changed") => {
                    if !expected_model.is_empty()
                        && update.get("model").and_then(Value::as_str) != Some(expected_model)
                    {
                        return Err(classified(Failure::ProtocolModelMismatch));
                    }
                    // Confirming the pinned model must not hide another change.
                    if !tolerates_unknown_fields(obj, &["jsonrpc", "method", "params"])
                        || !tolerates_unknown_fields(params, &["sessionId", "update"])
                        || !tolerates_unknown_fields(update, &["sessionUpdate", "model"])
                    {
                        return Err(rejected());
                    }
                    return Ok(None);
                }
                Some("background_task" | "subagent_started") => {
                    return Err(classified(Failure::ProtocolBackgroundActivity));
                }
                Some("compaction_started" | "compaction_completed") => {
                    return Err(classified(Failure::ProtocolSideInference));
                }
                Some(unknown_kind) => {
                    let envelope_ok = tolerates_unknown_fields(params, &["sessionId", "update"]);
                    if !envelope_ok {
                        return Err(classified(Failure::ProtocolUnknownNotification));
                    }
                    Self::drop_informational_notification(
                        obj,
                        unknown_kind,
                        Some(update),
                        &["sessionUpdate"],
                        raw_bytes.len(),
                        state,
                    )?;
                    return Ok(None);
                }
                None => return Err(classified(Failure::ProtocolUnknownNotification)),
            }
        }

        // Unknown top-level notification: only informational additions within
        // 8 KiB and 256-notification caps are dropped.
        let checked: &[&str] = if expected_session.is_some() {
            &["sessionId"]
        } else {
            &[]
        };
        Self::drop_informational_notification(
            obj,
            method,
            obj.get("params").and_then(Value::as_object),
            checked,
            raw_bytes.len(),
            state,
        )?;
        Ok(None)
    }

    fn drop_informational_notification(
        envelope: &Map<String, Value>,
        name: &str,
        payload: Option<&Map<String, Value>>,
        checked: &[&str],
        frame_bytes: usize,
        state: &mut WireState,
    ) -> Result<(), ProviderError> {
        let envelope_ok = tolerates_unknown_fields(envelope, &["jsonrpc", "method", "params"]);
        if !envelope_ok
            || state.unknown_notifications >= MAXIMUM_UNKNOWN_NOTIFICATIONS
            || !payload
                .is_some_and(|p| tolerates_unknown_notification(name, p, checked, frame_bytes))
        {
            return Err(classified(Failure::ProtocolUnknownNotification));
        }
        state.unknown_notifications += 1;
        state.dropped_informational_count = state.dropped_informational_count.saturating_add(1);
        tracing::debug!(
            dropped_count = state.dropped_informational_count,
            "dropped informational Antigravity ACP notification"
        );
        Ok(())
    }
}

fn has_only_exact_keys(obj: &Map<String, Value>, allowed: &[&str]) -> bool {
    obj.keys().all(|k| allowed.contains(&k.as_str()))
}
