//! Shared test fixtures, mock HTTP servers, and secret-store stubs for
//! OpenAI Responses API unit tests.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use secrecy::SecretString;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::normalizer::{OpenAiEventNormalizer, OpenAiToolBinding};
use crate::{
    AI_EGRESS_RETENTION_PROVIDER_RESPONSE, AiBudgetAmounts, AiBudgetReservation,
    AiBudgetReservationId, AiDataSourceRef, AiDestinationTrust, AiEgressCapability,
    AiEgressDecision, AiEgressManifest, AiRunId, AiScope, AiSecretStore, AiSessionId,
    AiSourceTrust, DataClassification, ProviderBackgroundRetrievalBinding,
    ProviderBackgroundRetrievalContext, ProviderError, ProviderEvent, ProviderKind,
    ProviderRequestContext, SecretError, SecretRef,
};

pub(super) struct TestSecrets(pub(super) SecretRef, pub(super) String);

pub(super) struct CountingSecrets {
    pub(super) reference: SecretRef,
    pub(super) resolves: AtomicUsize,
}

pub(super) struct LiveFileSecrets(pub(super) SecretRef, pub(super) PathBuf);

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

#[async_trait]
impl AiSecretStore for CountingSecrets {
    async fn resolve(&self, reference: &SecretRef) -> Result<SecretString, SecretError> {
        self.resolves.fetch_add(1, Ordering::SeqCst);
        if reference == &self.reference {
            Ok(SecretString::from("not-a-real-key".to_owned()))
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

#[async_trait]
impl AiSecretStore for LiveFileSecrets {
    async fn resolve(&self, reference: &SecretRef) -> Result<SecretString, SecretError> {
        if reference != &self.0 {
            return Err(SecretError::Unavailable);
        }
        let value = tokio::fs::read_to_string(&self.1)
            .await
            .map_err(|_| SecretError::Unavailable)?;
        let value = value.trim();
        if !value.starts_with("sk-")
            || value.len() > 512
            || value.bytes().any(|byte| byte.is_ascii_whitespace())
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        {
            return Err(SecretError::Unavailable);
        }
        Ok(SecretString::from(value.to_owned()))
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

pub(super) async fn mock_server(body: &'static str) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener should bind");
    let address = listener.local_addr().expect("listener should have address");
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("request should connect");
        let mut request = vec![0_u8; 32 * 1024];
        let _ = socket
            .read(&mut request)
            .await
            .expect("request should read");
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
    (format!("http://{address}/v1/responses"), task)
}

pub(super) async fn file_mock_server(
    responses: Vec<(String, String)>,
) -> (String, tokio::task::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener should bind");
    let address = listener.local_addr().expect("listener should have address");
    let task = tokio::spawn(async move {
        let mut requests = Vec::with_capacity(responses.len());
        for (status, body) in responses {
            let (mut socket, _) = listener.accept().await.expect("request should connect");
            let mut request = vec![0_u8; 32 * 1024];
            let count = socket
                .read(&mut request)
                .await
                .expect("request should read");
            let request = String::from_utf8_lossy(&request[..count]);
            requests.push(request.lines().next().unwrap_or_default().to_owned());
            let headers = format!(
                "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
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
        }
        requests
    });
    (format!("http://{address}/v1/files"), task)
}

pub(super) async fn background_mock_server(
    mismatched_store: bool,
) -> (String, tokio::task::JoinHandle<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener should bind");
    let address = listener.local_addr().expect("listener should have address");
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("request should connect");
        let mut request = vec![0_u8; 64 * 1024];
        let count = socket
            .read(&mut request)
            .await
            .expect("request should read");
        let request = String::from_utf8(request[..count].to_vec())
            .expect("synthetic request should be UTF-8");
        let body = request
            .split_once("\r\n\r\n")
            .map(|(_, body)| body)
            .expect("request should contain a body");
        let body: Value =
            serde_json::from_str(body).expect("request body should contain exact JSON");
        let acknowledgement = json!({
            "id": "resp_background_exact_1",
            "object": "response",
            "created_at": 2_000_000_000_i64,
            "status": "queued",
            "background": true,
            "model": body["model"],
            "max_output_tokens": body["max_output_tokens"],
            "store": if mismatched_store {
                Value::Bool(!body["store"].as_bool().unwrap_or(false))
            } else {
                body["store"].clone()
            },
            "metadata": body["metadata"],
        });
        let encoded = acknowledgement.to_string();
        let headers = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            encoded.len()
        );
        socket
            .write_all(headers.as_bytes())
            .await
            .expect("headers should write");
        socket
            .write_all(encoded.as_bytes())
            .await
            .expect("body should write");
        body
    });
    (format!("http://{address}/v1/responses"), task)
}

pub(super) async fn background_retrieval_mock_server(
    response: Value,
) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener should bind");
    let address = listener.local_addr().expect("listener should have address");
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("request should connect");
        let mut request = vec![0_u8; 32 * 1024];
        let count = socket
            .read(&mut request)
            .await
            .expect("request should read");
        let request = String::from_utf8_lossy(&request[..count]);
        let request_line = request.lines().next().unwrap_or_default().to_owned();
        let encoded = response.to_string();
        let headers = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
            encoded.len()
        );
        socket
            .write_all(headers.as_bytes())
            .await
            .expect("headers should write");
        socket
            .write_all(encoded.as_bytes())
            .await
            .expect("body should write");
        request_line
    });
    (format!("http://{address}/v1/responses"), task)
}

