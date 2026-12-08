//! Unit tests for OpenAI streaming transport, entity-reference freshness,
//! credential validation, DNS resolver hooks, and the opt-in live smoke test.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::TryStreamExt;
use serde_json::json;

use super::tests_support::{
    LiveFileSecrets, TestSecrets, background_context, context, mock_server, mock_server_capturing,
    visible_text,
};
use super::{
    OpenAiFileDeletionService, OpenAiProvider, OpenAiProviderConfig,
    OpenAiStoredResponseDeletionService,
};
use crate::{
    AiError, AiProvider, AiProviderDnsResolver, AiProviderFileDeletionRequest,
    AiProviderFileDeletionService, ModelInputBlock, ModelReasoningSummaryRequest, ModelRequest,
    ProviderBackgroundBinding, ProviderError, ProviderEvent, ProviderKind, SecretRef,
};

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

#[tokio::test]
async fn expired_entity_reference_deadline_sends_unavailable_marker() {
    let sse = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_ref\",\"model\":\"test-model\"}}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_ref\",\"model\":\"test-model\",\"status\":\"completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}}\n\n"
    )
    .to_owned();
    let base_request = ModelRequest {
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
    let mut dispatch = crate::ModelDispatchRequest::resolved_for_test(
        base_request,
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-1".to_owned(),
        },
        json!({"secret_note": "openai-resolved-sentinel"}),
    )
    .await;
    dispatch.expire_for_test();
    let (endpoint, rx, server) = mock_server_capturing("text/event-stream", sse).await;
    let reference = SecretRef::parse("openai/ref-test").expect("reference should parse");
    let provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("provider should build");
    let ctx = context("test-model", dispatch.request().conservative_egress_bytes());
    let _events = provider
        .stream(dispatch, ctx)
        .await
        .expect("expired reference falls back to unavailable marker")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream completes");
    let captured = rx.await.expect("captured");
    server.await.expect("server completes");
    assert!(
        !captured.contains("openai-resolved-sentinel"),
        "expired entity reference data must not be sent: {captured}"
    );
    assert!(
        captured.contains("unavailable"),
        "expired entity reference must degrade to unavailable marker: {captured}"
    );

    // Fresh dispatch delivers resolved data.
    let fresh_dispatch = crate::ModelDispatchRequest::resolved_for_test(
        ModelRequest {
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
        },
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-1".to_owned(),
        },
        json!({"secret_note": "openai-fresh-sentinel"}),
    )
    .await;
    let sse_fresh = concat!(
        "event: response.created\n",
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_fresh\",\"model\":\"test-model\"}}\n\n",
        "event: response.output_text.delta\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n",
        "event: response.completed\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_fresh\",\"model\":\"test-model\",\"status\":\"completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}}\n\n"
    )
    .to_owned();
    let (endpoint, rx, server) = mock_server_capturing("text/event-stream", sse_fresh).await;
    let reference = SecretRef::parse("openai/ref-fresh").expect("reference should parse");
    let provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("provider should build");
    let ctx = context(
        "test-model",
        fresh_dispatch.request().conservative_egress_bytes(),
    );
    let _events = provider
        .stream(fresh_dispatch, ctx)
        .await
        .expect("fresh reference should stream")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream completes");
    let fresh_captured = rx.await.expect("captured");
    server.await.expect("server completes");
    assert!(
        fresh_captured.contains("openai-fresh-sentinel"),
        "fresh entity reference data must be sent: {fresh_captured}"
    );

    // Background submission also enforces the freshness deadline.
    let submission_id = uuid::Uuid::new_v4();
    let binding =
        ProviderBackgroundBinding::new(submission_id, "b".repeat(64), "profile-1".to_owned());
    let ack_body = json!({
        "id": "resp_bg_expired_1",
        "object": "response",
        "status": "queued",
        "created_at": 1_760_000_000,
        "model": "test-model",
        "background": true,
        "store": false,
        "max_output_tokens": 32,
        "metadata": {
            "graphql_orm_ai_submission": submission_id.to_string(),
            "graphql_orm_ai_binding": binding.submission_key(),
        }
    })
    .to_string();
    let (bg_endpoint, bg_rx, bg_server) = mock_server_capturing("application/json", ack_body).await;
    let bg_provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        bg_endpoint,
    )
    .expect("background provider should build");
    let mut bg_dispatch = crate::ModelDispatchRequest::resolved_for_test(
        ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Respond eventually.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic background input".to_owned(),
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
        },
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-bg-1".to_owned(),
        },
        json!({"secret_note": "openai-bg-expired-sentinel"}),
    )
    .await;
    bg_dispatch.expire_for_test();
    let bg_bytes = bg_dispatch.request().conservative_egress_bytes();
    bg_provider
        .submit_background(
            bg_dispatch,
            background_context("test-model", bg_bytes),
            binding,
        )
        .await
        .expect("expired background reference falls back to unavailable marker");
    let bg_captured = bg_rx.await.expect("captured");
    bg_server.await.expect("server completes");
    assert!(
        !bg_captured.contains("openai-bg-expired-sentinel"),
        "expired background entity reference data must not be sent: {bg_captured}"
    );
    assert!(
        bg_captured.contains("unavailable"),
        "expired background entity reference must degrade to unavailable marker: {bg_captured}"
    );

    // Delivery-age validation rejects zero and > 60s.
    assert!(matches!(
        bg_provider.with_entity_reference_delivery_age(Duration::ZERO),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}

#[tokio::test]
async fn dns_resolver_hook_is_invoked_and_refuses_openai_provider_and_deletion_services() {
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

    let reference = SecretRef::parse("openai/dns-test").expect("reference should parse");
    let provider_resolver = Arc::new(DenyResolver(tokio::sync::Mutex::new(Vec::new())));
    let provider = OpenAiProvider::new(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
    )
    .expect("OpenAI provider should build")
    .with_dns_resolver(Arc::clone(&provider_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");
    let req = ModelRequest {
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
    let estimated_bytes = req.conservative_egress_bytes();
    let result = provider
        .stream(req.into(), context("test-model", estimated_bytes))
        .await;
    assert!(matches!(result, Err(ProviderError::EgressDenied)));
    assert_eq!(*provider_resolver.0.lock().await, vec!["api.openai.com"]);

    let file_resolver = Arc::new(DenyResolver(tokio::sync::Mutex::new(Vec::new())));
    let file_service = OpenAiFileDeletionService::new(
        "openai-profile",
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
    )
    .expect("file deletion service should build")
    .with_dns_resolver(Arc::clone(&file_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");
    let file_request = AiProviderFileDeletionRequest::new(
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        "provider_file".to_owned(),
        ProviderKind::OpenAi,
        "openai-profile".to_owned(),
        "file-abc123".to_owned(),
    );
    assert!(matches!(
        file_service.delete_and_confirm_absent(&file_request).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(*file_resolver.0.lock().await, vec!["api.openai.com"]);

    let response_resolver = Arc::new(DenyResolver(tokio::sync::Mutex::new(Vec::new())));
    let response_service = OpenAiStoredResponseDeletionService::new(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
    )
    .expect("stored-response deletion service should build")
    .with_dns_resolver(Arc::clone(&response_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");
    assert!(matches!(
        response_service
            .delete_and_confirm_absent("resp_abc123")
            .await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(*response_resolver.0.lock().await, vec!["api.openai.com"]);
}
