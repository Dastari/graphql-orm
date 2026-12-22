//! `AiProvider` dispatch, stream validation, usage-details recording (D3(a)),
//! and run lifecycle implementation for Claude Code.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use async_trait::async_trait;
use futures::StreamExt;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use super::deletion::delete_session;
use super::prompt_input::AiClaudeCodePromptInput;
use super::provider::{
    AiClaudeCodeProvider, BindingSlot, Entry, Launch, rejected, remove_exact_entry, timeout,
};
use crate::providers::admission::AdmissionRefusal;
use crate::{
    AiCapabilityDeliveryMode, AiHarnessDriverKind, AiProvider, AiProviderDispatchOutcome,
    AiProviderRunBinding, AiProviderRunCloseOutcome, AiProviderRunCloseReason,
    AiProviderRunInterruptOutcome, AiProviderSessionCursor, AiProviderSessionDescriptor,
    AiUsageRecordingDetails, ModelRequest, ProviderCapabilities, ProviderDynamicToolResponder,
    ProviderError, ProviderEvent, ProviderEventStream, ProviderKind, ProviderRequestContext,
};

struct RejectionTrackingResponder {
    inner: Arc<dyn ProviderDynamicToolResponder>,
    entry: Arc<Entry>,
    rejected: Mutex<BTreeMap<String, (String, [u8; 32])>>,
}

fn argument_digest(arguments: &serde_json::Value) -> Result<[u8; 32], ProviderError> {
    let encoded = serde_json::to_vec(arguments).map_err(|_| rejected())?;
    if encoded.len() > 16 * 1024 * 1024 {
        return Err(rejected());
    }
    Ok(Sha256::digest(encoded).into())
}

#[async_trait]
impl ProviderDynamicToolResponder for RejectionTrackingResponder {
    async fn authorize_delivery(
        &self,
        result: &crate::ProviderDynamicToolResult,
    ) -> Result<(), ProviderError> {
        if self.entry.is_terminated() {
            return Err(ProviderError::Cancelled);
        }
        self.inner.authorize_delivery(result).await
    }

    async fn respond(
        &self,
        call: crate::ProviderDynamicToolCall,
    ) -> Result<crate::ProviderDynamicToolResult, ProviderError> {
        if self.entry.is_terminated() {
            return Err(ProviderError::Cancelled);
        }
        self.inner.respond(call).await
    }

    async fn reject_invalid_arguments(
        &self,
        call: crate::ProviderInvalidDynamicToolCall,
    ) -> Result<crate::ProviderDynamicToolResult, ProviderError> {
        if self.entry.is_terminated() {
            return Err(ProviderError::Cancelled);
        }
        let call_id = call.call_id().to_owned();
        let tool_id = call.tool_id().to_owned();
        let digest = argument_digest(call.rejected_arguments())?;
        let mut rejected_calls = self.rejected.lock().await;
        if rejected_calls.len() >= crate::providers::claude_code::MAX_SDK_CALLS
            || rejected_calls.contains_key(&call_id)
        {
            return Err(rejected());
        }
        let result = self.inner.reject_invalid_arguments(call).await?;
        if result.call_id() != call_id || result.tool_id() != tool_id {
            return Err(rejected());
        }
        rejected_calls.insert(call_id, (tool_id, digest));
        Ok(result)
    }
}