pub(super) async fn mock_server_capturing(
    content_type: &'static str,
    body: String,
) -> (
    String,
    tokio::sync::oneshot::Receiver<String>,
    tokio::task::JoinHandle<()>,
) {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("loopback listener should bind");
    let address = listener.local_addr().expect("listener should have address");
    let (tx, rx) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("request should connect");
        let mut request = vec![0_u8; 128 * 1024];
        let count = socket
            .read(&mut request)
            .await
            .expect("request should read");
        request.truncate(count);
        let _ = tx.send(String::from_utf8_lossy(&request).into_owned());
        let headers = format!(
            "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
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
    (format!("http://{address}/v1/responses"), rx, task)
}

pub(super) fn background_retrieval_binding(
    maximum_response_bytes: usize,
    maximum_visible_bytes: usize,
) -> ProviderBackgroundRetrievalBinding {
    ProviderBackgroundRetrievalBinding::new(
        uuid::Uuid::parse_str("d8bc45f8-b7fd-4468-9980-a467e8cb8dac")
            .expect("synthetic submission ID should parse"),
        "a".repeat(64),
        "profile-1".to_owned(),
        "resp_background_exact_1".to_owned(),
        2_000_000_000,
        "test-model".to_owned(),
        32,
        false,
        maximum_response_bytes,
        maximum_visible_bytes,
        32,
        64,
        std::time::Duration::from_secs(5),
    )
    .expect("retrieval binding should validate")
}

pub(super) fn background_retrieval_context(
    binding: &ProviderBackgroundRetrievalBinding,
    provider_profile_id: &str,
) -> ProviderBackgroundRetrievalContext {
    let manifest = AiEgressManifest {
        provider_profile_id: provider_profile_id.to_owned(),
        provider_kind: ProviderKind::OpenAi.as_str().to_owned(),
        model: binding.provider_model().to_owned(),
        destination: "openai".to_owned(),
        destination_trust: AiDestinationTrust::ManagedProvider,
        capability: AiEgressCapability::ModelInference,
        scope: AiScope::new("project", "test"),
        session_id: Some(AiSessionId::new()),
        run_id: Some(AiRunId::new()),
        sources: vec![AiDataSourceRef {
            kind: "provider_response".to_owned(),
            reference: binding.egress_source_reference(),
            classification: DataClassification::Internal,
            trust: AiSourceTrust::ExternalUntrusted,
        }],
        estimated_bytes: binding.response_id().len() as u64,
        estimated_tokens: 0,
        attachment_count: 0,
        purpose: "background_response_retrieval".to_owned(),
        retention: AI_EGRESS_RETENTION_PROVIDER_RESPONSE.to_owned(),
        residency: None,
        policy_version: "retrieval-v1".to_owned(),
        consent_reference: None,
    };
    let proof = AiEgressDecision::allow(&manifest, "test", "test-user")
        .authorize(&manifest)
        .expect("retrieval manifest should authorize");
    ProviderBackgroundRetrievalContext::new(manifest, proof)
        .expect("retrieval context should validate")
}

pub(super) fn context(model: &str, estimated_bytes: u64) -> ProviderRequestContext {
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let attempt_id = uuid::Uuid::new_v4();
    let manifest = AiEgressManifest {
        provider_profile_id: "profile-1".to_owned(),
        provider_kind: "openai".to_owned(),
        model: model.to_owned(),
        destination: "openai".to_owned(),
        destination_trust: AiDestinationTrust::ManagedProvider,
        capability: AiEgressCapability::ModelInference,
        scope: AiScope::new("project", "test"),
        session_id: Some(session_id),
        run_id: Some(run_id),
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
        .expect("manifest should authorize");
    let budget = AiBudgetReservation::new_reserved(
        AiBudgetReservationId::new(),
        run_id,
        attempt_id,
        1,
        ProviderKind::OpenAi,
        model,
        "test-pricing-v1",
        AiBudgetAmounts {
            input_tokens: 1_000,
            output_tokens: 1_000,
            tool_units: 64,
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
        &ProviderKind::OpenAi,
        model,
        1_000,
        64,
        time::OffsetDateTime::now_utc(),
    )
    .expect("budget should authorize");
    ProviderRequestContext::new(session_id, run_id, "test", budget, manifest, proof)
        .expect("context should validate")
}

pub(super) fn background_context(model: &str, estimated_bytes: u64) -> ProviderRequestContext {
    let session_id = AiSessionId::new();
    let run_id = AiRunId::new();
    let attempt_id = uuid::Uuid::new_v4();
    let manifest = AiEgressManifest {
        provider_profile_id: "profile-1".to_owned(),
        provider_kind: "openai".to_owned(),
        model: model.to_owned(),
        destination: "openai".to_owned(),
        destination_trust: AiDestinationTrust::ManagedProvider,
        capability: AiEgressCapability::ModelInference,
        scope: AiScope::new("project", "test"),
        session_id: Some(session_id),
        run_id: Some(run_id),
        sources: vec![AiDataSourceRef {
            kind: "message".to_owned(),
            reference: "synthetic".to_owned(),
            classification: DataClassification::Public,
            trust: AiSourceTrust::UserProvided,
        }],
        estimated_bytes,
        estimated_tokens: 100,
        attachment_count: 0,
        purpose: "test_background".to_owned(),
        retention: crate::AI_EGRESS_RETENTION_PROVIDER_RESPONSE.to_owned(),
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
        ProviderKind::OpenAi,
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
        &ProviderKind::OpenAi,
        model,
        1_000,
        0,
        time::OffsetDateTime::now_utc(),
    )
    .expect("budget should authorize");
    ProviderRequestContext::new(session_id, run_id, "test", budget, manifest, proof)
        .expect("context should validate")
}

pub(super) fn with_capability(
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

/// #749 fixtures: a normalizer offering one function tool.
pub(super) fn incomplete_normalizer() -> OpenAiEventNormalizer {
    OpenAiEventNormalizer::new(
        "test-model".to_owned(),
        Some(32),
        BTreeMap::from([(
            "records_read".to_owned(),
            OpenAiToolBinding {
                tool_id: "records.read".to_owned(),
                projection: None,
            },
        )]),
        BTreeSet::new(),
        None,
    )
}

pub(super) fn incomplete_event(reason: &str, output_tokens: u64) -> Value {
    json!({
        "type": "response.incomplete",
        "response": {
            "id": "resp-cut",
            "model": "test-model",
            "status": "incomplete",
            "incomplete_details": {"reason": reason},
            "usage": {
                "input_tokens": 7,
                "output_tokens": output_tokens,
                "input_tokens_details": {"cached_tokens": 2}
            }
        }
    })
}

pub(super) fn normalize_sequence(
    normalizer: &mut OpenAiEventNormalizer,
    events: &[Value],
) -> Result<Vec<ProviderEvent>, ProviderError> {
    let mut normalized = Vec::new();
    for event in events {
        normalized.extend(normalizer.normalize(event)?);
    }
    normalizer.finish()?;
    Ok(normalized)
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

pub(super) fn created_event() -> Value {
    json!({
        "type": "response.created",
        "response": {"id": "resp-cut", "model": "test-model"}
    })
}
