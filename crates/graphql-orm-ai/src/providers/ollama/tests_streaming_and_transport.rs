//! Unit tests for Ollama HTTP streaming, loopback NDJSON framing, entity
//! reference freshness deadlines, and DNS pinning.

use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use serde_json::json;
use url::Url;

use super::config::OllamaProviderConfig;
use super::constants::MAXIMUM_STREAM_BYTES;
use super::provider::OllamaProvider;
use super::tests_support::{context, mock_server, provider, request, tool_definition};
use crate::{
    AiProvider, AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput,
    ModelContinuationMode, ModelInputBlock, ModelRequest, ProviderError, ProviderEvent,
};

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

#[tokio::test]
async fn expired_entity_reference_deadline_sends_unavailable_marker() {
    let base_request = ModelRequest {
        model: "local-test".to_owned(),
        instructions: vec!["Respond briefly.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "synthetic hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::StatelessReplay,
        tools: Vec::new(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(64),
    };
    let mut dispatch = crate::ModelDispatchRequest::resolved_for_test(
        base_request,
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-1".to_owned(),
        },
        json!({"secret_note": "ollama-resolved-sentinel"}),
    )
    .await;
    dispatch.expire_for_test();
    let response = concat!(
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"ok\"},\"done\":false}\n",
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":3,\"eval_count\":2}\n"
    );
    let (base_url, rx, server) = mock_server(response).await;
    let provider = provider(&base_url);
    let ctx = context("local-test", dispatch.request(), None, &base_url);
    let _events = provider
        .stream(dispatch, ctx)
        .await
        .expect("expired reference falls back to unavailable marker")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream completes");
    let captured = String::from_utf8(rx.await.expect("captured")).expect("utf8");
    server.await.expect("server completes");
    assert!(
        !captured.contains("ollama-resolved-sentinel"),
        "expired entity reference data must not be sent: {captured}"
    );
    assert!(
        captured.contains("unavailable"),
        "expired entity reference must degrade to unavailable marker: {captured}"
    );
}

#[tokio::test]
async fn dns_resolver_pins_and_refuses_ollama_connections() {
    struct PlaintextOllamaPolicy(String);

    impl AiProviderEndpointPolicy for PlaintextOllamaPolicy {
        fn authorize_endpoint(
            &self,
            provider_kind: AiProviderKindInput,
            normalized_url: &str,
        ) -> bool {
            provider_kind == AiProviderKindInput::Ollama && normalized_url == self.0
        }

        fn authorize_plaintext_endpoint(
            &self,
            provider_kind: AiProviderKindInput,
            normalized_url: &str,
        ) -> bool {
            provider_kind == AiProviderKindInput::Ollama && normalized_url == self.0
        }
    }

    struct TestResolver {
        calls: tokio::sync::Mutex<Vec<String>>,
        target: Option<std::net::SocketAddr>,
    }

    #[async_trait]
    impl AiProviderDnsResolver for TestResolver {
        async fn resolve_host(
            &self,
            host: &str,
        ) -> Result<Vec<std::net::SocketAddr>, ProviderError> {
            self.calls.lock().await.push(host.to_owned());
            self.target
                .map(|addr| vec![addr])
                .ok_or(ProviderError::EgressDenied)
        }
    }

    let response = concat!(
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"pinned\"},\"done\":false}\n",
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":3,\"eval_count\":2}\n"
    );
    let (loopback_base, _rx, server) = mock_server(response).await;
    let port = Url::parse(&loopback_base)
        .expect("loopback url parses")
        .port()
        .expect("port");
    let hostname_base = format!("http://ollama-gateway.invalid:{port}/");
    let allow_resolver = Arc::new(TestResolver {
        calls: tokio::sync::Mutex::new(Vec::new()),
        target: Some(std::net::SocketAddr::from(([127, 0, 0, 1], port))),
    });
    let provider = OllamaProvider::new(
        OllamaProviderConfig::new(&hostname_base),
        Arc::new(PlaintextOllamaPolicy(hostname_base.clone())),
    )
    .expect("ollama provider should build")
    .with_dns_resolver(Arc::clone(&allow_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");

    let model_request = request("local-test");
    let events = provider
        .stream(
            model_request.clone().into(),
            context("local-test", &model_request, None, &hostname_base),
        )
        .await
        .expect("pinned ollama stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("pinned ollama stream should normalize");
    server.await.expect("server completes");
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderEvent::TextDelta { text } if text == "pinned"
    )));
    assert_eq!(
        *allow_resolver.calls.lock().await,
        vec!["ollama-gateway.invalid"]
    );

    let deny_resolver = Arc::new(TestResolver {
        calls: tokio::sync::Mutex::new(Vec::new()),
        target: None,
    });
    let denied = OllamaProvider::new(
        OllamaProviderConfig::new(&hostname_base),
        Arc::new(PlaintextOllamaPolicy(hostname_base.clone())),
    )
    .expect("ollama provider should build")
    .with_dns_resolver(Arc::clone(&deny_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");
    assert!(matches!(
        denied
            .stream(
                model_request.clone().into(),
                context("local-test", &model_request, None, &hostname_base),
            )
            .await,
        Err(ProviderError::EgressDenied)
    ));
    assert_eq!(
        *deny_resolver.calls.lock().await,
        vec!["ollama-gateway.invalid"]
    );
}
