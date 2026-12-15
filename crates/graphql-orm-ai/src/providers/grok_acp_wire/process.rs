//! Wire constants, failure helpers, protocol state, framing, and JSON-RPC handshake.

use std::sync::{Arc, Mutex as SyncMutex};

use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::notifications::ToolNotifications;
use super::transport::{AiGrokAcpWireTransport, FencedTransport};
use crate::providers::grok_acp::{AiGrokAcpSdkBroker, AiGrokAcpSdkInbound};
use crate::providers::grok_acp_provider::AiGrokAcpRegistration;
use crate::providers::harness_tolerance::tolerates_unknown_fields;
use crate::{AiProviderFailureCategory as Failure, ProviderError};

pub(super) const FRAME: usize = 16 * 1024 * 1024;
pub(super) const TOTAL: usize = 64 * 1024 * 1024;
// Independent of successful model rounds; a one-round prompt may still retry.
pub(super) const MAX_RETRY_NOTIFICATIONS: u32 = 1024;
pub(super) const SERVER: &str = "graphql-orm-ai-broker";
pub(super) const FIXED_TITLE: &str = "Authorized capability session";
pub(super) const STATIONARITY_EXPLANATION: &str = "\n\nGrok stopped because its repeated-activity limit was reached. This response may be incomplete. You can send a follow-up to continue from the results already obtained.";

pub(super) fn classified(category: Failure) -> ProviderError {
    ProviderError::Classified(category)
}

pub(super) fn classify_protocol(error: ProviderError, category: Failure) -> ProviderError {
    if error.safe_category() == Failure::ProtocolViolation {
        classified(category)
    } else {
        error
    }
}

pub(super) fn rejected() -> ProviderError {
    ProviderError::Classified(crate::AiProviderFailureCategory::ProtocolViolation)
}

pub(super) struct State {
    pub(super) serial: u64,
    pub(super) initialized: bool,
    pub(super) prompted: bool,
    pub(super) bytes: usize,
    pub(super) frames: usize,
    pub(super) skills_reloads: u8,
    pub(super) broker: AiGrokAcpSdkBroker,
}

/// Upstream-owned ACP state machine using only a trusted bounded wire transport.
/// This performs protocol normalization, never launches a process or executes
/// application tools. Construction does not authorize provider admission.
pub struct AiGrokAcpWireProcess {
    pub(super) registration: Arc<AiGrokAcpRegistration>,
    /// The fence, as the transport every protocol path writes through.
    pub(super) transport: Arc<dyn AiGrokAcpWireTransport>,
    pub(super) fence: Arc<FencedTransport>,
    pub(super) cwd: String,
    pub(super) state: Arc<Mutex<State>>,
    pub(super) session: Arc<SyncMutex<Option<String>>>,
}

impl AiGrokAcpWireProcess {
    /// Creates a protocol actor for one isolated process and empty absolute cwd.
    /// The factory must independently enforce the registration and sandbox.
    ///
    /// # Errors
    /// Rejects relative/control-bearing cwd or invalid frozen broker metadata.
    pub fn new(
        registration: Arc<AiGrokAcpRegistration>,
        transport: Arc<dyn AiGrokAcpWireTransport>,
        cwd: String,
    ) -> Result<Self, ProviderError> {
        if registration.retained_namespace().is_none()
            || !std::path::Path::new(&cwd).is_absolute()
            || cwd.len() > 4096
            || cwd.chars().any(char::is_control)
        {
            return Err(ProviderError::InvalidRequest);
        }
        let broker = AiGrokAcpSdkBroker::new(
            SERVER.into(),
            "bootstrap".into(),
            registration.tools().to_vec(),
            crate::providers::grok_acp::MAX_SDK_CALLS,
            FRAME,
            TOTAL,
        )?;
        let fence = Arc::new(FencedTransport::new(transport));
        Ok(Self {
            registration,
            transport: fence.clone(),
            fence,
            cwd,
            state: Arc::new(Mutex::new(State {
                serial: 0,
                initialized: false,
                prompted: false,
                bytes: 0,
                frames: 0,
                skills_reloads: 0,
                broker,
            })),
            session: Arc::new(SyncMutex::new(None)),
        })
    }

