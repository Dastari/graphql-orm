//! Egress profile binding, capability fail-closed validation, and stateless
//! tool continuation tests for the OpenAI-compatible Responses adapter.

use std::sync::Arc;

use futures::TryStreamExt;

use super::tests_support::{
    TestEndpointPolicy, TestSecrets, context, context_with_tool_results, mock_server, read_tool,
    request, request_json, sse_server, stateless_provider,
};
use super::{OpenAiCompatibleProvider, OpenAiCompatibleProviderConfig};
use crate::{
    AiOpenAiCompatibleProfileView, AiProvider, AiProviderKindInput, AiProviderProfileView,
    ModelContinuationMode, ModelInputBlock, ProviderError, ProviderEvent, SecretRef,
};

#[tokio::test]
async fn exact_profile_destination_and_retention_are_bound_before_transport() {
    let (endpoint, request_rx, server) = mock_server().await;
    let reference = SecretRef::parse("compatible/test").expect("reference should parse");
    let mut config = OpenAiCompatibleProviderConfig::new(
        "compatible-profile",
        endpoint.clone(),
        reference.clone(),
        "deployment-reviewed",
    );
    config.capabilities.provider_retained_continuation = true;
    let provider = OpenAiCompatibleProvider::new(
        config,
        Arc::new(TestEndpointPolicy(endpoint.clone(), true)),
        Arc::new(TestSecrets(reference)),
    )
    .expect("compatible provider should build");
    let model_request = request();
    let events = provider
        .stream(
            model_request.clone().into(),
            context(&model_request, &endpoint),
        )
        .await
        .expect("compatible stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("compatible stream should normalize");
    assert!(matches!(
        events.as_slice(),
        [
            ProviderEvent::ResponseStarted { .. },
            ProviderEvent::TextDelta { .. },
            ProviderEvent::Usage { .. },
            ProviderEvent::ResponseCompleted { .. }
        ]
    ));
    let raw = String::from_utf8(request_rx.await.expect("request should be captured"))
        .expect("request should be UTF-8");
    assert!(
        raw.to_ascii_lowercase()
            .contains("authorization: bearer synthetic-compatible-key")
    );
    assert!(raw.contains("\"store\":true"));
    server.await.expect("mock server should finish");

    let reference = SecretRef::parse("compatible/test").expect("reference should parse");
    let denied_endpoint = "http://127.0.0.1:1/v1/responses".to_owned();
    let provider = OpenAiCompatibleProvider::new(
        OpenAiCompatibleProviderConfig::new(
            "compatible-profile",
            denied_endpoint.clone(),
            reference.clone(),
            "deployment-reviewed",
        ),
        Arc::new(TestEndpointPolicy(denied_endpoint.clone(), true)),
        Arc::new(TestSecrets(reference)),
    )
    .expect("compatible provider should build");
    let model_request = request();
    assert!(matches!(
        provider
            .stream(
                model_request.clone().into(),
                context(&model_request, "http://swapped.invalid/v1/responses")
            )
            .await,
        Err(ProviderError::EgressDenied)
    ));
}

#[tokio::test]
async fn stateless_tool_continuation_replays_without_provider_retention() {
    // Turn 1: the model calls one tool; no response reference is surfaced.
    let (endpoint, request_rx, server) = sse_server(concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-1\",\"model\":\"compatible-test\"}}\n\n",
        "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc-1\",\"call_id\":\"call-1\",\"name\":\"records_read\",\"arguments\":\"\"}}\n\n",
        "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc-1\",\"delta\":\"{\\\"id\\\":\\\"7\\\"}\"}\n\n",
        "data: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"fc-1\",\"arguments\":\"{\\\"id\\\":\\\"7\\\"}\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-1\",\"model\":\"compatible-test\",\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}\n\n"
    ))
    .await;
    let provider = stateless_provider(&endpoint);
    assert!(provider.capabilities().stateless_continuation);
    assert!(!provider.capabilities().provider_retained_continuation);
    let mut first = request();
    first.continuation_mode = ModelContinuationMode::StatelessReplay;
    first.tools = vec![read_tool()];
    let events = provider
        .stream(first.clone().into(), context(&first, &endpoint))
        .await
        .expect("stateless stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("stateless stream should normalize");
    assert!(matches!(
        events.first(),
        Some(ProviderEvent::ResponseStarted { response_id: None })
    ));
    assert!(matches!(
        events.last(),
        Some(ProviderEvent::ResponseCompleted { response_id: None })
    ));
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderEvent::ToolCallCompleted { call_id, .. } if call_id == "call-1"
    )));
    let body = request_json(request_rx.await.expect("request should be captured"));
    assert_eq!(body["store"], false);
    assert!(body.get("previous_response_id").is_none());
    server.await.expect("mock server should finish");

    // Turn 2: the bounded conversation and the tool result are replayed.
    let (endpoint2, request_rx, server) = sse_server(concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-2\",\"model\":\"compatible-test\"}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"done\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-2\",\"model\":\"compatible-test\",\"status\":\"completed\",\"usage\":{\"input_tokens\":9,\"output_tokens\":1}}}\n\n"
    ))
    .await;
    let provider = stateless_provider(&endpoint2);
    let mut second = request();
    second.instructions = Vec::new();
    second.continuation_mode = ModelContinuationMode::StatelessReplay;
    second.tools = vec![read_tool()];
    second.continuation = Some(crate::ModelContinuation::StatelessConversation {
        instructions: vec!["Return a synthetic greeting.".to_owned()],
        messages: vec![
            crate::ModelConversationMessage::User {
                content: vec![ModelInputBlock::Text {
                    text: "hello".to_owned(),
                }],
            },
            crate::ModelConversationMessage::Assistant {
                content: String::new(),
                tool_calls: vec![crate::ModelConversationToolCall {
                    call_id: "call-1".to_owned(),
                    tool_id: "records.read".to_owned(),
                    provider_name: "records_read".to_owned(),
                    tool_fingerprint: "reviewed-fingerprint".to_owned(),
                    arguments: serde_json::json!({"id": "7"}),
                }],
            },
        ],
    });
    second.input = vec![ModelInputBlock::ToolResult {
        call_id: "call-1".to_owned(),
        tool_id: "records.read".to_owned(),
        output: serde_json::json!({"record": 7}),
    }];
    let events = provider
        .stream(
            second.clone().into(),
            context_with_tool_results(&second, &endpoint2, 1),
        )
        .await
        .expect("stateless continuation should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("stateless continuation should normalize");
    assert!(events.iter().all(|event| !matches!(
        event,
        ProviderEvent::ResponseStarted {
            response_id: Some(_)
        } | ProviderEvent::ResponseCompleted {
            response_id: Some(_)
        }
    )));
    let body = request_json(request_rx.await.expect("request should be captured"));
    assert_eq!(body["store"], false);
    assert!(body.get("previous_response_id").is_none());
    assert_eq!(body["instructions"], "Return a synthetic greeting.");
    assert_eq!(
        body["input"],
        serde_json::json!([
            {"role": "user", "content": [{"type": "input_text", "text": "hello"}]},
            {"type": "function_call", "call_id": "call-1", "name": "records_read", "arguments": "{\"id\":\"7\"}"},
            {"type": "function_call_output", "call_id": "call-1", "output": "{\"record\":7}"}
        ])
    );
    server.await.expect("mock server should finish");
}

