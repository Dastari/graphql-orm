use std::collections::{BTreeMap, BTreeSet};

use serde_json::json;

use crate::{ModelRequest, ProviderError, ProviderEvent, ProviderEventStream};

use super::limits::AiLocalHarnessLimits;
use super::process::{
    AiLocalHarnessProcess, AiLocalHarnessProcessOutput, map_process_error, stop_process,
    timeout_until,
};
use super::validation::valid_event_reference;

pub(super) fn normalized_process_stream(
    mut process: Box<dyn AiLocalHarnessProcess>,
    limits: AiLocalHarnessLimits,
    maximum_input_tokens: u64,
    maximum_output_tokens: u64,
    offered_tool_ids: BTreeSet<String>,
) -> ProviderEventStream {
    Box::pin(async_stream::try_stream! {
        let deadline = tokio::time::Instant::now() + limits.turn_timeout();
        let mut buffer = Vec::new();
        let mut total_output_bytes = 0usize;
        let mut stderr_bytes = 0usize;
        let mut frame_count = 0usize;
        let mut state = HarnessEventState::new(
            maximum_input_tokens,
            maximum_output_tokens,
            offered_tool_ids,
        );
        loop {
            let observation = match timeout_until(deadline, process.next_output()).await {
                Ok(observation) => observation,
                Err(error) => {
                    stop_process(process.as_mut(), limits.shutdown_timeout()).await;
                    Err(map_process_error(error))?
                }
            };
            match observation {
                AiLocalHarnessProcessOutput::Stdout(chunk) => {
                    total_output_bytes = total_output_bytes.saturating_add(chunk.len());
                    if total_output_bytes > limits.maximum_total_output_bytes() {
                        stop_process(process.as_mut(), limits.shutdown_timeout()).await;
                        Err(ProviderError::Rejected)?;
                    }
                    buffer.extend_from_slice(&chunk);
                    loop {
                        let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') else {
                            if buffer.len() > limits.maximum_frame_bytes() {
                                stop_process(process.as_mut(), limits.shutdown_timeout()).await;
                                Err(ProviderError::Rejected)?;
                            }
                            break;
                        };
                        let mut frame = buffer.drain(..=newline).collect::<Vec<_>>();
                        frame.pop();
                        if frame.last() == Some(&b'\r') {
                            frame.pop();
                        }
                        frame_count = frame_count.saturating_add(1);
                        if frame.is_empty()
                            || frame.len() > limits.maximum_frame_bytes()
                            || frame_count > limits.maximum_frames()
                        {
                            stop_process(process.as_mut(), limits.shutdown_timeout()).await;
                            Err(ProviderError::Rejected)?;
                        }
                        let event: ProviderEvent = match serde_json::from_slice(&frame) {
                            Ok(event) => event,
                            Err(_) => {
                                stop_process(process.as_mut(), limits.shutdown_timeout()).await;
                                Err(ProviderError::Rejected)?
                            }
                        };
                        if state.accept(&event).is_err() {
                            stop_process(process.as_mut(), limits.shutdown_timeout()).await;
                            Err(ProviderError::Rejected)?;
                        }
                        yield event;
                    }
                }
                AiLocalHarnessProcessOutput::Stderr(chunk) => {
                    stderr_bytes = stderr_bytes.saturating_add(chunk.len());
                    if stderr_bytes > limits.maximum_stderr_bytes() {
                        stop_process(process.as_mut(), limits.shutdown_timeout()).await;
                        Err(ProviderError::Rejected)?;
                    }
                }
                AiLocalHarnessProcessOutput::Exited { success } => {
                    if !success || !buffer.is_empty() || !state.complete() {
                        stop_process(process.as_mut(), limits.shutdown_timeout()).await;
                        Err(ProviderError::Rejected)?;
                    }
                    break;
                }
            }
        }
    })
}

struct HarnessEventState {
    started: bool,
    usage: bool,
    completed: bool,
    maximum_input_tokens: u64,
    maximum_output_tokens: u64,
    offered_tool_ids: BTreeSet<String>,
    tool_calls: BTreeMap<String, bool>,
}

impl HarnessEventState {
    fn new(
        maximum_input_tokens: u64,
        maximum_output_tokens: u64,
        offered_tool_ids: BTreeSet<String>,
    ) -> Self {
        Self {
            started: false,
            usage: false,
            completed: false,
            maximum_input_tokens,
            maximum_output_tokens,
            offered_tool_ids,
            tool_calls: BTreeMap::new(),
        }
    }

