//! Bounded NDJSON stream framing and event normalization for Ollama `/api/chat`.

use std::collections::BTreeMap;

use futures::StreamExt;
use serde_json::Value;

use crate::{ProviderError, ProviderEvent, ProviderEventStream};

const MAXIMUM_NDJSON_LINE_BYTES: usize = 2 * 1024 * 1024;
pub(super) const MAXIMUM_STREAM_BYTES: usize = 16 * 1024 * 1024;
/// Visible text, including an incomplete-answer notice. Text decoded from the
/// stream can never exceed the stream's own bound, so only a notice can reach
/// this one.
pub(super) const MAXIMUM_VISIBLE_TEXT_BYTES: usize = MAXIMUM_STREAM_BYTES;
/// Appended when a turn stopped at the output-token limit.
const OUTPUT_LIMIT_NOTICE: &str =
    "The response stopped at the output limit, so it may be incomplete.";
/// Appended when that stop cut off one or more tool requests.
const DROPPED_TOOL_NOTICE: &str = " A tool request was cut off, so no tool was run.";

pub(super) fn normalized_stream(
    response: reqwest::Response,
    expected_model: String,
    offered_tools: BTreeMap<String, String>,
    maximum_chunks: usize,
) -> ProviderEventStream {
    normalized_chunks(
        response
            .bytes_stream()
            .map(|chunk| chunk.map_err(|_| ProviderError::Unavailable)),
        expected_model,
        offered_tools,
        maximum_chunks,
    )
}

pub(super) fn stream_chunk_limit(maximum_output_tokens: Option<u64>, ceiling: usize) -> usize {
    maximum_output_tokens
        .map(|tokens| {
            usize::try_from(tokens)
                .unwrap_or(usize::MAX)
                .saturating_mul(4)
                .saturating_add(1_024)
        })
        .unwrap_or(ceiling)
        .min(ceiling)
}

pub(super) fn normalized_chunks<S, B>(
    chunks: S,
    expected_model: String,
    offered_tools: BTreeMap<String, String>,
    maximum_chunks: usize,
) -> ProviderEventStream
where
    S: futures::Stream<Item = Result<B, ProviderError>> + Send + 'static,
    B: AsRef<[u8]> + Send + 'static,
{
    Box::pin(async_stream::try_stream! {
        let mut chunks = Box::pin(chunks);
        let mut buffer = Vec::new();
        let mut state = ChunkState::default();
        let mut stream_bytes = 0usize;
        let mut stream_chunks = 0usize;
        while let Some(chunk) = chunks.next().await {
            let chunk = chunk?;
            let chunk = chunk.as_ref();
            stream_bytes = stream_bytes.checked_add(chunk.len()).ok_or(ProviderError::Rejected)?;
            stream_chunks = stream_chunks.checked_add(1).ok_or(ProviderError::Rejected)?;
            if stream_bytes > MAXIMUM_STREAM_BYTES || stream_chunks > maximum_chunks {
                Err(ProviderError::Rejected)?;
            }
            buffer.extend_from_slice(chunk);
            loop {
                let Some(newline) = buffer.iter().position(|byte| *byte == b'\n') else {
                    if buffer.len() > MAXIMUM_NDJSON_LINE_BYTES {
                        Err(ProviderError::Rejected)?;
                    }
                    break;
                };
                let mut line = buffer.drain(..=newline).collect::<Vec<_>>();
                line.pop();
                if line.last() == Some(&b'\r') {
                    line.pop();
                }
                if line.is_empty() {
                    continue;
                }
                if line.len() > MAXIMUM_NDJSON_LINE_BYTES || state.completed {
                    Err(ProviderError::Rejected)?;
                }
                let value: Value = serde_json::from_slice(&line)
                    .map_err(|_| ProviderError::Rejected)?;
                for event in normalize_chunk(&value, &expected_model, &offered_tools, &mut state)? {
                    yield event;
                }
            }
        }
        if !buffer.is_empty() {
            if buffer.last() == Some(&b'\r') {
                buffer.pop();
            }
            if buffer.len() > MAXIMUM_NDJSON_LINE_BYTES || state.completed {
                Err(ProviderError::Rejected)?;
            }
            let value: Value = serde_json::from_slice(&buffer)
                .map_err(|_| ProviderError::Rejected)?;
            for event in normalize_chunk(&value, &expected_model, &offered_tools, &mut state)? {
                yield event;
            }
        }
        if !state.completed {
            Err(ProviderError::Unavailable)?;
        }
    })
}

/// Normalization state carried across one NDJSON stream.
#[derive(Default)]
pub(super) struct ChunkState {
    started: bool,
    completed: bool,
    tool_call_count: usize,
    pub(super) visible_bytes: usize,
    /// Tool events held until the final chunk shows the turn finished: a
    /// `length` stop can cut a request off, and a started call cannot be
    /// withdrawn once it reaches the executor.
    held_tool_events: Vec<ProviderEvent>,
}

