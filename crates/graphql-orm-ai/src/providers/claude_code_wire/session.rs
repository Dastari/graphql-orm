//! Pre-dispatch `initialize` handshake, `interrupt` control request, and
//! `AiClaudeCodeRunProcess` implementation.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::notifications::{attest_initialize_envelope, handle_preamble_frame};
use super::process::AiClaudeCodeWireProcess;
use super::prompt::PromptText;
use crate::providers::claude_code::{
    AiClaudeCodeSdkBroker, AiClaudeCodeSdkInbound, AiClaudeCodeUsage, classified,
    classify_protocol, rejected,
};
use crate::providers::claude_code_provider::{AiClaudeCodePromptInput, AiClaudeCodeRunProcess};
use crate::{
    AiProviderFailureCategory as Failure, ProviderDynamicToolResponder, ProviderError,
    ProviderEventStream,
};

#[async_trait]
impl AiClaudeCodeRunProcess for AiClaudeCodeWireProcess {
    async fn initialize(&self) -> Result<(), ProviderError> {
        let mut state = self.state.lock().await;
        if state.initialized || state.prompted || self.interrupted.load(Ordering::Acquire) {
            return Err(rejected());
        }
        let request_id = Self::next_request_id(&mut state, "init")?;
        Self::send_json(
            self.transport.as_ref(),
            json!({
                "type": "control_request",
                "request_id": request_id,
                "request": {
                    "subtype": "initialize"
                }
            }),
        )
        .await?;

        let mut init_response_verified = false;
        loop {
            if self.interrupted.load(Ordering::Acquire) {
                return Err(ProviderError::Cancelled);
            }
            let (bytes, value) = Self::read_json(self.transport.as_ref(), &mut state).await?;
            match value["type"].as_str() {
                Some("control_response") => {
                    let response = value["response"].as_object().ok_or_else(rejected)?;
                    let resp_req_id = response.get("request_id").and_then(Value::as_str);
                    if !init_response_verified && resp_req_id == Some(request_id.as_str()) {
                        if response.get("subtype").and_then(Value::as_str) != Some("success") {
                            return Err(classified(Failure::ProtocolResponse));
                        }
                        attest_initialize_envelope(response, &self.registration)?;
                        init_response_verified = true;
                    } else if Self::consume_expected_mcp_echo(&mut state, &value) {
                        // Correlated one-shot echo of our own MCP control_response
                        // (emitted by Claude Code 2.1.351 with --replay-user-messages).
                    } else {
                        return Err(classified(Failure::ProtocolResponse));
                    }
                }
                Some("control_request") => {
                    let subtype = value["request"]["subtype"].as_str();
                    if subtype != Some("mcp_message") {
                        return Err(rejected());
                    }
                    let Some(broker) = state.broker.as_mut() else {
                        return Err(classified(Failure::ProtocolNativeTool));
                    };
                    match broker
                        .accept(&bytes)
                        .map_err(|e| classify_protocol(e, Failure::ProtocolSdk))?
                    {
                        AiClaudeCodeSdkInbound::Response(response) => {
                            Self::record_expected_mcp_echo(&mut state, &response)?;
                            self.transport.write_frame(response).await?;
                        }
                        AiClaudeCodeSdkInbound::ToolCall(_)
                        | AiClaudeCodeSdkInbound::InvalidToolCall(_) => {
                            return Err(rejected());
                        }
                    }
                }
                Some("system") if value["subtype"].as_str() == Some("init") => {
                    Self::accept_system_init(
                        &value,
                        &self.registration,
                        &mut state,
                        &self.known_session,
                    )?;
                }
                _ => {
                    let mut unknown = state.unknown_notifications;
                    let mut session_id = state.session_id.clone();
                    handle_preamble_frame(&value, bytes.len(), &mut unknown, &mut session_id)?;
                    state.unknown_notifications = unknown;
                    state.session_id = session_id;
                }
            }

            let broker_ready = state
                .broker
                .as_ref()
                .is_none_or(AiClaudeCodeSdkBroker::is_discovery_complete);
            if init_response_verified && broker_ready {
                state.initialized = true;
                return Ok(());
            }
        }
    }

    async fn prompt(
        &self,
        input: Vec<String>,
        responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.send_prompt(PromptText::Plain(input), responder).await
    }

    async fn prompt_dispatch(
        &self,
        input: AiClaudeCodePromptInput,
        responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.send_prompt(PromptText::Dispatch(input), responder)
            .await
    }

    async fn interrupt(&self) -> Result<(), ProviderError> {
        // Immediately mark the terminal interrupted state and wake any active
        // stream reader BEFORE writing to transport so already-buffered frames
        // can never emit TextDelta, tool callbacks, Usage, or completion.
        self.interrupted.store(true, Ordering::Release);
        self.interrupt_wake.notify_waiters();

        // Send interrupt through the fenced transport. If a dropped or late
        // resolved write poisoned the fence, even `interrupt` is refused so no
        // buffered partial bytes can ever be flushed.
        let request_id = format!("interrupt-{}", uuid::Uuid::new_v4());
        Self::send_json(
            self.transport.as_ref(),
            json!({
                "type": "control_request",
                "request_id": request_id,
                "request": {
                    "subtype": "interrupt"
                }
            }),
        )
        .await
    }

    fn dispatch_started(&self) -> bool {
        self.dispatch_started.load(Ordering::Acquire)
    }

    fn take_turn_usage(&self) -> Option<AiClaudeCodeUsage> {
        self.last_usage.lock().ok().and_then(|mut slot| slot.take())
    }

    fn session_id(&self) -> Option<String> {
        self.known_session.lock().ok().and_then(|slot| slot.clone())
    }
}
