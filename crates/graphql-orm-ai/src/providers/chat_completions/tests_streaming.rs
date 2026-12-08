//! Streaming, stateless tool replay, parallel call, and HTTP failure tests for
//! the Chat Completions adapter.

use futures::TryStreamExt;
use serde_json::json;

use super::tests_support::{
    body_json, chat_provider, chunk, context, reference, request, serve, sse, text_of, tool, usage,
};
use crate::{
    AiProvider, ModelContinuation, ModelContinuationMode, ModelConversationMessage,
    ModelConversationToolCall, ModelInputBlock, ProviderError, ProviderEvent,
};

#[tokio::test]
async fn text_stream_normalizes_and_reports_usage_without_a_credential() {
    let (endpoint, request_rx, server) = serve(
        "200 OK",
        sse(&[
            chunk(json!({"role": "assistant", "content": "hel"}), None),
            chunk(json!({"content": "lo"}), None),
            chunk(json!({}), Some("stop")),
            usage(7, 2),
        ]),
    )
    .await;
    let provider = chat_provider(&endpoint, None, false, false);
    let model_request = request();
    let events = provider
        .stream(
            model_request.clone().into(),
            context(&model_request, &endpoint, 0),
        )
        .await
        .expect("stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream should normalize");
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
                input_tokens: 7,
                output_tokens: 2,
                cached_input_tokens: 0
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ]
    );
    let raw = request_rx.await.expect("request should be captured");
    assert!(!raw.to_ascii_lowercase().contains("authorization:"));
    let body = body_json(&raw);
    assert_eq!(body["stream"], true);
    assert_eq!(body["stream_options"]["include_usage"], true);
    assert_eq!(body["max_tokens"], 32);
    assert_eq!(
        body["messages"],
        json!([
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": "hello"}
        ])
    );
    server.await.expect("server should finish");
}

#[tokio::test]
async fn fragmented_tool_call_assembles_and_replays_statelessly() {
    let (endpoint, request_rx, server) = serve(
        "200 OK",
        sse(&[
            chunk(
                json!({"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "records_read", "arguments": ""}}]}),
                None,
            ),
            chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"id\":"}}]}), None),
            chunk(json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"7\"}"}}]}), None),
            chunk(json!({}), Some("tool_calls")),
            usage(9, 4),
        ]),
    )
    .await;
    let provider = chat_provider(&endpoint, Some(reference()), true, false);
    assert!(provider.capabilities().stateless_continuation);
    let mut first = request();
    first.continuation_mode = ModelContinuationMode::StatelessReplay;
    first.tools = vec![tool()];
    let events = provider
        .stream(first.clone().into(), context(&first, &endpoint, 0))
        .await
        .expect("stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream should normalize");
    assert!(events.contains(&ProviderEvent::ToolCallStarted {
        call_id: "call_1".to_owned(),
        tool_id: "records.read".to_owned()
    }));
    assert!(events.contains(&ProviderEvent::ToolCallCompleted {
        call_id: "call_1".to_owned(),
        arguments: json!({"id": "7"})
    }));
    let raw = request_rx.await.expect("request should be captured");
    assert!(
        raw.to_ascii_lowercase()
            .contains("authorization: bearer synthetic-chat-key")
    );
    let body = body_json(&raw);
    assert_eq!(body["parallel_tool_calls"], false);
    assert_eq!(body["tools"][0]["function"]["name"], "records_read");
    assert_eq!(body["tools"][0]["function"]["strict"], true);
    server.await.expect("server should finish");

    // Second turn: history and the tool result are replayed.
    let (endpoint, request_rx, server) = serve(
        "200 OK",
        sse(&[
            chunk(json!({"content": "Record 7."}), Some("stop")),
            usage(20, 3),
        ]),
    )
    .await;
    let provider = chat_provider(&endpoint, Some(reference()), true, false);
    let mut second = request();
    second.instructions = Vec::new();
    second.continuation_mode = ModelContinuationMode::StatelessReplay;
    second.tools = vec![tool()];
    second.continuation = Some(ModelContinuation::StatelessConversation {
        instructions: vec!["Be brief.".to_owned()],
        messages: vec![
            ModelConversationMessage::User {
                content: vec![ModelInputBlock::Text {
                    text: "hello".to_owned(),
                }],
            },
            ModelConversationMessage::Assistant {
                content: String::new(),
                tool_calls: vec![ModelConversationToolCall {
                    call_id: "call_1".to_owned(),
                    tool_id: "records.read".to_owned(),
                    provider_name: "records_read".to_owned(),
                    tool_fingerprint: "reviewed-fingerprint".to_owned(),
                    arguments: json!({"id": "7"}),
                }],
            },
        ],
    });
    second.input = vec![ModelInputBlock::ToolResult {
        call_id: "call_1".to_owned(),
        tool_id: "records.read".to_owned(),
        output: json!({"record": 7}),
    }];
    provider
        .stream(second.clone().into(), context(&second, &endpoint, 1))
        .await
        .expect("continuation should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("continuation should normalize");
    let body = body_json(&request_rx.await.expect("request should be captured"));
    assert_eq!(
        body["messages"],
        json!([
            {"role": "system", "content": "Be brief."},
            {"role": "user", "content": "hello"},
            {"role": "assistant", "content": "", "tool_calls": [
                {"id": "call_1", "type": "function", "function": {"name": "records_read", "arguments": "{\"id\":\"7\"}"}}
            ]},
            {"role": "tool", "tool_call_id": "call_1", "content": "{\"record\":7}"}
        ])
    );
    server.await.expect("server should finish");
}

