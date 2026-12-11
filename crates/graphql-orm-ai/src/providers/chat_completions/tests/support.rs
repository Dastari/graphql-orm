use std::sync::Arc;

use async_trait::async_trait;
use secrecy::SecretString;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use super::super::normalizer::ChunkNormalizer;
use super::super::{ChatCompletionsProvider, ChatCompletionsProviderConfig};
use crate::{
    AiBudgetAmounts, AiBudgetReservation, AiBudgetReservationId, AiDataSourceRef,
    AiDestinationTrust, AiEgressCapability, AiEgressDecision, AiEgressManifest,
    AiProviderEndpointPolicy, AiProviderKindInput, AiRunId, AiScope, AiSecretStore, AiSessionId,
    AiSourceTrust, DataClassification, ModelContinuationMode, ModelInputBlock, ModelRequest,
    ModelToolDefinition, ProviderError, ProviderEvent, ProviderKind, ProviderRequestContext,
    SecretError, SecretRef,
};

pub(super) struct Policy(pub(super) String, pub(super) bool);

impl AiProviderEndpointPolicy for Policy {
    fn authorize_endpoint(&self, kind: AiProviderKindInput, normalized_url: &str) -> bool {
        kind == AiProviderKindInput::ChatCompletions && self.1 && normalized_url == self.0
    }
}

pub(super) struct Secrets(pub(super) SecretRef);

#[async_trait]
impl AiSecretStore for Secrets {
    async fn resolve(&self, reference: &SecretRef) -> Result<SecretString, SecretError> {
        if reference == &self.0 {
            Ok(SecretString::from("synthetic-chat-key".to_owned()))
        } else {
            Err(SecretError::Unavailable)
        }
    }
    async fn put(&self, _: Option<&SecretRef>, _: SecretString) -> Result<SecretRef, SecretError> {
        Err(SecretError::ReadOnly)
    }
    async fn delete(&self, _: &SecretRef) -> Result<(), SecretError> {
        Err(SecretError::ReadOnly)
    }
}

pub(super) fn reference() -> SecretRef {
    SecretRef::parse("chat/test").expect("reference should parse")
}

pub(super) fn tool() -> ModelToolDefinition {
    ModelToolDefinition {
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
    }
}

