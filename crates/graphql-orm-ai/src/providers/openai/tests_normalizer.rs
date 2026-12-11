//! Stream-event normalization and error-classification tests.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Value, json};

use super::super::sse::SseDecoder;
use super::dispatch::MAXIMUM_SSE_EVENT_BYTES;
use super::normalizer::{
    MAXIMUM_RESPONSES_VISIBLE_BYTES, OpenAiEventNormalizer, OpenAiToolBinding, openai_stream_error,
};
use super::tests_support::visible_text;
use super::transport::openai_http_error;
use crate::{ProviderError, ProviderEvent};

#[test]
fn stream_normalizer_accepts_a_dated_snapshot_echo_of_the_requested_model() {
    let normalizer = || {
        OpenAiEventNormalizer::new(
            "test-model".to_owned(),
            Some(32),
            BTreeMap::new(),
            BTreeSet::new(),
            None,
        )
    };
    let mut dated = normalizer();
    dated
        .normalize(&json!({
            "type": "response.created",
            "response": {"id": "resp-test", "model": "test-model-2025-01-01"}
        }))
        .expect("a dated snapshot of the requested model starts the response");
    let events = dated
        .normalize(&json!({
            "type": "response.completed",
            "response": {
                "id": "resp-test",
                "model": "test-model-2025-01-01",
                "status": "completed",
                "usage": {"input_tokens": 2, "output_tokens": 1}
            }
        }))
        .expect("and completes it");
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted { .. })
    ));
    for other in ["test-model-mini", "other-model", "test-model-2025-01"] {
        assert!(matches!(
            normalizer().normalize(&json!({
                "type": "response.created",
                "response": {"id": "resp-test", "model": other}
            })),
            Err(ProviderError::Rejected)
        ));
    }
}

#[test]
fn stream_normalizer_bounds_requested_summaries_and_citation_provenance() {
    let created = json!({
        "type": "response.created",
        "response": {"id": "resp-test", "model": "test-model"}
    });
    let summary = json!({
        "type": "response.reasoning_summary_text.delta",
        "delta": "brief"
    });
    let mut disabled = OpenAiEventNormalizer::new(
        "test-model".to_owned(),
        Some(32),
        BTreeMap::new(),
        BTreeSet::new(),
        None,
    );
    disabled
        .normalize(&created)
        .expect("response start should normalize");
    assert!(matches!(
        disabled.normalize(&summary),
        Err(ProviderError::Rejected)
    ));

    let mut bounded = OpenAiEventNormalizer::new(
        "test-model".to_owned(),
        Some(32),
        BTreeMap::new(),
        BTreeSet::new(),
        Some(4),
    );
    bounded
        .normalize(&created)
        .expect("response start should normalize");
    assert!(matches!(
        bounded.normalize(&summary),
        Err(ProviderError::Rejected)
    ));

    let mut citation_normalizer = OpenAiEventNormalizer::new(
        "test-model".to_owned(),
        Some(32),
        BTreeMap::new(),
        BTreeSet::new(),
        None,
    );
    citation_normalizer
        .normalize(&created)
        .expect("response start should normalize");
    citation_normalizer
        .normalize(&json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {
                "type": "message",
                "id": "msg-test",
                "role": "assistant"
            }
        }))
        .expect("assistant item should bind citation provenance");
    let invalid = json!({
        "type": "response.output_text.annotation.added",
        "item_id": "msg-test",
        "output_index": 0,
        "content_index": 0,
        "annotation": {
            "type": "url_citation",
            "url": "http://example.com/source",
            "title": "Unsafe source",
            "start_index": 0,
            "end_index": 5
        }
    });
    assert!(matches!(
        citation_normalizer.normalize(&invalid),
        Err(ProviderError::Rejected)
    ));
    let valid = json!({
        "type": "response.output_text.annotation.added",
        "item_id": "msg-test",
        "output_index": 0,
        "content_index": 0,
        "annotation": {
            "type": "url_citation",
            "url": "https://example.com/source",
            "title": "Reviewed display source",
            "start_index": 0,
            "end_index": 5
        }
    });
    let events = citation_normalizer
        .normalize(&valid)
        .expect("safe exact citation should normalize");
    let [ProviderEvent::Citation { citation }] = events.as_slice() else {
        panic!("expected one citation event");
    };
    assert_eq!(citation.source_url(), "https://example.com/source");
    assert_eq!(citation.output_item_id(), "msg-test");
    assert_eq!(citation.output_index(), 0);
    assert_eq!(citation.content_index(), 0);
    assert_eq!((citation.start_index(), citation.end_index()), (0, 5));
}

