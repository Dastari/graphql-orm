//! Shared test fixtures and mock loopback HTTP server for the Ollama provider
//! unit tests.

use std::collections::BTreeMap;
use std::sync::Arc;

use futures::TryStreamExt;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use super::config::OllamaProviderConfig;
use super::constants::DEFAULT_MAXIMUM_STREAM_CHUNKS;
use super::normalizer::normalized_chunks;
use super::provider::OllamaProvider;
use crate::{
    AiBudgetAmounts, AiBudgetReservation, AiBudgetReservationId, AiDataSourceRef,
    AiDestinationTrust, AiEgressCapability, AiEgressDecision, AiEgressManifest,
    AiProviderEndpointPolicy, AiProviderKindInput, AiResolvedProviderAttachment, AiRunId, AiScope,
    AiSessionId, AiSourceTrust, DataClassification, ModelContinuation, ModelContinuationMode,
    ModelConversationMessage, ModelInputBlock, ModelRequest, ModelToolDefinition, ProviderError,
    ProviderEvent, ProviderKind, ProviderRequestContext,
};

pub(super) struct ExactEndpointPolicy(pub(super) String);

impl AiProviderEndpointPolicy for ExactEndpointPolicy {
    fn authorize_endpoint(&self, provider_kind: AiProviderKindInput, normalized_url: &str) -> bool {
        provider_kind == AiProviderKindInput::Ollama && normalized_url == self.0
    }
}

pub(super) fn provider(base_url: &str) -> OllamaProvider {
    OllamaProvider::new(
        OllamaProviderConfig::new(base_url),
        Arc::new(ExactEndpointPolicy(
            crate::providers::endpoint::normalized_provider_endpoint(
                base_url,
                AiProviderKindInput::Ollama,
            )
            .expect("test endpoint should normalize")
            .to_string(),
        )),
    )
    .expect("test provider should build")
}

pub(super) fn request(model: &str) -> ModelRequest {
    ModelRequest {
        model: model.to_owned(),
        instructions: vec!["Respond briefly.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "synthetic hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(64),
    }
}

pub(super) fn context(
    model: &str,
    request: &ModelRequest,
    attachment: Option<AiResolvedProviderAttachment>,
    destination: &str,
) -> ProviderRequestContext {
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let attempt_id = uuid::Uuid::new_v4();
    let mut inference_manifest = manifest(
        model,
        session_id,
        run_id,
        AiEgressCapability::ModelInference,
        request,
    );
    inference_manifest.destination = format!("{}/", destination.trim_end_matches('/'));
    let proof = AiEgressDecision::allow(&inference_manifest, "test", "test-user")
        .authorize(&inference_manifest)
        .expect("manifest should authorize");
    let budget = AiBudgetReservation::new_reserved(
        AiBudgetReservationId::new(),
        run_id,
        attempt_id,
        1,
        ProviderKind::Ollama,
        model,
        "test-pricing-v1",
        AiBudgetAmounts {
            input_tokens: 1_000,
            output_tokens: 1_000,
            runs: 1,
            ..AiBudgetAmounts::default()
        },
        time::OffsetDateTime::now_utc() + time::Duration::hours(1),
    )
    .expect("budget should validate")
    .authorize_provider_call(
        run_id,
        attempt_id,
        1,
        &ProviderKind::Ollama,
        model,
        64,
        0,
        time::OffsetDateTime::now_utc(),
    )
    .expect("budget should authorize");
    let mut context = ProviderRequestContext::new(
        session_id,
        run_id,
        "test",
        budget,
        inference_manifest,
        proof,
    )
    .expect("context should validate");
    if let Some(attachment) = attachment {
        let mut image_manifest = manifest(
            model,
            session_id,
            run_id,
            AiEgressCapability::ImageAnalysis,
            request,
        );
        image_manifest.destination = format!("{}/", destination.trim_end_matches('/'));
        let image_proof = AiEgressDecision::allow(&image_manifest, "test", "test-user")
            .authorize(&image_manifest)
            .expect("image manifest should authorize");
        context = context
            .with_authorized_transfer(image_manifest, image_proof)
            .expect("image transfer should bind")
            .with_resolved_attachments(request, vec![attachment])
            .expect("image bytes should bind");
    }
    let historical_tool_results = request
        .continuation
        .as_ref()
        .into_iter()
        .flat_map(|continuation| match continuation {
            ModelContinuation::StatelessConversation { messages, .. } => messages.as_slice(),
            ModelContinuation::ProviderResponse { .. } => &[],
        })
        .filter(|message| matches!(message, ModelConversationMessage::Tool { .. }))
        .count();
    let current_tool_results = request
        .input
        .iter()
        .filter(|block| matches!(block, ModelInputBlock::ToolResult { .. }))
        .count();
    for index in 0..historical_tool_results + current_tool_results {
        let mut tool_manifest = manifest(
            model,
            session_id,
            run_id,
            AiEgressCapability::ToolResult,
            request,
        );
        tool_manifest.destination = format!("{}/", destination.trim_end_matches('/'));
        tool_manifest.sources = vec![AiDataSourceRef {
            kind: "application_tool_result".to_owned(),
            reference: uuid::Uuid::new_v4().to_string(),
            classification: DataClassification::Internal,
            trust: AiSourceTrust::ResolverResult,
        }];
        tool_manifest.purpose = format!("test-tool-result-{index}");
        let tool_proof = AiEgressDecision::allow(&tool_manifest, "test", "test-user")
            .authorize(&tool_manifest)
            .expect("tool manifest should authorize");
        context = context
            .with_authorized_transfer(tool_manifest, tool_proof)
            .expect("tool transfer should bind");
    }
    context
}

pub(super) fn tool_definition() -> ModelToolDefinition {
    ModelToolDefinition {
        tool_id: "records.read".to_owned(),
        provider_name: "records_read".to_owned(),
        fingerprint: "records-read-v1".to_owned(),
        description: "Read one authorized record".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {"id": {"type": "integer"}},
            "required": ["id"],
            "additionalProperties": false
        }),
        strict: true,
        defer_loading: false,
    }
}