pub(super) fn request() -> ModelRequest {
    ModelRequest {
        model: "local-model".to_owned(),
        instructions: vec!["Be brief.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: Vec::new(),
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(32),
    }
}

fn manifest(
    request: &ModelRequest,
    destination: &str,
    session_id: AiSessionId,
    run_id: AiRunId,
    capability: AiEgressCapability,
) -> AiEgressManifest {
    AiEgressManifest {
        provider_profile_id: "chat-profile".to_owned(),
        provider_kind: ProviderKind::ChatCompletions.as_str().to_owned(),
        model: request.model.clone(),
        destination: destination.to_owned(),
        destination_trust: AiDestinationTrust::ExternalProcessor,
        capability,
        scope: AiScope::new("project", "chat-test"),
        session_id: Some(session_id),
        run_id: Some(run_id),
        sources: vec![AiDataSourceRef {
            kind: "message".to_owned(),
            reference: "synthetic".to_owned(),
            classification: DataClassification::Public,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes: request.conservative_egress_bytes(),
        estimated_tokens: 100,
        attachment_count: 0,
        purpose: "test".to_owned(),
        retention: "local-none".to_owned(),
        residency: None,
        policy_version: "test".to_owned(),
        consent_reference: None,
    }
}

pub(super) fn context(
    request: &ModelRequest,
    destination: &str,
    tool_results: usize,
) -> ProviderRequestContext {
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let attempt_id = uuid::Uuid::new_v4();
    let inference = manifest(
        request,
        destination,
        session_id,
        run_id,
        AiEgressCapability::ModelInference,
    );
    let proof = AiEgressDecision::allow(&inference, "test", "test-user")
        .authorize(&inference)
        .expect("manifest should authorize");
    let budget = AiBudgetReservation::new_reserved(
        AiBudgetReservationId::new(),
        run_id,
        attempt_id,
        1,
        ProviderKind::ChatCompletions,
        &request.model,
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
        &ProviderKind::ChatCompletions,
        &request.model,
        32,
        0,
        time::OffsetDateTime::now_utc(),
    )
    .expect("budget should authorize");
    let mut context =
        ProviderRequestContext::new(session_id, run_id, "test", budget, inference, proof)
            .expect("context should validate");
    for index in 0..tool_results {
        let mut transfer = manifest(
            request,
            destination,
            session_id,
            run_id,
            AiEgressCapability::ToolResult,
        );
        transfer.sources = vec![AiDataSourceRef {
            kind: "application_tool_result".to_owned(),
            reference: uuid::Uuid::new_v4().to_string(),
            classification: DataClassification::Internal,
            trust: AiSourceTrust::ResolverResult,
        }];
        transfer.purpose = format!("test-tool-result-{index}");
        let transfer_proof = AiEgressDecision::allow(&transfer, "test", "test-user")
            .authorize(&transfer)
            .expect("tool manifest should authorize");
        context = context
            .with_authorized_transfer(transfer, transfer_proof)
            .expect("tool transfer should bind");
    }
    context
}

/// One-request loopback server returning `status` and an SSE `body`.
pub(super) async fn serve(
    status: &'static str,
    body: String,
) -> (
    String,
    oneshot::Receiver<String>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind(std::net::SocketAddr::from((
        std::net::Ipv4Addr::LOCALHOST,
        0,
    )))
    .await
    .expect("loopback listener should bind");
    let address = listener.local_addr().expect("listener should have address");
    let endpoint = format!("http://{address}/v1/chat/completions");
    let (request_tx, request_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("request should connect");
        let mut request = Vec::new();
        let mut buffer = vec![0_u8; 64 * 1024];
        loop {
            let count = socket.read(&mut buffer).await.expect("request should read");
            request.extend_from_slice(&buffer[..count]);
            let text = String::from_utf8_lossy(&request).to_string();
            if let Some(split) = text.find("\r\n\r\n") {
                let length = text[..split]
                    .lines()
                    .find_map(|line| {
                        line.to_ascii_lowercase()
                            .strip_prefix("content-length:")
                            .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                    })
                    .unwrap_or(0);
                if request.len() >= split + 4 + length || count == 0 {
                    break;
                }
            }
        }
        let _ = request_tx.send(String::from_utf8(request).expect("request should be UTF-8"));
        let headers = format!(
            "HTTP/1.1 {status}\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        socket
            .write_all(headers.as_bytes())
            .await
            .expect("headers should write");
        socket
            .write_all(body.as_bytes())
            .await
            .expect("body should write");
    });
    (endpoint, request_rx, task)
}

pub(super) fn sse(chunks: &[Value]) -> String {
    let mut body = chunks
        .iter()
        .map(|chunk| format!("data: {chunk}\n\n"))
        .collect::<String>();
    body.push_str("data: [DONE]\n\n");
    body
}

pub(super) fn chunk(delta: Value, finish_reason: Option<&str>) -> Value {
    json!({
        "object": "chat.completion.chunk",
        "model": "local-model",
        "choices": [{"index": 0, "delta": delta, "finish_reason": finish_reason}]
    })
}

pub(super) fn normalize_all(
    normalizer: &mut ChunkNormalizer,
    chunks: &[Value],
) -> Result<Vec<ProviderEvent>, ProviderError> {
    let mut events = Vec::new();
    for value in chunks {
        events.extend(normalizer.normalize(value)?);
    }
    Ok(events)
}

pub(super) fn tool_fragment(id: Option<&str>, name: Option<&str>, arguments: &str) -> Value {
    let mut function = json!({"arguments": arguments});
    if let Some(name) = name {
        function["name"] = json!(name);
    }
    let mut call = json!({"index": 0, "function": function});
    if let Some(id) = id {
        call["id"] = json!(id);
    }
    json!({"tool_calls": [call]})
}

pub(super) fn records_normalizer() -> ChunkNormalizer {
    ChunkNormalizer::new(
        "local-model".to_owned(),
        [("records_read".to_owned(), "records.read".to_owned())]
            .into_iter()
            .collect(),
        false,
    )
}

pub(super) fn text_of(events: &[ProviderEvent]) -> String {
    events
        .iter()
        .filter_map(|event| match event {
            ProviderEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

pub(super) fn usage(prompt: u64, completion: u64) -> Value {
    json!({
        "object": "chat.completion.chunk",
        "model": "local-model",
        "choices": [],
        "usage": {"prompt_tokens": prompt, "completion_tokens": completion}
    })
}

pub(super) fn chat_provider(
    endpoint: &str,
    credential: Option<SecretRef>,
    tools: bool,
    parallel: bool,
) -> ChatCompletionsProvider {
    let mut config =
        ChatCompletionsProviderConfig::new("chat-profile", endpoint, credential, "local-none");
    config.capabilities.custom_tools = tools;
    config.capabilities.parallel_tool_calls = parallel;
    ChatCompletionsProvider::new(
        config,
        Arc::new(Policy(endpoint.to_owned(), true)),
        Arc::new(Secrets(reference())),
    )
    .expect("chat provider should build")
}

pub(super) fn body_json(raw: &str) -> Value {
    let (_, body) = raw
        .split_once("\r\n\r\n")
        .expect("request should have a body");
    serde_json::from_str(body).expect("request body should be JSON")
}
