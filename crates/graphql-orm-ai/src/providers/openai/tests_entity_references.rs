//! Entity-reference delivery freshness tests.

use std::sync::Arc;
use std::time::Duration;

use futures::TryStreamExt;
use serde_json::json;

use super::config::OpenAiProviderConfig;
use super::provider::OpenAiProvider;
use super::tests_support::{TestSecrets, background_context, context, mock_server_capturing};
use crate::{
    AiProvider, ModelInputBlock, ModelReasoningSummaryRequest, ModelRequest,
    ProviderBackgroundBinding, ProviderError, SecretRef,
};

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
    // 1. Default adapter (no opt-in) withholds even a fresh resolved entity
    // reference and sends the unavailable marker instead.
    let default_fresh_dispatch = crate::ModelDispatchRequest::resolved_for_test(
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
            id: "rec-default".to_owned(),
        },
        json!({"secret_note": "openai-default-off-sentinel"}),
    )
    .await;
    let (default_endpoint, default_rx, default_server) =
        mock_server_capturing("text/event-stream", sse.clone()).await;
    let reference = SecretRef::parse("openai/ref-test").expect("reference should parse");
    let default_provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
        default_endpoint,
    )
    .expect("provider should build");
    assert_eq!(default_provider.resolved_entity_reference_delivery(), None);
    let default_ctx = context(
        "test-model",
        default_fresh_dispatch.request().conservative_egress_bytes(),
    );
    let _events = default_provider
        .stream(default_fresh_dispatch, default_ctx)
        .await
        .expect("default provider sends unavailable marker")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream completes");
    let default_captured = default_rx.await.expect("captured");
    default_server.await.expect("server completes");
    assert!(
        !default_captured.contains("openai-default-off-sentinel"),
        "default OpenAI provider must withhold resolved entity references: {default_captured}"
    );
    assert!(
        default_captured.contains("unavailable"),
        "default OpenAI provider must send unavailable marker: {default_captured}"
    );
    assert!(
        default_captured.contains("rec-default"),
        "default OpenAI unavailable marker must preserve reference id: {default_captured}"
    );
    assert!(
        default_captured.contains("Do not guess"),
        "default OpenAI unavailable marker must include handling instruction: {default_captured}"
    );

    // 2. Opted-in adapter degrades expired entity references to unavailable markers.
    let (endpoint, rx, server) = mock_server_capturing("text/event-stream", sse).await;
    let provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        endpoint,
    )
    .expect("provider should build")
    .with_resolved_entity_reference_delivery(Duration::from_secs(30))
    .expect("delivery age should validate");
    assert_eq!(
        provider.resolved_entity_reference_delivery(),
        Some(Duration::from_secs(30))
    );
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
    assert!(
        captured.contains("rec-1"),
        "expired OpenAI unavailable marker must preserve reference id: {captured}"
    );
    assert!(
        captured.contains("Do not guess"),
        "expired OpenAI unavailable marker must include handling instruction: {captured}"
    );

    // 3. Opted-in adapter delivers fresh resolved data.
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
    .expect("provider should build")
    .with_resolved_entity_reference_delivery(Duration::from_secs(30))
    .expect("delivery age should validate");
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
        "opted-in fresh entity reference data must be sent: {fresh_captured}"
    );

    // 4. Background submission defaults to withholding resolved data and
    // honors explicit opt-in plus freshness expiration.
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
    let (bg_default_endpoint, bg_default_rx, bg_default_server) =
        mock_server_capturing("application/json", ack_body.clone()).await;
    let bg_default_provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
        bg_default_endpoint,
    )
    .expect("background provider should build");
    let bg_default_dispatch = crate::ModelDispatchRequest::resolved_for_test(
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
            id: "rec-bg-default".to_owned(),
        },
        json!({"secret_note": "openai-bg-default-off-sentinel"}),
    )
    .await;
    let bg_default_bytes = bg_default_dispatch.request().conservative_egress_bytes();
    bg_default_provider
        .submit_background(
            bg_default_dispatch,
            background_context("test-model", bg_default_bytes),
            binding.clone(),
        )
        .await
        .expect("default background provider sends unavailable marker");
    let bg_default_captured = bg_default_rx.await.expect("captured");
    bg_default_server.await.expect("server completes");
    assert!(
        !bg_default_captured.contains("openai-bg-default-off-sentinel"),
        "default background provider must withhold resolved data: {bg_default_captured}"
    );
    assert!(
        bg_default_captured.contains("unavailable"),
        "default background provider must send unavailable marker: {bg_default_captured}"
    );
    assert!(
        bg_default_captured.contains("rec-bg-default"),
        "default background unavailable marker must preserve reference id: {bg_default_captured}"
    );
    assert!(
        bg_default_captured.contains("Do not guess"),
        "default background unavailable marker must include handling instruction: {bg_default_captured}"
    );

    let (bg_endpoint, bg_rx, bg_server) = mock_server_capturing("application/json", ack_body).await;
    let bg_provider = OpenAiProvider::for_loopback_test(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        bg_endpoint,
    )
    .expect("background provider should build")
    .with_resolved_entity_reference_delivery(Duration::from_secs(30))
    .expect("delivery age should validate");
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
    assert!(
        bg_captured.contains("rec-bg-1"),
        "expired background unavailable marker must preserve reference id: {bg_captured}"
    );
    assert!(
        bg_captured.contains("Do not guess"),
        "expired background unavailable marker must include handling instruction: {bg_captured}"
    );

    // Delivery-age validation rejects zero and > 60s, and deprecated alias
    // continues to opt in with the requested freshness bound.
    #[allow(deprecated)]
    let alias_checked = bg_default_provider
        .with_entity_reference_delivery_age(Duration::from_secs(15))
        .expect("deprecated alias must still opt in");
    assert_eq!(
        alias_checked.resolved_entity_reference_delivery(),
        Some(Duration::from_secs(15))
    );
    assert!(matches!(
        bg_provider.with_resolved_entity_reference_delivery(Duration::ZERO),
        Err(ProviderError::InvalidConfiguration(_))
    ));
    assert!(matches!(
        alias_checked.with_resolved_entity_reference_delivery(
            crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE + Duration::from_secs(1)
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}
