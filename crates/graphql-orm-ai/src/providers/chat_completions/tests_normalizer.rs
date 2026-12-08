//! Unit tests for `ChunkNormalizer` model matching, length stops, and tool
//! call buffering.

use serde_json::{Value, json};

use super::normalizer::ChunkNormalizer;
use super::tests_support::{chunk, text_of, usage};
use crate::{ProviderError, ProviderEvent};

fn normalize_all(
    normalizer: &mut ChunkNormalizer,
    chunks: &[Value],
) -> Result<Vec<ProviderEvent>, ProviderError> {
    let mut events = Vec::new();
    for value in chunks {
        events.extend(normalizer.normalize(value)?);
    }
    Ok(events)
}

fn tool_fragment(id: Option<&str>, name: Option<&str>, arguments: &str) -> Value {
    let mut function = json!({"arguments": arguments});
    if let Some(name) = name {
        function["name"] = json!(name);
    }
    let mut call = json!({"index": 0, "function": function});
    if let Some(id) = id {
        call["id"] = json!(id);
    }
    json!({"tool_calls": [call]})
}

fn records_normalizer() -> ChunkNormalizer {
    ChunkNormalizer::new(
        "local-model".to_owned(),
        [("records_read".to_owned(), "records.read".to_owned())]
            .into_iter()
            .collect(),
        false,
    )
}

#[test]
fn a_dated_snapshot_echo_of_the_requested_model_is_accepted() {
    let mut dated = chunk(json!({"content": "hi"}), None);
    dated["model"] = json!("local-model-2025-01-01");
    assert!(records_normalizer().normalize(&dated).is_ok());
    let mut other = chunk(json!({"content": "hi"}), None);
    other["model"] = json!("local-model-mini");
    assert!(matches!(
        records_normalizer().normalize(&other),
        Err(ProviderError::Rejected)
    ));
}

#[test]
fn a_length_stop_completes_metered_and_drops_a_cut_off_tool_request() {
    let events = normalize_all(
        &mut records_normalizer(),
        &[
            chunk(json!({"content": "partial"}), None),
            chunk(json!({}), Some("length")),
            usage(4, 6),
        ],
    )
    .expect("a length stop is accepted");
    let text = text_of(&events);
    assert!(text.starts_with("partial\n\n"), "{text:?}");
    assert!(text.contains("may be incomplete"), "{text:?}");
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderEvent::Usage {
            input_tokens: 4,
            output_tokens: 6,
            ..
        }
    )));
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted { .. })
    ));

    let events = normalize_all(
        &mut records_normalizer(),
        &[
            chunk(
                tool_fragment(Some("call_1"), Some("records_read"), r#"{"id":"#),
                None,
            ),
            chunk(json!({}), Some("length")),
            usage(4, 6),
        ],
    )
    .expect("a cut-off tool request is dropped, not refused");
    assert!(!events.iter().any(|event| matches!(
        event,
        ProviderEvent::ToolCallStarted { .. }
            | ProviderEvent::ToolArgumentsDelta { .. }
            | ProviderEvent::ToolCallCompleted { .. }
    )));
    assert!(text_of(&events).contains("no tool was run"));
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted { .. })
    ));

    // A complete tool request is still released in order.
    let events = normalize_all(
        &mut records_normalizer(),
        &[
            chunk(
                tool_fragment(Some("call_1"), Some("records_read"), r#"{"id":"#),
                None,
            ),
            chunk(tool_fragment(None, None, r#""1"}"#), None),
            chunk(json!({}), Some("tool_calls")),
            usage(4, 6),
        ],
    )
    .expect("a complete tool request is accepted");
    let calls = events
        .iter()
        .filter(|event| {
            matches!(
                event,
                ProviderEvent::ToolCallStarted { .. }
                    | ProviderEvent::ToolArgumentsDelta { .. }
                    | ProviderEvent::ToolCallCompleted { .. }
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(calls.len(), 4);
    assert!(
        matches!(calls[0], ProviderEvent::ToolCallStarted { call_id, .. } if call_id == "call_1")
    );
    assert!(
        matches!(calls[3], ProviderEvent::ToolCallCompleted { arguments, .. } if arguments == &json!({"id": "1"}))
    );

    // Filtered output stays refused.
    assert!(matches!(
        normalize_all(
            &mut records_normalizer(),
            &[chunk(json!({"content": "x"}), Some("content_filter"))],
        ),
        Err(ProviderError::Rejected)
    ));
}
