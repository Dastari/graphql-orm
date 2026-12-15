use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use futures::TryStreamExt;
use serde_json::json;
use sha2::{Digest, Sha256};
use url::Url;

use super::super::{OllamaProvider, OllamaProviderConfig};
use super::fixtures::{
    ExactEndpointPolicy, context, mock_server, provider, request, stateless_tool_request,
    tool_definition,
};
use crate::{
    AiProvider, AiProviderAttachmentRequest, AiProviderDnsResolver, AiProviderEndpointPolicy,
    AiProviderKindInput, AiResolvedProviderAttachment, ModelContinuationMode, ModelInputBlock,
    ModelRequest, ProviderError, ProviderEvent, ProviderKind,
};

#[test]
fn endpoint_and_capability_contract_is_explicit_and_redacted() {
    let provider = provider("http://127.0.0.1:11434");
    assert_eq!(
        provider.adapter_id(),
        crate::ProviderAdapterId::for_kind(ProviderKind::Ollama)
    );
    let capabilities = provider.capabilities();
    assert!(capabilities.streaming);
    assert!(capabilities.image_input);
    assert!(capabilities.custom_tools);
    assert!(capabilities.parallel_tool_calls);
    assert!(capabilities.structured_output);
    assert!(capabilities.stateless_continuation);
    assert!(capabilities.local);
    assert!(!capabilities.provider_retained_continuation);
    assert!(!format!("{provider:?}").contains("127.0.0.1"));

    assert!(matches!(
        OllamaProvider::new(
            OllamaProviderConfig::new("http://127.0.0.1:11434/private"),
            Arc::new(ExactEndpointPolicy("unused".to_owned())),
        ),
        Err(ProviderError::InvalidEndpointPath(
            crate::AiProviderEndpointPathError::OriginRequired
        ))
    ));
    for unsafe_endpoint in [
        "ftp://127.0.0.1:11434",
        "http://user@127.0.0.1:11434",
        "http://127.0.0.1:11434?profile=other",
        "http://127.0.0.1:11434#other",
    ] {
        assert!(matches!(
            OllamaProvider::new(
                OllamaProviderConfig::new(unsafe_endpoint),
                Arc::new(ExactEndpointPolicy("unused".to_owned())),
            ),
            Err(ProviderError::InvalidConfiguration(_))
        ));
    }
    assert!(matches!(
        OllamaProvider::new(
            OllamaProviderConfig::new("http://127.0.0.1:11434"),
            Arc::new(ExactEndpointPolicy("http://127.0.0.1:9999/".to_owned())),
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));
}

#[test]
fn request_mapping_supports_schema_and_exact_images_but_rejects_stateful_tools() {
    let provider = provider("http://127.0.0.1:11434");
    let image_bytes = b"synthetic-png".to_vec();
    let image_block = ModelInputBlock::Attachment {
        attachment_id: uuid::Uuid::new_v4().to_string(),
        mime: "image/png".to_owned(),
        byte_count: image_bytes.len() as u64,
        sha256: hex::encode(Sha256::digest(&image_bytes)),
    };
    let mut model_request = request("local-test");
    model_request.input.push(image_block.clone());
    model_request.output_schema = Some(json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {"answer": {"type": "string"}},
        "required": ["answer"]
    }));
    let resolved = AiResolvedProviderAttachment::new(
        AiProviderAttachmentRequest::try_from(&image_block).expect("image attachment should parse"),
        "image.png",
        image_bytes.clone(),
    )
    .expect("image bytes should bind");
    let provider_context = context(
        "local-test",
        &model_request,
        Some(resolved),
        "http://127.0.0.1:11434",
    );
    let body = provider
        .request_body(&model_request, &provider_context)
        .expect("supported request should map");
    assert_eq!(body["think"], false);
    assert_eq!(body["stream"], true);
    assert_eq!(body["keep_alive"], "300s");
    assert_eq!(body["options"]["num_predict"], 64);
    assert_eq!(body["format"]["additionalProperties"], false);
    assert_eq!(
        body["messages"][1]["images"][0],
        base64::engine::general_purpose::STANDARD.encode(image_bytes)
    );

    let missing_image_proof = context("local-test", &model_request, None, "http://127.0.0.1:11434");
    assert!(matches!(
        provider.request_body(&model_request, &missing_image_proof),
        Err(ProviderError::EgressDenied)
    ));

    model_request.tools.push(tool_definition());
    assert!(matches!(
        provider.request_body(&model_request, &provider_context),
        Err(ProviderError::Unsupported)
    ));
}

