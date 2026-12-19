//! Prompt dispatch framing, resolved-write fencing, and stream-json turn
//! normalization.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use serde_json::{Value, json};

use super::notifications::{
    TurnMessageState, attest_system_init, handle_assistant_frame, handle_stream_event,
    handle_system_non_init, handle_user_frame, ignore_unknown_notification,
    validate_rate_limit_event, validate_result_envelope, validate_stream_reconciliation,
};
use super::process::AiClaudeCodeWireProcess;
use crate::providers::claude_code::{
    AiClaudeCodeSdkBroker, AiClaudeCodeSdkInbound, AiClaudeCodeUsage, MAX_FRAME_BYTES,
    MAX_USAGE_TOKENS, classified, classify_protocol, rejected,
};
use crate::providers::claude_code_provider::AiClaudeCodePromptInput;
use crate::{
    AiProviderFailureCategory as Failure, ProviderDynamicToolResponder, ProviderError,
    ProviderEvent, ProviderEventStream,
};

pub(super) enum PromptText {
    Plain(Vec<String>),
    Dispatch(AiClaudeCodePromptInput),
}

impl AiClaudeCodeWireProcess {
    pub(super) async fn send_prompt(
        &self,
        input: PromptText,
        responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
    ) -> Result<ProviderEventStream, ProviderError> {
        if self.interrupted.load(Ordering::Acquire) {
            return Err(ProviderError::Cancelled);
        }
        let maximum = self.registration.maximum_input_bytes();
        // Pre-write admission check on marker text before modifying state or
        // flipping `dispatch_started`.
        match &input {
            PromptText::Plain(text) => Self::literal_prompt(text.clone(), maximum)?,
            PromptText::Dispatch(input) => Self::literal_prompt(input.unavailable_text(), maximum)?,
        };
        let mut state = self.state.clone().lock_owned().await;
        if !state.initialized
            || state.prompted
            || !state
                .broker
                .as_ref()
                .is_none_or(AiClaudeCodeSdkBroker::is_discovery_complete)
        {
            return Err(rejected());
        }
        if state.broker.is_some() != responder.is_some() {
            return Err(ProviderError::Unsupported);
        }

        let response_id = format!("claude-{}", uuid::Uuid::new_v4());
        if let Some(broker) = state.broker.as_mut() {
            broker.bind_prompt(response_id.clone())?;
        }

        let build_frame = |text: Vec<String>| -> Result<(Vec<u8>, Value), ProviderError> {
            let content = Value::Array(Self::literal_prompt(text, maximum)?);
            let mut bytes = serde_json::to_vec(&json!({
                "type": "user",
                "message": {
                    "role": "user",
                    "content": content,
                }
            }))
            .map_err(|_| rejected())?;
            bytes.push(b'\n');
            if bytes.len() > MAX_FRAME_BYTES {
                return Err(ProviderError::InvalidRequest);
            }
            Ok((bytes, content))
        };

        let ((marker_bytes, marker_content), resolved) = match input {
            PromptText::Plain(text) => (build_frame(text)?, None),
            PromptText::Dispatch(input) => {
                let markers = build_frame(input.unavailable_text())?;
                let (text, deadline) =
                    input.into_wire_text(|candidate| build_frame(candidate.to_vec()).is_ok());
                let resolved = deadline.and_then(|deadline| {
                    let (bytes, content) = build_frame(text).ok()?;
                    Some((bytes, content, deadline))
                });
                (markers, resolved)
            }
        };

        if self.interrupted.load(Ordering::Acquire) {
            return Err(ProviderError::Cancelled);
        }

        state.prompted = true;
        let mut written = false;
        let mut expected_user_content = marker_content;
        if let Some((resolved_bytes, resolved_content, deadline)) = resolved {
            let dispatch_started = self.dispatch_started.clone();
            match self
                .fence
                .write_resolved_frame(resolved_bytes, deadline, move || {
                    dispatch_started.store(true, Ordering::Release);
                })
                .await
            {
                crate::entity_references::ResolvedWrite::Completed(result) => {
                    result?;
                    written = true;
                    expected_user_content = resolved_content;
                }
                // Stale before the transport write began: send marker frame.
                crate::entity_references::ResolvedWrite::NotStarted => {}
                // Expired while write was in progress (including late Ready(Ok)):
                // fence is poisoned; refuse all further writes (including interrupt)
                // and kill.
                crate::entity_references::ResolvedWrite::Abandoned => {
                    self.fence.poison();
                    return Err(classified(Failure::Timeout));
                }
            }
        }
        if !written {
            self.dispatch_started.store(true, Ordering::Release);
            self.transport.write_frame(marker_bytes).await?;
        }

        let transport = self.transport.clone();
        let registration = self.registration.clone();
        let accepted_by_provider = self.accepted_by_provider.clone();
        let interrupted = self.interrupted.clone();
        let interrupt_wake = self.interrupt_wake.clone();
        let last_usage = self.last_usage.clone();
        let quota_observer = self.quota_observer.clone();

        Ok(Box::pin(async_stream::try_stream! {
            let mut turn = TurnMessageState {
                expected_user_content,
                ..Default::default()
            };
            loop {
                if interrupted.load(Ordering::Acquire) {
                    Err(ProviderError::Cancelled)?;
                }
                let notified = interrupt_wake.notified();
                let (bytes, value) = tokio::select! {
                    biased;
                    () = notified => Err(ProviderError::Cancelled),
                    frame = Self::read_json(transport.as_ref(), &mut state) => frame,
                }?;
                if interrupted.load(Ordering::Acquire) {
                    Err(ProviderError::Cancelled)?;
                }
                match value["type"].as_str() {
                    Some("control_request") => {
                        let subtype = value["request"]["subtype"].as_str();
                        if subtype != Some("mcp_message") {
                            // Tier 1 hard refusal: can_use_tool, hook_callback,
                            // elicitation, or any unknown control_request.
                            Err(rejected())?;
                        }
                        let system_init_verified = state.system_init_verified;
                        let Some(broker) = state.broker.as_mut() else {
                            Err(classified(Failure::ProtocolNativeTool))?;
                            unreachable!();
                        };
                        let Some(responder) = &responder else {
                            Err(rejected())?;
                            unreachable!();
                        };
                        let response = match broker
                            .accept(&bytes)
                            .map_err(|e| classify_protocol(e, Failure::ProtocolSdk))?
                        {
                            AiClaudeCodeSdkInbound::Response(response) => response,
                            AiClaudeCodeSdkInbound::InvalidToolCall(call) => {
                                if !system_init_verified
                                    || !turn.user_replay_seen
                                    || !turn.response_started_emitted
                                {
                                    Err(rejected())?;
                                }
                                if interrupted.load(Ordering::Acquire) {
                                    Err(ProviderError::Cancelled)?;
                                }
                                let call_id = call.call_id().to_owned();
                                let arguments = call.rejected_arguments().clone();
                                yield ProviderEvent::ToolCallStarted {
                                    call_id: call_id.clone(),
                                    tool_id: call.tool_id().to_owned(),
                                };
                                if interrupted.load(Ordering::Acquire) {
                                    Err(ProviderError::Cancelled)?;
                                }
                                let result = responder.reject_invalid_arguments(call).await?;
                                if interrupted.load(Ordering::Acquire) {
                                    Err(ProviderError::Cancelled)?;
                                }
                                let response = broker
                                    .tool_response(&result)
                                    .map_err(|e| classify_protocol(e, Failure::ProtocolSdk))?;
                                turn.completed_broker_tool_calls += 1;
                                yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                                response
                            }
                            AiClaudeCodeSdkInbound::ToolCall(call) => {
                                if !system_init_verified
                                    || !turn.user_replay_seen
                                    || !turn.response_started_emitted
                                {
                                    Err(rejected())?;
                                }
                                if interrupted.load(Ordering::Acquire) {
                                    Err(ProviderError::Cancelled)?;
                                }
                                let call_id = call.call_id().to_owned();
                                let arguments = call.arguments().clone();
                                yield ProviderEvent::ToolCallStarted {
                                    call_id: call_id.clone(),
                                    tool_id: call.tool_id().to_owned(),
                                };
                                if interrupted.load(Ordering::Acquire) {
                                    Err(ProviderError::Cancelled)?;
                                }
                                let result = responder.respond(call).await?;
                                if interrupted.load(Ordering::Acquire) {
                                    Err(ProviderError::Cancelled)?;
                                }
                                responder.authorize_delivery(&result).await?;
                                if interrupted.load(Ordering::Acquire) {
                                    Err(ProviderError::Cancelled)?;
                                }
                                let response = broker
                                    .tool_response(&result)
                                    .map_err(|e| classify_protocol(e, Failure::ProtocolSdk))?;
                                turn.completed_broker_tool_calls += 1;
                                yield ProviderEvent::ToolCallCompleted { call_id, arguments };
                                response
                            }
                        };
                        Self::record_expected_mcp_echo(&mut state, &response)?;
                        transport.write_frame(response).await?;
                    }
                    Some("control_response") => {
                        if !Self::consume_expected_mcp_echo(&mut state, &value) {
                            Err(classified(Failure::ProtocolResponse))?;
                        }
                    }
                    Some("system") if value["subtype"].as_str() == Some("init") => {
                        if state.system_init_verified {
                            Err(rejected())?;
                        }
                        attest_system_init(&value, &registration, &mut state.session_id)?;
                        state.system_init_verified = true;
                    }
                    Some("system") => {
                        let mut unknown = state.unknown_notifications;
                        let mut session_id = state.session_id.clone();
                        handle_system_non_init(&value, bytes.len(), &mut unknown, &mut session_id)?;
                        state.unknown_notifications = unknown;
                        state.session_id = session_id;
                    }
                    Some("user") => {
                        let has_broker = state.broker.is_some();
                        let init_ok = state.system_init_verified;
                        let mut session_id = state.session_id.clone();
                        let is_replay = handle_user_frame(
                            &value,
                            has_broker,
                            init_ok,
                            &mut session_id,
                            &mut turn,
                        )?;
                        state.session_id = session_id;
                        if is_replay {
                            accepted_by_provider.store(true, Ordering::Release);
                            if !turn.response_started_emitted {
                                if interrupted.load(Ordering::Acquire) {
                                    Err(ProviderError::Cancelled)?;
                                }
                                turn.response_started_emitted = true;
                                yield ProviderEvent::ResponseStarted {
                                    response_id: Some(response_id.clone()),
                                };
                            }
                        }
                    }
                    Some("rate_limit_event") => {
                        validate_rate_limit_event(&value, &mut state.session_id)?;
                        // A session-less tick belongs only to this attested, one-turn process.
                        if state.system_init_verified && turn.user_replay_seen
                            && let Some(observer) = &quota_observer
                            && let Some(instance) = registration.provider_instance_id()
                            && let Ok(permit) = observer.try_reserve()
                            && let Some(update) = super::quota::quota_update(&value, instance)
                        {
                            permit.send(update);
                        }
                    }
                    Some("stream_event") => {
                        if !state.system_init_verified || !turn.user_replay_seen {
                            Err(rejected())?;
                        }
                        let mut session_id = state.session_id.clone();
                        let delta =
                            handle_stream_event(&value, &registration, &mut session_id, &mut turn)?;
                        state.session_id = session_id;
                        if let Some(text) = delta.filter(|text| !text.is_empty()) {
                            if interrupted.load(Ordering::Acquire) {
                                Err(ProviderError::Cancelled)?;
                            }
                            yield ProviderEvent::TextDelta { text };
                        }
                    }
                    Some("assistant") => {
                        if !state.system_init_verified || !turn.user_replay_seen {
                            Err(rejected())?;
                        }
                        let mut session_id = state.session_id.clone();
                        let deltas = handle_assistant_frame(
                            &value,
                            &registration,
                            &mut session_id,
                            &mut turn,
                        )?;
                        state.session_id = session_id;
                        for text in deltas {
                            if interrupted.load(Ordering::Acquire) {
                                Err(ProviderError::Cancelled)?;
                            }
                            yield ProviderEvent::TextDelta { text };
                        }
                    }
                    Some("result") => {
                        if !state.system_init_verified
                            || !turn.user_replay_seen
                            || state
                                .broker
                                .as_ref()
                                .is_some_and(AiClaudeCodeSdkBroker::has_pending_calls)
                        {
                            Err(classified(Failure::ProtocolToolLifecycle))?;
                        }
                        validate_result_envelope(
                            &value,
                            registration.usage_model(),
                            &mut state.session_id,
                        )?;
                        validate_stream_reconciliation(&turn)?;
                        let usage = AiClaudeCodeUsage::decode_with_tracker(
                            &value,
                            registration.usage_model(),
                            Some(&turn.usage_tracker),
                            MAX_USAGE_TOKENS,
                            MAX_USAGE_TOKENS,
                            u64::from(registration.maximum_model_calls()),
                        )?;
                        if interrupted.load(Ordering::Acquire) {
                            Err(ProviderError::Cancelled)?;
                        }
                        if let Ok(mut slot) = last_usage.lock() {
                            *slot = Some(usage);
                        } else {
                            Err(rejected())?;
                        }
                        yield ProviderEvent::Usage {
                            input_tokens: usage.input_tokens,
                            output_tokens: usage.output_tokens,
                            cached_input_tokens: usage.cached_input_tokens,
                        };
                        if interrupted.load(Ordering::Acquire) {
                            Err(ProviderError::Cancelled)?;
                        }
                        yield ProviderEvent::ResponseCompleted {
                            response_id: Some(response_id),
                        };
                        break;
                    }
                    Some(other) => {
                        let mut unknown = state.unknown_notifications;
                        let mut session_id = state.session_id.clone();
                        ignore_unknown_notification(
                            other,
                            &value,
                            bytes.len(),
                            &mut unknown,
                            &mut session_id,
                        )?;
                        state.unknown_notifications = unknown;
                        state.session_id = session_id;
                    }
                    None => Err(rejected())?,
                }
            }
        }))
    }
}