impl AiClaudeCodeProvider {
    async fn dispatch_turn(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Option<Arc<dyn ProviderDynamicToolResponder>>,
    ) -> AiProviderDispatchOutcome {
        let (request, references) = dispatch.into_unavailable_parts();
        let binding = match self.validate_context(&request, &context) {
            Ok(binding) => binding,
            Err(error) => return AiProviderDispatchOutcome::RejectedBeforeDispatch(error),
        };
        if self.registration.tools().is_empty() != responder.is_none() {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(ProviderError::Unsupported);
        }
        if let Err(error) = context.authorize_tool_source_delivery().await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        let usage_channel = context.usage_details_channel();
        let delivery = self.registration.resolved_entity_reference_delivery();
        let input = AiClaudeCodePromptInput::from_parts(request, &references, delivery);
        drop(references);

        // Pre-dispatch: launch + initialize control/MCP handshake. Any failure
        // here proves no business input crossed transport.
        let guard = match self.activate(binding, context.provider_session()).await {
            Ok(guard) => guard,
            Err(refusal) => {
                return AiProviderDispatchOutcome::RejectedBeforeDispatch(refusal.into());
            }
        };

        let entry = guard.entry.clone();
        let process = entry.process.process().clone();
        let deadline = tokio::time::Instant::now() + self.turn_timeout;
        let tracking_responder = responder.map(|inner| {
            Arc::new(RejectionTrackingResponder {
                inner,
                entry: entry.clone(),
                rejected: Mutex::new(BTreeMap::new()),
            })
        });
        let dynamic_responder: Option<Arc<dyn ProviderDynamicToolResponder>> = tracking_responder
            .as_ref()
            .map(|r| Arc::clone(r) as Arc<dyn ProviderDynamicToolResponder>);

        let prompt_result = if entry.is_terminated() {
            Err(ProviderError::Cancelled)
        } else {
            tokio::time::timeout_at(deadline, async {
                if delivery.is_some() {
                    process.prompt_dispatch(input, dynamic_responder).await
                } else {
                    process
                        .prompt(input.into_unavailable_text(), dynamic_responder)
                        .await
                }
            })
            .await
            .map_err(|_| timeout())
            .and_then(|result| result)
        };

        let mut stream = match prompt_result {
            Ok(stream) => stream,
            Err(error) => {
                // The process was started, whatever it says.
                let error = AdmissionRefusal::from(error).into();
                let dispatched = process.dispatch_started();
                // Dropping `guard` kills the process tree and removes the exact entry immediately.
                drop(guard);
                return if dispatched {
                    AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error)
                } else {
                    AiProviderDispatchOutcome::RejectedBeforeDispatch(error)
                };
            }
        };

        let tools = self
            .registration
            .tools()
            .iter()
            .cloned()
            .map(|tool| {
                (
                    tool.tool_id.clone(),
                    crate::provider::ModelToolOffer::new(tool),
                )
            })
            .collect::<BTreeMap<_, _>>();
        let provider_instance_id = self.registration.provider_instance_id().cloned();
        let maximum_model_calls = u64::from(self.registration.maximum_model_calls());
        let process_for_usage = process;