#[tokio::test]
async fn stateless_replay_is_refused_with_provider_retention() {
    let reference = SecretRef::parse("compatible/test").expect("reference should parse");
    let endpoint = "http://127.0.0.1:1/v1/responses".to_owned();
    let mut config = OpenAiCompatibleProviderConfig::new(
        "compatible-profile",
        endpoint.clone(),
        reference.clone(),
        "deployment-reviewed",
    );
    config.capabilities.custom_tools = true;
    config.capabilities.provider_retained_continuation = true;
    let provider = OpenAiCompatibleProvider::new(
        config,
        Arc::new(TestEndpointPolicy(endpoint.clone(), true)),
        Arc::new(TestSecrets(reference)),
    )
    .expect("compatible provider should build");
    assert!(!provider.capabilities().stateless_continuation);
    let mut stateless = request();
    stateless.continuation_mode = ModelContinuationMode::StatelessReplay;
    assert!(matches!(
        provider
            .stream(stateless.clone().into(), context(&stateless, &endpoint))
            .await,
        Err(ProviderError::Unsupported)
    ));

    // A profile without custom tools does not declare stateless replay.
    let reference = SecretRef::parse("compatible/test").expect("reference should parse");
    let text_only = OpenAiCompatibleProvider::new(
        OpenAiCompatibleProviderConfig::new(
            "compatible-profile",
            endpoint.clone(),
            reference.clone(),
            "deployment-reviewed",
        ),
        Arc::new(TestEndpointPolicy(endpoint.clone(), true)),
        Arc::new(TestSecrets(reference)),
    )
    .expect("text-only provider should build");
    assert!(!text_only.capabilities().stateless_continuation);
    assert!(matches!(
        text_only
            .stream(stateless.clone().into(), context(&stateless, &endpoint))
            .await,
        Err(ProviderError::Unsupported)
    ));
}

