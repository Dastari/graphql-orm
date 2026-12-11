//! Background submission, retrieval, and normalization tests.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::json;

use super::background::normalize_background_response;
use super::config::OpenAiProviderConfig;
use super::provider::OpenAiProvider;
use super::tests_support::{
    CountingSecrets, TestSecrets, background_context, background_mock_server,
    background_retrieval_binding, background_retrieval_context, background_retrieval_mock_server,
};
use crate::{
    AiProvider, ModelInputBlock, ModelReasoningSummaryRequest, ModelRequest,
    ProviderBackgroundBinding, ProviderBackgroundStatus, ProviderBackgroundUsage, ProviderCitation,
    ProviderError, ProviderEvent, SecretRef,
};

#[tokio::test]
async fn exact_background_submission_is_bounded_and_metadata_bound() {
    let reference =
        SecretRef::parse("openai/background-test").expect("test secret reference should parse");
    let (endpoint, server) = background_mock_server(false).await;
    let provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("background provider should build");
    let request = ModelRequest {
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
    };
    let submission_id = uuid::Uuid::new_v4();
    let binding =
        ProviderBackgroundBinding::new(submission_id, "a".repeat(64), "profile-1".to_owned());
    let debug = format!("{binding:?}");
    assert!(!debug.contains(&submission_id.to_string()));
    assert!(!debug.contains(&"a".repeat(64)));
    let estimated_bytes = request.conservative_egress_bytes();
    let acknowledgement = provider
        .submit_background(
            request.into(),
            background_context("test-model", estimated_bytes),
            binding,
        )
        .await
        .expect("exact background request should be accepted");
    assert_eq!(acknowledgement.response_id(), "resp_background_exact_1");
    assert_eq!(acknowledgement.status(), "queued");
    assert_eq!(acknowledgement.provider_model(), "test-model");
    assert_eq!(acknowledgement.maximum_output_tokens(), 32);
    assert!(!acknowledgement.provider_store());
    assert!(!format!("{acknowledgement:?}").contains("resp_background_exact_1"));
    let body = server.await.expect("background server should finish");
    assert_eq!(body["background"], true);
    assert_eq!(body["stream"], false);
    assert_eq!(body["store"], false);
    assert_eq!(
        body["metadata"]["graphql_orm_ai_submission"],
        submission_id.to_string()
    );
    assert_eq!(body["metadata"]["graphql_orm_ai_binding"], "a".repeat(64));
}

#[tokio::test]
async fn background_submission_rejects_swapped_storage_acknowledgement() {
    let reference = SecretRef::parse("openai/background-storage-swap-test")
        .expect("test secret reference should parse");
    let (endpoint, server) = background_mock_server(true).await;
    let provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("background provider should build");
    let request = ModelRequest {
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
    };
    let binding = ProviderBackgroundBinding::new(
        uuid::Uuid::new_v4(),
        "b".repeat(64),
        "profile-1".to_owned(),
    );
    let estimated_bytes = request.conservative_egress_bytes();

    assert!(matches!(
        provider
            .submit_background(
                request.into(),
                background_context("test-model", estimated_bytes),
                binding,
            )
            .await,
        Err(ProviderError::Rejected)
    ));
    server.await.expect("background server should finish");
}

#[tokio::test]
async fn exact_background_retrieval_uses_bound_get_and_normalizes_visible_output() {
    let binding = background_retrieval_binding(64 * 1024, 16 * 1024);
    let response = json!({
        "id": binding.response_id(),
        "object": "response",
        "created_at": binding.provider_created_at(),
        "status": "completed",
        "background": true,
        "model": binding.provider_model(),
        "max_output_tokens": binding.maximum_output_tokens(),
        "store": binding.provider_store(),
        "metadata": {
            "graphql_orm_ai_submission": binding.submission_id().to_string(),
            "graphql_orm_ai_binding": binding.submission_key(),
        },
        "output": [
            {
                "type": "reasoning",
                "id": "rs_background_1",
                "summary": [{"type": "summary_text", "text": "Visible summary."}]
            },
            {
                "type": "message",
                "id": "msg_background_1",
                "status": "completed",
                "role": "assistant",
                "content": [{
                    "type": "output_text",
                    "text": "Bound answer.",
                    "annotations": [{
                        "type": "url_citation",
                        "start_index": 0,
                        "end_index": 5,
                        "url": "https://example.invalid/source",
                        "title": "Synthetic source"
                    }]
                }]
            }
        ],
        "usage": {
            "input_tokens": 12,
            "output_tokens": 7,
            "total_tokens": 19,
            "input_tokens_details": {"cached_tokens": 2},
            "output_tokens_details": {"reasoning_tokens": 3}
        }
    });
    let (endpoint, server) = background_retrieval_mock_server(response).await;
    let reference = SecretRef::parse("openai/background-retrieval-test")
        .expect("test secret reference should parse");
    let provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("background provider should build");
    let observation = provider
        .retrieve_background(
            binding.clone(),
            background_retrieval_context(&binding, "profile-1"),
        )
        .await
        .expect("exact background response should normalize");

    assert_eq!(observation.status(), ProviderBackgroundStatus::Completed);
    assert_eq!(
        observation.usage(),
        Some(ProviderBackgroundUsage::new(12, 7, 2))
    );
    assert_eq!(
        observation.events(),
        &[
            ProviderEvent::ResponseStarted {
                response_id: Some("resp_background_exact_1".to_owned()),
            },
            ProviderEvent::ReasoningSummaryDelta {
                text: "Visible summary.".to_owned(),
            },
            ProviderEvent::TextDelta {
                text: "Bound answer.".to_owned(),
            },
            ProviderEvent::Citation {
                citation: ProviderCitation::new(
                    "https://example.invalid/source".to_owned(),
                    Some("Synthetic source".to_owned()),
                    "msg_background_1".to_owned(),
                    1,
                    0,
                    0,
                    5,
                )
                .expect("background citation should validate"),
            },
            ProviderEvent::Usage {
                input_tokens: 12,
                output_tokens: 7,
                cached_input_tokens: 2,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some("resp_background_exact_1".to_owned()),
            },
        ]
    );
    assert_eq!(
        server.await.expect("retrieval server should finish"),
        "GET /v1/responses/resp_background_exact_1 HTTP/1.1"
    );
    let debug = format!("{observation:?}");
    assert!(!debug.contains("Bound answer."));
    assert!(!format!("{binding:?}").contains("resp_background_exact_1"));
}

