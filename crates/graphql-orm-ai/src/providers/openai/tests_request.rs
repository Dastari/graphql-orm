//! Request-body mapping, retention, and reasoning tests.

use std::sync::Arc;

use base64::Engine;
use serde_json::{Value, json};
use sha2::Digest;

use super::config::OpenAiProviderConfig;
use super::provider::OpenAiProvider;
use super::tests_support::{TestSecrets, context};
use crate::{
    AiDataSourceRef, AiDestinationTrust, AiEgressCapability, AiEgressDecision, AiEgressManifest,
    AiProvider, AiProviderAttachmentRequest, AiScope, AiSecretStore, AiSourceTrust,
    DataClassification, ModelBuiltinTool, ModelContinuation, ModelInputBlock,
    ModelReasoningEffortProfile, ModelReasoningSummaryRequest, ModelRequest,
    ModelWebSearchDomainPolicy, ProviderError, ProviderRequestContext, SecretRef,
};

fn with_capability(
    context: ProviderRequestContext,
    model: &str,
    capability: AiEgressCapability,
    estimated_bytes: u64,
) -> ProviderRequestContext {
    let manifest = AiEgressManifest {
        provider_profile_id: "profile-1".to_owned(),
        provider_kind: "openai".to_owned(),
        model: model.to_owned(),
        destination: "openai".to_owned(),
        destination_trust: AiDestinationTrust::ManagedProvider,
        capability,
        scope: AiScope::new("project", "test"),
        session_id: Some(context.session_id()),
        run_id: Some(context.run_id()),
        sources: vec![AiDataSourceRef {
            kind: "message".to_owned(),
            reference: "synthetic".to_owned(),
            classification: DataClassification::Public,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes,
        estimated_tokens: 100,
        attachment_count: 0,
        purpose: "test".to_owned(),
        retention: "none".to_owned(),
        residency: None,
        policy_version: "test".to_owned(),
        consent_reference: None,
    };
    let proof = AiEgressDecision::allow(&manifest, "test", "test-user")
        .authorize(&manifest)
        .expect("capability manifest should authorize");
    context
        .with_authorized_transfer(manifest, proof)
        .expect("capability transfer should bind")
}

#[test]
fn native_reasoning_effort_maps_exactly_and_unspecified_is_omitted() {
    let reference = SecretRef::parse("openai/reasoning-effort-test")
        .expect("test secret reference should parse");
    let profile = ModelReasoningEffortProfile::new(
        "test-model",
        [
            crate::ModelReasoningEffort::None,
            crate::ModelReasoningEffort::Low,
            crate::ModelReasoningEffort::Medium,
            crate::ModelReasoningEffort::High,
            crate::ModelReasoningEffort::XHigh,
            crate::ModelReasoningEffort::Max,
            crate::ModelReasoningEffort::Ultra,
        ],
        crate::ModelReasoningEffort::Medium,
    )
    .expect("reviewed OpenAI profile should validate");
    let config = OpenAiProviderConfig::new(reference.clone())
        .with_reasoning_effort_profiles(vec![profile])
        .expect("unique OpenAI profiles should validate");
    let provider = OpenAiProvider::new(
        config,
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
    )
    .expect("reasoning-effort provider should build");
    let mut request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: Vec::new(),
        input: vec![ModelInputBlock::Text {
            text: "synthetic input".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: Vec::new(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(64),
    };
    let provider_context = context("test-model", request.conservative_egress_bytes());
    let body = provider
        .request_body(&request, &provider_context)
        .expect("unspecified effort should preserve provider defaults");
    assert!(body.get("reasoning").is_none());

    for effort in [
        crate::ModelReasoningEffort::None,
        crate::ModelReasoningEffort::Low,
        crate::ModelReasoningEffort::Medium,
        crate::ModelReasoningEffort::High,
        crate::ModelReasoningEffort::XHigh,
        crate::ModelReasoningEffort::Max,
        crate::ModelReasoningEffort::Ultra,
    ] {
        request.reasoning_effort = effort;
        let body = provider
            .request_body(&request, &provider_context)
            .expect("reviewed explicit effort should map");
        assert_eq!(
            body.pointer("/reasoning/effort").and_then(Value::as_str),
            effort.wire_value()
        );
        assert!(body.pointer("/reasoning/summary").is_none());
    }

    request.reasoning_effort = crate::ModelReasoningEffort::High;
    request.reasoning_summary =
        ModelReasoningSummaryRequest::auto(4_096).expect("summary bound should validate");
    let body = provider
        .request_body(&request, &provider_context)
        .expect("effort and visible summary are independent wire fields");
    assert_eq!(
        body["reasoning"],
        json!({"effort": "high", "summary": "auto"})
    );

    request.model = "unreviewed-model".to_owned();
    assert!(matches!(
        provider.request_body(&request, &provider_context),
        Err(ProviderError::Unsupported)
    ));
}

#[test]
fn stateful_tool_continuation_requires_explicit_response_storage() {
    let reference =
        SecretRef::parse("openai/continuation-test").expect("test secret reference should parse");
    let secrets: Arc<dyn AiSecretStore> =
        Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned()));
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec!["Continue after the exact tool output".to_owned()],
        input: vec![ModelInputBlock::ToolResult {
            call_id: "call-1".to_owned(),
            tool_id: "records.read".to_owned(),
            output: json!({"data": {"recordId": "54"}, "errorCodes": []}),
        }],
        continuation: Some(ModelContinuation::ProviderResponse {
            response_id: "resp-1".to_owned(),
        }),
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: Vec::new(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(64),
    };

    let provider = OpenAiProvider::new(
        OpenAiProviderConfig::new(reference.clone()),
        secrets.clone(),
    )
    .expect("default provider should build");
    let provider_context = context("test-model", 1_000);
    assert!(matches!(
        provider.request_body(&request, &provider_context),
        Err(ProviderError::Unsupported)
    ));

    let mut config = OpenAiProviderConfig::new(reference);
    config.store_responses = true;
    let provider =
        OpenAiProvider::new(config, secrets).expect("retained-response provider should build");
    let body = provider
        .request_body(&request, &provider_context)
        .expect("explicitly retained continuation should map");
    assert_eq!(body["previous_response_id"], "resp-1");
    assert_eq!(body["input"][0]["type"], "function_call_output");
    assert_eq!(body["input"][0]["call_id"], "call-1");
    assert_eq!(body["store"], true);
}

#[test]
fn the_retention_declaration_matches_the_store_flag_sent() {
    let reference = SecretRef::parse("openai/store-declaration-test").unwrap();
    let secrets: Arc<dyn AiSecretStore> =
        Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned()));
    let default = OpenAiProvider::new(
        OpenAiProviderConfig::new(reference.clone()),
        secrets.clone(),
    )
    .expect("default provider should build");
    assert!(!default.capabilities().provider_retained_continuation);
    let mut config = OpenAiProviderConfig::new(reference);
    config.store_responses = true;
    let storing = OpenAiProvider::new(config, secrets).expect("storing provider should build");
    assert!(storing.capabilities().provider_retained_continuation);
}

