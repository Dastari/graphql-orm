use std::collections::BTreeMap;

use futures::TryStreamExt;
use serde_json::json;

use super::super::provider::DEFAULT_MAXIMUM_STREAM_CHUNKS;
use super::super::stream::{
    ChunkState, MAXIMUM_STREAM_BYTES, MAXIMUM_VISIBLE_TEXT_BYTES, normalize_chunk,
    normalized_chunks, stream_chunk_limit,
};
use super::fixtures::{
    context, mock_server, normalize_lines, provider, request, tool_definition, visible_text,
};
use crate::{AiProvider, ModelContinuationMode, ProviderError, ProviderEvent};

#[tokio::test]
async fn total_ndjson_bytes_are_bounded_even_with_small_lines() {
    let line = "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"x\"},\"done\":false}\n";
    let body = line.repeat(MAXIMUM_STREAM_BYTES / line.len() + 1);
    let (base_url, _request, server) = mock_server(&body).await;
    let provider = provider(&base_url);
    let request = request("local-test");
    let context = context("local-test", &request, None, &base_url);
    let result = provider
        .stream(request.into(), context)
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await;
    assert!(matches!(result, Err(ProviderError::Rejected)));
    server.abort();
}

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

#[tokio::test]
async fn ndjson_stream_rejects_wrong_model_and_truncation() {
    let wrong_model = concat!(
        "{\"model\":\"swapped-model\",\"message\":{\"role\":\"assistant\",\"content\":\"unsafe\"},\"done\":false}\n",
        "{\"model\":\"swapped-model\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"prompt_eval_count\":1,\"eval_count\":1}\n"
    );
    let (base_url, request_receiver, server) = mock_server(wrong_model).await;
    let wrong_model_provider = provider(&base_url);
    let model_request = request("local-test");
    let error = wrong_model_provider
        .stream(
            model_request.clone().into(),
            context("local-test", &model_request, None, &base_url),
        )
        .await
        .expect("HTTP stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect_err("a model-swapped stream must fail");
    assert!(matches!(error, ProviderError::Rejected));
    request_receiver.await.expect("request should be captured");
    server.await.expect("server should finish");

    let truncated = "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"partial\"},\"done\":false}\n";
    let (base_url, request_receiver, server) = mock_server(truncated).await;
    let provider = provider(&base_url);
    let error = provider
        .stream(
            model_request.clone().into(),
            context("local-test", &model_request, None, &base_url),
        )
        .await
        .expect("HTTP stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect_err("a stream without a terminal event must fail");
    assert!(matches!(error, ProviderError::Unavailable));
    request_receiver.await.expect("request should be captured");
    server.await.expect("server should finish");
}

#[tokio::test]
async fn ndjson_stream_is_bounded_normalized_and_request_is_native_chat() {
    let ndjson = concat!(
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"hel\"},\"done\":false}\n",
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"lo\"},\"done\":false}\r\n",
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":3,\"eval_count\":2}\n"
    );
    let (base_url, request_receiver, server) = mock_server(ndjson).await;
    let provider = provider(&base_url);
    let model_request = request("local-test");
    let events = provider
        .stream(
            model_request.clone().into(),
            context("local-test", &model_request, None, &base_url),
        )
        .await
        .expect("stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream should normalize");
    let raw_request = request_receiver.await.expect("request should be captured");
    server.await.expect("server should finish");
    let raw_request = String::from_utf8(raw_request).expect("request should be UTF-8");
    assert!(raw_request.starts_with("POST /api/chat HTTP/1.1\r\n"));
    assert!(raw_request.contains("\"think\":false"));
    assert!(!raw_request.contains("synthetic-test-secret"));
    assert_eq!(
        events,
        vec![
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::TextDelta {
                text: "hel".to_owned()
            },
            ProviderEvent::TextDelta {
                text: "lo".to_owned()
            },
            ProviderEvent::Usage {
                input_tokens: 3,
                output_tokens: 2,
                cached_input_tokens: 0
            },
            ProviderEvent::ResponseCompleted { response_id: None }
        ]
    );
}

#[tokio::test]
async fn ndjson_native_tool_call_is_bounded_and_mapped_to_local_tool_id() {
    let ndjson = concat!(
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\",\"tool_calls\":[{\"type\":\"function\",\"function\":{\"name\":\"records_read\",\"arguments\":{\"id\":55}}}]},\"done\":false}\n",
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":12,\"eval_count\":4}\n"
    );
    let (base_url, request_receiver, server) = mock_server(ndjson).await;
    let provider = provider(&base_url);
    let mut model_request = request("local-test");
    model_request.continuation_mode = ModelContinuationMode::StatelessReplay;
    model_request.tools = vec![tool_definition()];
    let events = provider
        .stream(
            model_request.clone().into(),
            context("local-test", &model_request, None, &base_url),
        )
        .await
        .expect("tool stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("tool stream should normalize");
    request_receiver.await.expect("request should be captured");
    server.await.expect("server should finish");
    assert!(matches!(
        events.as_slice(),
        [
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::ToolCallStarted { call_id: started, tool_id },
            ProviderEvent::ToolCallCompleted { call_id: completed, arguments },
            ProviderEvent::Usage { input_tokens: 12, output_tokens: 4, cached_input_tokens: 0 },
            ProviderEvent::ResponseCompleted { response_id: None }
        ] if started == completed
            && started.starts_with("ollama-")
            && tool_id == "records.read"
            && arguments == &json!({"id": 55})
    ));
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
