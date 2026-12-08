//! Prompt dispatch framing, resolved-write fencing, and turn stream normalization.

use std::sync::Arc;

use serde_json::json;

use super::notifications::ToolNotifications;
use super::process::{
    AiGrokAcpWireProcess, FRAME, MAX_RETRY_NOTIFICATIONS, STATIONARITY_EXPLANATION, classified,
    classify_protocol, rejected,
};
use crate::providers::grok_acp::{AiGrokAcpSdkInbound, AiGrokAcpUsage};
use crate::providers::grok_acp_provider::AiGrokAcpPromptInput;
use crate::{
    AiProviderFailureCategory as Failure, ProviderDynamicToolResponder, ProviderError,
    ProviderEvent, ProviderEventStream,
};

/// What a prompt is built from: plain text, or the dispatch input that may
/// hold resolved entity-reference text.
pub(super) enum PromptText {
    Plain(Vec<String>),
    Dispatch(AiGrokAcpPromptInput),
}

impl AiGrokAcpWireProcess {
    /// Writes the one `session/prompt` frame and normalizes the turn.
    pub(super) async fn send_prompt(
        &self,
        input: PromptText,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        let maximum = self.registration.maximum_input_bytes();
        // Admission is decided on the marker text, which holds no reference
        // data, before any protocol state changes.
        match &input {
            PromptText::Plain(text) => Self::literal_prompt(text.clone(), maximum)?,
            PromptText::Dispatch(input) => Self::literal_prompt(input.unavailable_text(), maximum)?,
        };
        let mut state = self.state.clone().lock_owned().await;
        if state.prompted {
            return Err(rejected());
        }
        state.prompted = true;
        let session = self
            .session
            .lock()
            .map_err(|_| rejected())?
            .clone()
            .ok_or_else(rejected)?;
        let id = Self::next_id(&mut state)?;
        let response_id = format!("grok-{}", uuid::Uuid::new_v4());
        state.broker.bind_prompt(response_id.clone())?;
        // The complete escaped frame, checked against the wire ceiling.
        let frame = |text: Vec<String>| -> Result<Vec<u8>, ProviderError> {
            let prompt = Self::literal_prompt(text, maximum)?;
            let mut bytes = serde_json::to_vec(&json!({"jsonrpc":"2.0","id":id,"method":"session/prompt","params":{"sessionId":session,"prompt":prompt}})).map_err(|_| rejected())?;
            bytes.push(b'\n');
            if bytes.len() > FRAME {
                return Err(ProviderError::InvalidRequest);
            }
            Ok(bytes)
        };
        let (bytes, resolved) = match input {
            PromptText::Plain(text) => (frame(text)?, None),
            PromptText::Dispatch(input) => {
                // The one read of resolved reference text. It happens here,
                // with the session ready and the prompt slot taken. Resolved
                // text that is stale, over the input ceiling or whose frame
                // is over the wire ceiling is replaced by the all-marker text
                // before anything is rejected.
                let markers = frame(input.unavailable_text())?;
                let (text, deadline) =
                    input.into_wire_text(|candidate| frame(candidate.to_vec()).is_ok());
                let resolved = deadline.and_then(|deadline| Some((frame(text).ok()?, deadline)));
                (markers, resolved)
            }
        };
        let mut written = false;
        if let Some((resolved, deadline)) = resolved {
            // The freshness deadline bounds when this write may begin. The
            // fence checks it after encoding and after any wait for the
            // writer lock, immediately before the transport is given a byte,
            // and polls it before every later poll of the write.
            match self.fence.write_resolved_frame(resolved, deadline).await {
                crate::entity_references::ResolvedWrite::Completed(result) => {
                    result?;
                    written = true;
                }
                // Stale before the transport write began, whether on
                // arrival or after queuing for the writer: nothing was
                // written, and the turn continues with the all-marker frame.
                crate::entity_references::ResolvedWrite::NotStarted => {}
                // The write began and the deadline passed before it
                // completed. The transport may hold part of the frame, so
                // this writer is disabled for good: `session/cancel`,
                // deletion and every other write now refuse, and the
                // provider kills the process tree when the turn fails.
                crate::entity_references::ResolvedWrite::Abandoned => {
                    self.fence.poison();
                    return Err(classified(Failure::Timeout));
                }
            }
        }
        if !written {
            self.transport.write_frame(bytes).await?;
        }
        let transport = self.transport.clone();
        let registration = self.registration.clone();
        Ok(Box::pin(async_stream::try_stream! {
            yield ProviderEvent::ResponseStarted{response_id:Some(response_id.clone())};
            let mut tool_ids=ToolNotifications::default();
            let mut retry_notifications=0;
            loop {
                let (bytes,value)=Self::read(transport.as_ref(),&mut state).await?;
                if value.get("method").is_none(){
                    if Self::internal_reload(&value,&mut state)? {continue;}
                    if value["id"]!=id||value.get("error").is_some(){Err(classified(Failure::ProtocolResponse))?;}
                    let result=&value["result"];
                    if state.broker.has_pending_calls() || !tool_ids.awaiting_rejection.is_empty(){Err(classified(Failure::ProtocolToolLifecycle))?;}
                    let category=result["_meta"]["cancellationCategory"].as_str();
                    if result["stopReason"]=="cancelled" && result["_meta"].get("usage").is_none() {
                        if category==Some("max_turns_reached") {Err(ProviderError::Classified(crate::AiProviderFailureCategory::ExecutionLimit))?;} else {Err(ProviderError::Cancelled)?;}
                    }
                    let usage=AiGrokAcpUsage::decode(&result["_meta"]["usage"],registration.usage_model(),crate::providers::grok_acp::MAX_USAGE_TOKENS,crate::providers::grok_acp::MAX_USAGE_TOKENS,u64::from(registration.maximum_model_calls()))?;
                    // Native stationarity is a metered EndTurn. Decode usage first,
                    // then preserve the provider stream's text-before-usage ordering.
                    let stationary = result["stopReason"]=="end_turn" && category==Some("action_stationarity");
                    if stationary && result["_meta"].get("completionKind").is_none() {
                        yield ProviderEvent::TextDelta{text:STATIONARITY_EXPLANATION.to_owned()};
                    }
                    yield ProviderEvent::Usage{input_tokens:usage.input_tokens,output_tokens:usage.output_tokens,cached_input_tokens:usage.cached_input_tokens};
                    if category==Some("max_turns_reached") {Err(ProviderError::Classified(crate::AiProviderFailureCategory::ExecutionLimit))?;}
                    if result["stopReason"]=="cancelled" {Err(ProviderError::Cancelled)?;}
                    if result["stopReason"]!="end_turn"||(!stationary && result["_meta"].get("cancellationCategory").is_some())||result["_meta"].get("completionKind").is_some(){Err(classified(Failure::ProtocolResponse))?;}
                    yield ProviderEvent::ResponseCompleted{response_id:Some(response_id)};break;
                }
                if value["method"]=="_x.ai/mcp/sdk_call" {
                    let response=match state.broker.accept(&bytes).map_err(|e| classify_protocol(e, Failure::ProtocolSdk))? {
                        AiGrokAcpSdkInbound::Response(response)=>response,
                        AiGrokAcpSdkInbound::InvalidToolCall(call)=>{
                            let call_id=call.call_id().to_owned();
                            let arguments=call.rejected_arguments().clone();
                            yield ProviderEvent::ToolCallStarted{call_id:call_id.clone(),tool_id:call.tool_id().to_owned()};
                            let result=responder.reject_invalid_arguments(call).await?;
                            let response=state.broker.tool_response(&result).map_err(|e| classify_protocol(e, Failure::ProtocolSdk))?;
                            yield ProviderEvent::ToolCallCompleted{call_id,arguments};
                            response
                        }
                        AiGrokAcpSdkInbound::ToolCall(call)=>{
                            let call_id=call.call_id().to_owned();
                            let arguments=call.arguments().clone();
                            yield ProviderEvent::ToolCallStarted{call_id:call_id.clone(),tool_id:call.tool_id().to_owned()};
                            let result=responder.respond(call).await?;
                            responder.authorize_delivery(&result).await?;
                            let response=state.broker.tool_response(&result).map_err(|e| classify_protocol(e, Failure::ProtocolSdk))?;
                            yield ProviderEvent::ToolCallCompleted{call_id,arguments};
                            response
                        }
                    };
                    transport.write_frame(response).await?;
                } else {
                    if value["method"]=="_x.ai/session_notification" && value["params"]["update"]["sessionUpdate"]=="retry_state" {
                        Self::retry_notification(&value,&session,&mut retry_notifications,MAX_RETRY_NOTIFICATIONS)?;
                        continue;
                    }
                    if value["method"]=="session/update" && value["params"]["update"]["sessionUpdate"]=="config_option_update" {
                        let update=&value["params"]["update"];
                        if value["params"]["sessionId"]!=session || value.get("id").is_some() || !Self::option_matches(update,"model",registration.model()) || !Self::option_matches(update,"reasoning_effort",registration.reasoning_effort().as_str()) {Err(classified(Failure::ProtocolModelMismatch))?;}
                        continue;
                    }
                    if value["method"]=="_x.ai/session_notification" && value["params"]["update"]["sessionUpdate"]=="model_changed" {
                        let update=&value["params"]["update"];
                        if update["model_id"]!=registration.model() || update["reasoning_effort"]!=registration.reasoning_effort().as_str() {Err(classified(Failure::ProtocolModelMismatch))?;}
                    }
                    if let Some(text)=Self::notification(&value,Some(&session),false,&mut tool_ids)? { yield ProviderEvent::TextDelta{text}; }
                }
            }
        }))
    }
}