#[test]
fn stateless_request_maps_exact_native_tool_history() {
    let provider = provider("http://127.0.0.1:11434");
    let model_request = stateless_tool_request("local-test");
    let provider_context = context("local-test", &model_request, None, "http://127.0.0.1:11434");
    let body = provider
        .request_body(&model_request, &provider_context)
        .expect("stateless request should map");
    assert_eq!(body["messages"][0]["role"], "system");
    assert_eq!(body["messages"][1]["role"], "user");
    assert_eq!(
        body["messages"][2]["tool_calls"][0]["function"]["name"],
        "records_read"
    );
    assert_eq!(body["messages"][3]["role"], "tool");
    assert_eq!(body["messages"][3]["tool_name"], "records_read");
    assert_eq!(body["tools"][0]["function"]["name"], "records_read");
    assert!(body.get("format").is_none());
}

#[tokio::test]
async fn deployment_authorization_does_not_replace_exact_destination_proof() {
    let provider = provider("http://127.0.0.1:9");
    let request = request("local-test");
    let context = context("local-test", &request, None, "http://127.0.0.1:11434");
    assert!(matches!(
        provider.stream(request.into(), context).await,
        Err(ProviderError::EgressDenied)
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
    // 1. Default Ollama provider withholds fresh resolved entity references.
    let default_dispatch = crate::ModelDispatchRequest::resolved_for_test(
        base_request.clone(),
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-default".to_owned(),
        },
        json!({"secret_note": "ollama-default-off-sentinel"}),
    )
    .await;
    let response = concat!(
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"ok\"},\"done\":false}\n",
        "{\"model\":\"local-test\",\"message\":{\"role\":\"assistant\",\"content\":\"\"},\"done\":true,\"done_reason\":\"stop\",\"prompt_eval_count\":3,\"eval_count\":2}\n"
    );
    let (default_base_url, default_rx, default_server) = mock_server(response).await;
    let default_provider = provider(&default_base_url);
    assert_eq!(default_provider.resolved_entity_reference_delivery(), None);
    let default_ctx = context(
        "local-test",
        default_dispatch.request(),
        None,
        &default_base_url,
    );
    let _events = default_provider
        .stream(default_dispatch, default_ctx)
        .await
        .expect("default provider sends unavailable marker")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream completes");
    let default_captured = String::from_utf8(default_rx.await.expect("captured")).expect("utf8");
    default_server.await.expect("server completes");
    assert!(
        !default_captured.contains("ollama-default-off-sentinel"),
        "default Ollama provider must withhold resolved data: {default_captured}"
    );
    assert!(
        default_captured.contains("unavailable"),
        "default Ollama provider must send unavailable marker: {default_captured}"
    );
    assert!(
        default_captured.contains("rec-default"),
        "default Ollama unavailable marker must preserve reference id: {default_captured}"
    );
    assert!(
        default_captured.contains("Do not guess"),
        "default Ollama unavailable marker must include handling instruction: {default_captured}"
    );

    // 2. Opted-in adapter degrades expired references to unavailable markers.
    let mut dispatch = crate::ModelDispatchRequest::resolved_for_test(
        base_request.clone(),
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-1".to_owned(),
        },
        json!({"secret_note": "ollama-resolved-sentinel"}),
    )
    .await;
    dispatch.expire_for_test();
    let (base_url, rx, server) = mock_server(response).await;
    let opted_in_provider = provider(&base_url)
        .with_resolved_entity_reference_delivery(Duration::from_secs(30))
        .expect("opt-in delivery age validates");
    let ctx = context("local-test", dispatch.request(), None, &base_url);
    let _events = opted_in_provider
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
    assert!(
        captured.contains("rec-1"),
        "expired Ollama unavailable marker must preserve reference id: {captured}"
    );
    assert!(
        captured.contains("Do not guess"),
        "expired Ollama unavailable marker must include handling instruction: {captured}"
    );

    // 3. Opted-in adapter delivers fresh resolved data.
    let fresh_dispatch = crate::ModelDispatchRequest::resolved_for_test(
        base_request,
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-fresh".to_owned(),
        },
        json!({"secret_note": "ollama-fresh-sentinel"}),
    )
    .await;
    let (fresh_base_url, fresh_rx, fresh_server) = mock_server(response).await;
    let fresh_provider = provider(&fresh_base_url)
        .with_resolved_entity_reference_delivery(Duration::from_secs(30))
        .expect("opt-in delivery age validates");
    let fresh_ctx = context(
        "local-test",
        fresh_dispatch.request(),
        None,
        &fresh_base_url,
    );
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
        fresh_captured.contains("ollama-fresh-sentinel"),
        "opted-in Ollama provider must deliver fresh resolved data: {fresh_captured}"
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
