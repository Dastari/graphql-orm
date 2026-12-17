//! Pre-dispatch `initialize` handshake, `interrupt` control request, and
//! `AiClaudeCodeRunProcess` implementation.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use serde_json::{Value, json};

use super::notifications::{attest_initialize_response, attest_system_init, handle_preamble_frame};
use super::process::AiClaudeCodeWireProcess;
use super::prompt::PromptText;
use crate::providers::claude_code::{
    AiClaudeCodeSdkInbound, AiClaudeCodeUsage, classified, classify_protocol, rejected,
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
        if state.initialized || state.prompted {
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

        loop {
            let (bytes, value) = Self::read_json(self.transport.as_ref(), &mut state).await?;
            match value["type"].as_str() {
                Some("control_response") => {
                    let response = value["response"].as_object().ok_or_else(rejected)?;
                    if response.get("subtype").and_then(Value::as_str) != Some("success")
                        || response.get("request_id").and_then(Value::as_str)
                            != Some(request_id.as_str())
                    {
                        return Err(classified(Failure::ProtocolResponse));
                    }
                    if let Some(payload) = response.get("response") {
                        attest_initialize_response(payload)?;
                    }
                    state.initialized = true;
                    return Ok(());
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
                            self.transport.write_frame(response).await?;
                        }
                        AiClaudeCodeSdkInbound::ToolCall(_)
                        | AiClaudeCodeSdkInbound::InvalidToolCall(_) => {
                            return Err(rejected());
                        }
                    }
                }
                Some("system") if value["subtype"].as_str() == Some("init") => {
                    if state.system_init_verified {
                        return Err(rejected());
                    }
                    attest_system_init(&value, &self.registration)?;
                    state.system_init_verified = true;
                }
                _ => {
                    handle_preamble_frame(&value, bytes.len(), &mut state.unknown_notifications)?;
                }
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
        // Send interrupt through the fenced transport. If a dropped resolved
        // write poisoned the fence, even `interrupt` is refused so no buffered
        // partial bytes can ever be flushed.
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
}
