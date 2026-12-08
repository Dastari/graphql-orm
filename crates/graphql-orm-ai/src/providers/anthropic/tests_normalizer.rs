//! Unit tests for Anthropic SSE event normalization, stop-reason handling,
//! tool-call holding, model-snapshot matching, and output bounds.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::normalizer::AnthropicEventNormalizer;
use super::transport::SseFrame;
use crate::{ProviderError, ProviderEvent};

fn start_with_model(
    normalizer: &mut AnthropicEventNormalizer,
    model: &str,
) -> Result<Vec<ProviderEvent>, ProviderError> {
    normalizer.message_start(&json!({"message": {
        "role": "assistant",
        "model": model,
        "content": [],
        "usage": {"input_tokens": 1}
    }}))
}

fn frames(
    normalizer: &mut AnthropicEventNormalizer,
    values: Vec<Value>,
) -> Result<Vec<ProviderEvent>, ProviderError> {
    let mut events = Vec::new();
    for value in values {
        let event = value["type"].as_str().expect("frame type").to_owned();
        events.extend(normalizer.normalize(SseFrame {
            event,
            data: value.to_string(),
        })?);
    }
    Ok(events)
}

fn tool_normalizer() -> AnthropicEventNormalizer {
    AnthropicEventNormalizer::new(
        "test-model".into(),
        [("records_read".to_owned(), "records.read".to_owned())]
            .into_iter()
            .collect(),
        128,
    )
}

fn started() -> Value {
    json!({"type": "message_start", "message": {
        "role": "assistant", "model": "test-model", "content": [],
        "usage": {"input_tokens": 3}
    }})
}

fn text_block(index: u64, text: &str) -> Vec<Value> {
    vec![
        json!({"type": "content_block_start", "index": index,
            "content_block": {"type": "text", "text": ""}}),
        json!({"type": "content_block_delta", "index": index,
            "delta": {"type": "text_delta", "text": text}}),
        json!({"type": "content_block_stop", "index": index}),
    ]
}

fn tool_block(index: u64, call_id: &str, partial_json: &str) -> Vec<Value> {
    vec![
        json!({"type": "content_block_start", "index": index,
            "content_block": {"type": "tool_use", "id": call_id, "name": "records_read", "input": {}}}),
        json!({"type": "content_block_delta", "index": index,
            "delta": {"type": "input_json_delta", "partial_json": partial_json}}),
        json!({"type": "content_block_stop", "index": index}),
    ]
}

fn stopped(reason: &str) -> Vec<Value> {
    vec![
        json!({"type": "message_delta",
            "delta": {"stop_reason": reason, "stop_sequence": null},
            "usage": {"output_tokens": 5}}),
        json!({"type": "message_stop"}),
    ]
}

fn visible_text(events: &[ProviderEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn assert_metered_completion(events: &[ProviderEvent]) {
    assert!(
        events.iter().any(|event| matches!(
            event,
            ProviderEvent::Usage {
                input_tokens: 3,
                output_tokens: 5,
                cached_input_tokens: 0
            }
        )),
        "usage must be reported: {events:?}"
    );
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted { response_id: None })
    ));
}

fn has_tool_events(events: &[ProviderEvent]) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            ProviderEvent::ToolCallStarted { .. }
                | ProviderEvent::ToolArgumentsDelta { .. }
                | ProviderEvent::ToolCallCompleted { .. }
        )
    })
}

