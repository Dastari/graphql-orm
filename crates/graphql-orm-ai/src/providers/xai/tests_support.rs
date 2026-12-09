//! Shared unit-test fixtures, secret store, and loopback SSE harness for the
//! native xAI Responses adapter.

use std::sync::Arc;

use async_trait::async_trait;
use futures::TryStreamExt;
use secrecy::SecretString;
use serde_json::json;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::oneshot;

use super::{XAiProvider, XAiProviderConfig};
use crate::{
    AiBudgetAmounts, AiBudgetReservation, AiBudgetReservationId, AiDataSourceRef,
    AiDestinationTrust, AiEgressCapability, AiEgressDecision, AiEgressManifest, AiProvider,
    AiRunId, AiScope, AiSecretStore, AiSessionId, AiSourceTrust, DataClassification,
    ModelContinuationMode, ModelInputBlock, ModelRequest, ModelToolDefinition, ProviderError,
    ProviderEvent, ProviderKind, ProviderRequestContext, SecretError, SecretRef,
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

pub(super) fn request() -> ModelRequest {
    ModelRequest {
        model: "grok-test".to_owned(),
        instructions: vec!["Use only authorized application tools.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "Read synthetic record 54".to_owned(),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: vec![ModelToolDefinition {
            tool_id: "records.read".to_owned(),
            provider_name: "records_read".to_owned(),
            fingerprint: "records-read-v1".to_owned(),
            description: "Read one authorized synthetic record".to_owned(),
            parameters: json!({
                "type": "object",
                "properties": {"recordId": {"type": "string"}},
                "required": ["recordId"],
                "additionalProperties": false
            }),
            strict: true,
            defer_loading: false,
        }],
        builtin_tools: Vec::new(),
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(128),
    }
}

pub(super) fn context(request: &ModelRequest) -> ProviderRequestContext {
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let attempt_id = uuid::Uuid::new_v4();
    let manifest = AiEgressManifest {
        provider_profile_id: "xai-profile".to_owned(),
        provider_kind: ProviderKind::Xai.as_str().to_owned(),
        model: request.model.clone(),
        destination: "xai".to_owned(),
        destination_trust: AiDestinationTrust::ManagedProvider,
        capability: AiEgressCapability::ModelInference,
        scope: AiScope::new("project", "xai-test"),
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
        ProviderKind::Xai,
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
        &ProviderKind::Xai,
        &request.model,
        request
            .maximum_output_tokens
            .expect("request should have an output bound"),
        0,
        time::OffsetDateTime::now_utc(),
    )
    .expect("budget should authorize");
    ProviderRequestContext::new(session_id, run_id, "test", budget, manifest, proof)
        .expect("context should validate")
}

pub(super) async fn mock_server(
    body: String,
    zero_data_retention: bool,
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
        let zdr_header = if zero_data_retention {
            "x-zero-data-retention: true\r\n"
        } else {
            ""
        };
        let headers = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n{zdr_header}content-length: {}\r\nconnection: close\r\n\r\n",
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
    (format!("http://{address}/v1/responses"), request_rx, task)
}

pub(super) async fn collect_zdr_stream(body: String) -> Result<Vec<ProviderEvent>, ProviderError> {
    let (endpoint, _request_rx, server) = mock_server(body, true).await;
    let reference = SecretRef::parse("xai/test").expect("secret reference should parse");
    let provider = XAiProvider::for_loopback_test(
        XAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "synthetic-xai-key".to_owned())),
        endpoint,
    )
    .expect("loopback xAI provider should build");
    let model_request = request();
    let result = provider
        .stream(model_request.clone().into(), context(&model_request))
        .await?
        .try_collect::<Vec<_>>()
        .await;
    server.await.expect("mock server should finish");
    result
}
