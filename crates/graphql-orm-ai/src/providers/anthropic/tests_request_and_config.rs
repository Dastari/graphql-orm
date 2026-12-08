//! Unit tests for Anthropic request-body mapping, custom endpoint policy
//! checks, model snapshot pinning, and secret header redaction.

use std::sync::Arc;

use secrecy::SecretString;
use serde_json::json;

use super::config::AnthropicProviderConfig;
use super::constants::ANTHROPIC_MESSAGES_ENDPOINT;
use super::provider::AnthropicProvider;
use super::tests_support::{
    LoopbackPolicy, TestSecrets, context, definition, initial_request, test_provider,
};
use crate::{
    AiProvider, AiSecretStore, ModelContinuation, ModelContinuationMode, ModelConversationMessage,
    ModelConversationToolCall, ModelInputBlock, ModelRequest, ProviderError, SecretRef,
};

#[test]
fn stateless_history_tools_and_structured_output_map_exactly() {
    let provider = test_provider("http://127.0.0.1:1/v1/messages");
    let tool = definition();
    let first = ModelConversationToolCall {
        call_id: "toolu-first".to_owned(),
        tool_id: tool.tool_id.clone(),
        provider_name: tool.provider_name.clone(),
        tool_fingerprint: tool.fingerprint.clone(),
        arguments: json!({"recordId": "54"}),
    };
    let second = ModelConversationToolCall {
        call_id: "toolu-second".to_owned(),
        tool_id: tool.tool_id.clone(),
        provider_name: tool.provider_name.clone(),
        tool_fingerprint: tool.fingerprint.clone(),
        arguments: json!({"recordId": "55"}),
    };
    let current = ModelConversationToolCall {
        call_id: "toolu-current".to_owned(),
        tool_id: tool.tool_id.clone(),
        provider_name: tool.provider_name.clone(),
        tool_fingerprint: tool.fingerprint.clone(),
        arguments: json!({"recordId": "56"}),
    };
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: Vec::new(),
        input: vec![ModelInputBlock::ToolResult {
            call_id: current.call_id.clone(),
            tool_id: current.tool_id.clone(),
            output: json!({"recordId": "56", "subject": "current"}),
        }],
        continuation: Some(ModelContinuation::StatelessConversation {
            instructions: vec!["Use only authorized records.".to_owned()],
            messages: vec![
                ModelConversationMessage::User {
                    content: vec![ModelInputBlock::Text {
                        text: "Read three records".to_owned(),
                    }],
                },
                ModelConversationMessage::Assistant {
                    content: "I will read the first two.".to_owned(),
                    tool_calls: vec![first.clone(), second.clone()],
                },
                ModelConversationMessage::Tool {
                    call_id: first.call_id.clone(),
                    tool_id: first.tool_id.clone(),
                    provider_name: first.provider_name.clone(),
                    output: json!({"recordId": "54"}),
                },
                ModelConversationMessage::Tool {
                    call_id: second.call_id.clone(),
                    tool_id: second.tool_id.clone(),
                    provider_name: second.provider_name.clone(),
                    output: json!({"recordId": "55"}),
                },
                ModelConversationMessage::Assistant {
                    content: String::new(),
                    tool_calls: vec![current.clone()],
                },
            ],
        }),
        continuation_mode: ModelContinuationMode::StatelessReplay,
        tools: vec![tool],
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(256),
    };
    let body = provider
        .request_body(&request)
        .expect("exact stateless history should map");
    assert_eq!(body["system"], "Use only authorized records.");
    assert_eq!(body["tools"][0]["name"], "records_read");
    assert_eq!(body["tools"][0]["strict"], true);
    assert_eq!(body["messages"].as_array().map(Vec::len), Some(5));
    assert_eq!(body["messages"][1]["content"][1]["id"], "toolu-first");
    assert_eq!(body["messages"][2]["role"], "user");
    assert_eq!(
        body["messages"][2]["content"].as_array().map(Vec::len),
        Some(2)
    );
    assert_eq!(
        body["messages"][4]["content"][0]["tool_use_id"],
        "toolu-current"
    );

    let structured = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec!["Return the requested structure.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "Summarize this synthetic record.".to_owned(),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: Vec::new(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: Some(json!({
            "type": "object",
            "properties": {"summary": {"type": "string"}},
            "required": ["summary"],
            "additionalProperties": false
        })),
        maximum_output_tokens: Some(128),
    };
    let structured_body = provider
        .request_body(&structured)
        .expect("structured text request should map");
    assert_eq!(
        structured_body["output_config"]["format"]["type"],
        "json_schema"
    );

    let mut non_strict = initial_request();
    non_strict.tools[0].strict = false;
    assert!(matches!(
        provider.request_body(&non_strict),
        Err(ProviderError::Unsupported)
    ));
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

#[test]
fn snapshot_mappings_are_validated_and_single_valued() {
    let provider = || test_provider("http://127.0.0.1:9/v1/messages");
    let mapped = provider()
        .with_model_snapshot("model-alias", "model-alias-20250101")
        .expect("a pinned snapshot is accepted");
    assert_eq!(
        mapped
            .model_snapshots
            .get("model-alias")
            .map(String::as_str),
        Some("model-alias-20250101")
    );
    assert!(
        mapped
            .with_model_snapshot("model-alias", "model-alias-20260101")
            .is_err(),
        "one requested identifier pins one snapshot"
    );
    for (requested, snapshot) in [
        ("", "model-alias-20250101"),
        ("model-alias", ""),
        ("model-alias", "model-alias"),
        ("model alias", "model-alias-20250101"),
        ("model-alias", "model/alias"),
    ] {
        assert!(provider().with_model_snapshot(requested, snapshot).is_err());
    }
    let long = "m".repeat(129);
    assert!(provider().with_model_snapshot(long, "model-alias").is_err());
}

#[test]
fn debug_formatted_request_does_not_reveal_api_key() {
    let provider = test_provider("http://127.0.0.1:1/v1/messages");
    let body = provider
        .request_body(&initial_request())
        .expect("request body should build");
    let sentinel = "sk-ant-synthetic-secret-value-never-log";
    let secret = SecretString::from(sentinel.to_owned());
    let built = provider
        .build_stream_request(&body, &secret)
        .expect("stream request should build");
    let header = built
        .headers()
        .get("x-api-key")
        .expect("x-api-key header should be present");
    assert!(header.is_sensitive(), "x-api-key must be marked sensitive");
    let debug_request = format!("{built:?}");
    let debug_headers = format!("{:?}", built.headers());
    assert!(
        !debug_request.contains(sentinel),
        "Debug output of Anthropic request must not reveal API key: {debug_request}"
    );
    assert!(
        !debug_headers.contains(sentinel),
        "Debug output of Anthropic headers must not reveal API key: {debug_headers}"
    );
}