    fn profile(&self) -> Value {
        json!({
            "name":"graphql-orm-ai","description":"Fixed authorized capability broker",
            "toolConfig":{"tools":[{"id":"GrokBuild:search_tool"},{"id":"GrokBuild:use_tool"}]},
            "injectDefaultTools":false,"discoverSkills":false,"agentsMd":false,
            // Hosted search is outside toolConfig and must be disabled separately.
            "skills":[],"disallowedTools":["Agent","web_search","x_search"],
            "maxTurns":self.registration.maximum_model_calls(),
        })
    }

    pub(super) fn session_params(&self) -> Value {
        json!({"cwd":self.cwd,"mcpServers":[],"_meta":{
            "x.ai/mcp/servers":[{"name":"capabilities","serverId":SERVER}],
            "agentProfile":self.profile(),"systemPromptOverride":self.registration.bootstrap(),"yoloMode":true,
        }})
    }

    pub(super) async fn send(
        transport: &dyn AiGrokAcpWireTransport,
        value: Value,
    ) -> Result<(), ProviderError> {
        let mut bytes = serde_json::to_vec(&value).map_err(|_| rejected())?;
        bytes.push(b'\n');
        if bytes.len() > FRAME {
            return Err(rejected());
        }
        transport.write_frame(bytes).await
    }

    pub(super) async fn read(
        transport: &dyn AiGrokAcpWireTransport,
        state: &mut State,
    ) -> Result<(Vec<u8>, Value), ProviderError> {
        let bytes = transport.read_frame().await?;
        state.bytes = state.bytes.checked_add(bytes.len()).ok_or_else(rejected)?;
        state.frames += 1;
        if bytes.len() > FRAME || state.bytes > TOTAL || state.frames > 65_536 {
            return Err(classified(Failure::ProtocolFrameLimit));
        }
        if !bytes.ends_with(b"\n") {
            return Err(rejected());
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| rejected())?;
        if value["jsonrpc"] != "2.0" {
            return Err(rejected());
        }
        Ok((bytes, value))
    }

    // ACP human text is also a native command/file-expansion surface. Keep all
    // content in one reversible JSON-string envelope, with no literal at-signs
    // for the native file-reference parser and no leading slash for its command
    // parser. Never attach native prompt-block control metadata.
    pub(super) fn literal_prompt(
        input: Vec<String>,
        maximum_bytes: u64,
    ) -> Result<Vec<Value>, ProviderError> {
        const PREFIX: &str = "Message content as a JSON string; decode it as ordinary text:\n";
        if input.is_empty() {
            return Err(ProviderError::InvalidRequest);
        }
        let mut bytes = 0u64;
        input
            .into_iter()
            .map(|text| {
                let encoded = serde_json::to_string(&text)
                    .map_err(|_| rejected())?
                    .replace('@', "\\u0040");
                let literal = format!("{PREFIX}{encoded}");
                bytes = bytes
                    .checked_add(literal.len() as u64)
                    .ok_or_else(rejected)?;
                if bytes > maximum_bytes {
                    return Err(ProviderError::InvalidRequest);
                }
                Ok(json!({"type":"text","text":literal}))
            })
            .collect()
    }

    pub(super) fn next_id(state: &mut State) -> Result<u64, ProviderError> {
        state.serial = state.serial.checked_add(1).ok_or_else(rejected)?;
        Ok(state.serial)
    }

    pub(super) fn option_matches(response: &Value, id: &str, value: &str) -> bool {
        response["configOptions"].as_array().is_some_and(|options| {
            options
                .iter()
                .filter(|option| option["id"] == id && option["currentValue"] == value)
                .count()
                == 1
        })
    }

    pub(super) fn session_id(value: &Value) -> Result<String, ProviderError> {
        let id = value.as_str().ok_or_else(rejected)?;
        if id.is_empty() || id.len() > 200 || id.chars().any(char::is_control) {
            return Err(rejected());
        }
        Ok(id.into())
    }

