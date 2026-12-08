//! Shared test fixtures, mock HTTP servers, and secret-store stubs for
//! Anthropic Messages API unit tests.

use std::sync::Arc;

use async_trait::async_trait;
use secrecy::SecretString;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use super::config::AnthropicProviderConfig;
use super::provider::AnthropicProvider;
use crate::{
    AiBudgetAmounts, AiBudgetReservation, AiBudgetReservationId, AiDataSourceRef,
    AiDestinationTrust, AiEgressCapability, AiEgressDecision, AiEgressManifest,
    AiProviderEndpointPolicy, AiProviderKindInput, AiRunId, AiScope, AiSecretStore, AiSessionId,
    AiSourceTrust, DataClassification, ModelContinuationMode, ModelInputBlock, ModelRequest,
    ModelToolDefinition, ProviderKind, ProviderRequestContext, SecretError, SecretRef,
};

pub(super) struct TestSecrets(pub(super) SecretRef, pub(super) String);

#[async_trait]
impl AiSecretStore for TestSecrets {
    async fn resolve(&self, reference: &SecretRef) -> Result<SecretString, SecretError> {
        if reference == &self.0 {
            Ok(SecretString::from(self.1.clone()))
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

pub(super) struct LoopbackPolicy(pub(super) String);

impl AiProviderEndpointPolicy for LoopbackPolicy {
    fn authorize_endpoint(&self, kind: AiProviderKindInput, normalized_url: &str) -> bool {
        kind == AiProviderKindInput::Anthropic && normalized_url == self.0
    }
}

pub(super) fn test_provider(endpoint: &str) -> AnthropicProvider {
    let reference = SecretRef::parse("anthropic/test").expect("test secret reference should parse");
    AnthropicProvider::with_endpoint(
        AnthropicProviderConfig::new(reference.clone()),
        Arc::new(LoopbackPolicy(endpoint.to_owned())),
        Arc::new(TestSecrets(reference, "synthetic-anthropic-key".to_owned())),
        endpoint,
    )
    .expect("loopback Anthropic provider should build")
}

pub(super) fn definition() -> ModelToolDefinition {
    ModelToolDefinition {
        tool_id: "records.read".to_owned(),
        provider_name: "records_read".to_owned(),
        fingerprint: "records-read-v1".to_owned(),
        description: "Read one authorized record".to_owned(),
        parameters: json!({
            "type": "object",
            "properties": {"recordId": {"type": "string"}},
            "required": ["recordId"],
            "additionalProperties": false
        }),
        strict: true,
        defer_loading: false,
    }
}

pub(super) fn initial_request() -> ModelRequest {
    ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec!["Use only authorized records.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "Read record 54".to_owned(),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::StatelessReplay,
        tools: vec![definition()],
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(128),
    }
}

pub(super) fn context(request: &ModelRequest, destination: &str) -> ProviderRequestContext {
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let attempt_id = uuid::Uuid::new_v4();
    let manifest = AiEgressManifest {
        provider_profile_id: "anthropic-profile".to_owned(),
        provider_kind: ProviderKind::Anthropic.as_str().to_owned(),
        model: request.model.clone(),
        destination: destination.to_owned(),
        destination_trust: AiDestinationTrust::ManagedProvider,
        capability: AiEgressCapability::ModelInference,
        scope: AiScope::new("project", "anthropic-test"),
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
        retention: "none".to_owned(),
        residency: None,
        policy_version: "test".to_owned(),
        consent_reference: None,
    };
    let proof = AiEgressDecision::allow(&manifest, "test", "test-user")
        .authorize(&manifest)
        .expect("manifest should authorize");
    let budget = AiBudgetReservation::new_reserved(
        AiBudgetReservationId::new(),
        run_id,
        attempt_id,
        1,
        ProviderKind::Anthropic,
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
        &ProviderKind::Anthropic,
        &request.model,
        request
            .maximum_output_tokens
            .expect("test request should have output bound"),
        0,
        time::OffsetDateTime::now_utc(),
    )
    .expect("budget should authorize");
    ProviderRequestContext::new(session_id, run_id, "test", budget, manifest, proof)
        .expect("context should validate")
}

pub(super) async fn mock_server(
    status: &'static str,
    content_type: &'static str,
    body: String,
) -> (
    String,
    oneshot::Receiver<Vec<u8>>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener should bind");
    let address = listener.local_addr().expect("listener should have address");
    let (request_tx, request_rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("request should connect");
        let mut request = vec![0_u8; 128 * 1024];
        let count = socket
            .read(&mut request)
            .await
            .expect("request should read");
        request.truncate(count);
        let _ = request_tx.send(request);
        let headers = format!(
            "HTTP/1.1 {status}\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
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
    (format!("http://{address}/v1/messages"), request_rx, task)
}
