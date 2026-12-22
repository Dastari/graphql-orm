//! Wire state, bounded NDJSON framing, and reversible prompt-input envelope.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};

use serde_json::{Value, json};
use tokio::sync::{Mutex, Notify, mpsc};

use super::notifications::attest_system_init;
use super::transport::{AiClaudeCodeWireTransport, FencedTransport};
use crate::providers::claude_code::{
    AiClaudeCodeSdkBroker, AiClaudeCodeUsage, BROKER_SERVER_NAME, MAX_FRAME_BYTES, MAX_FRAMES,
    MAX_SDK_CALLS, MAX_TOTAL_BYTES, classified, rejected,
};
use crate::providers::claude_code_provider::{AiClaudeCodeRegistration, AiClaudeCodeSessionLaunch};
use crate::{AiHarnessQuotaUpdate, AiProviderFailureCategory as Failure, ProviderError};

pub(super) struct State {
    pub(super) serial: u64,
    pub(super) initialized: bool,
    pub(super) system_init_verified: bool,
    pub(super) prompted: bool,
    pub(super) bytes: usize,
    pub(super) frames: usize,
    pub(super) unknown_notifications: u16,
    pub(super) session_id: Option<String>,
    /// Working directory a retained session must report.
    pub(super) working_directory: Option<String>,
    pub(super) expected_mcp_echoes: BTreeMap<String, Value>,
    pub(super) broker: Option<AiClaudeCodeSdkBroker>,
}

/// Upstream-owned Claude Code stream-json protocol actor using only a trusted
/// bounded stdio wire transport.
///
/// Performs protocol normalization, init attestation, 3-tier tolerance,
/// SDK-MCP broker framing, and usage verification. Never launches a process,
/// reads credentials, or executes application tools. Construction does not
/// authorize provider admission.
pub struct AiClaudeCodeWireProcess {
    pub(super) registration: Arc<AiClaudeCodeRegistration>,
    pub(super) transport: Arc<dyn AiClaudeCodeWireTransport>,
    pub(super) fence: Arc<FencedTransport>,
    pub(super) state: Arc<Mutex<State>>,
    pub(super) dispatch_started: Arc<AtomicBool>,
    pub(super) accepted_by_provider: Arc<AtomicBool>,
    pub(super) interrupted: Arc<AtomicBool>,
    pub(super) interrupt_wake: Arc<Notify>,
    pub(super) quota_observer: Option<mpsc::Sender<AiHarnessQuotaUpdate>>,
    pub(super) last_usage: Arc<SyncMutex<Option<AiClaudeCodeUsage>>>,
    /// Session a retained launch is pinned to, or a run-scoped one attested.
    pub(super) known_session: Arc<SyncMutex<Option<String>>>,
}

impl AiClaudeCodeWireProcess {
    /// Creates a protocol actor for one isolated run-scoped Claude Code
    /// process. The factory must independently enforce the registration,
    /// resolved executable digest, argv, cleared environment, and OS sandbox.
    ///
    /// # Errors
    ///
    /// Rejects invalid frozen broker tool metadata and a registration with
    /// retained sessions, which needs [`Self::new_retained`].
    pub fn new(
        registration: Arc<AiClaudeCodeRegistration>,
        transport: Arc<dyn AiClaudeCodeWireTransport>,
    ) -> Result<Self, ProviderError> {
        if registration.retained_sessions().is_some() {
            return Err(ProviderError::Unsupported);
        }
        Self::build(registration, transport, None)
    }

    /// Creates a protocol actor for one retained session, pinned to the
    /// launch's session ID and working directory.
    ///
    /// Any frame naming another session fails the process, and so does a
    /// `system/init` reporting another working directory. Claude Code itself
    /// resumes a session from any directory, so this check is the only one.
    /// On a resume, `system/init` arrives only after the prompt was sent: a
    /// mismatch then ends the turn before any output or tool call is accepted,
    /// but not before Claude Code has received the prompt.
    ///
    /// # Errors
    ///
    /// Rejects invalid frozen broker tool metadata and a launch that was not
    /// built for this registration.
    pub fn new_retained(
        registration: Arc<AiClaudeCodeRegistration>,
        launch: &AiClaudeCodeSessionLaunch,
        transport: Arc<dyn AiClaudeCodeWireTransport>,
    ) -> Result<Self, ProviderError> {
        if !launch.belongs_to(&registration) {
            return Err(rejected());
        }
        Self::build(registration, transport, Some(launch))
    }