#[tokio::test]
async fn parallel_calls_require_the_declared_capability() {
    let two_calls = sse(&[
        chunk(
            json!({"tool_calls": [
                {"index": 0, "id": "call_a", "function": {"name": "records_read", "arguments": "{\"id\":\"1\"}"}},
                {"index": 1, "id": "call_b", "function": {"name": "records_read", "arguments": "{\"id\":\"2\"}"}}
            ]}),
            None,
        ),
        chunk(json!({}), Some("tool_calls")),
        usage(5, 5),
    ]);
    for parallel in [true, false] {
        let (endpoint, _request_rx, server) = serve("200 OK", two_calls.clone()).await;
        let provider = chat_provider(&endpoint, None, true, parallel);
        let mut model_request = request();
        model_request.continuation_mode = ModelContinuationMode::StatelessReplay;
        model_request.tools = vec![tool()];
        let result = provider
            .stream(
                model_request.clone().into(),
                context(&model_request, &endpoint, 0),
            )
            .await
            .expect("stream should start")
            .try_collect::<Vec<_>>()
            .await;
        if parallel {
            let events = result.expect("declared parallel calls should normalize");
            assert_eq!(
                events
                    .iter()
                    .filter(|event| matches!(event, ProviderEvent::ToolCallCompleted { .. }))
                    .count(),
                2
            );
        } else {
            assert!(matches!(result, Err(ProviderError::Rejected)));
        }
        server.abort();
    }
}

#[tokio::test]
async fn missing_usage_truncation_and_http_failures_fail_closed() {
    // No usage chunk: the turn is refused rather than estimated.
    let (endpoint, _rx, server_task) = serve(
        "200 OK",
        sse(&[chunk(json!({"content": "hi"}), Some("stop"))]),
    )
    .await;
    let provider = chat_provider(&endpoint, None, false, false);
    let model_request = request();
    assert!(matches!(
        provider
            .stream(
                model_request.clone().into(),
                context(&model_request, &endpoint, 0)
            )
            .await
            .expect("stream should start")
            .try_collect::<Vec<_>>()
            .await,
        Err(ProviderError::Rejected)
    ));
    server_task.await.expect("server should finish");

    // Truncated output completes metered and says it may be incomplete.
    let (endpoint, _rx, server_task) = serve(
        "200 OK",
        sse(&[chunk(json!({"content": "hi"}), Some("length")), usage(1, 1)]),
    )
    .await;
    let provider = chat_provider(&endpoint, None, false, false);
    let events = provider
        .stream(
            model_request.clone().into(),
            context(&model_request, &endpoint, 0),
        )
        .await
        .expect("stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("a length stop completes");
    assert!(text_of(&events).contains("may be incomplete"));
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted { .. })
    ));
    server_task.await.expect("server should finish");

    // Authentication and rate limiting map like the Responses adapter.
    for (status, expected) in [
        ("401 Unauthorized", ProviderError::CredentialUnavailable),
        ("429 Too Many Requests", ProviderError::RateLimited),
        ("503 Service Unavailable", ProviderError::Unavailable),
    ] {
        let (endpoint, _rx, server_task) = serve(
            status,
            "{\"error\":{\"message\":\"secret detail\"}}".to_owned(),
        )
        .await;
        let provider = chat_provider(&endpoint, Some(reference()), false, false);
        let Err(error) = provider
            .stream(
                model_request.clone().into(),
                context(&model_request, &endpoint, 0),
            )
            .await
        else {
            panic!("HTTP failure should be refused");
        };
        assert_eq!(
            std::mem::discriminant(&error),
            std::mem::discriminant(&expected)
        );
        assert!(!format!("{error:?}").contains("secret detail"));
        server_task.await.expect("server should finish");
    }
}
