//! Shared unit-test fixtures, policies, secrets, DNS resolver, and loopback
//! SSE harness for OpenAI-compatible adapter tests.

use std::sync::Arc;

use async_trait::async_trait;
use secrecy::SecretString;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use super::{OpenAiCompatibleProvider, OpenAiCompatibleProviderConfig};
use crate::{
    AiBudgetAmounts, AiBudgetReservation, AiBudgetReservationId, AiDataSourceRef,
    AiDestinationTrust, AiEgressCapability, AiEgressDecision, AiEgressManifest,
    AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput, AiRunId, AiScope,
    AiSecretStore, AiSessionId, AiSourceTrust, DataClassification, ModelContinuationMode,
    ModelInputBlock, ModelRequest, ProviderError, ProviderKind, ProviderRequestContext,
    SecretError, SecretRef,
};

pub(super) struct TestEndpointPolicy(pub(super) String, pub(super) bool);

impl AiProviderEndpointPolicy for TestEndpointPolicy {
    fn authorize_endpoint(&self, provider_kind: AiProviderKindInput, normalized_url: &str) -> bool {
        provider_kind == AiProviderKindInput::OpenAiCompatible && self.1 && normalized_url == self.0
    }
}

pub(super) struct PlaintextEndpointPolicy(pub(super) String);

impl AiProviderEndpointPolicy for PlaintextEndpointPolicy {
    fn authorize_endpoint(&self, provider_kind: AiProviderKindInput, normalized_url: &str) -> bool {
        provider_kind == AiProviderKindInput::OpenAiCompatible && normalized_url == self.0
    }

    fn authorize_plaintext_endpoint(
        &self,
        provider_kind: AiProviderKindInput,
        normalized_url: &str,
    ) -> bool {
        provider_kind == AiProviderKindInput::OpenAiCompatible && normalized_url == self.0
    }
}

pub(super) struct TestSecrets(pub(super) SecretRef);

#[async_trait]
impl AiSecretStore for TestSecrets {
    async fn resolve(&self, reference: &SecretRef) -> Result<SecretString, SecretError> {
        if reference == &self.0 {
            Ok(SecretString::from("synthetic-compatible-key".to_owned()))
        } else {
            Err(SecretError::Unavailable)
        }
    }

    async fn put(
        &self,
        _reference: Option<&SecretRef>,
        _value: SecretString,
    ) -> Result<SecretRef, SecretError> {
        Err(SecretError::ReadOnly)
    }

    async fn delete(&self, _reference: &SecretRef) -> Result<(), SecretError> {
        Err(SecretError::ReadOnly)
    }
}

pub(super) struct ToggleDnsResolver {
    pub(super) calls: tokio::sync::Mutex<Vec<String>>,
    target: std::net::SocketAddr,
    pub(super) allow: std::sync::atomic::AtomicBool,
}

impl ToggleDnsResolver {
    pub(super) fn new(target: std::net::SocketAddr, allow: bool) -> Self {
        Self {
            calls: tokio::sync::Mutex::new(Vec::new()),
            target,
            allow: std::sync::atomic::AtomicBool::new(allow),
        }
    }
}

#[async_trait]
impl AiProviderDnsResolver for ToggleDnsResolver {
    async fn resolve_host(&self, host: &str) -> Result<Vec<std::net::SocketAddr>, ProviderError> {
        self.calls.lock().await.push(host.to_owned());
        if self.allow.load(std::sync::atomic::Ordering::SeqCst) {
            Ok(vec![self.target])
        } else {
            Err(ProviderError::EgressDenied)
        }
    }
}

pub(super) fn request() -> ModelRequest {
    ModelRequest {
        model: "compatible-test".to_owned(),
        instructions: vec!["Return a synthetic greeting.".to_owned()],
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
        provider_profile_id: "compatible-profile".to_owned(),
        provider_kind: ProviderKind::OpenAiCompatible.as_str().to_owned(),
        model: request.model.clone(),
        destination: destination.to_owned(),
        destination_trust: AiDestinationTrust::ExternalProcessor,
        capability,
        scope: AiScope::new("project", "compatible-test"),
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
        retention: "deployment-reviewed".to_owned(),
        residency: None,
        policy_version: "test".to_owned(),
        consent_reference: None,
    }
}

pub(super) fn context(request: &ModelRequest, destination: &str) -> ProviderRequestContext {
    context_with_tool_results(request, destination, 0)
}

pub(super) fn context_with_tool_results(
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
        ProviderKind::OpenAiCompatible,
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
        &ProviderKind::OpenAiCompatible,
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
        let mut tool_manifest = manifest(
            request,
            destination,
            session_id,
            run_id,
            AiEgressCapability::ToolResult,
        );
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

pub(super) async fn mock_server() -> (
    String,
    oneshot::Receiver<Vec<u8>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener should bind");
    let address = listener.local_addr().expect("listener should have address");
    let endpoint = format!("http://{address}/v1/responses");
    let (request_tx, request_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("request should connect");
        let mut request = vec![0_u8; 64 * 1024];
        let count = socket
            .read(&mut request)
            .await
            .expect("request should read");
        request.truncate(count);
        let _ = request_tx.send(request);
        let body = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-test\",\"model\":\"compatible-test\"}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-test\",\"model\":\"compatible-test\",\"status\":\"completed\",\"usage\":{\"input_tokens\":2,\"output_tokens\":1}}}\n\n"
        );
        let headers = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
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

pub(super) async fn sse_server(
    body: &'static str,
) -> (
    String,
    oneshot::Receiver<Vec<u8>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener should bind");
    let address = listener.local_addr().expect("listener should have address");
    let endpoint = format!("http://{address}/v1/responses");
    let (request_tx, request_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("request should connect");
        let mut request = Vec::new();
        let mut buffer = vec![0_u8; 64 * 1024];
        // Read the full request: headers plus the declared body length.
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
        let _ = request_tx.send(request);
        let headers = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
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

pub(super) fn request_json(raw: Vec<u8>) -> serde_json::Value {
    let raw = String::from_utf8(raw).expect("request should be UTF-8");
    let (_, body) = raw
        .split_once("\r\n\r\n")
        .expect("request should have a body");
    serde_json::from_str(body).expect("request body should be JSON")
}

pub(super) fn stateless_provider(endpoint: &str) -> OpenAiCompatibleProvider {
    let reference = SecretRef::parse("compatible/test").expect("reference should parse");
    let mut config = OpenAiCompatibleProviderConfig::new(
        "compatible-profile",
        endpoint.to_owned(),
        reference.clone(),
        "deployment-reviewed",
    );
    config.capabilities.custom_tools = true;
    OpenAiCompatibleProvider::new(
        config,
        Arc::new(TestEndpointPolicy(endpoint.to_owned(), true)),
        Arc::new(TestSecrets(reference)),
    )
    .expect("compatible provider should build")
}

pub(super) fn read_tool() -> crate::ModelToolDefinition {
    crate::ModelToolDefinition {
        tool_id: "records.read".to_owned(),
        provider_name: "records_read".to_owned(),
        fingerprint: "reviewed-fingerprint".to_owned(),
        description: "Read one reviewed record.".to_owned(),
        parameters: serde_json::json!({
            "type": "object",
            "properties": {"id": {"type": "string"}},
            "required": ["id"],
            "additionalProperties": false
        }),
        strict: true,
        defer_loading: false,
    }
}
