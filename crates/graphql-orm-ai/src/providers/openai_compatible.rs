//! Explicitly profiled OpenAI-compatible Responses adapter.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;

use super::openai::{CompatibleRouteBinding, OpenAiProvider, OpenAiProviderConfig};
use crate::{
    AiOpenAiCompatibleProfileView, AiProvider, AiProviderDnsResolver, AiProviderEndpointPolicy,
    AiProviderKindInput, AiProviderProfileView, AiSecretStore, ProviderCapabilities, ProviderError,
    ProviderEventStream, ProviderKind, ProviderRequestContext, SecretRef,
};

/// Immutable capabilities declared for one OpenAI-compatible endpoint.
///
/// These flags are deployment-reviewed assertions, not capabilities discovered
/// from the endpoint or model. Streaming text is always required. Attachments,
/// provider built-ins, background work, and local authority are structurally
/// unavailable from this profile.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OpenAiCompatibleCapabilities {
    /// Permit strict custom application tools.
    pub custom_tools: bool,
    /// Permit more than one custom tool call in a response.
    pub parallel_tool_calls: bool,
    /// Permit JSON-schema structured output.
    pub structured_output: bool,
    /// Permit provider-retained response-ID continuation.
    pub provider_retained_continuation: bool,
}

impl OpenAiCompatibleCapabilities {
    fn validate(&self) -> Result<(), ProviderError> {
        if self.parallel_tool_calls && !self.custom_tools {
            return Err(ProviderError::InvalidConfiguration(
                "parallel compatible tools require custom-tool capability".to_owned(),
            ));
        }
        Ok(())
    }

    fn provider_capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            capability_delivery_modes: if self.custom_tools {
                [
                    crate::AiCapabilityDeliveryMode::EagerExact,
                    crate::AiCapabilityDeliveryMode::FixedBroker,
                ]
                .into_iter()
                .collect()
            } else {
                Default::default()
            },
            streaming: true,
            custom_tools: self.custom_tools,
            parallel_tool_calls: self.parallel_tool_calls,
            structured_output: self.structured_output,
            provider_retained_continuation: self.provider_retained_continuation,
            // Standard Responses input replay; never combined with retention.
            stateless_continuation: self.custom_tools && !self.provider_retained_continuation,
            ..ProviderCapabilities::default()
        }
    }
}

impl From<&AiOpenAiCompatibleProfileView> for OpenAiCompatibleCapabilities {
    fn from(profile: &AiOpenAiCompatibleProfileView) -> Self {
        Self {
            custom_tools: profile.custom_tools,
            parallel_tool_calls: profile.parallel_tool_calls,
            structured_output: profile.structured_output,
            provider_retained_continuation: profile.provider_retained_continuation,
        }
    }
}

/// Deployment-owned immutable OpenAI-compatible profile.
///
/// The exact profile ID, normalized endpoint, and retention declaration are
/// re-bound to every inference/tool-result egress manifest. Credential
/// plaintext is resolved only immediately before transport.
#[derive(Clone)]
pub struct OpenAiCompatibleProviderConfig {
    /// Stable GraphQL-managed provider-profile ID.
    pub profile_id: String,
    /// Exact deployment-configured Responses endpoint.
    pub responses_endpoint: String,
    /// Secret-store reference for the endpoint's Bearer credential.
    pub credential: SecretRef,
    /// Exact provider retention label expected in every egress manifest.
    pub retention: String,
    /// Overall HTTP request and stream timeout.
    pub timeout: Duration,
    /// Reviewed endpoint capabilities.
    pub capabilities: OpenAiCompatibleCapabilities,
}

impl OpenAiCompatibleProviderConfig {
    /// Creates a text-only, non-retaining compatible profile.
    pub fn new(
        profile_id: impl Into<String>,
        responses_endpoint: impl Into<String>,
        credential: SecretRef,
        retention: impl Into<String>,
    ) -> Self {
        Self {
            profile_id: profile_id.into(),
            responses_endpoint: responses_endpoint.into(),
            credential,
            retention: retention.into(),
            timeout: Duration::from_secs(120),
            capabilities: OpenAiCompatibleCapabilities::default(),
        }
    }