    fn accept(&mut self, event: &ProviderEvent) -> Result<(), ()> {
        match event {
            ProviderEvent::ResponseStarted { response_id: None }
                if !self.started && !self.usage && !self.completed =>
            {
                self.started = true;
            }
            ProviderEvent::TextDelta { .. } if self.started && !self.usage && !self.completed => {}
            ProviderEvent::ToolCallStarted { call_id, tool_id }
                if self.started
                    && !self.usage
                    && !self.completed
                    && valid_event_reference(call_id)
                    && self.offered_tool_ids.contains(tool_id)
                    && self.tool_calls.len() < 64
                    && !self.tool_calls.contains_key(call_id) =>
            {
                self.tool_calls.insert(call_id.clone(), false);
            }
            ProviderEvent::ToolArgumentsDelta { call_id, .. }
                if self.started
                    && !self.usage
                    && !self.completed
                    && self.tool_calls.get(call_id) == Some(&false) => {}
            ProviderEvent::ToolCallCompleted { call_id, arguments }
                if self.started
                    && !self.usage
                    && !self.completed
                    && arguments.is_object()
                    && self.tool_calls.get(call_id) == Some(&false) =>
            {
                self.tool_calls.insert(call_id.clone(), true);
            }
            ProviderEvent::Usage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
            } if self.started
                && !self.usage
                && !self.completed
                && *input_tokens <= self.maximum_input_tokens
                && *output_tokens <= self.maximum_output_tokens
                && *cached_input_tokens <= *input_tokens
                && self.tool_calls.values().all(|complete| *complete) =>
            {
                self.usage = true;
            }
            ProviderEvent::ResponseCompleted { response_id: None }
                if self.started && self.usage && !self.completed =>
            {
                self.completed = true;
            }
            ProviderEvent::ResponseStarted { .. }
            | ProviderEvent::TextDelta { .. }
            | ProviderEvent::ReasoningSummaryDelta { .. }
            | ProviderEvent::ToolCallStarted { .. }
            | ProviderEvent::ToolArgumentsDelta { .. }
            | ProviderEvent::ToolCallCompleted { .. }
            | ProviderEvent::BuiltinToolStarted { .. }
            | ProviderEvent::BuiltinToolCompleted { .. }
            | ProviderEvent::Citation { .. }
            | ProviderEvent::Usage { .. }
            | ProviderEvent::ResponseCompleted { .. }
            | ProviderEvent::Unknown { .. } => return Err(()),
        }
        Ok(())
    }

    const fn complete(&self) -> bool {
        self.started && self.usage && self.completed
    }
}

/// Encodes the one JSON-lines request frame written to a harness process.
///
/// `request` is the handle-only request. Each JSON input block, in the
/// current input and in the replayed user messages of a stateless
/// continuation, is written as [`crate::ModelDispatchReferences::wire_json`]
/// returns it, so an entity-reference handle becomes what it resolved to for
/// this dispatch or the unavailable marker. The returned bytes are the only
/// copy of resolved data outside `references`.
pub(super) fn encode_request_frame(
    request: &ModelRequest,
    references: &crate::ModelDispatchReferences,
) -> Result<Vec<u8>, ProviderError> {
    fn rewrite(
        blocks: Option<&mut serde_json::Value>,
        references: &crate::ModelDispatchReferences,
    ) {
        let Some(blocks) = blocks.and_then(serde_json::Value::as_array_mut) else {
            return;
        };
        for block in blocks {
            if block.get("type").and_then(serde_json::Value::as_str) != Some("json") {
                continue;
            }
            let Some(value) = block.get_mut("value") else {
                continue;
            };
            let wire = references.wire_json(value);
            if !std::ptr::eq(wire, &*value) {
                *value = wire.clone();
            }
        }
    }
    let invalid = |_| ProviderError::InvalidRequest;
    let mut input = serde_json::to_value(&request.input).map_err(invalid)?;
    rewrite(Some(&mut input), references);
    let mut continuation = serde_json::to_value(&request.continuation).map_err(invalid)?;
    if let Some(messages) = continuation
        .get_mut("messages")
        .and_then(serde_json::Value::as_array_mut)
    {
        for message in messages {
            if message.get("role").and_then(serde_json::Value::as_str) == Some("user") {
                rewrite(message.get_mut("content"), references);
            }
        }
    }
    let mut encoded = serde_json::to_vec(&json!({
        "protocol": "graphql-orm-ai/local-harness-jsonl/v2",
        "type": "request",
        "model": request.model,
        "instructions": request.instructions,
        "input": input,
        "continuation_mode": request.continuation_mode,
        "continuation": continuation,
        "tools": request.tools,
        "output_schema": request.output_schema,
        "maximum_output_tokens": request.maximum_output_tokens,
    }))
    .map_err(invalid)?;
    encoded.push(b'\n');
    Ok(encoded)
}
