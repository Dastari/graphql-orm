use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use futures::TryStreamExt;
use serde_json::json;
use tokio::net::TcpListener;

use super::normalizer::AnthropicEventNormalizer;
use super::provider::ANTHROPIC_MESSAGES_ENDPOINT;
use super::sse::SseFrame;
use super::tests_support::{
    LoopbackPolicy, TestSecrets, context, initial_request, mock_server, test_provider,
};
use super::{AnthropicProvider, AnthropicProviderConfig};
use crate::{AiProvider, AiSecretStore, ProviderError, ProviderEvent, SecretRef};

#[tokio::test]
async fn messages_sse_normalizes_text_tools_and_cumulative_usage() {
    let body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-test\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"usage\":{\"input_tokens\":12,\"output_tokens\":1,\"cache_creation_input_tokens\":0,\"cache_read_input_tokens\":2}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"Checking.\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":1,\"content_block\":{\"type\":\"tool_use\",\"id\":\"toolu-test\",\"name\":\"records_read\",\"input\":{}}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":1,\"delta\":{\"type\":\"input_json_delta\",\"partial_json\":\"{\\\"recordId\\\":\\\"54\\\"}\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"tool_use\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":7}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    )
    .to_owned();
    let (endpoint, request_rx, server) = mock_server("200 OK", "text/event-stream", body).await;
    let provider = test_provider(&endpoint);
    let request = initial_request();
    let events = provider
        .stream(request.clone().into(), context(&request, &endpoint))
        .await
        .expect("Anthropic stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("Anthropic stream should normalize");
    assert_eq!(
        events,
        vec![
            ProviderEvent::ResponseStarted { response_id: None },
            ProviderEvent::TextDelta {
                text: "Checking.".to_owned(),
            },
            ProviderEvent::ToolCallStarted {
                call_id: "toolu-test".to_owned(),
                tool_id: "records.read".to_owned(),
            },
            ProviderEvent::ToolArgumentsDelta {
                call_id: "toolu-test".to_owned(),
                delta: "{\"recordId\":\"54\"}".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "toolu-test".to_owned(),
                arguments: json!({"recordId": "54"}),
            },
            ProviderEvent::Usage {
                input_tokens: 14,
                output_tokens: 7,
                cached_input_tokens: 2,
            },
            ProviderEvent::ResponseCompleted { response_id: None },
        ]
    );
    let request_bytes = request_rx.await.expect("request should be captured");
    let request_text = String::from_utf8(request_bytes).expect("request should be UTF-8");
    let request_lower = request_text.to_ascii_lowercase();
    assert!(request_lower.contains("x-api-key: synthetic-anthropic-key"));
    assert!(request_lower.contains("anthropic-version: 2023-06-01"));
    assert!(request_text.contains("\"name\":\"records_read\""));
    server.await.expect("mock server should finish");
}

#[tokio::test]
async fn custom_endpoints_are_policy_checked_and_bind_the_egress_destination() {
    let reference = SecretRef::parse("anthropic/test").expect("reference should parse");
    let secrets: Arc<dyn AiSecretStore> = Arc::new(TestSecrets(
        reference.clone(),
        "synthetic-anthropic-key".to_owned(),
    ));
    let gateway = "https://gateway.example/anthropic/v1/messages";
    assert!(matches!(
        AnthropicProvider::with_endpoint(
            AnthropicProviderConfig::new(reference.clone()),
            Arc::new(LoopbackPolicy(
                "https://other.example/v1/messages".to_owned()
            )),
            secrets.clone(),
            gateway,
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));
    for unsafe_endpoint in [
        "ftp://gateway.example/v1/messages",
        "https://user:pass@gateway.example/v1/messages",
        "https://gateway.example/v1/messages?key=1",
        "https://gateway.example/v1/messages#fragment",
        "https://gateway.example/",
        "https:///v1/messages",
    ] {
        assert!(
            AnthropicProvider::with_endpoint(
                AnthropicProviderConfig::new(reference.clone()),
                Arc::new(LoopbackPolicy(unsafe_endpoint.to_owned())),
                secrets.clone(),
                unsafe_endpoint,
            )
            .is_err(),
            "{unsafe_endpoint}"
        );
    }
    let provider = AnthropicProvider::with_endpoint(
        AnthropicProviderConfig::new(reference.clone()),
        Arc::new(LoopbackPolicy(gateway.to_owned())),
        secrets.clone(),
        gateway,
    )
    .expect("approved gateway should build");
    assert!(format!("{provider:?}").contains("<deployment-authorized>"));
    assert!(!format!("{provider:?}").contains("gateway.example"));
    // A manifest approved for the default destination cannot reach a gateway.
    let request = initial_request();
    assert!(matches!(
        provider
            .stream(request.clone().into(), context(&request, "anthropic"))
            .await,
        Err(ProviderError::EgressDenied)
    ));

    // The default constructor keeps the fixed official endpoint and checks.
    let official = AnthropicProvider::new(AnthropicProviderConfig::new(reference), secrets)
        .expect("default provider should build");
    assert_eq!(official.endpoint, ANTHROPIC_MESSAGES_ENDPOINT);
    assert!(official.bound_destination.is_none());
    assert!(format!("{official:?}").contains("<official>"));
}

#[tokio::test]
async fn http_and_stream_failures_are_safely_classified() {
    let request = initial_request();
    let (endpoint, _request_rx, server) =
        mock_server("401 Unauthorized", "application/json", "{}".to_owned()).await;
    let provider = test_provider(&endpoint);
    assert!(matches!(
        provider
            .stream(request.clone().into(), context(&request, &endpoint))
            .await,
        Err(ProviderError::CredentialUnavailable)
    ));
    server.await.expect("401 server should finish");

    let (endpoint, _request_rx, server) =
        mock_server("529 Overloaded", "application/json", "{}".to_owned()).await;
    let provider = test_provider(&endpoint);
    assert!(matches!(
        provider
            .stream(request.clone().into(), context(&request, &endpoint))
            .await,
        Err(ProviderError::Unavailable)
    ));
    server.await.expect("529 server should finish");

    let mut normalizer = AnthropicEventNormalizer::new(
        "test-model".to_owned(),
        [("records_read".to_owned(), "records.read".to_owned())]
            .into_iter()
            .collect(),
        128,
    );
    normalizer
        .normalize(SseFrame {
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
        .expect("message should start");
    assert!(matches!(
        normalizer.normalize(SseFrame {
            event: "content_block_start".to_owned(),
            data: json!({
                "type": "content_block_start",
                "index": 0,
                "content_block": {"type": "thinking", "thinking": "hidden"}
            })
            .to_string(),
        }),
        Err(ProviderError::Rejected)
    ));

    let mut cache_write =
        AnthropicEventNormalizer::new("test-model".to_owned(), BTreeMap::new(), 128);
    assert!(matches!(
        cache_write.normalize(SseFrame {
            event: "message_start".to_owned(),
            data: json!({
                "type": "message_start",
                "message": {
                    "role": "assistant",
                    "model": "test-model",
                    "content": [],
                    "usage": {
                        "input_tokens": 1,
                        "cache_creation_input_tokens": 2,
                        "cache_read_input_tokens": 0
                    }
                }
            })
            .to_string(),
        }),
        Err(ProviderError::Rejected)
    ));
}

#[tokio::test]
async fn empty_and_whitespace_secrets_are_refused() {
    let request = initial_request();
    let reference = SecretRef::parse("anthropic/empty-test").expect("reference should parse");
    for bad_secret in ["", "   ", "\t  "] {
        let (endpoint, _request_rx, server) =
            mock_server("200 OK", "text/event-stream", String::new()).await;
        let provider = AnthropicProvider::with_endpoint(
            AnthropicProviderConfig::new(reference.clone()),
            Arc::new(LoopbackPolicy(endpoint.clone())),
            Arc::new(TestSecrets(reference.clone(), bad_secret.to_owned())),
            &endpoint,
        )
        .expect("provider should build");
        let result = provider
            .stream(request.clone().into(), context(&request, &endpoint))
            .await;
        server.abort();
        assert!(
            matches!(result, Err(ProviderError::InvalidConfiguration(_))),
            "empty or whitespace secret {bad_secret:?} must be refused"
        );
    }
}

#[tokio::test]
async fn prepare_dispatch_refuses_empty_and_whitespace_secrets() {
    let request = initial_request();
    let reference =
        SecretRef::parse("anthropic/prepare-empty-test").expect("reference should parse");
    let endpoint = "http://127.0.0.1:1/v1/messages";
    for bad_secret in ["", "   ", "\t  ", "bad\r\nkey"] {
        let provider = AnthropicProvider::with_endpoint(
            AnthropicProviderConfig::new(reference.clone()),
            Arc::new(LoopbackPolicy(endpoint.to_owned())),
            Arc::new(TestSecrets(reference.clone(), bad_secret.to_owned())),
            endpoint,
        )
        .expect("provider should build");
        let ctx = context(&request, endpoint);
        assert!(
            matches!(
                provider.prepare_dispatch(&request, &ctx).await,
                Err(ProviderError::InvalidConfiguration(_))
            ),
            "prepare_dispatch must refuse invalid secret {bad_secret:?}"
        );
        assert!(
            matches!(
                provider.dispatch(request.clone().into(), ctx).await,
                crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(
                    ProviderError::InvalidConfiguration(_)
                )
            ),
            "dispatch must report RejectedBeforeDispatch for invalid secret {bad_secret:?}"
        );
    }
}

#[tokio::test]
async fn prepare_dispatch_and_dispatch_refuse_empty_key_without_connecting_to_server() {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener should bind");
    let address = listener.local_addr().expect("listener address");
    let endpoint = format!("http://{address}/v1/messages");
    let request = initial_request();
    let reference = SecretRef::parse("anthropic/live-empty-test").expect("reference should parse");

    for bad_secret in ["", "   ", "\t\n"] {
        let provider = AnthropicProvider::with_endpoint(
            AnthropicProviderConfig::new(reference.clone()),
            Arc::new(LoopbackPolicy(endpoint.clone())),
            Arc::new(TestSecrets(reference.clone(), bad_secret.to_owned())),
            &endpoint,
        )
        .expect("provider should build");
        let ctx = context(&request, &endpoint);
        assert!(
            matches!(
                provider.prepare_dispatch(&request, &ctx).await,
                Err(ProviderError::InvalidConfiguration(_))
            ),
            "prepare_dispatch must refuse empty/invalid secret {bad_secret:?}"
        );
        assert!(
            matches!(
                provider.dispatch(request.clone().into(), ctx).await,
                crate::AiProviderDispatchOutcome::RejectedBeforeDispatch(
                    ProviderError::InvalidConfiguration(_)
                )
            ),
            "dispatch must report RejectedBeforeDispatch for {bad_secret:?}"
        );
    }

    assert!(
        tokio::time::timeout(Duration::from_millis(50), listener.accept())
            .await
            .is_err(),
        "empty Anthropic key must be refused before any network connection is opened"
    );
}
