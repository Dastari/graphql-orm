//! Contract, capability, continuation, fail-closed, and DNS resolver unit tests
//! for the native xAI Responses adapter.

use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use serde_json::json;

use super::tests_support::{TestSecrets, collect_zdr_stream, context, mock_server, request};
use super::{XAiProvider, XAiProviderConfig};
use crate::{AiProvider, AiProviderDnsResolver, ProviderError, ProviderEvent, SecretRef};

#[tokio::test]
async fn fixed_xai_responses_contract_maps_and_normalizes_tools() {
    let body = concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-test\",\"model\":\"grok-test\"}}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"function_call\",\"id\":\"item-test\",\"call_id\":\"call-test\",\"name\":\"records_read\"}}\n\n",
        "data: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"item-test\",\"arguments\":\"{\\\"recordId\\\":\\\"54\\\"}\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-test\",\"model\":\"grok-test\",\"status\":\"completed\",\"usage\":{\"input_tokens\":12,\"output_tokens\":3,\"input_tokens_details\":{\"cached_tokens\":2}}}}\n\n",
        "data: [DONE]\n\n"
    )
    .to_owned();
    let (endpoint, request_rx, server) = mock_server(body, true).await;
    let reference = SecretRef::parse("xai/test").expect("secret reference should parse");
    let provider = XAiProvider::for_loopback_test(
        XAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "synthetic-xai-key".to_owned())),
        endpoint,
    )
    .expect("loopback xAI provider should build");
    let model_request = request();
    let events = provider
        .stream(model_request.clone().into(), context(&model_request))
        .await
        .expect("xAI stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("xAI stream should normalize");
    assert_eq!(
        events,
        vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("resp-test".to_owned()),
            },
            ProviderEvent::ToolCallStarted {
                call_id: "call-test".to_owned(),
                tool_id: "records.read".to_owned(),
            },
            ProviderEvent::ToolCallCompleted {
                call_id: "call-test".to_owned(),
                arguments: json!({"recordId": "54"}),
            },
            ProviderEvent::Usage {
                input_tokens: 12,
                output_tokens: 3,
                cached_input_tokens: 2,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("resp-test".to_owned()),
            },
        ]
    );
    let request_bytes = request_rx.await.expect("request should be captured");
    let request_text = String::from_utf8(request_bytes).expect("request should be UTF-8");
    let request_lower = request_text.to_ascii_lowercase();
    assert!(request_lower.contains("authorization: bearer synthetic-xai-key"));
    assert!(request_text.contains("\"parallel_tool_calls\":true"));
    assert!(request_text.contains("\"store\":false"));
    assert!(!request_text.contains("openai-organization"));
    assert!(!request_text.contains("\"strict\""));
    server.await.expect("mock server should finish");

    let missing_zdr_body = concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-test\",\"model\":\"grok-test\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-test\",\"model\":\"grok-test\",\"status\":\"completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n"
    )
    .to_owned();
    let (endpoint, _request_rx, server) = mock_server(missing_zdr_body, false).await;
    let reference = SecretRef::parse("xai/test").expect("secret reference should parse");
    let provider = XAiProvider::for_loopback_test(
        XAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "synthetic-xai-key".to_owned())),
        endpoint,
    )
    .expect("loopback xAI provider should build");
    let missing_zdr_request = request();
    assert!(matches!(
        provider
            .stream(
                missing_zdr_request.clone().into(),
                context(&missing_zdr_request)
            )
            .await,
        Err(ProviderError::Rejected)
    ));
    server.await.expect("missing-ZDR server should finish");
}

#[test]
fn capabilities_and_unsupported_surface_are_narrow() {
    let reference = SecretRef::parse("xai/test").expect("secret reference should parse");
    let provider = XAiProvider::for_loopback_test(
        XAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "synthetic-xai-key".to_owned())),
        "http://127.0.0.1:1/v1/responses".to_owned(),
    )
    .expect("loopback xAI provider should build");
    let capabilities = provider.capabilities();
    assert!(capabilities.streaming);
    assert!(capabilities.custom_tools);
    assert!(capabilities.parallel_tool_calls);
    assert!(capabilities.structured_output);
    assert!(!capabilities.image_input);
    assert!(!capabilities.file_input);
    assert!(!capabilities.web_search);
    assert!(!capabilities.code_execution);
    assert!(!capabilities.provider_retained_continuation);
    assert!(!capabilities.stateless_continuation);

    let reference = SecretRef::parse("xai/test").expect("secret reference should parse");
    let mut incompatible = XAiProviderConfig::new(reference.clone());
    incompatible.store_responses = true;
    assert!(matches!(
        XAiProvider::new(
            incompatible,
            Arc::new(TestSecrets(reference, "synthetic-xai-key".to_owned()))
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}

#[tokio::test]
async fn stateless_replay_is_refused_on_xai() {
    let reference = SecretRef::parse("xai/test").expect("secret reference should parse");
    let provider = XAiProvider::for_loopback_test(
        XAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "synthetic-xai-key".to_owned())),
        "http://127.0.0.1:1/v1/responses".to_owned(),
    )
    .expect("loopback xAI provider should build");
    let mut stateless = request();
    stateless.continuation_mode = crate::ModelContinuationMode::StatelessReplay;
    assert!(matches!(
        provider
            .stream(stateless.clone().into(), context(&stateless))
            .await,
        Err(ProviderError::Unsupported)
    ));
}

#[tokio::test]
async fn wrong_model_incomplete_stream_and_unsolicited_builtin_fail_closed() {
    let wrong_model = concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-test\",\"model\":\"swapped-model\"}}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-test\",\"model\":\"swapped-model\",\"status\":\"completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n"
    )
    .to_owned();
    assert!(matches!(
        collect_zdr_stream(wrong_model).await,
        Err(ProviderError::Rejected)
    ));

    let incomplete =
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-test\",\"model\":\"grok-test\"}}\n\n"
            .to_owned();
    assert!(matches!(
        collect_zdr_stream(incomplete).await,
        Err(ProviderError::Unavailable)
    ));

    let unsolicited_builtin = concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-test\",\"model\":\"grok-test\"}}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"item\":{\"type\":\"web_search_call\",\"id\":\"search-test\"}}\n\n"
    )
    .to_owned();
    assert!(matches!(
        collect_zdr_stream(unsolicited_builtin).await,
        Err(ProviderError::Rejected)
    ));
}

#[tokio::test]
async fn dns_resolver_hook_refuses_xai_outbound_connection() {
    struct DenyResolver(tokio::sync::Mutex<Vec<String>>);

    #[async_trait]
    impl AiProviderDnsResolver for DenyResolver {
        async fn resolve_host(
            &self,
            host: &str,
        ) -> Result<Vec<std::net::SocketAddr>, ProviderError> {
            self.0.lock().await.push(host.to_owned());
            Err(ProviderError::EgressDenied)
        }
    }

    let reference = SecretRef::parse("xai/dns-test").expect("secret reference should parse");
    let resolver = Arc::new(DenyResolver(tokio::sync::Mutex::new(Vec::new())));
    let provider = XAiProvider::new(
        XAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "synthetic-xai-key".to_owned())),
    )
    .expect("xAI provider should build")
    .with_dns_resolver(Arc::clone(&resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");

    let model_request = request();
    let result = provider
        .stream(model_request.clone().into(), context(&model_request))
        .await;
    assert!(matches!(result, Err(ProviderError::EgressDenied)));
    assert_eq!(*resolver.0.lock().await, vec!["api.x.ai"]);
}