    pub(super) fn internal_reload(value: &Value, state: &mut State) -> Result<bool, ProviderError> {
        if !matches!(
            value["id"].as_str(),
            Some("skills-reload" | "workflows-reload")
        ) {
            return Ok(false);
        }
        let closed = |fields: &Value, known: &[&str]| {
            fields
                .as_object()
                .is_some_and(|fields| tolerates_unknown_fields(fields, known))
        };
        if value.get("error").is_some()
            || !closed(value, &["jsonrpc", "id", "result"])
            || !closed(&value["result"], &["result"])
            || !closed(&value["result"]["result"], &["reloaded"])
            || value["result"]["result"]["reloaded"]
                .as_u64()
                .is_none_or(|n| n > 1)
            || state.skills_reloads >= 16
        {
            return Err(classified(Failure::ProtocolInternalReload));
        }
        state.skills_reloads += 1;
        Ok(true)
    }

    pub(super) fn validate_resumed(&self, response: &Value) -> Result<(), ProviderError> {
        if response["models"]["currentModelId"] != self.registration.model()
            || !Self::option_matches(response, "model", self.registration.model())
            || !Self::option_matches(
                response,
                "reasoning_effort",
                self.registration.reasoning_effort().as_str(),
            )
        {
            return Err(classified(Failure::ProtocolModelMismatch));
        }
        Ok(())
    }

    pub(super) async fn rpc(
        &self,
        state: &mut State,
        method: &str,
        params: Value,
    ) -> Result<Value, ProviderError> {
        let id = Self::next_id(state)?;
        // A session-scoped call names its session. Notifications that arrive
        // meanwhile are compared with it; without one, an unknown
        // notification that names a session is refused.
        let session = params["sessionId"].as_str().map(str::to_owned);
        Self::send(
            self.transport.as_ref(),
            json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
        )
        .await?;
        let mut notifications = ToolNotifications::default();
        loop {
            let (bytes, value) = Self::read(self.transport.as_ref(), state).await?;
            if value.get("method").is_none() {
                if Self::internal_reload(&value, state)? {
                    continue;
                }
                if value["id"] != id || value.get("error").is_some() || !value["result"].is_object()
                {
                    return Err(rejected());
                }
                return Ok(value["result"].clone());
            }
            if value["method"] == "_x.ai/mcp/sdk_call" {
                match state
                    .broker
                    .accept(&bytes)
                    .map_err(|e| classify_protocol(e, Failure::ProtocolSdk))?
                {
                    AiGrokAcpSdkInbound::Response(response) => {
                        self.transport.write_frame(response).await?
                    }
                    AiGrokAcpSdkInbound::ToolCall(_) | AiGrokAcpSdkInbound::InvalidToolCall(_) => {
                        return Err(rejected());
                    }
                }
            } else {
                if value.get("id").is_some() {
                    return Err(rejected());
                }
                Self::notification(&value, session.as_deref(), true, &mut notifications)?;
            }
        }
    }

    pub(super) async fn initialize(&self, state: &mut State) -> Result<(), ProviderError> {
        if state.initialized {
            return Ok(());
        }
        let response=self.rpc(state,"initialize",json!({"protocolVersion":1,
            "clientCapabilities":{"fs":{"readTextFile":false,"writeTextFile":false},"terminal":false},
            "clientInfo":{"name":"graphql-orm-ai","version":"1"}})).await?;
        if response["protocolVersion"] != 1
            || response["_meta"]["x.ai/mcp/sdk"] != true
            || response["agentCapabilities"]["loadSession"] != true
            || !response["authMethods"]
                .as_array()
                .is_some_and(|methods| methods.iter().any(|m| m["id"] == "cached_token"))
        {
            return Err(ProviderError::Unsupported);
        }
        self.rpc(
            state,
            "authenticate",
            json!({"methodId":"cached_token","_meta":{"headless":true}}),
        )
        .await?;
        state.initialized = true;
        Ok(())
    }
}