#[test]
fn stateless_replay_maps_the_conversation_without_storage() {
    let reference =
        SecretRef::parse("openai/stateless-test").expect("test secret reference should parse");
    let secrets: Arc<dyn AiSecretStore> =
        Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned()));
    let tool = crate::ModelToolDefinition {
        tool_id: "records.read".to_owned(),
        provider_name: "records_read".to_owned(),
        fingerprint: "reviewed-fingerprint".to_owned(),
        description: "Read one reviewed record.".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "required": ["id"],
            "additionalProperties": false
        }),
        strict: true,
        defer_loading: false,
    };
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: Vec::new(),
        input: vec![ModelInputBlock::ToolResult {
            call_id: "call-1".to_owned(),
            tool_id: "records.read".to_owned(),
            output: json!({"record": 54}),
        }],
        continuation: Some(ModelContinuation::StatelessConversation {
            instructions: vec!["Answer from the record.".to_owned()],
            messages: vec![
                crate::ModelConversationMessage::User {
                    content: vec![ModelInputBlock::Text {
                        text: "Read record 54".to_owned(),
                    }],
                },
                crate::ModelConversationMessage::Assistant {
                    content: "Reading it.".to_owned(),
                    tool_calls: vec![crate::ModelConversationToolCall {
                        call_id: "call-1".to_owned(),
                        tool_id: "records.read".to_owned(),
                        provider_name: "records_read".to_owned(),
                        tool_fingerprint: "reviewed-fingerprint".to_owned(),
                        arguments: json!({"id": "54"}),
                    }],
                },
            ],
        }),
        continuation_mode: crate::ModelContinuationMode::StatelessReplay,
        tools: vec![tool],
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(64),
    };
    let provider_context = context("test-model", 1_000);

    let provider = OpenAiProvider::new(
        OpenAiProviderConfig::new(reference.clone()),
        secrets.clone(),
    )
    .expect("default provider should build");
    assert!(provider.capabilities().stateless_continuation);
    let body = provider
        .request_body(&request, &provider_context)
        .expect("stateless replay should map");
    assert_eq!(body["store"], false);
    assert!(body.get("previous_response_id").is_none());
    assert_eq!(body["instructions"], "Answer from the record.");
    assert_eq!(
        body["input"],
        json!([
            {"role": "user", "content": [{"type": "input_text", "text": "Read record 54"}]},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Reading it."}]},
            {"type": "function_call", "call_id": "call-1", "name": "records_read", "arguments": "{\"id\":\"54\"}"},
            {"type": "function_call_output", "call_id": "call-1", "output": "{\"record\":54}"}
        ])
    );

    // A changed tool definition cannot be replayed as the reviewed call.
    let mut drifted = request.clone();
    drifted.tools[0].fingerprint = "other-fingerprint".to_owned();
    assert!(matches!(
        provider.request_body(&drifted, &provider_context),
        Err(ProviderError::InvalidRequest)
    ));

    // Stored responses keep provider retention, so stateless replay is refused.
    let mut config = OpenAiProviderConfig::new(reference);
    config.store_responses = true;
    let retained =
        OpenAiProvider::new(config, secrets).expect("retained-response provider should build");
    assert!(!retained.capabilities().stateless_continuation);
    assert!(matches!(
        retained.request_body(&request, &provider_context),
        Err(ProviderError::Unsupported)
    ));
}