pub(super) fn normalize_chunk(
    value: &Value,
    expected_model: &str,
    offered_tools: &BTreeMap<String, String>,
    state: &mut ChunkState,
) -> Result<Vec<ProviderEvent>, ProviderError> {
    if value.get("error").is_some() || state.completed {
        return Err(ProviderError::Rejected);
    }
    let model = value
        .get("model")
        .and_then(Value::as_str)
        .ok_or(ProviderError::Rejected)?;
    if model != expected_model {
        return Err(ProviderError::Rejected);
    }
    let message = value
        .get("message")
        .and_then(Value::as_object)
        .ok_or(ProviderError::Rejected)?;
    if message.get("role").and_then(Value::as_str) != Some("assistant") {
        return Err(ProviderError::Rejected);
    }
    let tool_calls = match message.get("tool_calls") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(calls)) => calls.as_slice(),
        Some(_) => return Err(ProviderError::Rejected),
    };
    if message
        .get("thinking")
        .is_some_and(|thinking| !thinking.is_string())
    {
        return Err(ProviderError::Rejected);
    }
    let content = message
        .get("content")
        .and_then(Value::as_str)
        .ok_or(ProviderError::Rejected)?;
    let done = value
        .get("done")
        .and_then(Value::as_bool)
        .ok_or(ProviderError::Rejected)?;
    let done_reason = match value.get("done_reason") {
        None | Some(Value::Null) => None,
        Some(Value::String(reason)) => Some(reason.as_str()),
        Some(_) => return Err(ProviderError::Rejected),
    };
    let mut events = Vec::new();
    if !state.started {
        state.started = true;
        events.push(ProviderEvent::ResponseStarted { response_id: None });
    }
    if !content.is_empty() {
        state.visible_bytes = state
            .visible_bytes
            .checked_add(content.len())
            .filter(|bytes| *bytes <= MAXIMUM_VISIBLE_TEXT_BYTES)
            .ok_or(ProviderError::Rejected)?;
        events.push(ProviderEvent::TextDelta {
            text: content.to_owned(),
        });
    }
    for call in tool_calls {
        state.tool_call_count = state
            .tool_call_count
            .checked_add(1)
            .ok_or(ProviderError::Rejected)?;
        if state.tool_call_count > 64 {
            return Err(ProviderError::Rejected);
        }
        let function = call
            .get("function")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        let provider_name = function
            .get("name")
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        let tool_id = offered_tools
            .get(provider_name)
            .ok_or(ProviderError::Rejected)?;
        let arguments = function
            .get("arguments")
            .filter(|value| value.is_object())
            .cloned()
            .ok_or(ProviderError::Rejected)?;
        let call_id = format!("ollama-{}", uuid::Uuid::new_v4());
        state.held_tool_events.push(ProviderEvent::ToolCallStarted {
            call_id: call_id.clone(),
            tool_id: tool_id.clone(),
        });
        state
            .held_tool_events
            .push(ProviderEvent::ToolCallCompleted { call_id, arguments });
    }
    if done {
        let input_tokens = value
            .get("prompt_eval_count")
            .and_then(Value::as_u64)
            .ok_or(ProviderError::Rejected)?;
        let output_tokens = value
            .get("eval_count")
            .and_then(Value::as_u64)
            .ok_or(ProviderError::Rejected)?;
        if done_reason == Some("length") {
            // The model spent the tokens and stopped early. The turn completes
            // metered with what was said and a visible notice; a tool request
            // in it is dropped, never dispatched, because the stop can cut it
            // off.
            let dropped = !state.held_tool_events.is_empty();
            state.held_tool_events.clear();
            let mut text = String::new();
            if state.visible_bytes > 0 {
                text.push_str("\n\n");
            }
            text.push_str(OUTPUT_LIMIT_NOTICE);
            if dropped {
                text.push_str(DROPPED_TOOL_NOTICE);
            }
            // The notice is visible text and counts against the same bound.
            state.visible_bytes = state
                .visible_bytes
                .checked_add(text.len())
                .filter(|bytes| *bytes <= MAXIMUM_VISIBLE_TEXT_BYTES)
                .ok_or(ProviderError::Rejected)?;
            events.push(ProviderEvent::TextDelta { text });
        } else {
            events.append(&mut state.held_tool_events);
        }
        events.push(ProviderEvent::Usage {
            input_tokens,
            output_tokens,
            cached_input_tokens: 0,
        });
        events.push(ProviderEvent::ResponseCompleted { response_id: None });
        state.completed = true;
    }
    Ok(events)
}