pub(super) fn stateless_tool_request(model: &str) -> ModelRequest {
    ModelRequest {
        model: model.to_owned(),
        instructions: Vec::new(),
        input: vec![ModelInputBlock::ToolResult {
            call_id: "call-1".to_owned(),
            tool_id: "records.read".to_owned(),
            output: json!({"records": [54]}),
        }],
        continuation: Some(ModelContinuation::StatelessConversation {
            instructions: vec!["Use only offered tools.".to_owned()],
            messages: vec![
                ModelConversationMessage::User {
                    content: vec![ModelInputBlock::Text {
                        text: "Find record 54".to_owned(),
                    }],
                },
                ModelConversationMessage::Assistant {
                    content: String::new(),
                    tool_calls: vec![crate::ModelConversationToolCall {
                        call_id: "call-1".to_owned(),
                        tool_id: "records.read".to_owned(),
                        provider_name: "records_read".to_owned(),
                        tool_fingerprint: "records-read-v1".to_owned(),
                        arguments: json!({"id": 54}),
                    }],
                },
            ],
        }),
        continuation_mode: ModelContinuationMode::StatelessReplay,
        tools: vec![tool_definition()],
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(64),
    }
}

fn manifest(
    model: &str,
    session_id: AiSessionId,
    run_id: AiRunId,
    capability: AiEgressCapability,
    request: &ModelRequest,
) -> AiEgressManifest {
    AiEgressManifest {
        provider_profile_id: "profile-local".to_owned(),
        provider_kind: "ollama".to_owned(),
        model: model.to_owned(),
        destination: "http://127.0.0.1:11434/".to_owned(),
        destination_trust: AiDestinationTrust::Local,
        capability,
        scope: AiScope::new("project", "test"),
        session_id: Some(session_id),
        run_id: Some(run_id),
        sources: request
            .input
            .iter()
            .filter_map(|block| {
                block
                    .attachment_egress_reference()
                    .map(|reference| AiDataSourceRef {
                        kind: "attachment".to_owned(),
                        reference,
                        classification: DataClassification::Public,
                        trust: AiSourceTrust::UserProvided,
                    })
            })
            .chain(std::iter::once(AiDataSourceRef {
                kind: "message".to_owned(),
                reference: "synthetic".to_owned(),
                classification: DataClassification::Public,
                trust: AiSourceTrust::UserProvided,
            }))
            .collect(),
        estimated_bytes: 1_000_000,
        estimated_tokens: 1_000,
        attachment_count: request
            .input
            .iter()
            .filter(|block| matches!(block, ModelInputBlock::Attachment { .. }))
            .count() as u32,
        purpose: "test".to_owned(),
        retention: "none".to_owned(),
        residency: Some("local".to_owned()),
        policy_version: "test-v1".to_owned(),
        consent_reference: None,
    }
}

pub(super) async fn mock_server(
    response_body: &str,
) -> (
    String,
    oneshot::Receiver<Vec<u8>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener should bind");
    let address = listener.local_addr().expect("listener should have address");
    let (sender, receiver) = oneshot::channel();
    let response_body = response_body.to_owned();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("request should connect");
        let mut request = Vec::new();
        let mut temporary = [0_u8; 4_096];
        let expected_length = loop {
            let read = socket
                .read(&mut temporary)
                .await
                .expect("request should read");
            assert!(read > 0, "request should contain headers");
            request.extend_from_slice(&temporary[..read]);
            if let Some(header_end) = request.windows(4).position(|item| item == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&request[..header_end]);
                let content_length = headers
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .expect("request should have content length");
                break (header_end + 4, content_length);
            }
        };
        while request.len() < expected_length.0 + expected_length.1 {
            let read = socket
                .read(&mut temporary)
                .await
                .expect("request body should read");
            assert!(read > 0, "request body should complete");
            request.extend_from_slice(&temporary[..read]);
        }
        sender
            .send(request)
            .expect("request receiver should remain");
        let headers = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/x-ndjson\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            response_body.len()
        );
        socket
            .write_all(headers.as_bytes())
            .await
            .expect("headers should write");
        for part in response_body.as_bytes().chunks(17) {
            if socket.write_all(part).await.is_err() {
                break;
            }
            tokio::task::yield_now().await;
        }
    });
    (format!("http://{address}/"), receiver, task)
}

pub(super) async fn normalize_lines(
    lines: &'static [&'static str],
) -> Result<Vec<ProviderEvent>, ProviderError> {
    let chunks = futures::stream::iter(lines.iter().map(|line| Ok(line.as_bytes())));
    normalized_chunks(
        chunks,
        "local-test".to_owned(),
        BTreeMap::from([("records_read".to_owned(), "records.read".to_owned())]),
        DEFAULT_MAXIMUM_STREAM_CHUNKS,
    )
    .try_collect::<Vec<_>>()
    .await
}

pub(super) fn visible_text(events: &[ProviderEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}