        let validated: ProviderEventStream = Box::pin(async_stream::try_stream! {
            let mut calls = BTreeMap::new();
            let mut guard = guard;
            let entry = guard.entry.clone();
            let mut started = false;
            let mut usage_seen = false;
            let mut completed = false;
            let mut bytes = 0usize;

            loop {
                if entry.is_terminated() {
                    Err(ProviderError::Cancelled)?;
                }
                let notified = entry.interrupt_notified();
                let next_event = tokio::select! {
                    biased;
                    () = notified => Err(ProviderError::Cancelled),
                    item = tokio::time::timeout_at(deadline, stream.next()) => {
                        item.map_err(|_| timeout())
                    }
                }?;
                let Some(event) = next_event else {
                    break;
                };
                if entry.is_terminated() {
                    Err(ProviderError::Cancelled)?;
                }
                let event = event?;
                if entry.is_terminated() {
                    Err(ProviderError::Cancelled)?;
                }
                if completed {
                    Err(rejected())?;
                }
                match &event {
                    ProviderEvent::ResponseStarted { .. } if !started => started = true,
                    ProviderEvent::TextDelta { text } if started && !usage_seen => {
                        bytes = bytes.checked_add(text.len()).ok_or_else(rejected)?;
                        if bytes > 16 * 1024 * 1024 {
                            Err(rejected())?;
                        }
                    }
                    ProviderEvent::ToolCallStarted { call_id, tool_id } if started && !usage_seen => {
                        if call_id.is_empty()
                            || call_id.len() > 1024
                            || !call_id
                                .bytes()
                                .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
                            || calls.len() >= crate::providers::claude_code::MAX_SDK_CALLS
                            || calls.contains_key(call_id)
                            || !tools.contains_key(tool_id)
                        {
                            Err(rejected())?;
                        }
                        calls.insert(call_id.clone(), (tool_id.clone(), false));
                    }
                    ProviderEvent::ToolCallCompleted { call_id, arguments }
                        if started && !usage_seen =>
                    {
                        let (tool_id, complete) = calls.get_mut(call_id).ok_or_else(rejected)?;
                        if *complete {
                            Err(rejected())?;
                        }
                        let offer = tools.get(tool_id).ok_or_else(rejected)?;
                        if crate::ProviderDynamicToolCall::from_offer(
                            "validated-turn",
                            call_id.clone(),
                            offer,
                            arguments.clone(),
                        )
                        .is_err()
                        {
                            let digest = argument_digest(arguments)?;
                            let verified = match &tracking_responder {
                                Some(tracker) => {
                                    tracker.rejected.lock().await.get(call_id)
                                        == Some(&(tool_id.clone(), digest))
                                }
                                None => false,
                            };
                            if !verified {
                                Err(rejected())?;
                            }
                        }
                        *complete = true;
                    }
                    ProviderEvent::Usage {
                        input_tokens,
                        output_tokens,
                        cached_input_tokens,
                    } if started && !usage_seen && calls.values().all(|(_, complete)| *complete) => {
                        if *input_tokens > crate::providers::claude_code::MAX_USAGE_TOKENS
                            || *output_tokens > crate::providers::claude_code::MAX_USAGE_TOKENS
                            || cached_input_tokens > input_tokens
                        {
                            Err(rejected())?;
                        }
                        // Authoritative turn usage details are mandatory: never fall
                        // back to `0` cache-write tokens on a custom/forwarding wrapper.
                        let Some(wire_usage) = process_for_usage.take_turn_usage() else {
                            Err(ProviderError::Classified(
                                crate::AiProviderFailureCategory::UsageIncomplete,
                            ))?;
                            unreachable!();
                        };
                        if wire_usage.model_calls == 0 {
                            Err(ProviderError::Classified(
                                crate::AiProviderFailureCategory::UsageInvalid,
                            ))?;
                        }
                        if wire_usage.model_calls > maximum_model_calls {
                            Err(ProviderError::Classified(
                                crate::AiProviderFailureCategory::ExecutionLimit,
                            ))?;
                        }
                        if wire_usage.input_tokens != *input_tokens
                            || wire_usage.output_tokens != *output_tokens
                            || wire_usage.cached_input_tokens != *cached_input_tokens
                            || wire_usage.reasoning_output_tokens != 0
                            || wire_usage
                                .cached_input_tokens
                                .checked_add(wire_usage.cache_write_input_tokens)
                                .is_none_or(|sum| sum > wire_usage.input_tokens)
                        {
                            Err(ProviderError::Classified(
                                crate::AiProviderFailureCategory::UsageInvalid,
                            ))?;
                        }
                        if entry.is_terminated() {
                            Err(ProviderError::Cancelled)?;
                        }
                        if let Some(channel) = &usage_channel {
                            let mut details = AiUsageRecordingDetails::new()
                                .with_cache_write_input_tokens(wire_usage.cache_write_input_tokens)
                                .with_reasoning_output_tokens(0)
                                .with_harness_kind(AiHarnessDriverKind::claude_code());
                            if let Some(instance_id) = &provider_instance_id {
                                details = details.with_provider_instance_id(instance_id.clone());
                            }
                            channel.record(details)?;
                        }
                        usage_seen = true;
                    }
                    ProviderEvent::ResponseCompleted { .. } if usage_seen => completed = true,
                    _ => Err(rejected())?,
                }
                if entry.is_terminated() {
                    Err(ProviderError::Cancelled)?;
                }
                yield event;
            }
            if entry.is_terminated() {
                Err(ProviderError::Cancelled)?;
            }
            if !completed {
                Err(ProviderError::Classified(
                    crate::AiProviderFailureCategory::UsageIncomplete,
                ))?;
            }
            guard.complete = true;
        });

        AiProviderDispatchOutcome::Dispatched(validated)
    }
}

#[async_trait]
impl AiProvider for AiClaudeCodeProvider {
    fn adapter_id(&self) -> crate::ProviderAdapterId {
        crate::ProviderAdapterId::for_registered_profile(
            ProviderKind::LocalHarness,
            self.registration.provider_profile_id(),
        )
    }

    fn capabilities(&self) -> ProviderCapabilities {
        if !self.is_admitted() {
            return ProviderCapabilities::default();
        }
        let has_tools = !self.registration.tools().is_empty();
        ProviderCapabilities {
            capability_delivery_modes: if has_tools {
                [AiCapabilityDeliveryMode::FixedBroker]
                    .into_iter()
                    .collect()
            } else {
                Default::default()
            },
            streaming: true,
            custom_tools: has_tools,
            parallel_tool_calls: has_tools,
            // Without retained sessions, supervised park/resume is refused at
            // plan time.
            provider_retained_continuation: self.registration.retained_sessions().is_some(),
            stateless_continuation: false,
            local: true,
            maximum_context_tokens: None,
            maximum_output_tokens: Some(self.registration.maximum_output_tokens()),
            reasoning_effort_profiles: vec![self.registration.effort_profile().clone()],
            ..Default::default()
        }
    }