    fn build(
        registration: Arc<AiClaudeCodeRegistration>,
        transport: Arc<dyn AiClaudeCodeWireTransport>,
        launch: Option<&AiClaudeCodeSessionLaunch>,
    ) -> Result<Self, ProviderError> {
        let session_id = launch.map(|launch| launch.session_id().to_owned());
        let broker = if registration.tools().is_empty() {
            None
        } else {
            Some(AiClaudeCodeSdkBroker::new(
                BROKER_SERVER_NAME.to_owned(),
                "bootstrap".to_owned(),
                registration.tools().to_vec(),
                MAX_SDK_CALLS,
                MAX_FRAME_BYTES,
                MAX_TOTAL_BYTES,
            )?)
        };
        let fence = Arc::new(FencedTransport::new(transport));
        Ok(Self {
            registration,
            transport: fence.clone(),
            fence,
            state: Arc::new(Mutex::new(State {
                serial: 0,
                initialized: false,
                system_init_verified: false,
                prompted: false,
                bytes: 0,
                frames: 0,
                unknown_notifications: 0,
                session_id: session_id.clone(),
                working_directory: launch.map(|launch| launch.working_directory().to_owned()),
                expected_mcp_echoes: BTreeMap::new(),
                broker,
            })),
            dispatch_started: Arc::new(AtomicBool::new(false)),
            accepted_by_provider: Arc::new(AtomicBool::new(false)),
            interrupted: Arc::new(AtomicBool::new(false)),
            interrupt_wake: Arc::new(Notify::new()),
            quota_observer: None,
            last_usage: Arc::new(SyncMutex::new(None)),
            known_session: Arc::new(SyncMutex::new(session_id)),
        })
    }

    /// Accepts the one `system/init` frame of this process.
    pub(super) fn accept_system_init(
        value: &Value,
        registration: &AiClaudeCodeRegistration,
        state: &mut State,
        known_session: &SyncMutex<Option<String>>,
    ) -> Result<(), ProviderError> {
        if state.system_init_verified {
            return Err(rejected());
        }
        attest_system_init(value, registration, &mut state.session_id)?;
        if let Some(expected) = state.working_directory.as_deref()
            && (value["cwd"].as_str() != Some(expected)
                || value
                    .get("original_cwd")
                    .is_some_and(|cwd| !cwd.is_null() && cwd.as_str() != Some(expected)))
        {
            return Err(classified(Failure::ProtocolSessionMismatch));
        }
        known_session
            .lock()
            .map_err(|_| rejected())?
            .clone_from(&state.session_id);
        state.system_init_verified = true;
        Ok(())
    }

    pub(super) fn record_expected_mcp_echo(
        state: &mut State,
        encoded_response: &[u8],
    ) -> Result<(), ProviderError> {
        let value: Value = serde_json::from_slice(encoded_response).map_err(|_| rejected())?;
        let request_id = value["response"]["request_id"]
            .as_str()
            .ok_or_else(rejected)?
            .to_owned();
        if state.expected_mcp_echoes.len() >= MAX_SDK_CALLS.saturating_add(4)
            || state
                .expected_mcp_echoes
                .insert(request_id, value)
                .is_some()
        {
            return Err(rejected());
        }
        Ok(())
    }

    pub(super) fn consume_expected_mcp_echo(state: &mut State, value: &Value) -> bool {
        let Some(request_id) = value["response"]["request_id"].as_str() else {
            return false;
        };
        if state.expected_mcp_echoes.get(request_id) == Some(value) {
            state.expected_mcp_echoes.remove(request_id);
            true
        } else {
            false
        }
    }

    /// Whether the provider echoed back the dispatched user message frame
    /// (`--replay-user-messages`), proving `AcceptedByProvider`.
    pub fn accepted_by_provider(&self) -> bool {
        self.accepted_by_provider.load(Ordering::Acquire)
    }

    pub(super) fn next_request_id(
        state: &mut State,
        prefix: &str,
    ) -> Result<String, ProviderError> {
        state.serial = state.serial.checked_add(1).ok_or_else(rejected)?;
        Ok(format!("{prefix}-{}", state.serial))
    }

    pub(super) async fn send_json(
        transport: &dyn AiClaudeCodeWireTransport,
        value: Value,
    ) -> Result<(), ProviderError> {
        let mut bytes = serde_json::to_vec(&value).map_err(|_| rejected())?;
        bytes.push(b'\n');
        if bytes.len() > MAX_FRAME_BYTES {
            return Err(rejected());
        }
        transport.write_frame(bytes).await
    }

    pub(super) async fn read_json(
        transport: &dyn AiClaudeCodeWireTransport,
        state: &mut State,
    ) -> Result<(Vec<u8>, Value), ProviderError> {
        let bytes = transport.read_frame().await?;
        state.bytes = state.bytes.checked_add(bytes.len()).ok_or_else(rejected)?;
        state.frames += 1;
        if bytes.len() > MAX_FRAME_BYTES
            || state.bytes > MAX_TOTAL_BYTES
            || state.frames > MAX_FRAMES
        {
            return Err(classified(Failure::ProtocolFrameLimit));
        }
        if !bytes.ends_with(b"\n") {
            return Err(rejected());
        }
        let value: Value = serde_json::from_slice(&bytes).map_err(|_| rejected())?;
        if !value.is_object() || value.get("type").and_then(Value::as_str).is_none() {
            return Err(rejected());
        }
        Ok((bytes, value))
    }

    /// Encodes human/application prompt input inside a reversible JSON-string
    /// envelope with a fixed non-command prefix and escaped `@` (`\u0040`),
    /// preventing native slash-command and `@`-file expansion alongside
    /// `--disable-slash-commands`.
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
                Ok(json!({"type": "text", "text": literal}))
            })
            .collect()
    }
}
