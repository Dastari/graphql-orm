//! `AiProvider` dispatch, stream validation, and run/session lifecycle implementation.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use sha2::{Digest, Sha256};
use tokio::sync::Mutex;

use super::prompt_input::AiGrokAcpPromptInput;
use super::provider::{AiGrokAcpProvider, TurnGuard, rejected, timeout};
use crate::providers::admission::AdmissionRefusal;
use crate::{
    AiCapabilityDeliveryMode, AiProvider, AiProviderDispatchOutcome, AiProviderRunBinding,
    AiProviderRunCloseOutcome, AiProviderRunCloseReason, AiProviderRunInterruptOutcome,
    AiProviderSessionCursor, AiProviderSessionDescriptor, ModelRequest, ProviderCapabilities,
    ProviderDynamicToolResponder, ProviderError, ProviderEvent, ProviderEventStream, ProviderKind,
    ProviderRequestContext,
};

// A malformed argument event is admissible only after the coordinator returned
// its exact durable rejection. Keep hashes rather than another copy of content.
struct RejectionTrackingResponder {
    inner: Arc<dyn ProviderDynamicToolResponder>,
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
        self.inner.authorize_delivery(result).await
    }

    async fn respond(
        &self,
        call: crate::ProviderDynamicToolCall,
    ) -> Result<crate::ProviderDynamicToolResult, ProviderError> {
        self.inner.respond(call).await
    }

    async fn reject_invalid_arguments(
        &self,
        call: crate::ProviderInvalidDynamicToolCall,
    ) -> Result<crate::ProviderDynamicToolResult, ProviderError> {
        let call_id = call.call_id().to_owned();
        let tool_id = call.tool_id().to_owned();
        let digest = argument_digest(call.rejected_arguments())?;
        let mut rejected_calls = self.rejected.lock().await;
        if rejected_calls.len() >= crate::providers::grok_acp::MAX_SDK_CALLS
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

impl AiGrokAcpProvider {
    async fn start_turn(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, AdmissionRefusal> {
        // The request is admitted in its marker form, which holds no
        // reference data: validation, session binding and activation see
        // nothing resolved. For a registration that opted in, what the
        // references resolved to stays in the non-`Clone` prompt input, which
        // is moved to the process for its one `session/prompt` write. A
        // process that does not take it sends the markers.
        let (request, references) = dispatch.into_unavailable_parts();
        let binding = self.validate_context(&request, &context)?;
        let delivery = self.registration.resolved_entity_reference_delivery();
        let input = AiGrokAcpPromptInput::from_parts(request, &references, delivery);
        drop(references);
        let session = context.provider_session().ok_or_else(rejected)?;
        let guard = self.activate(binding, session).await?;
        let entry = guard.entry.clone();
        let deadline = tokio::time::Instant::now() + self.turn_timeout;
        let responder = Arc::new(RejectionTrackingResponder {
            inner: responder,
            rejected: Mutex::new(BTreeMap::new()),
        });
        // The prompt input's freshness bound started at resolution, so it
        // already includes validation, launch admission, launch and resume
        // above. The process checks it again at the write.
        let process = entry.process.process().clone();
        let mut stream = tokio::time::timeout_at(deadline, async {
            if delivery.is_some() {
                process.prompt_dispatch(input, responder.clone()).await
            } else {
                // Not opted in: the process is given marker text and never
                // sees the prompt input.
                process
                    .prompt(input.into_unavailable_text(), responder.clone())
                    .await
            }
        })
        .await
        .map_err(|_| timeout())??;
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
        Ok(Box::pin(async_stream::try_stream! {
            let mut calls=BTreeMap::new();
            let mut guard=guard;
            let mut started=false; let mut usage=false; let mut completed=false; let mut bytes=0usize;
            while let Some(event)=tokio::time::timeout_at(deadline,stream.next()).await.map_err(|_|timeout())? {
                let event=event?;
                if completed {Err(rejected())?;}
                match &event {
                    ProviderEvent::ResponseStarted{..} if !started=>started=true,
                    ProviderEvent::TextDelta{text} if started&&!usage=>{bytes=bytes.checked_add(text.len()).ok_or_else(rejected)?;if bytes>16*1024*1024{Err(rejected())?;}},
                    ProviderEvent::ToolCallStarted { call_id, tool_id } if started && !usage => {
                        if call_id.is_empty()
                            || call_id.len() > 1024
                            || !call_id.bytes().all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
                            || calls.len() >= crate::providers::grok_acp::MAX_SDK_CALLS
                            || calls.contains_key(call_id)
                            || !tools.contains_key(tool_id)
                        {
                            Err(rejected())?;
                        }
                        calls.insert(call_id.clone(), (tool_id.clone(), false));
                    },
                    ProviderEvent::ToolCallCompleted { call_id, arguments } if started && !usage => {
                        let (tool_id, complete) = calls.get_mut(call_id).ok_or_else(rejected)?;
                        if *complete { Err(rejected())?; }
                        let offer = tools.get(tool_id).ok_or_else(rejected)?;
                        if crate::ProviderDynamicToolCall::from_offer(
                            "validated-turn", call_id.clone(), offer, arguments.clone()
                        ).is_err() {
                            let digest = argument_digest(arguments)?;
                            if responder.rejected.lock().await.get(call_id) != Some(&(tool_id.clone(), digest)) {
                                Err(rejected())?;
                            }
                        }
                        *complete = true;
                    },
                    ProviderEvent::Usage{input_tokens,output_tokens,cached_input_tokens} if started&&!usage&&calls.values().all(|(_,complete)|*complete)=>{if *input_tokens>crate::providers::grok_acp::MAX_USAGE_TOKENS||*output_tokens>crate::providers::grok_acp::MAX_USAGE_TOKENS||cached_input_tokens>input_tokens{Err(rejected())?;}usage=true;},
                    ProviderEvent::ResponseCompleted{..} if usage=>completed=true,
                    _=>Err(rejected())?,
                }
                yield event;
            }
            if !completed {Err(rejected())?;}
            guard.complete=true;
        }))
    }
}

#[async_trait]
impl AiProvider for AiGrokAcpProvider {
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
        ProviderCapabilities {
            capability_delivery_modes: [AiCapabilityDeliveryMode::FixedBroker]
                .into_iter()
                .collect(),
            streaming: true,
            custom_tools: true,
            parallel_tool_calls: true,
            provider_retained_continuation: true,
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

    async fn stream(
        &self,
        _request: crate::ModelDispatchRequest,
        _context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(ProviderError::Unsupported)
    }

    async fn stream_with_dynamic_tools(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.start_turn(dispatch, context, responder)
            .await
            .map_err(Into::into)
    }

    /// As the default, except that a refusal which left the stored session
    /// unused is reported as not dispatched. Every other error of the turn
    /// may have followed the prompt and stays uncertain.
    async fn dispatch_with_dynamic_tools(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        responder: Arc<dyn ProviderDynamicToolResponder>,
    ) -> AiProviderDispatchOutcome {
        if let Err(error) = self.prepare_dispatch(request.request(), &context).await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        if let Err(error) = context.authorize_tool_source_delivery().await {
            return AiProviderDispatchOutcome::RejectedBeforeDispatch(error);
        }
        match self.start_turn(request, context, responder).await {
            Ok(stream) => AiProviderDispatchOutcome::Dispatched(stream),
            Err(refusal @ AdmissionRefusal::SessionUnused(_)) => {
                AiProviderDispatchOutcome::RejectedBeforeDispatch(refusal.into())
            }
            Err(AdmissionRefusal::Other(error)) => {
                AiProviderDispatchOutcome::FailedAfterPossibleDispatch(error)
            }
        }
    }

    async fn interrupt_run(
        &self,
        binding: &AiProviderRunBinding,
    ) -> Result<AiProviderRunInterruptOutcome, ProviderError> {
        let pending = self.cancel_pending(binding)?;
        let entry = self.entries.lock().await.get(binding).cloned();
        let Some(entry) = entry else {
            return Ok(if pending {
                AiProviderRunInterruptOutcome::Requested
            } else {
                AiProviderRunInterruptOutcome::NotActive
            });
        };
        let result =
            tokio::time::timeout(Duration::from_secs(5), entry.process.process().cancel()).await;
        entry.process.terminate();
        result.map_err(|_| timeout())??;
        Ok(AiProviderRunInterruptOutcome::Requested)
    }

    async fn close_run(
        &self,
        binding: &AiProviderRunBinding,
        _reason: AiProviderRunCloseReason,
    ) -> Result<AiProviderRunCloseOutcome, ProviderError> {
        let pending = self.cancel_pending(binding)?;
        match self.entries.lock().await.remove(binding) {
            Some(entry) => {
                entry.process.terminate();
                Ok(AiProviderRunCloseOutcome::Closed)
            }
            None => Ok(if pending {
                AiProviderRunCloseOutcome::Closed
            } else {
                AiProviderRunCloseOutcome::NotActive
            }),
        }
    }

    async fn create_empty_session(
        &self,
        binding: &AiProviderRunBinding,
        descriptor: &AiProviderSessionDescriptor,
        request: &ModelRequest,
    ) -> Result<AiProviderSessionCursor, ProviderError> {
        self.registration.validate_request(request)?;
        if !self.registration.matches(descriptor) {
            return Err(rejected());
        }
        let entry = self.entry(*binding).await?;
        let mut guard = TurnGuard {
            entry: entry.clone(),
            complete: false,
        };
        let mut cursor = entry.cursor.lock().await;
        if cursor.is_some() {
            return Err(rejected());
        }
        let created = tokio::time::timeout(
            self.startup_timeout,
            entry.process.process().create_empty_session(),
        )
        .await
        .map_err(|_| timeout())
        .and_then(|result| result);
        let created = match created {
            Ok(value) => value,
            Err(error) => {
                entry.process.terminate();
                return Err(error);
            }
        };
        if created.kind() != self.registration.cursor_kind() {
            entry.process.terminate();
            return Err(rejected());
        }
        *cursor = Some(created.clone());
        entry.newly_created.store(true, Ordering::Release);
        guard.complete = true;
        Ok(created)
    }

    async fn discard_empty_session(
        &self,
        binding: &AiProviderRunBinding,
        descriptor: &AiProviderSessionDescriptor,
        cursor: &AiProviderSessionCursor,
    ) -> Result<(), ProviderError> {
        if !self.registration.matches(descriptor) {
            return Err(rejected());
        }
        let entry = self
            .entries
            .lock()
            .await
            .remove(binding)
            .ok_or_else(rejected)?;
        if entry.cursor.lock().await.as_ref() != Some(cursor)
            || !entry.newly_created.load(Ordering::Acquire)
        {
            entry.process.terminate();
            return Err(rejected());
        }
        let result = tokio::time::timeout(
            self.startup_timeout,
            entry.process.process().delete_session(cursor),
        )
        .await
        .map_err(|_| timeout());
        entry.process.terminate();
        result?
    }
}
