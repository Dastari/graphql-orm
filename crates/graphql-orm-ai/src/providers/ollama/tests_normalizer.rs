//! Unit tests for Ollama NDJSON chunk normalization, chunk headroom limits,
//! tool-call holding, and output-limit stop handling.

use std::collections::BTreeMap;

use futures::TryStreamExt;
use serde_json::json;

use super::constants::{DEFAULT_MAXIMUM_STREAM_CHUNKS, MAXIMUM_VISIBLE_TEXT_BYTES};
use super::normalizer::{ChunkState, normalize_chunk, normalized_chunks, stream_chunk_limit};
use super::tests_support::{normalize_lines, visible_text};
use crate::{ProviderError, ProviderEvent};

#[tokio::test]
async fn long_generation_uses_token_headroom_and_enforces_the_chunk_ceiling() {
    let line = b"{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"x\"},\"done\":false}\n";
    let done = b"{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"eval_count\":20000,\"prompt_eval_count\":1}\n";
    let chunks = futures::stream::iter(
        (0..20_000)
            .map(move |_| Ok(line.as_slice()))
            .chain(std::iter::once(Ok(done.as_slice()))),
    );
    let limit = stream_chunk_limit(Some(20_001), DEFAULT_MAXIMUM_STREAM_CHUNKS);
    let events = normalized_chunks(chunks, "local-test".to_owned(), BTreeMap::new(), limit)
        .try_collect::<Vec<_>>()
        .await
        .expect("a token-flushed 20k generation is within its token bound");
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted { .. })
    ));
    let chunks = futures::stream::iter((0..33).map(move |_| Ok(line.as_slice())));
    let error = normalized_chunks(
        chunks,
        "local-test".to_owned(),
        BTreeMap::new(),
        stream_chunk_limit(Some(20_001), 32),
    )
    .try_collect::<Vec<_>>()
    .await
    .unwrap_err();
    assert!(matches!(error, ProviderError::Rejected));
    assert_eq!(stream_chunk_limit(None, 32), 32);
    assert_eq!(stream_chunk_limit(Some(u64::MAX), 32), 32);
}

/// #749: a `length` stop completes metered and says the answer may be
/// incomplete, and a tool request in that turn never runs.
#[tokio::test]
async fn a_length_stop_completes_metered_with_a_notice_and_drops_tool_requests() {
    let events = normalize_lines(&[
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"partial\"},\"done\":false}\n",
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"length\",\"prompt_eval_count\":3,\"eval_count\":16}\n",
    ])
    .await
    .expect("a length stop completes the turn");
    let text = visible_text(&events);
    assert!(text.starts_with("partial\n\n"), "{text:?}");
    assert!(text.contains("may be incomplete"), "{text:?}");
    assert!(!text.contains("no tool was run"), "{text:?}");
    assert_eq!(
        events[events.len() - 2..],
        [
            ProviderEvent::Usage {
                input_tokens: 3,
                output_tokens: 16,
                cached_input_tokens: 0,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ]
    );

    let events = normalize_lines(&[
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"type\":\"function\",\"function\":{\"name\":\"records_read\",\"arguments\":{\"id\":55}}}]},\"done\":false}\n",
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"length\",\"prompt_eval_count\":3,\"eval_count\":16}\n",
    ])
    .await
    .expect("a cut-off tool turn completes without the tool");
    assert!(
        !events.iter().any(|event| matches!(
            event,
            ProviderEvent::ToolCallStarted { .. } | ProviderEvent::ToolCallCompleted { .. }
        )),
        "{events:?}"
    );
    let text = visible_text(&events);
    assert!(text.starts_with("The response stopped"), "{text:?}");
    assert!(text.contains("no tool was run"), "{text:?}");
}

#[tokio::test]
async fn tool_requests_are_released_only_by_a_finished_turn() {
    let events = normalize_lines(&[
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"type\":\"function\",\"function\":{\"name\":\"records_read\",\"arguments\":{\"id\":55}}}]},\"done\":false}\n",
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"prompt_eval_count\":3,\"eval_count\":4}\n",
    ])
    .await
    .expect("a finished tool turn without a reason keeps working");
    assert!(matches!(
        events.as_slice(),
        [
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::ToolCallStarted { call_id: started, tool_id },
            ProviderEvent::ToolCallCompleted { call_id: completed, .. },
            ProviderEvent::Usage { .. },
            ProviderEvent::ResponseCompleted { response_id: None }
        ] if started == completed && tool_id == "records.read"
    ));
    assert!(!visible_text(&events).contains("may be incomplete"));
}

#[test]
fn the_length_notice_counts_against_the_visible_text_bound() {
    let mut state = ChunkState::default();
    state.visible_bytes = MAXIMUM_VISIBLE_TEXT_BYTES - 8;
    let done = json!({
        "model": "local-test",
        "message": {"role": "assistant", "content": ""},
        "done": true,
        "done_reason": "length",
        "prompt_eval_count": 1,
        "eval_count": 1
    });
    assert!(matches!(
        normalize_chunk(&done, "local-test", &BTreeMap::new(), &mut state),
        Err(ProviderError::Rejected)
    ));
}
