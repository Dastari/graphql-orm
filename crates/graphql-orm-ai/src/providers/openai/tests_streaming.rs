//! Response streaming, retention, and credential tests.

use std::path::PathBuf;
use std::sync::Arc;

use futures::TryStreamExt;

use super::config::OpenAiProviderConfig;
use super::provider::OpenAiProvider;
use super::tests_support::{
    LiveFileSecrets, TestSecrets, background_context, context, mock_server, mock_server_capturing,
    visible_text,
};
use crate::{
    AiProvider, AiSecretStore, ModelInputBlock, ModelReasoningSummaryRequest, ModelRequest,
    ProviderError, ProviderEvent, SecretRef,
};

#[tokio::test]
async fn retained_response_transport_requires_matching_egress_retention() {
    let reference =
        SecretRef::parse("openai/retention-test").expect("test secret reference should parse");
    let secrets: Arc<dyn AiSecretStore> =
        Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned()));
    let mut config = OpenAiProviderConfig::new(reference);
    config.store_responses = true;
    let provider =
        OpenAiProvider::new(config, secrets).expect("retained-response provider should build");
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec!["Respond briefly.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "synthetic hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(32),
    };

    let estimated_bytes = request.conservative_egress_bytes();
    assert!(matches!(
        provider
            .stream(request.into(), context("test-model", estimated_bytes))
            .await,
        Err(ProviderError::EgressDenied)
    ));
}

#[tokio::test]
async fn stateless_turns_surface_no_provider_response_id() {
    let sse = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_test\",\"model\":\"test-model\"}}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_test\",\"model\":\"test-model\",\"status\":\"completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n"
    );
    let (endpoint, server) = mock_server(sse).await;
    let reference = SecretRef::parse("openai/test").expect("reference should parse");
    let provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("provider should build");
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec!["Respond briefly.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "synthetic hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::StatelessReplay,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(32),
    };
    let estimated_bytes = request.conservative_egress_bytes();
    let events = provider
        .stream(request.into(), context("test-model", estimated_bytes))
        .await
        .expect("stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream should normalize");
    server.await.expect("server task should finish");
    assert_eq!(
        events.first(),
        Some(&ProviderEvent::ResponseStarted { response_id: None })
    );
    assert_eq!(
        events.last(),
        Some(&ProviderEvent::ResponseCompleted { response_id: None })
    );
}

#[tokio::test]
async fn responses_sse_is_normalized_without_retaining_secret_or_raw_body() {
    let sse = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_test\",\"model\":\"test-model\"}}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_test\",\"model\":\"test-model\",\"status\":\"completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":1,\"input_tokens_details\":{\"cached_tokens\":1}}}}\n\n"
    );
    let (endpoint, server) = mock_server(sse).await;
    let reference = SecretRef::parse("openai/test").expect("reference should parse");
    let provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("provider should build");
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec!["Respond briefly.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "synthetic hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(32),
    };
    let estimated_bytes = request.conservative_egress_bytes();
    let events = provider
        .stream(request.into(), context("test-model", estimated_bytes))
        .await
        .expect("stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream should normalize");
    server.await.expect("server task should finish");

    assert_eq!(
        events,
        vec![
            ProviderEvent::ResponseStarted {
                response_id: Some("resp_test".to_owned())
            },
            ProviderEvent::TextDelta {
                text: "hello".to_owned()
            },
            ProviderEvent::Usage {
                input_tokens: 3,
                output_tokens: 1,
                cached_input_tokens: 1
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("resp_test".to_owned())
            }
        ]
    );
}

