//! Unit tests for Ollama endpoint configuration, capability contract, and
//! request-body mapping.

use std::sync::Arc;

use base64::Engine;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::config::OllamaProviderConfig;
use super::provider::OllamaProvider;
use super::tests_support::{
    ExactEndpointPolicy, context, provider, request, stateless_tool_request, tool_definition,
};
use crate::{
    AiProvider, AiProviderAttachmentRequest, AiResolvedProviderAttachment, ModelInputBlock,
    ProviderError, ProviderKind,
};

#[test]
fn endpoint_and_capability_contract_is_explicit_and_redacted() {
    let provider = provider("http://127.0.0.1:11434");
    assert_eq!(provider.provider_kind(), ProviderKind::Ollama);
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