#[test]
fn endpoint_and_capability_profiles_fail_closed() {
    let reference = SecretRef::parse("compatible/test").expect("reference should parse");
    let endpoint = "https://compatible.example/v1/responses".to_owned();
    let config = OpenAiCompatibleProviderConfig::new(
        "compatible-profile",
        endpoint.clone(),
        reference.clone(),
        "deployment-reviewed",
    );
    assert!(matches!(
        OpenAiCompatibleProvider::new(
            config,
            Arc::new(TestEndpointPolicy(endpoint.clone(), false)),
            Arc::new(TestSecrets(reference.clone()))
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));

    let mut invalid = OpenAiCompatibleProviderConfig::new(
        "compatible-profile",
        endpoint.clone(),
        reference.clone(),
        "deployment-reviewed",
    );
    invalid.capabilities.parallel_tool_calls = true;
    assert!(matches!(
        OpenAiCompatibleProvider::new(
            invalid,
            Arc::new(TestEndpointPolicy(endpoint, true)),
            Arc::new(TestSecrets(reference))
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));

    let profile = AiProviderProfileView {
        id: uuid::Uuid::new_v4(),
        scope_kind: "project".to_owned(),
        scope_id: "compatible-test".to_owned(),
        tenant_id: None,
        provider_kind: AiProviderKindInput::OpenAiCompatible.as_str().to_owned(),
        display_name: "Compatible test".to_owned(),
        base_url: Some("https://compatible.example/v1/responses".to_owned()),
        openai_compatible: Some(AiOpenAiCompatibleProfileView {
            retention: "deployment-reviewed".to_owned(),
            custom_tools: true,
            parallel_tool_calls: false,
            structured_output: true,
            provider_retained_continuation: false,
        }),
        credential_configured: true,
        enabled: true,
        row_version: 1,
        updated_at: 1,
    };
    let from_profile = OpenAiCompatibleProviderConfig::from_profile(
        &profile,
        SecretRef::parse("compatible/profile").expect("reference should parse"),
    )
    .expect("reviewed enabled profile should construct configuration");
    assert_eq!(from_profile.profile_id, profile.id.to_string());
    assert!(from_profile.capabilities.custom_tools);
    assert!(from_profile.capabilities.structured_output);

    let mut disabled = profile;
    disabled.enabled = false;
    assert!(matches!(
        OpenAiCompatibleProviderConfig::from_profile(
            &disabled,
            SecretRef::parse("compatible/profile").expect("reference should parse")
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}