#[test]
fn builtin_call_ceiling_maps_to_the_openai_wire_contract() {
    let reference =
        SecretRef::parse("openai/builtin-limit-test").expect("test secret reference should parse");
    let provider = OpenAiProvider::new(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
    )
    .expect("provider should build");
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec![],
        input: vec![ModelInputBlock::Text {
            text: "synthetic search".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![ModelBuiltinTool::WebSearch {
            domains: ModelWebSearchDomainPolicy::AllowedDomains {
                domains: vec!["example.com".to_owned()],
            },
        }],
        maximum_builtin_tool_calls: Some(3),
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(32),
    };
    let estimated_bytes = request.conservative_egress_bytes();
    let provider_context = with_capability(
        context("test-model", estimated_bytes),
        "test-model",
        AiEgressCapability::WebSearch,
        estimated_bytes,
    );
    let body = provider
        .request_body(&request, &provider_context)
        .expect("authorized web search should map");
    assert_eq!(body["max_tool_calls"], 3);
    assert_eq!(body["tools"][0]["type"], "web_search");
    assert_eq!(
        body["tools"][0]["filters"]["allowed_domains"],
        json!(["example.com"])
    );

    let mut request = request;
    request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
        domains: ModelWebSearchDomainPolicy::BlockedDomains {
            domains: vec!["untrusted.example".to_owned()],
        },
    }];
    request.reasoning_summary =
        ModelReasoningSummaryRequest::auto(4_096).expect("summary bound should validate");
    let body = provider
        .request_body(&request, &provider_context)
        .expect("blocked domains and visible summary should map");
    assert_eq!(
        body["tools"][0]["filters"]["blocked_domains"],
        json!(["untrusted.example"])
    );
    assert_eq!(body["reasoning"]["summary"], "auto");

    request.builtin_tools = vec![ModelBuiltinTool::WebSearch {
        domains: ModelWebSearchDomainPolicy::PublicWeb,
    }];
    let body = provider
        .request_body(&request, &provider_context)
        .expect("explicit public web policy should map");
    assert!(body["tools"][0].get("filters").is_none());
}