#[tokio::test]
async fn background_retrieval_rejects_profile_swap_before_credential_resolution() {
    let reference = SecretRef::parse("openai/background-retrieval-profile-swap")
        .expect("test secret reference should parse");
    let secrets = Arc::new(CountingSecrets {
        reference: reference.clone(),
        resolves: AtomicUsize::new(0),
    });
    let provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference),
        secrets.clone(),
        "http://127.0.0.1:1/v1/responses".to_owned(),
    )
    .expect("background provider should build");
    let binding = background_retrieval_binding(64 * 1024, 16 * 1024);

    assert!(matches!(
        provider
            .retrieve_background(
                binding.clone(),
                background_retrieval_context(&binding, "profile-swapped"),
            )
            .await,
        Err(ProviderError::EgressDenied)
    ));
    assert_eq!(secrets.resolves.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn background_retrieval_rejects_full_body_overflow() {
    let binding = background_retrieval_binding(128, 64);
    let response = json!({
        "id": binding.response_id(),
        "object": "response",
        "created_at": binding.provider_created_at(),
        "status": "queued",
        "background": true,
        "model": binding.provider_model(),
        "max_output_tokens": binding.maximum_output_tokens(),
        "store": binding.provider_store(),
        "metadata": {
            "graphql_orm_ai_submission": binding.submission_id().to_string(),
            "graphql_orm_ai_binding": binding.submission_key(),
        },
        "output": [],
        "usage": null
    });
    let (endpoint, server) = background_retrieval_mock_server(response).await;
    let reference = SecretRef::parse("openai/background-retrieval-body-bound")
        .expect("test secret reference should parse");
    let provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("background provider should build");

    assert!(matches!(
        provider
            .retrieve_background(
                binding.clone(),
                background_retrieval_context(&binding, "profile-1"),
            )
            .await,
        Err(ProviderError::Rejected)
    ));
    assert_eq!(
        server.await.expect("retrieval server should finish"),
        "GET /v1/responses/resp_background_exact_1 HTTP/1.1"
    );
}

#[test]
fn background_retrieval_rejects_unreviewed_output_and_usage_or_visible_overflow() {
    let binding = background_retrieval_binding(64 * 1024, 8);
    let base = json!({
        "id": binding.response_id(),
        "object": "response",
        "created_at": binding.provider_created_at(),
        "status": "completed",
        "background": true,
        "model": binding.provider_model(),
        "max_output_tokens": binding.maximum_output_tokens(),
        "store": binding.provider_store(),
        "metadata": {
            "graphql_orm_ai_submission": binding.submission_id().to_string(),
            "graphql_orm_ai_binding": binding.submission_key(),
        },
        "output": [{
            "type": "function_call",
            "id": "fc_background_1",
            "call_id": "call_background_1",
            "name": "unreviewed",
            "arguments": "{}"
        }],
        "usage": {
            "input_tokens": 2,
            "output_tokens": 1,
            "total_tokens": 3,
            "input_tokens_details": {"cached_tokens": 0},
            "output_tokens_details": {"reasoning_tokens": 0}
        }
    });
    assert!(matches!(
        normalize_background_response(&base, &binding),
        Err(ProviderError::Rejected)
    ));

    let mut oversized = base;
    oversized["output"] = json!([{
        "type": "message",
        "id": "msg_background_oversized",
        "status": "completed",
        "role": "assistant",
        "content": [{
            "type": "output_text",
            "text": "more-than-eight",
            "annotations": []
        }]
    }]);
    assert!(matches!(
        normalize_background_response(&oversized, &binding),
        Err(ProviderError::Rejected)
    ));

    let mut malformed_usage = oversized;
    malformed_usage["output"] = json!([]);
    malformed_usage["usage"]["input_tokens_details"]["cached_tokens"] = json!(3);
    assert!(matches!(
        normalize_background_response(&malformed_usage, &binding),
        Err(ProviderError::Rejected)
    ));
}
