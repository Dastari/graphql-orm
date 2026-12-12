use std::time::Duration;

use futures::TryStreamExt;
use serde_json::json;

use super::tests_support::{context, initial_request, mock_server, test_provider};
use crate::AiProvider;

#[tokio::test]
async fn expired_entity_reference_deadline_sends_unavailable_marker() {
    let sse_body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-ref\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    )
    .to_owned();
    let mut dispatch = crate::ModelDispatchRequest::resolved_for_test(
        initial_request(),
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-1".to_owned(),
        },
        json!({"secret_note": "anthropic-resolved-sentinel"}),
    )
    .await;
    dispatch.expire_for_test();
    let (endpoint, request_rx, server) =
        mock_server("200 OK", "text/event-stream", sse_body.clone()).await;
    let provider = test_provider(&endpoint)
        .with_resolved_entity_reference_delivery(Duration::from_secs(30))
        .expect("opt-in delivery age validates");
    let ctx = context(dispatch.request(), &endpoint);
    let _events = provider
        .stream(dispatch, ctx)
        .await
        .expect("expired reference falls back to unavailable marker")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream completes");
    let captured = String::from_utf8(request_rx.await.expect("captured")).expect("utf8");
    server.await.expect("server completes");
    assert!(
        !captured.contains("anthropic-resolved-sentinel"),
        "expired entity reference data must not be sent: {captured}"
    );
    assert!(
        captured.contains("unavailable"),
        "expired entity reference must degrade to unavailable marker: {captured}"
    );
    assert!(
        captured.contains("rec-1"),
        "expired Anthropic unavailable marker must preserve reference id: {captured}"
    );
    assert!(
        captured.contains("Do not guess"),
        "expired Anthropic unavailable marker must include handling instruction: {captured}"
    );

    // Opted-in adapter delivers fresh resolved data.
    let fresh_dispatch = crate::ModelDispatchRequest::resolved_for_test(
        initial_request(),
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-fresh".to_owned(),
        },
        json!({"secret_note": "anthropic-fresh-sentinel"}),
    )
    .await;
    let (fresh_endpoint, fresh_rx, fresh_server) =
        mock_server("200 OK", "text/event-stream", sse_body).await;
    let fresh_provider = test_provider(&fresh_endpoint)
        .with_resolved_entity_reference_delivery(Duration::from_secs(30))
        .expect("opt-in delivery age validates");
    let fresh_ctx = context(fresh_dispatch.request(), &fresh_endpoint);
    let _events = fresh_provider
        .stream(fresh_dispatch, fresh_ctx)
        .await
        .expect("opted-in fresh reference streams")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream completes");
    let fresh_captured = String::from_utf8(fresh_rx.await.expect("captured")).expect("utf8");
    fresh_server.await.expect("server completes");
    assert!(
        fresh_captured.contains("anthropic-fresh-sentinel"),
        "opted-in Anthropic provider must send fresh resolved entity reference: {fresh_captured}"
    );
}

#[tokio::test]
async fn default_http_provider_withholds_resolved_entity_references() {
    let sse_body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-default-off\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"usage\":{\"input_tokens\":5,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    )
    .to_owned();
    let dispatch = crate::ModelDispatchRequest::resolved_for_test(
        initial_request(),
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-default".to_owned(),
        },
        json!({"secret_note": "anthropic-default-off-sentinel"}),
    )
    .await;
    let (endpoint, request_rx, server) = mock_server("200 OK", "text/event-stream", sse_body).await;
    let provider = test_provider(&endpoint);
    let ctx = context(dispatch.request(), &endpoint);
    let _events = provider
        .stream(dispatch, ctx)
        .await
        .expect("default provider sends unavailable markers")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream completes");
    let captured = String::from_utf8(request_rx.await.expect("captured")).expect("utf8");
    server.await.expect("server completes");
    assert!(
        !captured.contains("anthropic-default-off-sentinel"),
        "default HTTP provider must withhold resolved entity references: {captured}"
    );
    assert!(
        captured.contains("unavailable"),
        "default HTTP provider must send unavailable marker: {captured}"
    );
    assert!(
        captured.contains("rec-default"),
        "default Anthropic unavailable marker must preserve reference id: {captured}"
    );
    assert!(
        captured.contains("Do not guess"),
        "default Anthropic unavailable marker must include handling instruction: {captured}"
    );
}