#[test]
fn web_policy_and_reasoning_bounds_fail_closed() {
    assert_eq!(
        ModelWebSearchDomainPolicy::allowed_domains(vec![
            "WWW.OpenAI.COM".to_owned(),
            "example.com".to_owned(),
        ])
        .expect("reviewed domains should canonicalize"),
        ModelWebSearchDomainPolicy::AllowedDomains {
            domains: vec!["example.com".to_owned(), "www.openai.com".to_owned()],
        }
    );
    assert!(matches!(
        ModelWebSearchDomainPolicy::blocked_domains(vec![
            "example.com".to_owned(),
            "EXAMPLE.COM".to_owned(),
        ]),
        Err(ProviderError::InvalidRequest)
    ));
    assert!(matches!(
        ModelWebSearchDomainPolicy::allowed_domains(vec!["*.example.com".to_owned()]),
        Err(ProviderError::InvalidRequest)
    ));
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec![],
        input: vec![ModelInputBlock::Text {
            text: "synthetic search".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![ModelBuiltinTool::WebSearch {
            domains: ModelWebSearchDomainPolicy::AllowedDomains { domains: vec![] },
        }],
        maximum_builtin_tool_calls: Some(1),
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(32),
    };
    assert!(matches!(
        request.validate(),
        Err(ProviderError::InvalidRequest)
    ));
    assert!(matches!(
        ModelReasoningSummaryRequest::auto(0),
        Err(ProviderError::InvalidRequest)
    ));
    assert!(matches!(
        ModelReasoningSummaryRequest::auto(1024 * 1024 + 1),
        Err(ProviderError::InvalidRequest)
    ));
}

#[test]
fn provider_retained_request_can_mix_web_and_exact_application_tools() {
    let reference =
        SecretRef::parse("openai/mixed-tools-test").expect("test secret reference should parse");
    let mut config = OpenAiProviderConfig::new(reference.clone())
        .with_native_tool_search_models(["test-model".to_owned()])
        .expect("test model should enable native tool search");
    config.store_responses = true;
    let provider = OpenAiProvider::new(
        config,
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
    )
    .expect("retained provider should build");
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec![],
        input: vec![ModelInputBlock::ToolResult {
            call_id: "call-1".to_owned(),
            tool_id: "records.read".to_owned(),
            output: json!({"record": 1}),
        }],
        continuation: Some(ModelContinuation::ProviderResponse {
            response_id: "resp-1".to_owned(),
        }),
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![crate::ModelToolDefinition {
            tool_id: "records.read".to_owned(),
            provider_name: "records_read".to_owned(),
            fingerprint: "reviewed-fingerprint".to_owned(),
            description: "Read one reviewed record.".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"id": {"type": "string"}},
                "required": ["id"],
                "additionalProperties": false
            }),
            strict: true,
            defer_loading: false,
        }],
        builtin_tools: vec![ModelBuiltinTool::WebSearch {
            domains: ModelWebSearchDomainPolicy::PublicWeb,
        }],
        maximum_builtin_tool_calls: Some(4),
        reasoning_summary: ModelReasoningSummaryRequest::auto(4_096)
            .expect("summary bound should validate"),
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(128),
    };
    request
        .validate()
        .expect("mixed retained request should validate");
    let body = provider
        .request_body(
            &request,
            &context("test-model", request.conservative_egress_bytes()),
        )
        .expect("mixed retained request should map");
    assert_eq!(body["previous_response_id"], "resp-1");
    assert_eq!(body["tools"].as_array().map(Vec::len), Some(2));
    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][1]["type"], "web_search");

    let mut deferred = request;
    deferred.continuation = None;
    deferred.input = vec![ModelInputBlock::Text {
        text: "synthetic".to_owned(),
    }];
    deferred.tools[0].defer_loading = true;
    let deferred_body = provider
        .request_body(
            &deferred,
            &context("test-model", deferred.conservative_egress_bytes()),
        )
        .expect("native deferred definitions should map");
    assert_eq!(deferred_body["tools"][0]["defer_loading"], true);
    assert_eq!(deferred_body["tools"][1]["type"], "tool_search");
    let mut stateless = deferred;
    stateless.continuation_mode = crate::ModelContinuationMode::StatelessReplay;
    assert!(matches!(
        stateless.validate(),
        Err(ProviderError::InvalidRequest)
    ));
}

#[test]
fn exact_resolved_attachments_map_to_inline_image_and_file_inputs() {
    let reference =
        SecretRef::parse("openai/attachment-test").expect("test secret reference should parse");
    let provider = OpenAiProvider::new(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
    )
    .expect("provider should build");
    let image_bytes = b"synthetic-png".to_vec();
    let file_bytes = b"synthetic text file".to_vec();
    let image_block = ModelInputBlock::Attachment {
        attachment_id: uuid::Uuid::new_v4().to_string(),
        mime: "image/png".to_owned(),
        byte_count: image_bytes.len() as u64,
        sha256: hex::encode(sha2::Sha256::digest(&image_bytes)),
    };
    let file_block = ModelInputBlock::Attachment {
        attachment_id: uuid::Uuid::new_v4().to_string(),
        mime: "text/plain".to_owned(),
        byte_count: file_bytes.len() as u64,
        sha256: hex::encode(sha2::Sha256::digest(&file_bytes)),
    };
    let request = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec![],
        input: vec![image_block.clone(), file_block.clone()],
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
    let resolved = vec![
        crate::AiResolvedProviderAttachment::new(
            AiProviderAttachmentRequest::try_from(&image_block)
                .expect("image attachment should parse"),
            "image.png",
            image_bytes.clone(),
        )
        .expect("image bytes should bind"),
        crate::AiResolvedProviderAttachment::new(
            AiProviderAttachmentRequest::try_from(&file_block)
                .expect("file attachment should parse"),
            "notes.txt",
            file_bytes.clone(),
        )
        .expect("file bytes should bind"),
    ];
    let provider_context = context("test-model", 100_000)
        .with_resolved_attachments(&request, resolved)
        .expect("resolved attachments should bind");
    let body = provider
        .request_body(&request, &provider_context)
        .expect("inline attachments should map");

    let content = body["input"][0]["content"]
        .as_array()
        .expect("user content should be an array");
    assert_eq!(content[0]["type"], "input_image");
    assert_eq!(content[0]["detail"], "auto");
    assert_eq!(
        content[0]["image_url"],
        format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(image_bytes)
        )
    );
    assert_eq!(content[1]["type"], "input_file");
    assert_eq!(content[1]["filename"], "notes.txt");
    assert_eq!(
        content[1]["file_data"],
        format!(
            "data:text/plain;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(file_bytes)
        )
    );
}