    async fn prepare_dispatch(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<(), ProviderError> {
        self.validate_context(request, context).map(|_| ())
    }

    async fn dispatch(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> AiProviderDispatchOutcome {
        self.dispatch_turn(request, context, None).await
    }

    async fn stream(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        match self.dispatch(request, context).await {
            AiProviderDispatchOutcome::Dispatched(stream) => Ok(stream),
            AiProviderDispatchOutcome::RejectedBeforeDispatch(error)
            | AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => Err(error),
        }
    }

    async fn dispatch_with_dynamic_tools(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> AiProviderDispatchOutcome {
        self.dispatch_turn(request, context, Some(responder)).await
    }

    async fn stream_with_dynamic_tools(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        match self
            .dispatch_with_dynamic_tools(request, context, responder)
            .await
        {
            AiProviderDispatchOutcome::Dispatched(stream) => Ok(stream),
            AiProviderDispatchOutcome::RejectedBeforeDispatch(error)
            | AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error) => Err(error),
        }
    }

    async fn interrupt_run(
        &self,
        binding: &AiProviderRunBinding,
    ) -> Result<AiProviderRunInterruptOutcome, ProviderError> {
        let entry = {
            let map = self.table.lock().map_err(|_| rejected())?;
            match map.get(binding) {
                Some(BindingSlot::Launching(pending)) => {
                    pending.cancelled.store(true, Ordering::Release);
                    pending.wake.notify_waiters();
                    return Ok(AiProviderRunInterruptOutcome::Requested);
                }
                Some(BindingSlot::Installed(entry)) => {
                    // Mark interrupted & wake active stream immediately under the
                    // same lock before awaiting bounded interrupt write.
                    entry.mark_interrupted();
                    entry.clone()
                }
                None => return Ok(AiProviderRunInterruptOutcome::NotActive),
            }
        };
        let result =
            tokio::time::timeout(self.interrupt_timeout, entry.process.process().interrupt()).await;
        // Whole-tree kill ALWAYS executes after bounded interrupt wait;
        // interrupt is never settled proof.
        entry.process.terminate();
        remove_exact_entry(&self.table, binding, &entry);
        result.map_err(|_| timeout())??;
        Ok(AiProviderRunInterruptOutcome::Requested)
    }

    async fn close_run(
        &self,
        binding: &AiProviderRunBinding,
        _reason: AiProviderRunCloseReason,
    ) -> Result<AiProviderRunCloseOutcome, ProviderError> {
        let entry = {
            let mut map = self.table.lock().map_err(|_| rejected())?;
            match map.get(binding) {
                Some(BindingSlot::Launching(pending)) => {
                    pending.cancelled.store(true, Ordering::Release);
                    pending.wake.notify_waiters();
                    return Ok(AiProviderRunCloseOutcome::Closed);
                }
                Some(BindingSlot::Installed(entry)) => {
                    let entry = entry.clone();
                    entry.mark_interrupted();
                    map.remove(binding);
                    entry
                }
                None => return Ok(AiProviderRunCloseOutcome::NotActive),
            }
        };
        entry.process.terminate();
        Ok(AiProviderRunCloseOutcome::Closed)
    }

    async fn create_empty_session(
        &self,
        binding: &AiProviderRunBinding,
        descriptor: &AiProviderSessionDescriptor,
        request: &ModelRequest,
    ) -> Result<AiProviderSessionCursor, ProviderError> {
        self.check_admission()?;
        self.registration.validate_request(request)?;
        let cursor_kind = self
            .registration
            .cursor_kind()
            .ok_or(ProviderError::Unsupported)?;
        if !self.registration.matches(descriptor) {
            return Err(rejected());
        }
        let entry = self.entry(*binding, Launch::CreateRetained).await?;
        // Until `complete`, dropping the guard kills the process, and dropping
        // the entry then removes the unused working directory.
        let mut guard = self.guard(*binding, entry.clone());
        self.initialize(&entry).await?;
        let retained = entry.retained.as_ref().ok_or_else(rejected)?;
        let cursor = AiProviderSessionCursor::new(cursor_kind, retained.session_id.to_string())
            .map_err(|_| rejected())?;
        retained.lock.keep();
        retained.newly_created.store(true, Ordering::Release);
        guard.complete = true;
        Ok(cursor)
    }

    async fn discard_empty_session(
        &self,
        binding: &AiProviderRunBinding,
        descriptor: &AiProviderSessionDescriptor,
        cursor: &AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        let session_id = self.registration.session_id(cursor)?;
        let retained = self
            .registration
            .retained_sessions()
            .ok_or(ProviderError::Unsupported)?;
        if !self.registration.matches(descriptor) {
            return Err(rejected());
        }
        // Takes the entry only if its session is exactly this one and unused.
        let entry = self.created_entry(binding, session_id)?;
        entry.mark_interrupted();
        entry.process.terminate();
        remove_exact_entry(&self.table, binding, &entry);
        // Ends the hold on the session's storage, which the deletion needs.
        drop(entry);
        delete_session(retained, session_id).await
    }
}