#[test]
fn sse_decoder_handles_chunk_boundaries_and_crlf() {
    let mut decoder = SseDecoder::new(MAXIMUM_SSE_EVENT_BYTES);
    assert!(
        decoder
            .push(b"event: x\r\ndata: {\"type\":\"x\"")
            .expect("partial frame should buffer")
            .is_empty()
    );
    assert_eq!(
        decoder
            .push(b"}\r\n\r\n")
            .expect("completed frame should decode"),
        vec!["{\"type\":\"x\"}"]
    );
    assert!(decoder.finish().is_ok());
}

#[test]
fn stream_quota_errors_are_safely_classified_as_rate_limited() {
    let event = json!({
        "type": "error",
        "error": {"code": "insufficient_quota", "message": "not retained"}
    });
    assert!(matches!(
        openai_stream_error(&event),
        ProviderError::RateLimited
    ));
}

#[test]
fn unauthorized_http_status_is_safely_classified_as_credential_unavailable() {
    assert!(matches!(
        openai_http_error(reqwest::StatusCode::UNAUTHORIZED),
        Some(ProviderError::CredentialUnavailable)
    ));
}

/// #749 fixtures: a normalizer offering one function tool.
fn incomplete_normalizer() -> OpenAiEventNormalizer {
    OpenAiEventNormalizer::new(
        "test-model".to_owned(),
        Some(32),
        BTreeMap::from([(
            "records_read".to_owned(),
            OpenAiToolBinding {
                tool_id: "records.read".to_owned(),
                projection: None,
            },
        )]),
        BTreeSet::new(),
        None,
    )
}

fn incomplete_event(reason: &str, output_tokens: u64) -> Value {
    json!({
        "type": "response.incomplete",
        "response": {
            "id": "resp-cut",
            "model": "test-model",
            "status": "incomplete",
            "incomplete_details": {"reason": reason},
            "usage": {
                "input_tokens": 7,
                "output_tokens": output_tokens,
                "input_tokens_details": {"cached_tokens": 2}
            }
        }
    })
}

fn normalize_sequence(
    normalizer: &mut OpenAiEventNormalizer,
    events: &[Value],
) -> Result<Vec<ProviderEvent>, ProviderError> {
    let mut normalized = Vec::new();
    for event in events {
        normalized.extend(normalizer.normalize(event)?);
    }
    normalizer.finish()?;
    Ok(normalized)
}

fn created_event() -> Value {
    json!({
        "type": "response.created",
        "response": {"id": "resp-cut", "model": "test-model"}
    })
}

#[test]
fn an_output_limit_stop_completes_metered_with_a_visible_notice() {
    let events = normalize_sequence(
        &mut incomplete_normalizer(),
        &[
            created_event(),
            json!({"type": "response.output_text.delta", "delta": "partial answer"}),
            incomplete_event("max_output_tokens", 32),
        ],
    )
    .expect("an output-limit stop completes the turn");
    let text = visible_text(&events);
    assert!(text.starts_with("partial answer\n\n"), "{text:?}");
    assert!(text.contains("may be incomplete"), "{text:?}");
    assert!(!text.contains("no tool was run"), "{text:?}");
    assert_eq!(
        events[events.len() - 2..],
        [
            ProviderEvent::Usage {
                input_tokens: 7,
                output_tokens: 32,
                cached_input_tokens: 2,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("resp-cut".to_owned()),
            },
        ]
    );
}

