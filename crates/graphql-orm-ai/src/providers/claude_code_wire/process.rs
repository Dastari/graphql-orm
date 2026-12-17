//! Wire state, bounded NDJSON framing, and reversible prompt-input envelope.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as SyncMutex};

use serde_json::{Value, json};
use tokio::sync::Mutex;

use super::transport::{AiClaudeCodeWireTransport, FencedTransport};
use crate::providers::claude_code::{
    AiClaudeCodeSdkBroker, AiClaudeCodeUsage, BROKER_SERVER_NAME, MAX_FRAME_BYTES, MAX_FRAMES,
    MAX_SDK_CALLS, MAX_TOTAL_BYTES, classified, rejected,
};
use crate::providers::claude_code_provider::AiClaudeCodeRegistration;
use crate::{AiProviderFailureCategory as Failure, ProviderError};

pub(super) struct State {
    pub(super) serial: u64,
    pub(super) initialized: bool,
    pub(super) system_init_verified: bool,
    pub(super) prompted: bool,
    pub(super) bytes: usize,
    pub(super) frames: usize,
    pub(super) unknown_notifications: u16,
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
    pub(super) last_usage: Arc<SyncMutex<Option<AiClaudeCodeUsage>>>,
}

impl AiClaudeCodeWireProcess {
    /// Creates a protocol actor for one isolated Claude Code process. The
    /// factory must independently enforce the registration, resolved
    /// executable digest, argv, cleared environment, and OS sandbox.
    ///
    /// # Errors
    ///
    /// Rejects invalid frozen broker tool metadata.
    pub fn new(
        registration: Arc<AiClaudeCodeRegistration>,
        transport: Arc<dyn AiClaudeCodeWireTransport>,
    ) -> Result<Self, ProviderError> {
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
                broker,
            })),
            dispatch_started: Arc::new(AtomicBool::new(false)),
            accepted_by_provider: Arc::new(AtomicBool::new(false)),
            last_usage: Arc::new(SyncMutex::new(None)),
        })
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