    /// Creates a transport profile from one redacted GraphQL-managed view and
    /// its separately loaded secret reference.
    ///
    /// The view does not prove endpoint authorization, credential
    /// availability, or egress permission. [`OpenAiCompatibleProvider::new`]
    /// still validates the exact endpoint through the deployment policy, and
    /// each request must carry exact egress and budget proofs.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] unless the view is an
    /// enabled, fully configured `openai_compatible` profile with an endpoint.
    pub fn from_profile(
        profile: &AiProviderProfileView,
        credential: SecretRef,
    ) -> Result<Self, ProviderError> {
        let compatible = profile.openai_compatible.as_ref().ok_or_else(|| {
            ProviderError::InvalidConfiguration(
                "OpenAI-compatible profile has no reviewed capability contract".to_owned(),
            )
        })?;
        let endpoint = profile.base_url.clone().ok_or_else(|| {
            ProviderError::InvalidConfiguration(
                "OpenAI-compatible profile has no endpoint".to_owned(),
            )
        })?;
        if profile.provider_kind != AiProviderKindInput::OpenAiCompatible.as_str()
            || !profile.enabled
            || !profile.credential_configured
        {
            return Err(ProviderError::InvalidConfiguration(
                "provider profile is not an enabled OpenAI-compatible route".to_owned(),
            ));
        }
        let mut config = Self::new(
            profile.id.to_string(),
            endpoint,
            credential,
            compatible.retention.clone(),
        );
        config.capabilities = compatible.into();
        Ok(config)
    }
}

impl std::fmt::Debug for OpenAiCompatibleProviderConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenAiCompatibleProviderConfig")
            .field("profile_id", &self.profile_id)
            .field("responses_endpoint", &"<deployment-authorized>")
            .field("credential", &"<secret-reference>")
            .field("retention", &self.retention)
            .field("timeout", &self.timeout)
            .field("capabilities", &self.capabilities)
            .finish()
    }
}

/// OpenAI-compatible Responses provider with immutable endpoint/profile bounds.
///
/// Compatibility is deliberately narrow: exact Responses SSE, bounded
/// text/JSON, optional strict application tools, optional structured output,
/// and optional explicitly retained response IDs. The adapter never probes
/// capabilities or accepts a runtime URL.
pub struct OpenAiCompatibleProvider {
    config: OpenAiCompatibleProviderConfig,
    inner: OpenAiProvider,
}

impl std::fmt::Debug for OpenAiCompatibleProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenAiCompatibleProvider")
            .field("config", &self.config)
            .finish_non_exhaustive()
    }
}

impl OpenAiCompatibleProvider {
    /// Builds an adapter only after deployment authorization of the exact
    /// normalized endpoint.
    ///
    /// Redirects are disabled. The endpoint policy must enforce permitted
    /// hosts, ports, DNS/network zones, TLS requirements, and local/container
    /// rules. String authorization cannot by itself prevent DNS rebinding;
    /// install an [`AiProviderDnsResolver`] with [`Self::with_dns_resolver`]
    /// to pin and validate resolved addresses at connect time.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an unsafe or denied
    /// endpoint, invalid profile/retention/capability/timeout data, or HTTP
    /// client construction failure.
    /// Returns [`ProviderError::InvalidEndpointPath`] when the path
    /// does not meet this adapter's requirement.
    pub fn new(
        config: OpenAiCompatibleProviderConfig,
        endpoint_policy: Arc<dyn AiProviderEndpointPolicy>,
        secrets: Arc<dyn AiSecretStore>,
    ) -> Result<Self, ProviderError> {
        validate_config(&config)?;
        let endpoint = super::endpoint::normalized_provider_endpoint(
            &config.responses_endpoint,
            AiProviderKindInput::OpenAiCompatible,
        )?;
        let guard = super::endpoint::ProviderEndpointGuard::authorize(
            endpoint_policy,
            AiProviderKindInput::OpenAiCompatible,
            endpoint.clone(),
        )
        .ok_or_else(|| {
            ProviderError::InvalidConfiguration(
                "OpenAI-compatible endpoint was not authorized".to_owned(),
            )
        })?;
        let capabilities = config.capabilities.provider_capabilities();
        let core = OpenAiProviderConfig {
            credential: config.credential.clone(),
            organization: None,
            project: None,
            timeout: config.timeout,
            store_responses: config.capabilities.provider_retained_continuation,
            native_tool_search_models: std::collections::BTreeSet::new(),
            reasoning_effort_profiles: Vec::new(),
        };
        let binding = CompatibleRouteBinding {
            profile_id: config.profile_id.clone(),
            destination: endpoint.as_str().to_owned(),
            retention: config.retention.clone(),
        };
        let inner = OpenAiProvider::new_compatible(core, secrets, guard, capabilities, binding)?;
        Ok(Self { config, inner })
    }

    /// Lets this provider's client use the process proxy environment
    /// (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`).
    ///
    /// By default provider clients ignore it. A loopback endpoint never uses a
    /// proxy. When a proxy applies alongside [`Self::with_dns_resolver`], the
    /// resolver checks only the proxy hostname (and is not consulted at all if
    /// the proxy address is an IP literal), while the proxy resolves the
    /// target host.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when the HTTP client
    /// cannot be rebuilt.
    pub fn with_environment_proxy(mut self) -> Result<Self, ProviderError> {
        self.inner = self.inner.with_environment_proxy()?;
        Ok(self)
    }