#[test]
fn a_function_call_cut_off_by_the_output_limit_is_never_dispatched() {
    // One call whose arguments finished and one cut off mid-arguments:
    // the turn did not finish, so neither may run.
    let events = normalize_sequence(
        &mut incomplete_normalizer(),
        &[
            created_event(),
            json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": {"type": "function_call", "id": "fc-1", "call_id": "call-1", "name": "records_read"}
            }),
            json!({"type": "response.function_call_arguments.delta", "item_id": "fc-1", "delta": "{\"id\":1}"}),
            json!({"type": "response.function_call_arguments.done", "item_id": "fc-1", "arguments": "{\"id\":1}"}),
            json!({
                "type": "response.output_item.added",
                "output_index": 1,
                "item": {"type": "function_call", "id": "fc-2", "call_id": "call-2", "name": "records_read"}
            }),
            json!({"type": "response.function_call_arguments.delta", "item_id": "fc-2", "delta": "{\"id\":"}),
            incomplete_event("max_output_tokens", 32),
        ],
    )
    .expect("a cut-off tool turn completes without the tool");
    assert!(
        !events.iter().any(|event| matches!(
            event,
            ProviderEvent::ToolCallStarted { .. }
                | ProviderEvent::ToolArgumentsDelta { .. }
                | ProviderEvent::ToolCallCompleted { .. }
        )),
        "{events:?}"
    );
    let text = visible_text(&events);
    assert!(text.contains("may be incomplete"), "{text:?}");
    assert!(text.contains("no tool was run"), "{text:?}");
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted {
            response_id: Some(id)
        }) if id == "resp-cut"
    ));
}

#[test]
fn complete_function_calls_are_released_in_order_only_on_completion() {
    let mut normalizer = incomplete_normalizer();
    let mut events = Vec::new();
    for event in [
        created_event(),
        json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc-1", "call_id": "call-1", "name": "records_read"}
        }),
        json!({"type": "response.function_call_arguments.delta", "item_id": "fc-1", "delta": "{\"id\":1}"}),
        json!({"type": "response.function_call_arguments.done", "item_id": "fc-1", "arguments": "{\"id\":1}"}),
    ] {
        events.extend(normalizer.normalize(&event).expect("event normalizes"));
    }
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, ProviderEvent::ToolCallStarted { .. })),
        "a request is held until the response completes: {events:?}"
    );
    events.extend(
        normalizer
            .normalize(&json!({
                "type": "response.completed",
                "response": {
                    "id": "resp-cut",
                    "model": "test-model",
                    "status": "completed",
                    "usage": {"input_tokens": 7, "output_tokens": 5}
                }
            }))
            .expect("a complete tool turn completes"),
    );
    normalizer.finish().expect("stream finished");
    assert!(matches!(
        events.as_slice(),
        [
            ProviderEvent::ResponseStarted { .. },
            ProviderEvent::ToolCallStarted { call_id: started, tool_id },
            ProviderEvent::ToolArgumentsDelta { call_id: delta, .. },
            ProviderEvent::ToolCallCompleted { call_id: completed, arguments },
            ProviderEvent::Usage { output_tokens: 5, .. },
            ProviderEvent::ResponseCompleted { .. },
        ] if started == "call-1"
            && delta == "call-1"
            && completed == "call-1"
            && tool_id == "records.read"
            && arguments == &json!({"id": 1})
    ));
}

#[test]
fn other_incomplete_responses_and_overspent_usage_are_refused() {
    for reason in ["content_filter", "unknown_reason"] {
        assert!(matches!(
            normalize_sequence(
                &mut incomplete_normalizer(),
                &[created_event(), incomplete_event(reason, 3)],
            ),
            Err(ProviderError::Rejected)
        ));
    }
    // The output-limit stop still enforces the requested token bound.
    assert!(matches!(
        normalize_sequence(
            &mut incomplete_normalizer(),
            &[created_event(), incomplete_event("max_output_tokens", 33)],
        ),
        Err(ProviderError::Rejected)
    ));
    // A provider-run built-in call that did not finish is not metered by
    // guesswork; the turn is refused as before.
    let mut builtin = OpenAiEventNormalizer::new(
        "test-model".to_owned(),
        Some(32),
        BTreeMap::new(),
        BTreeSet::from(["web_search".to_owned()]),
        None,
    );
    assert!(matches!(
        normalize_sequence(
            &mut builtin,
            &[
                created_event(),
                json!({
                    "type": "response.output_item.added",
                    "output_index": 0,
                    "item": {"type": "web_search_call", "id": "ws-1"}
                }),
                incomplete_event("max_output_tokens", 3),
            ],
        ),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn the_incomplete_notice_counts_against_the_visible_text_bound() {
    let mut normalizer = incomplete_normalizer();
    normalizer
        .normalize(&created_event())
        .expect("response starts");
    normalizer.visible_bytes = MAXIMUM_RESPONSES_VISIBLE_BYTES - 8;
    assert!(matches!(
        normalizer.normalize(&incomplete_event("max_output_tokens", 3)),
        Err(ProviderError::Rejected)
    ));
}