#[tokio::test]
#[ignore = "explicit opt-in live OpenAI smoke test; synthetic text only"]
async fn live_openai_synthetic_text_smoke_test() {
    let key_file = std::env::var_os("GRAPHQL_ORM_AI_OPENAI_KEY_FILE")
        .map(PathBuf::from)
        .expect("set GRAPHQL_ORM_AI_OPENAI_KEY_FILE for the ignored live test");
    let model =
        std::env::var("GRAPHQL_ORM_AI_OPENAI_MODEL").unwrap_or_else(|_| "gpt-5.4".to_owned());
    let reference = SecretRef::parse("openai/live-smoke").expect("reference should parse");
    let provider = OpenAiProvider::new(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(LiveFileSecrets(reference, key_file)),
    )
    .expect("provider should build");
    let request = ModelRequest {
        model: model.clone(),
        instructions: vec!["Reply with exactly the uppercase word OK.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "This is a synthetic provider smoke test.".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(64),
    };
    let estimated_bytes = request.conservative_egress_bytes();
    let events = provider
        .stream(request.into(), context(&model, estimated_bytes))
        .await
        .expect("live stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("live stream should complete");

    assert!(events.iter().any(|event| matches!(
        event,
        ProviderEvent::ResponseCompleted {
            response_id: Some(_)
        }
    )));
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderEvent::TextDelta { text } if !text.is_empty()
    )));
}

async fn incomplete_stream(
    store_responses: bool,
    continuation_mode: crate::ModelContinuationMode,
) -> Vec<ProviderEvent> {
    let sse = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_cut\",\"model\":\"test-model\"}}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
        "event: response.incomplete\n",
        "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"resp_cut\",\"model\":\"test-model\",\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":3,\"output_tokens\":32}}}\n\n"
    );
    let (endpoint, server) = mock_server(sse).await;
    let reference = SecretRef::parse("openai/test").expect("reference should parse");
    let mut config = OpenAiProviderConfig::new(reference.clone());
    config.store_responses = store_responses;
    let provider = OpenAiProvider::for_loopback_test(
        config,
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("provider should build");
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec!["Respond briefly.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "synthetic hello".to_owned(),
        }],
        continuation: None,
        continuation_mode,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(32),
    };
    let estimated_bytes = request.conservative_egress_bytes();
    let context = if store_responses {
        background_context("test-model", estimated_bytes)
    } else {
        context("test-model", estimated_bytes)
    };
    let events = provider
        .stream(request.into(), context)
        .await
        .expect("stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("an output-limit stop completes the stream");
    server.await.expect("server task should finish");
    events
}

#[tokio::test]
async fn an_output_limit_stop_completes_in_both_continuation_modes() {
    // Provider-retained: the stored response keeps its ID, so the
    // stored-response ledger records it for deletion.
    let stored = incomplete_stream(true, crate::ModelContinuationMode::ProviderRetained).await;
    assert!(visible_text(&stored).contains("may be incomplete"));
    assert!(stored.contains(&ProviderEvent::Usage {
        input_tokens: 3,
        output_tokens: 32,
        cached_input_tokens: 0,
    }));
    assert_eq!(
        stored.last(),
        Some(&ProviderEvent::ResponseCompleted {
            response_id: Some("resp_cut".to_owned())
        })
    );
    // Stateless replay surfaces no response reference at all.
    let stateless = incomplete_stream(false, crate::ModelContinuationMode::StatelessReplay).await;
    assert!(visible_text(&stateless).contains("may be incomplete"));
    assert_eq!(
        stateless.last(),
        Some(&ProviderEvent::ResponseCompleted { response_id: None })
    );
    assert!(!stateless.iter().any(|event| matches!(
        event,
        ProviderEvent::ResponseStarted {
            response_id: Some(_)
        }
    )));
}

#[tokio::test]
async fn empty_and_whitespace_secrets_are_refused() {
    let reference = SecretRef::parse("openai/empty-test").expect("reference should parse");
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec!["Respond briefly.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "synthetic hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::StatelessReplay,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(32),
    };
    for bad_secret in ["", "   ", "\t "] {
        let (endpoint, _rx, server) =
            mock_server_capturing("text/event-stream", String::new()).await;
        let provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference.clone(), bad_secret.to_owned())),
            endpoint,
        )
        .expect("provider should build");
        let ctx = context("test-model", request.conservative_egress_bytes());
        let result = provider.stream(request.clone().into(), ctx).await;
        server.abort();
        assert!(
            matches!(result, Err(ProviderError::InvalidConfiguration(_))),
            "empty or whitespace secret {bad_secret:?} must be refused"
        );
    }
}