    /// Installs a host-owned DNS resolver and outbound socket-address policy
    /// for this provider's HTTP client.
    ///
    /// The HTTP connector consults `resolver` per new connection and dials
    /// only the returned socket addresses, without a second system DNS lookup.
    /// Idle pooled connections are capped at 60 seconds and may still be
    /// reused after an address is revoked; IP-literal endpoints are checked
    /// before every request. Redirects stay disabled and proxies stay ignored
    /// unless [`Self::with_environment_proxy`] is also called; when an
    /// environment proxy applies, `resolver` checks only the proxy hostname
    /// (and is not consulted at all if the proxy is an IP literal), while the
    /// proxy resolves the target host.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when the HTTP client
    /// cannot be rebuilt.
    pub fn with_dns_resolver(
        mut self,
        resolver: Arc<dyn AiProviderDnsResolver>,
    ) -> Result<Self, ProviderError> {
        self.inner = self.inner.with_dns_resolver(resolver)?;
        Ok(self)
    }

    /// Opts this HTTP provider adapter in to receiving what entity references
    /// resolved to, bounded by `maximum_age`.
    ///
    /// Off by default: without this call every entity reference is sent as its
    /// unavailable marker, matching local-process adapters.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when `maximum_age` is
    /// zero or exceeds [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    pub fn with_resolved_entity_reference_delivery(
        mut self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        self.inner = self
            .inner
            .with_resolved_entity_reference_delivery(maximum_age)?;
        Ok(self)
    }

    /// Returns the freshness bound for resolved entity-reference delivery, or
    /// `None` when the adapter has not opted in and sends unavailable markers.
    pub const fn resolved_entity_reference_delivery(&self) -> Option<Duration> {
        self.inner.resolved_entity_reference_delivery()
    }

    /// Deprecated alias for [`Self::with_resolved_entity_reference_delivery`].
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when `maximum_age` is
    /// zero or exceeds [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    #[deprecated(
        since = "0.199.0",
        note = "use `with_resolved_entity_reference_delivery` to opt this HTTP adapter into resolved entity-reference delivery with a freshness bound"
    )]
    pub fn with_entity_reference_delivery_age(
        self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        self.with_resolved_entity_reference_delivery(maximum_age)
    }
}

#[async_trait]
impl AiProvider for OpenAiCompatibleProvider {
    fn adapter_id(&self) -> crate::ProviderAdapterId {
        crate::ProviderAdapterId::for_kind(ProviderKind::OpenAiCompatible)
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.inner.capabilities()
    }

    async fn stream(
        &self,
        request: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        self.inner.stream(request, context).await
    }
}