#[test]
fn a_dated_snapshot_of_the_requested_model_or_a_declared_pin_is_accepted() {
    let exact = || AnthropicEventNormalizer::new("model-alias".into(), BTreeMap::new(), 128);
    // Anthropic answers an alias with the dated snapshot it resolves to.
    assert!(start_with_model(&mut exact(), "model-alias").is_ok());
    assert!(start_with_model(&mut exact(), "model-alias-20250101").is_ok());
    let latest = || AnthropicEventNormalizer::new("model-latest".into(), BTreeMap::new(), 128);
    assert!(start_with_model(&mut latest(), "model-20250101").is_ok());
    assert!(start_with_model(&mut latest(), "model-latest").is_ok());

    // A declared pin is exact: only the requested identifier or the pinned
    // one, never another dated snapshot the alias moves to.
    let pinned = || exact().with_pinned_snapshot(Some("model-alias-20250101".to_owned()));
    assert!(start_with_model(&mut pinned(), "model-alias").is_ok());
    assert!(start_with_model(&mut pinned(), "model-alias-20250101").is_ok());
    assert!(matches!(
        start_with_model(&mut pinned(), "model-alias-20260101"),
        Err(ProviderError::Rejected)
    ));
    // Unpinned, the same newer snapshot is accepted.
    assert!(start_with_model(&mut exact(), "model-alias-20260101").is_ok());
    // Another family, a prefix-sharing model or a malformed date is refused.
    for other in [
        "model-alias-2025010",
        "model-alias-202501011",
        "model-alias-20250101-extra",
        "model-alias-x-20250101",
        "model-alias20250101",
        "model-alias-2025a101",
        "model-20250101",
        "another-model",
        "",
    ] {
        assert!(
            matches!(
                start_with_model(&mut pinned(), other),
                Err(ProviderError::Rejected)
            ),
            "{other:?} must be refused"
        );
    }
    assert!(matches!(
        start_with_model(&mut latest(), "model-latest-20250101-x"),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn a_paused_turn_completes_metered_with_a_visible_notice() {
    let mut values = vec![started()];
    values.extend(text_block(0, "partial answer"));
    values.extend(stopped("pause_turn"));
    let events = frames(&mut tool_normalizer(), values).expect("pause_turn is accepted");
    let text = visible_text(&events);
    assert!(text.starts_with("partial answer\n\n"), "{text:?}");
    assert!(text.contains("paused"), "{text:?}");
    assert_metered_completion(&events);
}

#[test]
fn output_limit_stops_complete_metered_and_say_the_answer_may_be_incomplete() {
    for reason in ["max_tokens", "model_context_window_exceeded"] {
        let mut values = vec![started()];
        values.extend(text_block(0, "partial answer"));
        values.extend(stopped(reason));
        let events = frames(&mut tool_normalizer(), values).expect("text stop is accepted");
        let text = visible_text(&events);
        assert!(text.starts_with("partial answer\n\n"), "{reason}: {text:?}");
        assert!(text.contains("may be incomplete"), "{reason}: {text:?}");
        assert_metered_completion(&events);
    }
    // A configured stop sequence ends a complete answer: no notice.
    let mut values = vec![started()];
    values.extend(text_block(0, "answer"));
    values.extend(stopped("stop_sequence"));
    let events = frames(&mut tool_normalizer(), values).expect("stop_sequence is accepted");
    assert_eq!(visible_text(&events), "answer");
    assert_metered_completion(&events);
}

#[test]
fn a_tool_request_cut_off_by_the_output_limit_is_dropped_not_dispatched() {
    for reason in ["max_tokens", "pause_turn", "model_context_window_exceeded"] {
        let mut values = vec![started()];
        values.extend(text_block(0, "looking"));
        values.extend(tool_block(1, "toolu_complete", r#"{"id":"1"}"#));
        values.extend(tool_block(2, "toolu_cut", r#"{"id":"#));
        values.extend(stopped(reason));
        let events =
            frames(&mut tool_normalizer(), values).expect("a truncated tool turn is accepted");
        assert!(!has_tool_events(&events), "{reason}: {events:?}");
        let text = visible_text(&events);
        assert!(text.contains("no tool was run"), "{reason}: {text:?}");
        assert_metered_completion(&events);
    }
    // Without any visible text the notice carries no leading separator.
    let mut values = vec![started()];
    values.extend(tool_block(0, "toolu_cut", r#"{"id":"#));
    values.extend(stopped("max_tokens"));
    let events = frames(&mut tool_normalizer(), values).expect("accepted");
    assert!(!visible_text(&events).starts_with('\n'));
}

#[test]
fn the_notice_counts_against_the_visible_text_bound() {
    // One output token allows 64 visible bytes; the notice is longer.
    let mut tight = AnthropicEventNormalizer::new("test-model".into(), BTreeMap::new(), 1);
    let mut values = vec![started()];
    values.extend(stopped("max_tokens"));
    // `stopped` reports five output tokens, above this bound, so use one.
    values[1]["usage"]["output_tokens"] = json!(1);
    assert!(matches!(
        frames(&mut tight, values),
        Err(ProviderError::Rejected)
    ));
    let mut roomy = tool_normalizer();
    let mut values = vec![started()];
    values.extend(stopped("max_tokens"));
    let events = frames(&mut roomy, values).expect("the notice fits");
    assert_eq!(roomy.visible_text_bytes, visible_text(&events).len());
}

#[test]
fn complete_tool_requests_are_released_in_order_only_on_tool_use() {
    let mut values = vec![started()];
    values.extend(tool_block(0, "toolu_a", r#"{"id":"1"}"#));
    values.extend(tool_block(1, "toolu_b", r#"{"id":"2"}"#));
    values.extend(stopped("tool_use"));
    let events = frames(&mut tool_normalizer(), values).expect("tool_use is accepted");
    let calls = events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::ToolCallStarted { call_id, tool_id } => {
                Some(format!("start:{call_id}:{tool_id}"))
            }
            ProviderEvent::ToolArgumentsDelta { call_id, delta } => {
                Some(format!("delta:{call_id}:{delta}"))
            }
            ProviderEvent::ToolCallCompleted { call_id, arguments } => {
                Some(format!("done:{call_id}:{arguments}"))
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        calls,
        [
            "start:toolu_a:records.read",
            r#"delta:toolu_a:{"id":"1"}"#,
            r#"done:toolu_a:{"id":"1"}"#,
            "start:toolu_b:records.read",
            r#"delta:toolu_b:{"id":"2"}"#,
            r#"done:toolu_b:{"id":"2"}"#,
        ]
    );
    assert_eq!(visible_text(&events), "");
    assert_metered_completion(&events);

    // Truncated arguments are never released as a finished request.
    for reason in ["tool_use", "end_turn", "stop_sequence", "refusal"] {
        let mut values = vec![started()];
        values.extend(tool_block(0, "toolu_cut", r#"{"id":"#));
        values.extend(stopped(reason));
        assert!(
            matches!(
                frames(&mut tool_normalizer(), values),
                Err(ProviderError::Rejected)
            ),
            "{reason}"
        );
    }
    // A finished answer cannot carry a tool request.
    let mut values = vec![started()];
    values.extend(tool_block(0, "toolu_a", r#"{"id":"1"}"#));
    values.extend(stopped("end_turn"));
    assert!(matches!(
        frames(&mut tool_normalizer(), values),
        Err(ProviderError::Rejected)
    ));
    // An unknown stop reason stays refused.
    let mut values = vec![started()];
    values.extend(text_block(0, "answer"));
    values.extend(stopped("something_new"));
    assert!(matches!(
        frames(&mut tool_normalizer(), values),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn stream_output_and_forward_compatibility_are_bounded() {
    let start = |normalizer: &mut AnthropicEventNormalizer| {
        normalizer.normalize(SseFrame {
            event: "message_start".to_owned(),
            data: json!({
                "type": "message_start",
                "message": {
                    "role": "assistant",
                    "model": "test-model",
                    "content": [],
                    "usage": {"input_tokens": 1}
                }
            })
            .to_string(),
        })
    };

    let mut oversized_text =
        AnthropicEventNormalizer::new("test-model".to_owned(), BTreeMap::new(), 1);
    start(&mut oversized_text).expect("bounded response should start");
    assert!(matches!(
        oversized_text.normalize(SseFrame {
            event: "content_block_start".to_owned(),
            data: json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "text", "text": "x".repeat(65)}
            })
            .to_string(),
        }),
        Err(ProviderError::Rejected)
    ));

    let mut oversized_usage =
        AnthropicEventNormalizer::new("test-model".to_owned(), BTreeMap::new(), 1);
    start(&mut oversized_usage).expect("bounded response should start");
    assert!(matches!(
        oversized_usage.normalize(SseFrame {
            event: "message_delta".to_owned(),
            data: json!({
                "type": "message_delta",
                "delta": {"stop_reason": "end_turn", "stop_sequence": null},
                "usage": {"output_tokens": 2}
            })
            .to_string(),
        }),
        Err(ProviderError::Rejected)
    ));

    let mut unknown = AnthropicEventNormalizer::new("test-model".to_owned(), BTreeMap::new(), 1);
    start(&mut unknown).expect("bounded response should start");
    let event_type = "x".repeat(201);
    assert!(matches!(
        unknown.normalize(SseFrame {
            event: event_type.clone(),
            data: json!({"type": event_type}).to_string(),
        }),
        Err(ProviderError::Rejected)
    ));
}