fn validate_config(config: &OpenAiCompatibleProviderConfig) -> Result<(), ProviderError> {
    if config.profile_id.is_empty()
        || config.profile_id.len() > 200
        || config.retention.is_empty()
        || config.retention.len() > 200
        || config.timeout.is_zero()
        || config.timeout > Duration::from_secs(600)
        || !config
            .profile_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
        || !config
            .retention
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':'))
    {
        return Err(ProviderError::InvalidConfiguration(
            "invalid OpenAI-compatible profile binding".to_owned(),
        ));
    }
    config.capabilities.validate()
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use async_trait::async_trait;
    use futures::TryStreamExt;
    use secrecy::SecretString;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;

    use super::*;
    use crate::ModelRequest;
    use crate::{
        AiBudgetAmounts, AiBudgetReservation, AiBudgetReservationId, AiDataSourceRef,
        AiDestinationTrust, AiEgressCapability, AiEgressDecision, AiEgressManifest, AiRunId,
        AiScope, AiSessionId, AiSourceTrust, DataClassification, ModelContinuationMode,
        ModelInputBlock, ProviderEvent, SecretError,
    };

    struct TestEndpointPolicy(String, bool);

    impl AiProviderEndpointPolicy for TestEndpointPolicy {
        fn authorize_endpoint(
            &self,
            provider_kind: AiProviderKindInput,
            normalized_url: &str,
        ) -> bool {
            provider_kind == AiProviderKindInput::OpenAiCompatible
                && self.1
                && normalized_url == self.0
        }
    }

    struct TestSecrets(SecretRef);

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

    fn request() -> ModelRequest {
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

    fn context(request: &ModelRequest, destination: &str) -> ProviderRequestContext {
        context_with_tool_results(request, destination, 0)
    }

    fn context_with_tool_results(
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

    async fn mock_server() -> (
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

    #[tokio::test]
    async fn exact_profile_destination_and_retention_are_bound_before_transport() {
        let (endpoint, request_rx, server) = mock_server().await;
        let reference = SecretRef::parse("compatible/test").expect("reference should parse");
        let mut config = OpenAiCompatibleProviderConfig::new(
            "compatible-profile",
            endpoint.clone(),
            reference.clone(),
            "deployment-reviewed",
        );
        config.capabilities.provider_retained_continuation = true;
        let provider = OpenAiCompatibleProvider::new(
            config,
            Arc::new(TestEndpointPolicy(endpoint.clone(), true)),
            Arc::new(TestSecrets(reference)),
        )
        .expect("compatible provider should build");
        let model_request = request();
        let events = provider
            .stream(
                model_request.clone().into(),
                context(&model_request, &endpoint),
            )
            .await
            .expect("compatible stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("compatible stream should normalize");
        assert!(matches!(
            events.as_slice(),
            [
                ProviderEvent::ResponseStarted { .. },
                ProviderEvent::TextDelta { .. },
                ProviderEvent::Usage { .. },
                ProviderEvent::ResponseCompleted { .. }
            ]
        ));
        let raw = String::from_utf8(request_rx.await.expect("request should be captured"))
            .expect("request should be UTF-8");
        assert!(
            raw.to_ascii_lowercase()
                .contains("authorization: bearer synthetic-compatible-key")
        );
        assert!(raw.contains("\"store\":true"));
        server.await.expect("mock server should finish");

        let reference = SecretRef::parse("compatible/test").expect("reference should parse");
        let denied_endpoint = "http://127.0.0.1:1/v1/responses".to_owned();
        let provider = OpenAiCompatibleProvider::new(
            OpenAiCompatibleProviderConfig::new(
                "compatible-profile",
                denied_endpoint.clone(),
                reference.clone(),
                "deployment-reviewed",
            ),
            Arc::new(TestEndpointPolicy(denied_endpoint.clone(), true)),
            Arc::new(TestSecrets(reference)),
        )
        .expect("compatible provider should build");
        let model_request = request();
        assert!(matches!(
            provider
                .stream(
                    model_request.clone().into(),
                    context(&model_request, "http://swapped.invalid/v1/responses")
                )
                .await,
            Err(ProviderError::EgressDenied)
        ));
    }

    async fn sse_server(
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

    fn request_json(raw: Vec<u8>) -> serde_json::Value {
        let raw = String::from_utf8(raw).expect("request should be UTF-8");
        let (_, body) = raw
            .split_once("\r\n\r\n")
            .expect("request should have a body");
        serde_json::from_str(body).expect("request body should be JSON")
    }

    fn stateless_provider(endpoint: &str) -> OpenAiCompatibleProvider {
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

    fn read_tool() -> crate::ModelToolDefinition {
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

    #[tokio::test]
    async fn stateless_tool_continuation_replays_without_provider_retention() {
        // Turn 1: the model calls one tool; no response reference is surfaced.
        let (endpoint, request_rx, server) = sse_server(concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-1\",\"model\":\"compatible-test\"}}\n\n",
            "data: {\"type\":\"response.output_item.added\",\"output_index\":0,\"item\":{\"type\":\"function_call\",\"id\":\"fc-1\",\"call_id\":\"call-1\",\"name\":\"records_read\",\"arguments\":\"\"}}\n\n",
            "data: {\"type\":\"response.function_call_arguments.delta\",\"item_id\":\"fc-1\",\"delta\":\"{\\\"id\\\":\\\"7\\\"}\"}\n\n",
            "data: {\"type\":\"response.function_call_arguments.done\",\"item_id\":\"fc-1\",\"arguments\":\"{\\\"id\\\":\\\"7\\\"}\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-1\",\"model\":\"compatible-test\",\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}\n\n"
        ))
        .await;
        let provider = stateless_provider(&endpoint);
        assert!(provider.capabilities().stateless_continuation);
        assert!(!provider.capabilities().provider_retained_continuation);
        let mut first = request();
        first.continuation_mode = ModelContinuationMode::StatelessReplay;
        first.tools = vec![read_tool()];
        let events = provider
            .stream(first.clone().into(), context(&first, &endpoint))
            .await
            .expect("stateless stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("stateless stream should normalize");
        assert!(matches!(
            events.first(),
            Some(ProviderEvent::ResponseStarted { response_id: None })
        ));
        assert!(matches!(
            events.last(),
            Some(ProviderEvent::ResponseCompleted { response_id: None })
        ));
        assert!(events.iter().any(|event| matches!(
            event,
            ProviderEvent::ToolCallCompleted { call_id, .. } if call_id == "call-1"
        )));
        let body = request_json(request_rx.await.expect("request should be captured"));
        assert_eq!(body["store"], false);
        assert!(body.get("previous_response_id").is_none());
        server.await.expect("mock server should finish");

        // Turn 2: the bounded conversation and the tool result are replayed.
        let (endpoint2, request_rx, server) = sse_server(concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-2\",\"model\":\"compatible-test\"}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"done\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-2\",\"model\":\"compatible-test\",\"status\":\"completed\",\"usage\":{\"input_tokens\":9,\"output_tokens\":1}}}\n\n"
        ))
        .await;
        let provider = stateless_provider(&endpoint2);
        let mut second = request();
        second.instructions = Vec::new();
        second.continuation_mode = ModelContinuationMode::StatelessReplay;
        second.tools = vec![read_tool()];
        second.continuation = Some(crate::ModelContinuation::StatelessConversation {
            instructions: vec!["Return a synthetic greeting.".to_owned()],
            messages: vec![
                crate::ModelConversationMessage::User {
                    content: vec![ModelInputBlock::Text {
                        text: "hello".to_owned(),
                    }],
                },
                crate::ModelConversationMessage::Assistant {
                    content: String::new(),
                    tool_calls: vec![crate::ModelConversationToolCall {
                        call_id: "call-1".to_owned(),
                        tool_id: "records.read".to_owned(),
                        provider_name: "records_read".to_owned(),
                        tool_fingerprint: "reviewed-fingerprint".to_owned(),
                        arguments: serde_json::json!({"id": "7"}),
                    }],
                },
            ],
        });
        second.input = vec![ModelInputBlock::ToolResult {
            call_id: "call-1".to_owned(),
            tool_id: "records.read".to_owned(),
            output: serde_json::json!({"record": 7}),
        }];
        let events = provider
            .stream(
                second.clone().into(),
                context_with_tool_results(&second, &endpoint2, 1),
            )
            .await
            .expect("stateless continuation should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("stateless continuation should normalize");
        assert!(events.iter().all(|event| !matches!(
            event,
            ProviderEvent::ResponseStarted {
                response_id: Some(_)
            } | ProviderEvent::ResponseCompleted {
                response_id: Some(_)
            }
        )));
        let body = request_json(request_rx.await.expect("request should be captured"));
        assert_eq!(body["store"], false);
        assert!(body.get("previous_response_id").is_none());
        assert_eq!(body["instructions"], "Return a synthetic greeting.");
        assert_eq!(
            body["input"],
            serde_json::json!([
                {"role": "user", "content": [{"type": "input_text", "text": "hello"}]},
                {"type": "function_call", "call_id": "call-1", "name": "records_read", "arguments": "{\"id\":\"7\"}"},
                {"type": "function_call_output", "call_id": "call-1", "output": "{\"record\":7}"}
            ])
        );
        server.await.expect("mock server should finish");
    }

    #[tokio::test]
    async fn stateless_replay_is_refused_with_provider_retention() {
        let reference = SecretRef::parse("compatible/test").expect("reference should parse");
        let endpoint = "http://127.0.0.1:1/v1/responses".to_owned();
        let mut config = OpenAiCompatibleProviderConfig::new(
            "compatible-profile",
            endpoint.clone(),
            reference.clone(),
            "deployment-reviewed",
        );
        config.capabilities.custom_tools = true;
        config.capabilities.provider_retained_continuation = true;
        let provider = OpenAiCompatibleProvider::new(
            config,
            Arc::new(TestEndpointPolicy(endpoint.clone(), true)),
            Arc::new(TestSecrets(reference)),
        )
        .expect("compatible provider should build");
        assert!(!provider.capabilities().stateless_continuation);
        let mut stateless = request();
        stateless.continuation_mode = ModelContinuationMode::StatelessReplay;
        assert!(matches!(
            provider
                .stream(stateless.clone().into(), context(&stateless, &endpoint))
                .await,
            Err(ProviderError::Unsupported)
        ));

        // A profile without custom tools does not declare stateless replay.
        let reference = SecretRef::parse("compatible/test").expect("reference should parse");
        let text_only = OpenAiCompatibleProvider::new(
            OpenAiCompatibleProviderConfig::new(
                "compatible-profile",
                endpoint.clone(),
                reference.clone(),
                "deployment-reviewed",
            ),
            Arc::new(TestEndpointPolicy(endpoint.clone(), true)),
            Arc::new(TestSecrets(reference)),
        )
        .expect("text-only provider should build");
        assert!(!text_only.capabilities().stateless_continuation);
        assert!(matches!(
            text_only
                .stream(stateless.clone().into(), context(&stateless, &endpoint))
                .await,
            Err(ProviderError::Unsupported)
        ));
    }

    #[test]
    fn endpoint_and_capability_profiles_fail_closed() {
        let reference = SecretRef::parse("compatible/test").expect("reference should parse");
        let endpoint = "https://compatible.example/v1/responses".to_owned();
        let config = OpenAiCompatibleProviderConfig::new(
            "compatible-profile",
            endpoint.clone(),
            reference.clone(),
            "deployment-reviewed",
        );
        assert!(matches!(
            OpenAiCompatibleProvider::new(
                config,
                Arc::new(TestEndpointPolicy(endpoint.clone(), false)),
                Arc::new(TestSecrets(reference.clone()))
            ),
            Err(ProviderError::InvalidConfiguration(_))
        ));

        let mut invalid = OpenAiCompatibleProviderConfig::new(
            "compatible-profile",
            endpoint.clone(),
            reference.clone(),
            "deployment-reviewed",
        );
        invalid.capabilities.parallel_tool_calls = true;
        assert!(matches!(
            OpenAiCompatibleProvider::new(
                invalid,
                Arc::new(TestEndpointPolicy(endpoint, true)),
                Arc::new(TestSecrets(reference))
            ),
            Err(ProviderError::InvalidConfiguration(_))
        ));

        let profile = AiProviderProfileView {
            id: uuid::Uuid::new_v4(),
            scope_kind: "project".to_owned(),
            scope_id: "compatible-test".to_owned(),
            tenant_id: None,
            provider_kind: AiProviderKindInput::OpenAiCompatible.as_str().to_owned(),
            display_name: "Compatible test".to_owned(),
            base_url: Some("https://compatible.example/v1/responses".to_owned()),
            openai_compatible: Some(AiOpenAiCompatibleProfileView {
                retention: "deployment-reviewed".to_owned(),
                custom_tools: true,
                parallel_tool_calls: false,
                structured_output: true,
                provider_retained_continuation: false,
            }),
            credential_configured: true,
            enabled: true,
            row_version: 1,
            updated_at: 1,
        };
        let from_profile = OpenAiCompatibleProviderConfig::from_profile(
            &profile,
            SecretRef::parse("compatible/profile").expect("reference should parse"),
        )
        .expect("reviewed enabled profile should construct configuration");
        assert_eq!(from_profile.profile_id, profile.id.to_string());
        assert!(from_profile.capabilities.custom_tools);
        assert!(from_profile.capabilities.structured_output);

        let mut disabled = profile;
        disabled.enabled = false;
        assert!(matches!(
            OpenAiCompatibleProviderConfig::from_profile(
                &disabled,
                SecretRef::parse("compatible/profile").expect("reference should parse")
            ),
            Err(ProviderError::InvalidConfiguration(_))
        ));
    }

    struct PlaintextEndpointPolicy(String);

    impl AiProviderEndpointPolicy for PlaintextEndpointPolicy {
        fn authorize_endpoint(
            &self,
            provider_kind: AiProviderKindInput,
            normalized_url: &str,
        ) -> bool {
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

    struct ToggleDnsResolver {
        calls: tokio::sync::Mutex<Vec<String>>,
        target: std::net::SocketAddr,
        allow: std::sync::atomic::AtomicBool,
    }

    impl ToggleDnsResolver {
        fn new(target: std::net::SocketAddr, allow: bool) -> Self {
            Self {
                calls: tokio::sync::Mutex::new(Vec::new()),
                target,
                allow: std::sync::atomic::AtomicBool::new(allow),
            }
        }
    }

    #[async_trait]
    impl AiProviderDnsResolver for ToggleDnsResolver {
        async fn resolve_host(
            &self,
            host: &str,
        ) -> Result<Vec<std::net::SocketAddr>, ProviderError> {
            self.calls.lock().await.push(host.to_owned());
            if self.allow.load(std::sync::atomic::Ordering::SeqCst) {
                Ok(vec![self.target])
            } else {
                Err(ProviderError::EgressDenied)
            }
        }
    }

    #[tokio::test]
    async fn dns_resolver_pins_host_reuses_validated_connection_refuses_rebind_and_blocks_redirects()
     {
        use std::sync::atomic::{AtomicUsize, Ordering};

        // 1. Keep-alive server handles two requests on one TCP connection, then closes.
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let address = listener.local_addr().expect("listener address");
        let accepts = Arc::new(AtomicUsize::new(0));
        let accepts_server = Arc::clone(&accepts);
        let sse_body = concat!(
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-dns\",\"model\":\"compatible-test\"}}\n\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"pinned\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-dns\",\"model\":\"compatible-test\",\"status\":\"completed\",\"usage\":{\"input_tokens\":2,\"output_tokens\":1}}}\n\n"
        );
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("client connects");
            accepts_server.fetch_add(1, Ordering::SeqCst);
            let mut buffer = vec![0_u8; 64 * 1024];
            for index in 0..2 {
                let mut received = Vec::new();
                loop {
                    let count = socket.read(&mut buffer).await.expect("request reads");
                    if count == 0 {
                        return;
                    }
                    received.extend_from_slice(&buffer[..count]);
                    let text = String::from_utf8_lossy(&received);
                    if let Some(split) = text.find("\r\n\r\n") {
                        let content_length = text[..split]
                            .lines()
                            .find_map(|line| {
                                line.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                            })
                            .unwrap_or(0);
                        if received.len() >= split + 4 + content_length {
                            break;
                        }
                    }
                }
                let connection_header = if index == 0 { "keep-alive" } else { "close" };
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: {connection_header}\r\n\r\n{sse_body}",
                    sse_body.len()
                );
                socket
                    .write_all(response.as_bytes())
                    .await
                    .expect("response writes");
            }
        });

        let endpoint = format!(
            "http://model-gateway.invalid:{}/v1/responses",
            address.port()
        );
        let reference = SecretRef::parse("compatible/dns-test").expect("reference should parse");
        let resolver = Arc::new(ToggleDnsResolver::new(address, true));
        let provider = OpenAiCompatibleProvider::new(
            OpenAiCompatibleProviderConfig::new(
                "compatible-profile",
                endpoint.clone(),
                reference.clone(),
                "deployment-reviewed",
            ),
            Arc::new(PlaintextEndpointPolicy(endpoint.clone())),
            Arc::new(TestSecrets(reference.clone())),
        )
        .expect("compatible provider should build")
        .with_dns_resolver(Arc::clone(&resolver) as Arc<dyn AiProviderDnsResolver>)
        .expect("dns resolver should attach");

        let model_request = request();
        for _ in 0..2 {
            let events = provider
                .stream(
                    model_request.clone().into(),
                    context(&model_request, &endpoint),
                )
                .await
                .expect("pinned compatible stream should start")
                .try_collect::<Vec<_>>()
                .await
                .expect("pinned compatible stream should normalize");
            assert!(events.iter().any(|event| matches!(
                event,
                ProviderEvent::TextDelta { text } if text == "pinned"
            )));
        }
        server.await.expect("server completes");
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            1,
            "two sequential requests must reuse the single host-validated TCP connection"
        );
        assert_eq!(*resolver.calls.lock().await, vec!["model-gateway.invalid"]);

        // 2. After connection close, simulated DNS rebind refusal prevents any new TCP connect.
        let rebound_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("rebound listener binds");
        resolver.allow.store(false, Ordering::SeqCst);
        let refused = provider
            .stream(
                model_request.clone().into(),
                context(&model_request, &endpoint),
            )
            .await;
        assert!(matches!(refused, Err(ProviderError::EgressDenied)));
        assert_eq!(
            resolver.calls.lock().await.len(),
            2,
            "fresh connection after close must re-invoke the host resolver"
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(50), rebound_listener.accept())
                .await
                .is_err(),
            "refused address must prevent any outbound connection"
        );

        // 3. Redirects remain disabled: a 302 to another listener is never followed.
        let redirect_target = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("redirect target binds");
        let target_addr = redirect_target.local_addr().expect("target addr");
        let redirect_origin = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("redirect origin binds");
        let origin_addr = redirect_origin.local_addr().expect("origin addr");
        let redirect_server = tokio::spawn(async move {
            let (mut socket, _) = redirect_origin.accept().await.expect("client connects");
            let mut buffer = [0_u8; 4096];
            let _ = socket.read(&mut buffer).await;
            let reply = format!(
                "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{}/v1/responses\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                target_addr.port()
            );
            socket
                .write_all(reply.as_bytes())
                .await
                .expect("redirect writes");
        });
        let redirect_endpoint = format!(
            "http://redirect-origin.invalid:{}/v1/responses",
            origin_addr.port()
        );
        let redirect_resolver = Arc::new(ToggleDnsResolver::new(origin_addr, true));
        let redirect_provider = OpenAiCompatibleProvider::new(
            OpenAiCompatibleProviderConfig::new(
                "compatible-profile",
                redirect_endpoint.clone(),
                reference.clone(),
                "deployment-reviewed",
            ),
            Arc::new(PlaintextEndpointPolicy(redirect_endpoint.clone())),
            Arc::new(TestSecrets(reference.clone())),
        )
        .expect("redirect provider should build")
        .with_dns_resolver(Arc::clone(&redirect_resolver) as Arc<dyn AiProviderDnsResolver>)
        .expect("dns resolver should attach");
        let redirect_result = redirect_provider
            .stream(
                model_request.clone().into(),
                context(&model_request, &redirect_endpoint),
            )
            .await;
        redirect_server.await.expect("redirect server completes");
        assert!(matches!(redirect_result, Err(ProviderError::Rejected)));
        assert!(
            tokio::time::timeout(Duration::from_millis(50), redirect_target.accept())
                .await
                .is_err(),
            "redirect target must never receive a connection"
        );

        // 4. IP-literal endpoint is also validated through the host resolver before connect.
        let literal_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("literal listener binds");
        let literal_addr = literal_listener.local_addr().expect("literal addr");
        let literal_endpoint = format!("http://{literal_addr}/v1/responses");
        let literal_refuser = Arc::new(ToggleDnsResolver::new(literal_addr, false));
        let literal_provider = OpenAiCompatibleProvider::new(
            OpenAiCompatibleProviderConfig::new(
                "compatible-profile",
                literal_endpoint.clone(),
                reference.clone(),
                "deployment-reviewed",
            ),
            Arc::new(TestEndpointPolicy(literal_endpoint.clone(), true)),
            Arc::new(TestSecrets(reference)),
        )
        .expect("literal provider should build")
        .with_dns_resolver(Arc::clone(&literal_refuser) as Arc<dyn AiProviderDnsResolver>)
        .expect("dns resolver should attach");
        let literal_result = literal_provider
            .stream(
                model_request.clone().into(),
                context(&model_request, &literal_endpoint),
            )
            .await;
        assert!(matches!(literal_result, Err(ProviderError::EgressDenied)));
        assert_eq!(*literal_refuser.calls.lock().await, vec!["127.0.0.1"]);
        assert!(
            tokio::time::timeout(Duration::from_millis(50), literal_listener.accept())
                .await
                .is_err(),
            "refused IP-literal endpoint must never open a socket"
        );
    }

    #[test]
    fn with_dns_resolver_and_with_environment_proxy_preserve_each_other_in_both_orders() {
        let endpoint = "https://compatible.example/v1/responses".to_owned();
        let reference = SecretRef::parse("compatible/order-test").expect("reference should parse");
        let resolver: Arc<dyn AiProviderDnsResolver> = Arc::new(ToggleDnsResolver::new(
            std::net::SocketAddr::from(([127, 0, 0, 1], 443)),
            false,
        ));

        let resolver_then_proxy = OpenAiCompatibleProvider::new(
            OpenAiCompatibleProviderConfig::new(
                "compatible-profile",
                endpoint.clone(),
                reference.clone(),
                "deployment-reviewed",
            ),
            Arc::new(TestEndpointPolicy(endpoint.clone(), true)),
            Arc::new(TestSecrets(reference.clone())),
        )
        .expect("provider builds")
        .with_dns_resolver(Arc::clone(&resolver))
        .expect("resolver attaches")
        .with_environment_proxy()
        .expect("proxy attaches");
        assert!(resolver_then_proxy.inner.has_dns_resolver_for_test());
        assert!(resolver_then_proxy.inner.uses_environment_proxy_for_test());

        let proxy_then_resolver = OpenAiCompatibleProvider::new(
            OpenAiCompatibleProviderConfig::new(
                "compatible-profile",
                endpoint.clone(),
                reference.clone(),
                "deployment-reviewed",
            ),
            Arc::new(TestEndpointPolicy(endpoint, true)),
            Arc::new(TestSecrets(reference)),
        )
        .expect("provider builds")
        .with_environment_proxy()
        .expect("proxy attaches")
        .with_dns_resolver(resolver)
        .expect("resolver attaches");
        assert!(proxy_then_resolver.inner.has_dns_resolver_for_test());
        assert!(proxy_then_resolver.inner.uses_environment_proxy_for_test());
    }

    #[test]
    fn resolved_entity_reference_delivery_is_off_by_default_and_opts_in() {
        let endpoint = "https://compatible.example/v1/responses".to_owned();
        let reference = SecretRef::parse("compatible/ref-default").expect("reference should parse");
        let default_provider = OpenAiCompatibleProvider::new(
            OpenAiCompatibleProviderConfig::new(
                "compatible-profile",
                endpoint.clone(),
                reference.clone(),
                "deployment-reviewed",
            ),
            Arc::new(TestEndpointPolicy(endpoint, true)),
            Arc::new(TestSecrets(reference)),
        )
        .expect("provider builds");
        assert_eq!(default_provider.resolved_entity_reference_delivery(), None);

        let opted_in = default_provider
            .with_resolved_entity_reference_delivery(Duration::from_secs(25))
            .expect("opt-in delivery age should validate");
        assert_eq!(
            opted_in.resolved_entity_reference_delivery(),
            Some(Duration::from_secs(25))
        );
    }
}
