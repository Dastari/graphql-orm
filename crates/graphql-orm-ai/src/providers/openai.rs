//! Native OpenAI Responses API adapter.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine;
use futures::StreamExt;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};
use serde_json::{Value, json};

use super::sse::SseDecoder;

#[cfg(feature = "provider-openai-core")]
use crate::{
    AiError, AiProviderFileDeletionRequest, AiProviderFileDeletionService,
    ProviderBackgroundBinding, ProviderBackgroundObservation, ProviderBackgroundRetrievalBinding,
    ProviderBackgroundRetrievalContext, ProviderBackgroundStatus, ProviderBackgroundSubmission,
    ProviderBackgroundUsage,
};
use crate::{
    AiProvider, AiProviderAttachmentRequest, AiProviderDnsResolver, AiSecretStore,
    ModelBuiltinTool, ModelContinuation, ModelInputBlock, ModelReasoningEffortProfile,
    ModelReasoningSummaryRequest, ModelRequest, ModelWebSearchDomainPolicy,
    OpenAiStrictToolProjection, ProviderCapabilities, ProviderCitation, ProviderError,
    ProviderEvent, ProviderEventStream, ProviderKind, ProviderRequestContext, SecretRef,
};

#[cfg(feature = "provider-openai-core")]
const OPENAI_RESPONSES_ENDPOINT: &str = "https://api.openai.com/v1/responses";
#[cfg(feature = "provider-openai-core")]
const OPENAI_FILES_ENDPOINT: &str = "https://api.openai.com/v1/files";
#[cfg(feature = "provider-xai-core")]
const XAI_RESPONSES_ENDPOINT: &str = "https://api.x.ai/v1/responses";
const MAXIMUM_SSE_EVENT_BYTES: usize = 2 * 1024 * 1024;
const MAXIMUM_RESPONSES_STREAM_EVENTS: usize = 65_536;
const MAXIMUM_RESPONSES_TOOL_CALLS: usize = 64;
const MAXIMUM_RESPONSES_VISIBLE_BYTES: usize = 64 * 1024 * 1024;
const MAXIMUM_RESPONSES_TOOL_ARGUMENT_BYTES: usize = 16 * 1024 * 1024;
#[cfg(feature = "provider-openai-core")]
const MAXIMUM_BACKGROUND_ACKNOWLEDGEMENT_BYTES: usize = 1024 * 1024;
#[cfg(feature = "provider-openai-core")]
const MAXIMUM_FILE_DELETE_RESPONSE_BYTES: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResponsesFlavor {
    OpenAi,
    XAi,
    Compatible,
}

#[cfg(feature = "provider-openai-compatible-core")]
#[derive(Clone, Debug)]
pub(super) struct CompatibleRouteBinding {
    pub(super) profile_id: String,
    pub(super) destination: String,
    pub(super) retention: String,
}

/// Native OpenAI adapter configuration. Credential plaintext is never stored
/// in this structure.
#[derive(Clone, Debug)]
pub struct OpenAiProviderConfig {
    /// Secret-store reference resolved immediately before each request.
    pub credential: SecretRef,
    /// Optional OpenAI organization header.
    pub organization: Option<String>,
    /// Optional OpenAI project header.
    pub project: Option<String>,
    /// Overall HTTP request/stream timeout.
    pub timeout: Duration,
    /// Whether OpenAI may retain the response object. Defaults to false so the
    /// local session remains canonical.
    pub store_responses: bool,
    /// Exact reviewed models permitted to use native `tool_search` deferred
    /// loading. Empty disables native tool search.
    pub native_tool_search_models: BTreeSet<String>,
    /// Exact reviewed model-specific reasoning-effort profiles.
    ///
    /// Empty preserves existing provider-default behavior and rejects every
    /// explicit effort selection.
    pub reasoning_effort_profiles: Vec<ModelReasoningEffortProfile>,
}

impl OpenAiProviderConfig {
    /// Creates secure defaults for the native Responses endpoint.
    #[cfg(feature = "provider-openai-core")]
    pub fn new(credential: SecretRef) -> Self {
        Self {
            credential,
            organization: None,
            project: None,
            timeout: Duration::from_secs(120),
            store_responses: false,
            native_tool_search_models: BTreeSet::new(),
            reasoning_effort_profiles: Vec::new(),
        }
    }

    /// Installs exact reviewed model-specific reasoning-effort profiles.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for duplicate exact
    /// model declarations. Individual profiles are already validated by
    /// [`ModelReasoningEffortProfile::new`].
    #[cfg(feature = "provider-openai-core")]
    pub fn with_reasoning_effort_profiles(
        mut self,
        profiles: Vec<ModelReasoningEffortProfile>,
    ) -> Result<Self, ProviderError> {
        ProviderCapabilities {
            reasoning_effort_profiles: profiles.clone(),
            ..ProviderCapabilities::default()
        }
        .validate()?;
        self.reasoning_effort_profiles = profiles;
        Ok(self)
    }

    /// Enables native deferred tool search only for exact reviewed model IDs.
    ///
    /// # Errors
    ///
    /// Rejects an empty, oversized, duplicate, or control-bearing model set.
    #[cfg(feature = "provider-openai-core")]
    pub fn with_native_tool_search_models(
        mut self,
        models: impl IntoIterator<Item = String>,
    ) -> Result<Self, ProviderError> {
        let models = models.into_iter().collect::<Vec<_>>();
        let unique = models.iter().cloned().collect::<BTreeSet<_>>();
        if models.is_empty()
            || models.len() != unique.len()
            || models.len() > 64
            || models.iter().any(|model| {
                model.trim().is_empty() || model.len() > 200 || model.chars().any(char::is_control)
            })
        {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI native tool-search models are invalid".to_owned(),
            ));
        }
        self.native_tool_search_models = unique;
        Ok(self)
    }
}

/// Native OpenAI Responses API provider.
pub struct OpenAiProvider {
    config: OpenAiProviderConfig,
    secrets: Arc<dyn AiSecretStore>,
    client: reqwest::Client,
    endpoint: String,
    flavor: ResponsesFlavor,
    provider_kind: ProviderKind,
    require_xai_zero_data_retention: bool,
    capabilities: ProviderCapabilities,
    #[cfg(feature = "provider-openai-compatible-core")]
    compatible_binding: Option<CompatibleRouteBinding>,
    #[cfg(feature = "provider-openai-compatible-core")]
    endpoint_guard: Option<super::endpoint::ProviderEndpointGuard>,
    resolved_entity_reference_delivery: Option<Duration>,
    proxy: super::http::ProviderProxy,
    dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
}

/// Native OpenAI exact-reference file deletion boundary.
///
/// This adapter implements only the host maintenance capability selected by
/// [`crate::AiAttachmentCleanupService`]. It cannot list, upload, search, or
/// retrieve file content. Each call resolves credentials just in time, sends
/// an exact fixed-endpoint delete, validates the exact deletion response, and
/// then requires authoritative retrieval to report the same file as absent.
#[cfg(feature = "provider-openai-core")]
pub struct OpenAiFileDeletionService {
    provider_profile_id: String,
    config: OpenAiProviderConfig,
    secrets: Arc<dyn AiSecretStore>,
    client: reqwest::Client,
    files_endpoint: String,
    proxy: super::http::ProviderProxy,
    dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
}

#[cfg(feature = "provider-openai-core")]
impl std::fmt::Debug for OpenAiFileDeletionService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenAiFileDeletionService")
            .field("provider_profile_id", &"[REDACTED]")
            .field("credential", &"[REDACTED]")
            .field(
                "organization_configured",
                &self.config.organization.is_some(),
            )
            .field("project_configured", &self.config.project.is_some())
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "provider-openai-core")]
impl OpenAiFileDeletionService {
    /// Builds a deletion service fixed to OpenAI's official Files endpoint
    /// with redirects disabled.
    ///
    /// The `store_responses` setting is irrelevant to file maintenance; the
    /// remaining credential, organization/project, and timeout settings are
    /// shared with [`OpenAiProvider`].
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an invalid logical
    /// profile, safe header metadata, timeout, or HTTP client construction.
    pub fn new(
        provider_profile_id: impl Into<String>,
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
    ) -> Result<Self, ProviderError> {
        Self::build(
            provider_profile_id.into(),
            config,
            secrets,
            OPENAI_FILES_ENDPOINT.to_owned(),
        )
    }

    fn build(
        provider_profile_id: String,
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        files_endpoint: String,
    ) -> Result<Self, ProviderError> {
        validate_optional_header(config.organization.as_deref())?;
        validate_optional_header(config.project.as_deref())?;
        if provider_profile_id.trim().is_empty()
            || provider_profile_id.len() > 200
            || provider_profile_id.chars().any(char::is_control)
            || config.timeout.is_zero()
            || config.timeout > Duration::from_secs(600)
        {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI file-deletion profile or timeout is invalid".to_owned(),
            ));
        }
        let proxy = super::http::ProviderProxy::Disabled;
        let client = openai_client(config.timeout, &files_endpoint, proxy, None)?;
        Ok(Self {
            provider_profile_id,
            config,
            secrets,
            client,
            files_endpoint,
            proxy,
            dns_resolver: None,
        })
    }

    /// Lets this service's client use the process proxy environment
    /// (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`).
    ///
    /// By default provider clients ignore it. When a proxy applies alongside
    /// [`Self::with_dns_resolver`], the resolver checks only the proxy
    /// hostname (and is not consulted at all if the proxy address is an IP
    /// literal), while the proxy resolves the target host.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when the HTTP client
    /// cannot be rebuilt.
    pub fn with_environment_proxy(mut self) -> Result<Self, ProviderError> {
        self.proxy = super::http::ProviderProxy::Environment;
        self.client = openai_client(
            self.config.timeout,
            &self.files_endpoint,
            self.proxy,
            self.dns_resolver.clone(),
        )?;
        Ok(self)
    }

    /// Installs a host-owned DNS resolver and outbound socket-address policy
    /// for this service's HTTP client.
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
        self.dns_resolver = Some(resolver);
        self.client = openai_client(
            self.config.timeout,
            &self.files_endpoint,
            self.proxy,
            self.dns_resolver.clone(),
        )?;
        Ok(self)
    }

    #[cfg(all(test, feature = "provider-openai-core"))]
    pub(crate) fn for_loopback_test(
        provider_profile_id: impl Into<String>,
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        files_endpoint: String,
    ) -> Result<Self, ProviderError> {
        if !files_endpoint.starts_with("http://127.0.0.1:")
            || !files_endpoint.ends_with("/v1/files")
        {
            return Err(ProviderError::InvalidConfiguration(
                "test Files endpoint must use IPv4 loopback".to_owned(),
            ));
        }
        Self::build(provider_profile_id.into(), config, secrets, files_endpoint)
    }

    fn request_headers(&self) -> Result<HeaderMap, AiError> {
        let mut headers = HeaderMap::new();
        insert_optional_header(
            &mut headers,
            HeaderName::from_static("openai-organization"),
            self.config.organization.as_deref(),
        )
        .map_err(|_| AiError::ProviderFailed)?;
        insert_optional_header(
            &mut headers,
            HeaderName::from_static("openai-project"),
            self.config.project.as_deref(),
        )
        .map_err(|_| AiError::ProviderFailed)?;
        Ok(headers)
    }

    async fn send(
        &self,
        method: reqwest::Method,
        endpoint: &str,
    ) -> Result<reqwest::Response, AiError> {
        super::http::validate_literal_endpoint_str(
            self.dns_resolver.as_ref(),
            endpoint,
            self.config.timeout,
        )
        .await
        .map_err(|_| AiError::ProviderFailed)?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| AiError::ProviderFailed)?;
        let authorization = super::http::sensitive_bearer_secret(&secret)
            .map_err(|error| AiError::InvalidConfiguration(error.to_string()))?;
        self.client
            .request(method, endpoint)
            .headers(self.request_headers()?)
            .header(AUTHORIZATION, authorization)
            .send()
            .await
            .map_err(|_| AiError::ProviderFailed)
    }
}

/// What one stored-response deletion attempt established.
#[cfg(feature = "provider-openai-core")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenAiStoredResponseDeletion {
    /// OpenAI acknowledged deleting this exact response and a following
    /// retrieval with the same credential returned not-found.
    DeletedAndConfirmedAbsent,
    /// The delete request returned not-found.
    ///
    /// This is not proof of absence. A credential that moved to another
    /// project, or one scoped to a different project than the one that stored
    /// the response, also receives not-found while the response still exists.
    /// Record the attempt and keep the identifier for operator follow-up.
    NotFoundUnconfirmed,
}

/// Exact deletion adapter for responses stored by `store_responses = true`.
///
/// The crate records every response OpenAI retains for a run in its
/// stored-response ledger and deletes it after the session is deleted:
/// install this adapter, bound to the logical profile that stored the
/// responses with [`Self::with_provider_profile_id`], through
/// `OrmAiSessionRetentionService::with_stored_response_deletion_service`, and
/// schedule `OrmAiSessionRetentionService::delete_stored_provider_responses`.
/// [`Self::delete_and_confirm_absent`] remains available for one exact
/// identifier a host selects itself.
#[cfg(feature = "provider-openai-core")]
pub struct OpenAiStoredResponseDeletionService {
    transport: OpenAiFileDeletionService,
    provider_profile_id: Option<String>,
}

#[cfg(feature = "provider-openai-core")]
impl std::fmt::Debug for OpenAiStoredResponseDeletionService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenAiStoredResponseDeletionService")
            .field("credential", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

#[cfg(feature = "provider-openai-core")]
impl OpenAiStoredResponseDeletionService {
    /// Builds a deletion service fixed to OpenAI's official Responses
    /// endpoint with redirects disabled.
    ///
    /// Use the credential, organization and project of the provider that
    /// stored the responses; `store_responses` is ignored.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for invalid safe header
    /// metadata, timeout, or HTTP client construction.
    pub fn new(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
    ) -> Result<Self, ProviderError> {
        Self::build(config, secrets, OPENAI_RESPONSES_ENDPOINT.to_owned())
    }

    fn build(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        responses_endpoint: String,
    ) -> Result<Self, ProviderError> {
        Ok(Self {
            transport: OpenAiFileDeletionService::build(
                "stored-responses".to_owned(),
                config,
                secrets,
                responses_endpoint,
            )?,
            provider_profile_id: None,
        })
    }

    /// Binds this adapter to the logical provider profile whose credential
    /// stored the responses.
    ///
    /// The stored-response ledger hands it only responses recorded for that
    /// exact profile; a request for any other profile is refused without a
    /// network call. Use the same credential, organization and project as
    /// that profile.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for an empty profile, one
    /// longer than 512 bytes, or one with control characters.
    pub fn with_provider_profile_id(
        mut self,
        provider_profile_id: impl Into<String>,
    ) -> Result<Self, ProviderError> {
        let provider_profile_id = provider_profile_id.into();
        if provider_profile_id.trim().is_empty()
            || provider_profile_id.len() > 512
            || provider_profile_id.chars().any(char::is_control)
        {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI stored-response profile is invalid".to_owned(),
            ));
        }
        self.provider_profile_id = Some(provider_profile_id);
        Ok(self)
    }

    /// Lets this service's client use the process proxy environment.
    ///
    /// By default provider clients ignore it. When a proxy applies alongside
    /// [`Self::with_dns_resolver`], the resolver checks only the proxy
    /// hostname (and is not consulted at all if the proxy address is an IP
    /// literal), while the proxy resolves the target host.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when the HTTP client
    /// cannot be rebuilt.
    pub fn with_environment_proxy(mut self) -> Result<Self, ProviderError> {
        self.transport = self.transport.with_environment_proxy()?;
        Ok(self)
    }

    /// Installs a host-owned DNS resolver and outbound socket-address policy
    /// for this service's HTTP client.
    ///
    /// The HTTP connector consults `resolver` per new connection and caps idle
    /// pooled connections at 60 seconds; idle connections may still be reused
    /// after an address is revoked. When [`Self::with_environment_proxy`] is
    /// also enabled and a proxy applies, `resolver` checks only the proxy
    /// hostname (and is not consulted at all if the proxy is an IP literal),
    /// while the proxy resolves the target host.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when the HTTP client
    /// cannot be rebuilt.
    pub fn with_dns_resolver(
        mut self,
        resolver: Arc<dyn AiProviderDnsResolver>,
    ) -> Result<Self, ProviderError> {
        self.transport = self.transport.with_dns_resolver(resolver)?;
        Ok(self)
    }

    #[cfg(test)]
    pub(crate) fn for_loopback_test(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        responses_endpoint: String,
    ) -> Result<Self, ProviderError> {
        if !responses_endpoint.starts_with("http://127.0.0.1:")
            || !responses_endpoint.ends_with("/v1/responses")
        {
            return Err(ProviderError::InvalidConfiguration(
                "test Responses endpoint must use IPv4 loopback".to_owned(),
            ));
        }
        Self::build(config, secrets, responses_endpoint)
    }

    /// Deletes one stored response and confirms the result.
    ///
    /// Sends `DELETE` for the exact identifier, requires an acknowledgement
    /// naming that identifier with `deleted: true`, then requires a retrieval
    /// to return not-found. The identifier is never logged or placed in an
    /// error.
    ///
    /// # Errors
    ///
    /// Returns [`AiError::InvalidInput`] for a value that is not an OpenAI
    /// response identifier, and [`AiError::ProviderFailed`] when the request
    /// fails, the acknowledgement does not match, or the response is still
    /// retrievable afterwards. A failed attempt may be retried.
    pub async fn delete_and_confirm_absent(
        &self,
        response_id: &str,
    ) -> Result<OpenAiStoredResponseDeletion, AiError> {
        if !valid_provider_identifier(response_id, "resp_") {
            return Err(AiError::InvalidInput(
                "invalid OpenAI response identifier".to_owned(),
            ));
        }
        let endpoint = format!("{}/{response_id}", self.transport.files_endpoint);
        let deletion = self
            .transport
            .send(reqwest::Method::DELETE, &endpoint)
            .await?;
        if deletion.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(OpenAiStoredResponseDeletion::NotFoundUnconfirmed);
        }
        if !deletion.status().is_success() {
            return Err(AiError::ProviderFailed);
        }
        let acknowledgement = bounded_json(deletion).await?;
        if acknowledgement.get("id").and_then(Value::as_str) != Some(response_id)
            || acknowledgement.get("deleted").and_then(Value::as_bool) != Some(true)
        {
            return Err(AiError::ProviderFailed);
        }
        let retrieval = self.transport.send(reqwest::Method::GET, &endpoint).await?;
        if retrieval.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(OpenAiStoredResponseDeletion::DeletedAndConfirmedAbsent)
        } else {
            Err(AiError::ProviderFailed)
        }
    }
}

#[cfg(feature = "provider-openai-core")]
#[async_trait]
impl crate::AiStoredProviderResponseDeletionService for OpenAiStoredResponseDeletionService {
    async fn delete_and_confirm_absent(
        &self,
        request: &crate::AiStoredProviderResponseDeletionRequest,
    ) -> Result<(), AiError> {
        if request.provider_kind() != &ProviderKind::OpenAi
            || self.provider_profile_id.as_deref() != Some(request.provider_profile_id())
        {
            // Nothing is sent: this adapter does not own the request.
            return Err(AiError::InvalidConfiguration(
                "stored-response deletion boundary does not own this profile".to_owned(),
            ));
        }
        match Self::delete_and_confirm_absent(self, request.provider_response_id()).await? {
            OpenAiStoredResponseDeletion::DeletedAndConfirmedAbsent => Ok(()),
            OpenAiStoredResponseDeletion::NotFoundUnconfirmed => Err(AiError::ProviderFailed),
        }
    }
}

#[cfg(feature = "provider-openai-core")]
#[async_trait]
impl AiProviderFileDeletionService for OpenAiFileDeletionService {
    async fn delete_and_confirm_absent(
        &self,
        request: &AiProviderFileDeletionRequest,
    ) -> Result<(), AiError> {
        if request.provider_kind() != &ProviderKind::OpenAi
            || request.provider_profile_id() != self.provider_profile_id
            || request.artifact_kind() != "provider_file"
            || !valid_openai_file_id(request.provider_reference())
        {
            return Err(AiError::ProviderFailed);
        }
        let endpoint = format!("{}/{}", self.files_endpoint, request.provider_reference());
        let deletion = self.send(reqwest::Method::DELETE, &endpoint).await?;
        // A 404 is never proof of absence, not even after the recorded expiry:
        // a credential that now addresses another project receives the same
        // answer while the file still exists. Only an acknowledged delete
        // followed by a not-found retrieval confirms it.
        if !deletion.status().is_success() {
            return Err(AiError::ProviderFailed);
        }
        let acknowledgement = bounded_json(deletion).await?;
        if acknowledgement.get("id").and_then(Value::as_str) != Some(request.provider_reference())
            || acknowledgement.get("object").and_then(Value::as_str) != Some("file")
            || acknowledgement.get("deleted").and_then(Value::as_bool) != Some(true)
        {
            return Err(AiError::ProviderFailed);
        }

        let retrieval = self.send(reqwest::Method::GET, &endpoint).await?;
        if retrieval.status() == reqwest::StatusCode::NOT_FOUND {
            Ok(())
        } else {
            Err(AiError::ProviderFailed)
        }
    }
}

impl std::fmt::Debug for OpenAiProvider {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenAiProvider")
            .field("config", &self.config)
            .field("endpoint", &self.endpoint)
            .finish_non_exhaustive()
    }
}

impl OpenAiProvider {
    /// Builds a provider fixed to OpenAI's official HTTPS endpoint with
    /// redirects disabled.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] for invalid safe header
    /// metadata or an HTTP client construction failure.
    #[cfg(feature = "provider-openai-core")]
    pub fn new(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
    ) -> Result<Self, ProviderError> {
        Self::build(
            config,
            secrets,
            OPENAI_RESPONSES_ENDPOINT.to_owned(),
            ResponsesFlavor::OpenAi,
            false,
            None,
            #[cfg(feature = "provider-openai-compatible-core")]
            None,
        )
    }

    fn build(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        endpoint: String,
        flavor: ResponsesFlavor,
        require_xai_zero_data_retention: bool,
        compatible_capabilities: Option<ProviderCapabilities>,
        #[cfg(feature = "provider-openai-compatible-core")] compatible_binding: Option<
            CompatibleRouteBinding,
        >,
    ) -> Result<Self, ProviderError> {
        validate_optional_header(config.organization.as_deref())?;
        validate_optional_header(config.project.as_deref())?;
        if flavor == ResponsesFlavor::XAi
            && (config.organization.is_some() || config.project.is_some())
        {
            return Err(ProviderError::InvalidConfiguration(
                "xAI does not accept OpenAI organization/project headers".to_owned(),
            ));
        }
        if flavor == ResponsesFlavor::Compatible
            && (config.organization.is_some()
                || config.project.is_some()
                || compatible_capabilities.is_none())
        {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI-compatible profile is incomplete".to_owned(),
            ));
        }
        #[cfg(feature = "provider-openai-compatible-core")]
        if flavor == ResponsesFlavor::Compatible && compatible_binding.is_none() {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI-compatible route binding is incomplete".to_owned(),
            ));
        }
        if flavor == ResponsesFlavor::XAi
            && require_xai_zero_data_retention
            && config.store_responses
        {
            return Err(ProviderError::InvalidConfiguration(
                "xAI retained response continuation is unavailable when zero-data-retention verification is required"
                    .to_owned(),
            ));
        }
        if config.timeout.is_zero() || config.timeout > Duration::from_secs(600) {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI timeout must be between one millisecond and ten minutes".to_owned(),
            ));
        }
        if config.native_tool_search_models.len() > 64
            || config.native_tool_search_models.iter().any(|model| {
                model.trim().is_empty() || model.len() > 200 || model.chars().any(char::is_control)
            })
            || (flavor != ResponsesFlavor::OpenAi && !config.native_tool_search_models.is_empty())
        {
            return Err(ProviderError::InvalidConfiguration(
                "OpenAI native tool-search models are invalid".to_owned(),
            ));
        }
        let proxy = super::http::ProviderProxy::Disabled;
        let client = openai_client(config.timeout, &endpoint, proxy, None)?;
        let provider_kind = match flavor {
            ResponsesFlavor::OpenAi => ProviderKind::OpenAi,
            ResponsesFlavor::XAi => ProviderKind::Xai,
            ResponsesFlavor::Compatible => ProviderKind::OpenAiCompatible,
        };
        let capabilities = compatible_capabilities.unwrap_or_else(|| {
            let mut capabilities = ProviderCapabilities {
                capability_delivery_modes: match flavor {
                    ResponsesFlavor::OpenAi => [
                        crate::AiCapabilityDeliveryMode::EagerExact,
                        crate::AiCapabilityDeliveryMode::ClientDeferred,
                        crate::AiCapabilityDeliveryMode::FixedBroker,
                    ]
                    .into_iter()
                    .chain(
                        (!config.native_tool_search_models.is_empty())
                            .then_some(crate::AiCapabilityDeliveryMode::ProviderDeferred),
                    )
                    .collect(),
                    ResponsesFlavor::XAi | ResponsesFlavor::Compatible => [
                        crate::AiCapabilityDeliveryMode::EagerExact,
                        crate::AiCapabilityDeliveryMode::FixedBroker,
                    ]
                    .into_iter()
                    .collect(),
                },
                streaming: true,
                custom_tools: true,
                parallel_tool_calls: flavor == ResponsesFlavor::XAi,
                structured_output: true,
                provider_retained_continuation: config.store_responses,
                stateless_continuation: flavor == ResponsesFlavor::OpenAi
                    && !config.store_responses,
                reasoning_effort_profiles: if flavor == ResponsesFlavor::OpenAi {
                    config.reasoning_effort_profiles.clone()
                } else {
                    Vec::new()
                },
                ..ProviderCapabilities::default()
            };
            if flavor == ResponsesFlavor::OpenAi {
                capabilities.image_input = true;
                capabilities.file_input = true;
                capabilities.web_search = true;
                capabilities.file_search = true;
                capabilities.code_execution = true;
                capabilities.image_generation = true;
                capabilities.background = true;
                capabilities.visible_reasoning_summaries = true;
            }
            capabilities
        });
        if !capabilities.streaming
            || capabilities.provider_retained_continuation != config.store_responses
        {
            return Err(ProviderError::InvalidConfiguration(
                "Responses capabilities do not match transport configuration".to_owned(),
            ));
        }
        capabilities.validate()?;
        Ok(Self {
            config,
            secrets,
            client,
            endpoint,
            flavor,
            provider_kind,
            require_xai_zero_data_retention,
            capabilities,
            #[cfg(feature = "provider-openai-compatible-core")]
            compatible_binding,
            #[cfg(feature = "provider-openai-compatible-core")]
            endpoint_guard: None,
            resolved_entity_reference_delivery: None,
            proxy,
            dns_resolver: None,
        })
    }

    /// Opts this HTTP provider adapter in to receiving what entity references
    /// resolved to, bounded by `maximum_age`.
    ///
    /// Off by default: without this call every entity reference is sent as its
    /// unavailable marker, matching local-process adapters, regardless of
    /// whether the deployment installed an [`crate::AiEntityReferenceRegistry`].
    ///
    /// `maximum_age` bounds the time from the start of resolution to HTTP
    /// dispatch (checked before encoding and again immediately before sending).
    /// When the bound passes before dispatch begins, entity references degrade
    /// to unavailable markers instead of resolved data.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when `maximum_age` is
    /// zero or exceeds [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    pub fn with_resolved_entity_reference_delivery(
        mut self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        self.resolved_entity_reference_delivery = Some(
            super::http::validate_entity_reference_delivery_age(maximum_age)?,
        );
        Ok(self)
    }

    /// Returns the freshness bound for resolved entity-reference delivery, or
    /// `None` when the adapter has not opted in and sends unavailable markers.
    pub const fn resolved_entity_reference_delivery(&self) -> Option<Duration> {
        self.resolved_entity_reference_delivery
    }

    /// Deprecated alias for [`Self::with_resolved_entity_reference_delivery`].
    ///
    /// Preserves existing opt-in freshness configuration for hosts that already
    /// called this method explicitly.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when `maximum_age` is
    /// zero or exceeds [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    #[cfg_attr(not(feature = "provider-openai"), allow(dead_code))]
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
        self.proxy = super::http::ProviderProxy::Environment;
        self.client = openai_client(
            self.config.timeout,
            &self.endpoint,
            self.proxy,
            self.dns_resolver.clone(),
        )?;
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
        self.dns_resolver = Some(resolver);
        self.client = openai_client(
            self.config.timeout,
            &self.endpoint,
            self.proxy,
            self.dns_resolver.clone(),
        )?;
        Ok(self)
    }

    #[cfg(all(test, feature = "provider-openai-compatible-core"))]
    pub(super) fn has_dns_resolver_for_test(&self) -> bool {
        self.dns_resolver.is_some()
    }

    #[cfg(all(test, feature = "provider-openai-compatible-core"))]
    pub(super) fn uses_environment_proxy_for_test(&self) -> bool {
        self.proxy == super::http::ProviderProxy::Environment
    }

    /// Re-applies the deployment endpoint policy for a policy-checked
    /// endpoint immediately before a request. Fixed official endpoints have
    /// no policy to recheck.
    fn recheck_endpoint(&self) -> Result<(), ProviderError> {
        #[cfg(feature = "provider-openai-compatible-core")]
        if let Some(guard) = &self.endpoint_guard {
            guard.recheck()?;
        }
        Ok(())
    }

    #[cfg(feature = "provider-xai-core")]
    pub(super) fn new_xai(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        require_zero_data_retention: bool,
    ) -> Result<Self, ProviderError> {
        Self::build(
            config,
            secrets,
            XAI_RESPONSES_ENDPOINT.to_owned(),
            ResponsesFlavor::XAi,
            require_zero_data_retention,
            None,
            #[cfg(feature = "provider-openai-compatible-core")]
            None,
        )
    }

    #[cfg(feature = "provider-openai-compatible-core")]
    pub(super) fn new_compatible(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        guard: super::endpoint::ProviderEndpointGuard,
        capabilities: ProviderCapabilities,
        binding: CompatibleRouteBinding,
    ) -> Result<Self, ProviderError> {
        let mut provider = Self::build(
            config,
            secrets,
            guard.endpoint().as_str().to_owned(),
            ResponsesFlavor::Compatible,
            false,
            Some(capabilities),
            Some(binding),
        )?;
        provider.endpoint_guard = Some(guard);
        Ok(provider)
    }

    #[cfg(all(test, feature = "provider-openai-core"))]
    fn for_loopback_test(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        endpoint: String,
    ) -> Result<Self, ProviderError> {
        if !endpoint.starts_with("http://127.0.0.1:") {
            return Err(ProviderError::InvalidConfiguration(
                "test endpoint must use IPv4 loopback".to_owned(),
            ));
        }
        Self::build(
            config,
            secrets,
            endpoint,
            ResponsesFlavor::OpenAi,
            false,
            None,
            #[cfg(feature = "provider-openai-compatible-core")]
            None,
        )
    }

    #[cfg(all(test, feature = "provider-xai-core"))]
    pub(super) fn for_xai_loopback_test(
        config: OpenAiProviderConfig,
        secrets: Arc<dyn AiSecretStore>,
        endpoint: String,
        require_zero_data_retention: bool,
    ) -> Result<Self, ProviderError> {
        if !endpoint.starts_with("http://127.0.0.1:") {
            return Err(ProviderError::InvalidConfiguration(
                "test endpoint must use IPv4 loopback".to_owned(),
            ));
        }
        Self::build(
            config,
            secrets,
            endpoint,
            ResponsesFlavor::XAi,
            require_zero_data_retention,
            None,
            #[cfg(feature = "provider-openai-compatible-core")]
            None,
        )
    }

    fn request_headers(&self) -> Result<HeaderMap, ProviderError> {
        let mut headers = HeaderMap::new();
        if self.flavor != ResponsesFlavor::OpenAi {
            return Ok(headers);
        }
        insert_optional_header(
            &mut headers,
            HeaderName::from_static("openai-organization"),
            self.config.organization.as_deref(),
        )?;
        insert_optional_header(
            &mut headers,
            HeaderName::from_static("openai-project"),
            self.config.project.as_deref(),
        )?;
        Ok(headers)
    }

    fn request_body(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<Value, ProviderError> {
        self.dispatch_body(
            request,
            context,
            &crate::ModelDispatchReferences::withheld(),
        )
    }

    #[cfg(all(test, feature = "provider-openai-core", feature = "sqlite"))]
    pub(crate) fn serialize_fixture_request(request: &ModelRequest) -> Value {
        let config = OpenAiProviderConfig {
            store_responses: true,
            ..OpenAiProviderConfig::new(SecretRef::parse("openai/wire-fixture").unwrap())
        };
        let provider = Self::new(config, Arc::new(crate::EnvironmentSecretStore::new())).unwrap();
        provider
            .request_body(request, &tests::context(&request.model, 16_384))
            .unwrap()
    }

    fn dispatch_body(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
        references: &crate::ModelDispatchReferences,
    ) -> Result<Value, ProviderError> {
        self.capabilities
            .validate_reasoning_effort(&request.model, request.reasoning_effort)?;
        // Stateless replay is available only where the declared capability
        // admits it: never with stored responses, on xAI, or for a compatible
        // profile without custom tools.
        let stateless = request.continuation_mode == crate::ModelContinuationMode::StatelessReplay;
        if stateless && !self.capabilities.stateless_continuation {
            return Err(ProviderError::Unsupported);
        }
        if request.reasoning_summary.maximum_bytes().is_some()
            && !self.capabilities.visible_reasoning_summaries
        {
            return Err(ProviderError::Unsupported);
        }
        if request.input.is_empty()
            || (self.flavor != ResponsesFlavor::OpenAi
                && (request.maximum_output_tokens.is_none()
                    || !request.builtin_tools.is_empty()
                    || request.tools.iter().any(|tool| !tool.strict)
                    || request
                        .input
                        .iter()
                        .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))))
        {
            return Err(ProviderError::InvalidRequest);
        }
        if self.flavor == ResponsesFlavor::Compatible
            && ((!request.tools.is_empty() && !self.capabilities.custom_tools)
                || (request.output_schema.is_some() && !self.capabilities.structured_output))
        {
            return Err(ProviderError::Unsupported);
        }
        let mut content = Vec::with_capacity(request.input.len());
        let mut tool_outputs = Vec::new();
        let mut direct_input_bytes = 0_u64;
        for block in &request.input {
            match block {
                ModelInputBlock::Text { text } => {
                    content.push(json!({"type": "input_text", "text": text}));
                }
                ModelInputBlock::Json { value } => {
                    content.push(json!({
                        "type": "input_text",
                        "text": references.wire_json(value).to_string()
                    }));
                }
                ModelInputBlock::Attachment { mime, .. } => {
                    let attachment_request = AiProviderAttachmentRequest::try_from(block)
                        .map_err(|_| ProviderError::InvalidRequest)?;
                    let attachment = context.resolved_attachment(&attachment_request)?;
                    let is_supported_image = matches!(
                        mime.as_str(),
                        "image/png" | "image/jpeg" | "image/webp" | "image/gif"
                    );
                    if mime.starts_with("image/") && !is_supported_image {
                        return Err(ProviderError::Unsupported);
                    }
                    if !mime.starts_with("image/")
                        && attachment_request.byte_count() >= 50 * 1024 * 1024
                    {
                        return Err(ProviderError::Unsupported);
                    }
                    direct_input_bytes = direct_input_bytes
                        .checked_add(attachment_request.byte_count())
                        .ok_or(ProviderError::InvalidRequest)?;
                    if direct_input_bytes > 50 * 1024 * 1024 {
                        return Err(ProviderError::Unsupported);
                    }
                    let encoded =
                        base64::engine::general_purpose::STANDARD.encode(attachment.bytes());
                    let data_url = format!("data:{mime};base64,{encoded}");
                    if is_supported_image {
                        content.push(json!({
                            "type": "input_image",
                            "image_url": data_url,
                            "detail": "auto"
                        }));
                    } else {
                        content.push(json!({
                            "type": "input_file",
                            "filename": attachment.safe_filename(),
                            "file_data": data_url
                        }));
                    }
                }
                ModelInputBlock::ToolResult {
                    call_id, output, ..
                } => {
                    tool_outputs.push(json!({
                        "type": "function_call_output",
                        "call_id": call_id,
                        "output": output.to_string()
                    }));
                }
            }
        }

        if request.tools.iter().any(|tool| tool.defer_loading)
            && (self.flavor != ResponsesFlavor::OpenAi
                || !self
                    .config
                    .native_tool_search_models
                    .contains(&request.model))
        {
            return Err(ProviderError::Unsupported);
        }
        let mut tools = Vec::with_capacity(request.tools.len() + request.builtin_tools.len() + 1);
        for tool in &request.tools {
            let parameters = if self.flavor == ResponsesFlavor::OpenAi && tool.strict {
                OpenAiStrictToolProjection::compile(&tool.parameters)?
                    .provider_schema()
                    .clone()
            } else {
                tool.parameters.clone()
            };
            let mut definition = json!({
                "type": "function",
                "name": tool.provider_name,
                "description": tool.description,
                "parameters": parameters
            });
            if self.flavor != ResponsesFlavor::XAi {
                definition["strict"] = Value::Bool(tool.strict);
            }
            if self.flavor == ResponsesFlavor::OpenAi && tool.defer_loading {
                definition["defer_loading"] = Value::Bool(true);
            } else if tool.defer_loading {
                return Err(ProviderError::Unsupported);
            }
            tools.push(definition);
        }
        if self.flavor == ResponsesFlavor::OpenAi
            && request.tools.iter().any(|tool| tool.defer_loading)
        {
            tools.push(json!({"type": "tool_search"}));
        }
        for builtin in &request.builtin_tools {
            tools.push(openai_builtin(builtin)?);
        }

        let mut input = Vec::with_capacity(usize::from(!content.is_empty()) + tool_outputs.len());
        let mut instructions = &request.instructions;
        if let Some(ModelContinuation::StatelessConversation {
            instructions: replayed,
            messages,
        }) = &request.continuation
        {
            if !stateless {
                return Err(ProviderError::InvalidRequest);
            }
            let definitions = request
                .tools
                .iter()
                .map(|tool| (tool.tool_id.as_str(), tool))
                .collect::<BTreeMap<_, _>>();
            for message in messages {
                stateless_input_items(message, &definitions, references, &mut input)?;
            }
            instructions = replayed;
        }
        if !content.is_empty() {
            input.push(json!({"role": "user", "content": content}));
        }
        input.extend(tool_outputs);
        let mut body = json!({
            "model": request.model,
            "input": input,
            "stream": true,
            "store": self.config.store_responses,
            "tools": tools,
            "parallel_tool_calls": self.capabilities.parallel_tool_calls
        });
        if let Some(ModelContinuation::ProviderResponse { response_id }) = &request.continuation {
            if !self.config.store_responses || stateless {
                return Err(ProviderError::Unsupported);
            }
            body["previous_response_id"] = Value::String(response_id.clone());
        }
        if !instructions.is_empty() {
            body["instructions"] = Value::String(instructions.join("\n\n"));
        }
        if let Some(maximum_output_tokens) = request.maximum_output_tokens {
            body["max_output_tokens"] = Value::from(maximum_output_tokens);
        }
        if let Some(maximum_builtin_tool_calls) = request.maximum_builtin_tool_calls {
            body["max_tool_calls"] = Value::from(maximum_builtin_tool_calls);
        }
        let mut reasoning = serde_json::Map::new();
        if let Some(effort) = request.reasoning_effort.wire_value() {
            reasoning.insert("effort".to_owned(), Value::String(effort.to_owned()));
        }
        if matches!(
            request.reasoning_summary,
            ModelReasoningSummaryRequest::Auto { .. }
        ) {
            reasoning.insert("summary".to_owned(), Value::String("auto".to_owned()));
        }
        if !reasoning.is_empty() {
            body["reasoning"] = Value::Object(reasoning);
        }
        if let Some(schema) = &request.output_schema {
            body["text"] = json!({
                "format": {
                    "type": "json_schema",
                    "name": "graphql_orm_ai_response",
                    "strict": true,
                    "schema": schema
                }
            });
        }
        Ok(body)
    }
}

#[async_trait]
impl AiProvider for OpenAiProvider {
    fn provider_kind(&self) -> ProviderKind {
        self.provider_kind.clone()
    }

    fn capabilities(&self) -> ProviderCapabilities {
        self.capabilities.clone()
    }

    async fn prepare_dispatch(
        &self,
        request: &ModelRequest,
        context: &ProviderRequestContext,
    ) -> Result<(), ProviderError> {
        context.validate_request(&self.provider_kind, request)?;
        #[cfg(feature = "provider-openai-compatible-core")]
        if let Some(binding) = &self.compatible_binding
            && !context.permits_profile_destination_retention(
                &self.provider_kind,
                request,
                &binding.profile_id,
                &binding.destination,
                &binding.retention,
            )
        {
            return Err(ProviderError::EgressDenied);
        }
        if self.flavor != ResponsesFlavor::Compatible
            && self.config.store_responses
            && !context.permits_retained_response(&self.provider_kind, request)
        {
            return Err(ProviderError::EgressDenied);
        }
        self.request_body(request, context)?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        super::http::sensitive_bearer_secret(&secret)?;
        Ok(())
    }

    #[cfg(feature = "provider-openai-core")]
    async fn submit_background(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
        binding: ProviderBackgroundBinding,
    ) -> Result<ProviderBackgroundSubmission, ProviderError> {
        let (request, references) = dispatch.into_parts();

        if self.flavor != ResponsesFlavor::OpenAi || !self.capabilities.background {
            return Err(ProviderError::Unsupported);
        }
        context.validate_request(&self.provider_kind, &request)?;
        if !context.permits_background_response(
            &self.provider_kind,
            &request,
            binding.provider_profile_id(),
        ) || !request.tools.is_empty()
            || !request.builtin_tools.is_empty()
            || request.maximum_output_tokens.is_none()
            || request.continuation.is_some()
            || request.reasoning_summary.maximum_bytes().is_some()
            || request
                .input
                .iter()
                .any(|block| matches!(block, ModelInputBlock::Attachment { .. }))
        {
            return Err(ProviderError::EgressDenied);
        }
        let build_background_body = |refs: &crate::ModelDispatchReferences| {
            let mut body = self.dispatch_body(&request, &context, refs)?;
            body["stream"] = Value::Bool(false);
            body["background"] = Value::Bool(true);
            body["metadata"] = json!({
                "graphql_orm_ai_submission": binding.submission_id().to_string(),
                "graphql_orm_ai_binding": binding.submission_key(),
            });
            Ok(body)
        };
        let prepared = super::http::PreparedHttpBody::encode(
            &request,
            references,
            self.resolved_entity_reference_delivery,
            &build_background_body,
        )?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        let authorization = super::http::sensitive_bearer_secret(&secret)?;
        self.recheck_endpoint()?;
        super::http::validate_literal_endpoint_str(
            self.dns_resolver.as_ref(),
            &self.endpoint,
            self.config.timeout,
        )
        .await?;
        let body = prepared.finalize_before_send(&request, &build_background_body)?;
        let response = self
            .client
            .post(&self.endpoint)
            .headers(self.request_headers()?)
            .header(AUTHORIZATION, authorization)
            .json(&body)
            .send()
            .await
            .map_err(|error| super::http::classify_transport_error(&error))?;
        if let Some(error) = openai_http_error(response.status()) {
            return Err(error);
        }
        if response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_none_or(|value| !value.to_ascii_lowercase().starts_with("application/json"))
        {
            return Err(ProviderError::Rejected);
        }
        let acknowledgement =
            bounded_provider_json(response, MAXIMUM_BACKGROUND_ACKNOWLEDGEMENT_BYTES).await?;
        let response_id = acknowledgement
            .get("id")
            .and_then(Value::as_str)
            .filter(|value| valid_provider_identifier(value, "resp_"))
            .ok_or(ProviderError::Rejected)?;
        let status = acknowledgement
            .get("status")
            .and_then(Value::as_str)
            .filter(|value| {
                matches!(
                    *value,
                    "queued" | "in_progress" | "completed" | "failed" | "incomplete" | "cancelled"
                )
            })
            .ok_or(ProviderError::Rejected)?;
        let created_at = acknowledgement
            .get("created_at")
            .and_then(Value::as_i64)
            .filter(|value| *value > 0)
            .ok_or(ProviderError::Rejected)?;
        let maximum_output_tokens = request
            .maximum_output_tokens
            .ok_or(ProviderError::Rejected)?;
        let metadata = acknowledgement
            .get("metadata")
            .and_then(Value::as_object)
            .ok_or(ProviderError::Rejected)?;
        if acknowledgement.get("object").and_then(Value::as_str) != Some("response")
            || acknowledgement.get("background").and_then(Value::as_bool) != Some(true)
            || !acknowledgement
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| super::http::echoed_model_matches(&request.model, model))
            || acknowledgement
                .get("max_output_tokens")
                .and_then(Value::as_u64)
                != Some(maximum_output_tokens)
            || acknowledgement.get("store").and_then(Value::as_bool)
                != Some(self.config.store_responses)
            || metadata
                .get("graphql_orm_ai_submission")
                .and_then(Value::as_str)
                != Some(binding.submission_id().to_string().as_str())
            || metadata
                .get("graphql_orm_ai_binding")
                .and_then(Value::as_str)
                != Some(binding.submission_key())
        {
            return Err(ProviderError::Rejected);
        }
        Ok(ProviderBackgroundSubmission::new(
            response_id.to_owned(),
            status.to_owned(),
            created_at,
            request.model,
            maximum_output_tokens,
            self.config.store_responses,
        ))
    }

    #[cfg(feature = "provider-openai-core")]
    async fn retrieve_background(
        &self,
        binding: ProviderBackgroundRetrievalBinding,
        context: ProviderBackgroundRetrievalContext,
    ) -> Result<ProviderBackgroundObservation, ProviderError> {
        if self.flavor != ResponsesFlavor::OpenAi
            || !self.capabilities.background
            || !context.permits(&self.provider_kind, &binding)
            || !valid_provider_identifier(binding.response_id(), "resp_")
        {
            return Err(ProviderError::EgressDenied);
        }
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        let authorization = super::http::sensitive_bearer_secret(&secret)?;
        self.recheck_endpoint()?;
        let endpoint = format!("{}/{}", self.endpoint, binding.response_id());
        super::http::validate_literal_endpoint_str(
            self.dns_resolver.as_ref(),
            &endpoint,
            self.config.timeout.min(binding.request_timeout()),
        )
        .await?;
        let response = self
            .client
            .get(endpoint)
            .timeout(binding.request_timeout())
            .headers(self.request_headers()?)
            .header(AUTHORIZATION, authorization)
            .send()
            .await
            .map_err(|error| super::http::classify_transport_error(&error))?;
        if let Some(error) = openai_background_retrieval_http_error(response.status()) {
            return Err(error);
        }
        if response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_none_or(|value| !value.to_ascii_lowercase().starts_with("application/json"))
        {
            return Err(ProviderError::Rejected);
        }
        let maximum_response_bytes = binding.maximum_response_bytes();
        let response = bounded_provider_json(response, maximum_response_bytes).await?;
        normalize_background_response(&response, &binding)
    }

    async fn stream(
        &self,
        dispatch: crate::ModelDispatchRequest,
        context: ProviderRequestContext,
    ) -> Result<ProviderEventStream, ProviderError> {
        let (request, references) = dispatch.into_parts();
        context.validate_request(&self.provider_kind, &request)?;
        #[cfg(feature = "provider-openai-compatible-core")]
        if let Some(binding) = &self.compatible_binding
            && !context.permits_profile_destination_retention(
                &self.provider_kind,
                &request,
                &binding.profile_id,
                &binding.destination,
                &binding.retention,
            )
        {
            return Err(ProviderError::EgressDenied);
        }
        if self.flavor != ResponsesFlavor::Compatible
            && self.config.store_responses
            && !context.permits_retained_response(&self.provider_kind, &request)
        {
            return Err(ProviderError::EgressDenied);
        }
        let prepared = super::http::PreparedHttpBody::encode(
            &request,
            references,
            self.resolved_entity_reference_delivery,
            |refs| self.dispatch_body(&request, &context, refs),
        )?;
        let secret = self
            .secrets
            .resolve(&self.config.credential)
            .await
            .map_err(|_| ProviderError::CredentialUnavailable)?;
        let authorization = super::http::sensitive_bearer_secret(&secret)?;
        self.recheck_endpoint()?;
        super::http::validate_literal_endpoint_str(
            self.dns_resolver.as_ref(),
            &self.endpoint,
            self.config.timeout,
        )
        .await?;
        let body = prepared.finalize_before_send(&request, |refs| {
            self.dispatch_body(&request, &context, refs)
        })?;
        let response = self
            .client
            .post(&self.endpoint)
            .headers(self.request_headers()?)
            .header(AUTHORIZATION, authorization)
            .json(&body)
            .send()
            .await
            .map_err(|error| super::http::classify_transport_error(&error))?;
        let status = response.status();
        if let Some(error) = openai_http_error(status) {
            return Err(error);
        }
        if self.flavor == ResponsesFlavor::XAi
            && self.require_xai_zero_data_retention
            && response
                .headers()
                .get("x-zero-data-retention")
                .is_none_or(|value| !value.as_bytes().eq_ignore_ascii_case(b"true"))
        {
            return Err(ProviderError::Rejected);
        }
        if response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_none_or(|value| !value.to_ascii_lowercase().starts_with("text/event-stream"))
        {
            return Err(ProviderError::Rejected);
        }

        let mut bytes = response.bytes_stream();
        let tool_bindings = request
            .tools
            .iter()
            .map(|tool| {
                let projection = (self.flavor == ResponsesFlavor::OpenAi && tool.strict)
                    .then(|| OpenAiStrictToolProjection::compile(&tool.parameters))
                    .transpose()?;
                Ok((
                    tool.provider_name.clone(),
                    OpenAiToolBinding {
                        tool_id: tool.tool_id.clone(),
                        projection,
                    },
                ))
            })
            .collect::<Result<BTreeMap<_, _>, ProviderError>>()?;
        let allowed_builtin_kinds = request
            .builtin_tools
            .iter()
            .map(model_builtin_kind)
            .map(str::to_owned)
            .collect::<BTreeSet<_>>();
        let maximum_reasoning_summary_bytes = request.reasoning_summary.maximum_bytes();
        // A stateless turn never surfaces a provider response reference, so no
        // later turn can continue from provider-retained state.
        let surface_response_id =
            request.continuation_mode != crate::ModelContinuationMode::StatelessReplay;
        let output = async_stream::try_stream! {
            let mut decoder = SseDecoder::new(MAXIMUM_SSE_EVENT_BYTES);
            let mut normalizer = OpenAiEventNormalizer::new(
                request.model,
                request.maximum_output_tokens,
                tool_bindings,
                allowed_builtin_kinds,
                maximum_reasoning_summary_bytes,
            );
            while let Some(chunk) = bytes.next().await {
                let chunk = chunk.map_err(|_| ProviderError::Unavailable)?;
                for payload in decoder.push(&chunk)? {
                    let value: Value = serde_json::from_str(&payload)
                        .map_err(|_| ProviderError::Rejected)?;
                    for mut event in normalizer.normalize(&value)? {
                        if !surface_response_id
                            && let ProviderEvent::ResponseStarted { response_id }
                            | ProviderEvent::ResponseCompleted { response_id } = &mut event
                        {
                            *response_id = None;
                        }
                        yield event;
                    }
                }
            }
            decoder.finish()?;
            normalizer.finish()?;
        };
        Ok(Box::pin(output))
    }
}

/// Appends one stateless conversation message as Responses input items.
///
/// Assistant tool calls and tool results must match the exact reviewed
/// definitions offered in this request. Hidden reasoning is never replayed.
fn stateless_input_items(
    message: &crate::ModelConversationMessage,
    definitions: &BTreeMap<&str, &crate::ModelToolDefinition>,
    references: &crate::ModelDispatchReferences,
    input: &mut Vec<Value>,
) -> Result<(), ProviderError> {
    match message {
        crate::ModelConversationMessage::User { content } => {
            let content = content
                .iter()
                .map(|block| match block {
                    ModelInputBlock::Text { text } => {
                        Ok(json!({"type": "input_text", "text": text}))
                    }
                    ModelInputBlock::Json { value } => Ok(json!({
                        "type": "input_text",
                        "text": references.wire_json(value).to_string()
                    })),
                    ModelInputBlock::Attachment { .. } | ModelInputBlock::ToolResult { .. } => {
                        Err(ProviderError::InvalidRequest)
                    }
                })
                .collect::<Result<Vec<_>, _>>()?;
            input.push(json!({"role": "user", "content": content}));
        }
        crate::ModelConversationMessage::Assistant {
            content,
            tool_calls,
        } => {
            if !content.is_empty() {
                input.push(json!({
                    "type": "message",
                    "role": "assistant",
                    "content": [{"type": "output_text", "text": content}]
                }));
            }
            for call in tool_calls {
                let definition = definitions
                    .get(call.tool_id.as_str())
                    .ok_or(ProviderError::InvalidRequest)?;
                if definition.provider_name != call.provider_name
                    || definition.fingerprint != call.tool_fingerprint
                {
                    return Err(ProviderError::InvalidRequest);
                }
                input.push(json!({
                    "type": "function_call",
                    "call_id": call.call_id,
                    "name": call.provider_name,
                    "arguments": call.arguments.to_string()
                }));
            }
        }
        crate::ModelConversationMessage::Tool {
            call_id,
            tool_id,
            provider_name,
            output,
        } => {
            let definition = definitions
                .get(tool_id.as_str())
                .ok_or(ProviderError::InvalidRequest)?;
            if definition.provider_name != *provider_name {
                return Err(ProviderError::InvalidRequest);
            }
            input.push(json!({
                "type": "function_call_output",
                "call_id": call_id,
                "output": output.to_string()
            }));
        }
    }
    Ok(())
}

fn openai_http_error(status: reqwest::StatusCode) -> Option<ProviderError> {
    if status.is_success() {
        None
    } else if status == reqwest::StatusCode::UNAUTHORIZED {
        Some(ProviderError::CredentialUnavailable)
    } else if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        Some(ProviderError::RateLimited)
    } else if status.is_server_error() {
        Some(ProviderError::Unavailable)
    } else {
        Some(ProviderError::Rejected)
    }
}

#[cfg(feature = "provider-openai-core")]
fn openai_background_retrieval_http_error(status: reqwest::StatusCode) -> Option<ProviderError> {
    if status.is_success() {
        None
    } else if status == reqwest::StatusCode::UNAUTHORIZED {
        Some(ProviderError::CredentialUnavailable)
    } else if status == reqwest::StatusCode::NOT_FOUND
        || status == reqwest::StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
    {
        Some(if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            ProviderError::RateLimited
        } else {
            ProviderError::Unavailable
        })
    } else {
        Some(ProviderError::Rejected)
    }
}

#[cfg(feature = "provider-openai-core")]
async fn bounded_provider_json(
    response: reqwest::Response,
    maximum_bytes: usize,
) -> Result<Value, ProviderError> {
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| ProviderError::Unavailable)?;
        if body.len().saturating_add(chunk.len()) > maximum_bytes {
            return Err(ProviderError::Rejected);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| ProviderError::Rejected)
}

#[cfg(feature = "provider-openai-core")]
fn normalize_background_response(
    response: &Value,
    binding: &ProviderBackgroundRetrievalBinding,
) -> Result<ProviderBackgroundObservation, ProviderError> {
    let status = match response.get("status").and_then(Value::as_str) {
        Some("queued") => ProviderBackgroundStatus::Queued,
        Some("in_progress") => ProviderBackgroundStatus::InProgress,
        Some("completed") => ProviderBackgroundStatus::Completed,
        Some("failed") => ProviderBackgroundStatus::Failed,
        Some("incomplete") => ProviderBackgroundStatus::Incomplete,
        Some("cancelled") => ProviderBackgroundStatus::Cancelled,
        _ => return Err(ProviderError::Rejected),
    };
    let metadata = response
        .get("metadata")
        .and_then(Value::as_object)
        .ok_or(ProviderError::Rejected)?;
    if response.get("object").and_then(Value::as_str) != Some("response")
        || response.get("id").and_then(Value::as_str) != Some(binding.response_id())
        || response.get("created_at").and_then(Value::as_i64) != Some(binding.provider_created_at())
        || response.get("background").and_then(Value::as_bool) != Some(true)
        || !response
            .get("model")
            .and_then(Value::as_str)
            .is_some_and(|model| super::http::echoed_model_matches(binding.provider_model(), model))
        || response.get("max_output_tokens").and_then(Value::as_u64)
            != Some(binding.maximum_output_tokens())
        || response.get("store").and_then(Value::as_bool) != Some(binding.provider_store())
        || metadata
            .get("graphql_orm_ai_submission")
            .and_then(Value::as_str)
            != Some(binding.submission_id().to_string().as_str())
        || metadata
            .get("graphql_orm_ai_binding")
            .and_then(Value::as_str)
            != Some(binding.submission_key())
    {
        return Err(ProviderError::Rejected);
    }

    let output = response
        .get("output")
        .and_then(Value::as_array)
        .ok_or(ProviderError::Rejected)?;
    if output.len() > binding.maximum_output_items()
        || (!status.is_terminal() && !output.is_empty())
    {
        return Err(ProviderError::Rejected);
    }
    let normalized_output = if status.is_terminal() {
        normalize_background_output(output, status, binding)?
    } else {
        Vec::new()
    };
    let usage = if status.is_terminal() {
        Some(normalize_background_usage(response, binding)?)
    } else {
        if response.get("usage").is_some_and(|usage| !usage.is_null()) {
            return Err(ProviderError::Rejected);
        }
        None
    };
    let events = if status == ProviderBackgroundStatus::Completed {
        let usage = usage.ok_or(ProviderError::Rejected)?;
        let mut events = Vec::with_capacity(normalized_output.len().saturating_add(3));
        events.push(ProviderEvent::ResponseStarted {
            response_id: Some(binding.response_id().to_owned()),
        });
        events.extend(normalized_output);
        events.push(ProviderEvent::Usage {
            input_tokens: usage.input_tokens(),
            output_tokens: usage.output_tokens(),
            cached_input_tokens: usage.cached_input_tokens(),
        });
        events.push(ProviderEvent::ResponseCompleted {
            response_id: Some(binding.response_id().to_owned()),
        });
        events
    } else {
        Vec::new()
    };
    ProviderBackgroundObservation::new(status, events, usage)
}

#[cfg(feature = "provider-openai-core")]
fn normalize_background_usage(
    response: &Value,
    binding: &ProviderBackgroundRetrievalBinding,
) -> Result<ProviderBackgroundUsage, ProviderError> {
    let usage = response
        .get("usage")
        .and_then(Value::as_object)
        .ok_or(ProviderError::Rejected)?;
    let input_tokens = usage
        .get("input_tokens")
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)?;
    let output_tokens = usage
        .get("output_tokens")
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)?;
    let total_tokens = usage
        .get("total_tokens")
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)?;
    let cached_input_tokens = optional_nested_u64(
        response.get("usage").ok_or(ProviderError::Rejected)?,
        &["input_tokens_details", "cached_tokens"],
    )?;
    let reasoning_tokens = optional_nested_u64(
        response.get("usage").ok_or(ProviderError::Rejected)?,
        &["output_tokens_details", "reasoning_tokens"],
    )?;
    if cached_input_tokens > input_tokens
        || output_tokens > binding.maximum_output_tokens()
        || reasoning_tokens > output_tokens
        || input_tokens.checked_add(output_tokens) != Some(total_tokens)
    {
        return Err(ProviderError::Rejected);
    }
    Ok(ProviderBackgroundUsage::new(
        input_tokens,
        output_tokens,
        cached_input_tokens,
    ))
}

#[cfg(feature = "provider-openai-core")]
fn normalize_background_output(
    output: &[Value],
    status: ProviderBackgroundStatus,
    binding: &ProviderBackgroundRetrievalBinding,
) -> Result<Vec<ProviderEvent>, ProviderError> {
    let mut events = Vec::new();
    let mut visible_bytes = 0_usize;
    let mut content_items = 0_usize;
    for (output_index, item) in output.iter().enumerate() {
        match item.get("type").and_then(Value::as_str) {
            Some("message") => {
                if item.get("role").and_then(Value::as_str) != Some("assistant")
                    || item
                        .get("id")
                        .and_then(Value::as_str)
                        .is_none_or(|id| !valid_responses_reference(id))
                {
                    return Err(ProviderError::Rejected);
                }
                let message_status = item
                    .get("status")
                    .and_then(Value::as_str)
                    .ok_or(ProviderError::Rejected)?;
                if (status == ProviderBackgroundStatus::Completed && message_status != "completed")
                    || (status != ProviderBackgroundStatus::Completed
                        && !matches!(message_status, "in_progress" | "completed" | "incomplete"))
                {
                    return Err(ProviderError::Rejected);
                }
                let output_item_id = item
                    .get("id")
                    .and_then(Value::as_str)
                    .ok_or(ProviderError::Rejected)?;
                let output_index =
                    u32::try_from(output_index).map_err(|_| ProviderError::Rejected)?;
                let content = item
                    .get("content")
                    .and_then(Value::as_array)
                    .ok_or(ProviderError::Rejected)?;
                content_items = content_items
                    .checked_add(content.len())
                    .filter(|count| *count <= binding.maximum_content_items())
                    .ok_or(ProviderError::Rejected)?;
                for (content_index, content_item) in content.iter().enumerate() {
                    normalize_background_content_item(
                        content_item,
                        output_item_id,
                        output_index,
                        u32::try_from(content_index).map_err(|_| ProviderError::Rejected)?,
                        binding,
                        &mut visible_bytes,
                        &mut content_items,
                        &mut events,
                    )?;
                }
            }
            Some("reasoning") => {
                if item
                    .get("id")
                    .and_then(Value::as_str)
                    .is_none_or(|id| !valid_responses_reference(id))
                {
                    return Err(ProviderError::Rejected);
                }
                let summaries = item
                    .get("summary")
                    .and_then(Value::as_array)
                    .ok_or(ProviderError::Rejected)?;
                content_items = content_items
                    .checked_add(summaries.len())
                    .filter(|count| *count <= binding.maximum_content_items())
                    .ok_or(ProviderError::Rejected)?;
                for summary in summaries {
                    if summary.get("type").and_then(Value::as_str) != Some("summary_text") {
                        return Err(ProviderError::Rejected);
                    }
                    let text = summary
                        .get("text")
                        .and_then(Value::as_str)
                        .ok_or(ProviderError::Rejected)?;
                    record_background_visible_bytes(
                        &mut visible_bytes,
                        text.len(),
                        binding.maximum_visible_bytes(),
                    )?;
                    events.push(ProviderEvent::ReasoningSummaryDelta {
                        text: text.to_owned(),
                    });
                }
            }
            _ => return Err(ProviderError::Rejected),
        }
    }
    Ok(events)
}

#[cfg(feature = "provider-openai-core")]
#[allow(clippy::too_many_arguments)]
fn normalize_background_content_item(
    item: &Value,
    output_item_id: &str,
    output_index: u32,
    content_index: u32,
    binding: &ProviderBackgroundRetrievalBinding,
    visible_bytes: &mut usize,
    content_items: &mut usize,
    events: &mut Vec<ProviderEvent>,
) -> Result<(), ProviderError> {
    match item.get("type").and_then(Value::as_str) {
        Some("output_text") => {
            let text = item
                .get("text")
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?;
            record_background_visible_bytes(
                visible_bytes,
                text.len(),
                binding.maximum_visible_bytes(),
            )?;
            events.push(ProviderEvent::TextDelta {
                text: text.to_owned(),
            });
            let annotations = item
                .get("annotations")
                .and_then(Value::as_array)
                .ok_or(ProviderError::Rejected)?;
            *content_items = content_items
                .checked_add(annotations.len())
                .filter(|count| *count <= binding.maximum_content_items())
                .ok_or(ProviderError::Rejected)?;
            for annotation in annotations {
                if annotation.get("type").and_then(Value::as_str) != Some("url_citation") {
                    return Err(ProviderError::Rejected);
                }
                let maximum_end =
                    u32::try_from(text.chars().count()).map_err(|_| ProviderError::Rejected)?;
                let citation = normalize_openai_citation(
                    annotation,
                    output_item_id,
                    output_index,
                    content_index,
                    Some(maximum_end),
                )?;
                let citation_bytes = citation
                    .source_url()
                    .len()
                    .checked_add(citation.title().map_or(0, str::len))
                    .ok_or(ProviderError::Rejected)?;
                record_background_visible_bytes(
                    visible_bytes,
                    citation_bytes,
                    binding.maximum_visible_bytes(),
                )?;
                events.push(ProviderEvent::Citation { citation });
            }
            Ok(())
        }
        Some("refusal") => {
            let refusal = item
                .get("refusal")
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?;
            record_background_visible_bytes(
                visible_bytes,
                refusal.len(),
                binding.maximum_visible_bytes(),
            )?;
            events.push(ProviderEvent::TextDelta {
                text: refusal.to_owned(),
            });
            Ok(())
        }
        _ => Err(ProviderError::Rejected),
    }
}

#[cfg(feature = "provider-openai-core")]
fn record_background_visible_bytes(
    total: &mut usize,
    additional: usize,
    maximum: usize,
) -> Result<(), ProviderError> {
    *total = total
        .checked_add(additional)
        .filter(|bytes| *bytes <= maximum)
        .ok_or(ProviderError::Rejected)?;
    Ok(())
}

#[cfg(feature = "provider-openai-core")]
fn valid_provider_identifier(value: &str, prefix: &str) -> bool {
    value.starts_with(prefix)
        && (prefix.len() + 1..=200).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(feature = "provider-openai-core")]
fn valid_openai_file_id(value: &str) -> bool {
    value.starts_with("file-")
        && (6..=200).contains(&value.len())
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(feature = "provider-openai-core")]
async fn bounded_json(response: reqwest::Response) -> Result<Value, AiError> {
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|_| AiError::ProviderFailed)?;
        if body.len().saturating_add(chunk.len()) > MAXIMUM_FILE_DELETE_RESPONSE_BYTES {
            return Err(AiError::ProviderFailed);
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| AiError::ProviderFailed)
}

fn openai_client(
    timeout: Duration,
    endpoint: &str,
    proxy: super::http::ProviderProxy,
    dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
) -> Result<reqwest::Client, ProviderError> {
    let endpoint = url::Url::parse(endpoint).ok();
    super::http::provider_client("OpenAI", timeout, endpoint.as_ref(), proxy, dns_resolver)
}

fn validate_optional_header(value: Option<&str>) -> Result<(), ProviderError> {
    if let Some(value) = value
        && (value.is_empty() || value.len() > 200 || HeaderValue::from_str(value).is_err())
    {
        return Err(ProviderError::InvalidConfiguration(
            "OpenAI organization/project header is invalid".to_owned(),
        ));
    }
    Ok(())
}

fn insert_optional_header(
    headers: &mut HeaderMap,
    name: HeaderName,
    value: Option<&str>,
) -> Result<(), ProviderError> {
    if let Some(value) = value {
        let value = HeaderValue::from_str(value).map_err(|_| {
            ProviderError::InvalidConfiguration(
                "OpenAI organization/project header is invalid".to_owned(),
            )
        })?;
        headers.insert(name, value);
    }
    Ok(())
}

fn openai_builtin(tool: &ModelBuiltinTool) -> Result<Value, ProviderError> {
    match tool {
        ModelBuiltinTool::WebSearch { domains } => match domains {
            ModelWebSearchDomainPolicy::PublicWeb => Ok(json!({"type": "web_search"})),
            ModelWebSearchDomainPolicy::AllowedDomains { domains } => Ok(json!({
                "type": "web_search",
                "filters": {"allowed_domains": domains}
            })),
            ModelWebSearchDomainPolicy::BlockedDomains { domains } => Ok(json!({
                "type": "web_search",
                "filters": {"blocked_domains": domains}
            })),
        },
        ModelBuiltinTool::FileSearch {
            store_ids,
            maximum_results,
        } => {
            if store_ids.is_empty()
                || store_ids.len() > 20
                || store_ids.iter().any(|id| id.is_empty() || id.len() > 200)
                || maximum_results.is_some_and(|value| value == 0 || value > 50)
            {
                return Err(ProviderError::InvalidRequest);
            }
            let mut value = json!({
                "type": "file_search",
                "vector_store_ids": store_ids
            });
            if let Some(maximum_results) = maximum_results {
                value["max_num_results"] = Value::from(*maximum_results);
            }
            Ok(value)
        }
        ModelBuiltinTool::CodeInterpreter => Ok(json!({
            "type": "code_interpreter",
            "container": {"type": "auto"}
        })),
        ModelBuiltinTool::ImageGeneration => Ok(json!({"type": "image_generation"})),
    }
}

#[derive(Clone, Debug)]
struct FunctionCallState {
    call_id: String,
    arguments: String,
    projection: Option<OpenAiStrictToolProjection>,
}

#[derive(Clone, Debug)]
struct OpenAiToolBinding {
    tool_id: String,
    projection: Option<OpenAiStrictToolProjection>,
}

struct OpenAiEventNormalizer {
    expected_model: String,
    maximum_output_tokens: Option<u64>,
    tool_bindings: BTreeMap<String, OpenAiToolBinding>,
    allowed_builtin_kinds: BTreeSet<String>,
    maximum_reasoning_summary_bytes: Option<u64>,
    function_calls: BTreeMap<String, FunctionCallState>,
    builtin_calls: BTreeMap<String, (String, String)>,
    message_output_indices: BTreeMap<String, u32>,
    seen_call_ids: BTreeSet<String>,
    completed_calls: BTreeSet<String>,
    /// Function-call events held until the response completes. An
    /// output-limit stop can cut a request off, and a started call cannot be
    /// withdrawn once it reaches the executor.
    held_tool_events: Vec<ProviderEvent>,
    response_id: Option<String>,
    started: bool,
    completed: bool,
    answered_text: bool,
    visible_bytes: usize,
    reasoning_summary_bytes: u64,
    wire_events: usize,
}

/// Appended when a response stopped at the output-token limit.
const OUTPUT_LIMIT_NOTICE: &str =
    "The response stopped at the output limit, so it may be incomplete.";
/// Appended when that stop cut off one or more function-call requests.
const DROPPED_TOOL_NOTICE: &str = " A tool request was cut off, so no tool was run.";

impl OpenAiEventNormalizer {
    fn new(
        expected_model: String,
        maximum_output_tokens: Option<u64>,
        tool_bindings: BTreeMap<String, OpenAiToolBinding>,
        allowed_builtin_kinds: BTreeSet<String>,
        maximum_reasoning_summary_bytes: Option<u64>,
    ) -> Self {
        Self {
            expected_model,
            maximum_output_tokens,
            tool_bindings,
            allowed_builtin_kinds,
            maximum_reasoning_summary_bytes,
            function_calls: BTreeMap::new(),
            builtin_calls: BTreeMap::new(),
            message_output_indices: BTreeMap::new(),
            seen_call_ids: BTreeSet::new(),
            completed_calls: BTreeSet::new(),
            held_tool_events: Vec::new(),
            response_id: None,
            started: false,
            completed: false,
            answered_text: false,
            visible_bytes: 0,
            reasoning_summary_bytes: 0,
            wire_events: 0,
        }
    }

    fn normalize(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        self.wire_events = self
            .wire_events
            .checked_add(1)
            .filter(|count| *count <= MAXIMUM_RESPONSES_STREAM_EVENTS)
            .ok_or(ProviderError::Rejected)?;
        let event_type = event
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        if !valid_responses_event_type(event_type) {
            return Err(ProviderError::Rejected);
        }
        match event_type {
            "response.created" => self.response_created(event),
            "response.failed" | "error" => Err(openai_stream_error(event)),
            _ if !self.started || self.completed => Err(ProviderError::Rejected),
            "response.output_text.delta" => {
                let text = required_string(event, "delta")?;
                self.record_visible_bytes(text.len())?;
                self.answered_text |= !text.is_empty();
                Ok(vec![ProviderEvent::TextDelta { text }])
            }
            "response.reasoning_summary_text.delta" => {
                let text = required_string(event, "delta")?;
                let maximum = self
                    .maximum_reasoning_summary_bytes
                    .ok_or(ProviderError::Rejected)?;
                self.reasoning_summary_bytes = self
                    .reasoning_summary_bytes
                    .checked_add(u64::try_from(text.len()).map_err(|_| ProviderError::Rejected)?)
                    .filter(|bytes| *bytes <= maximum)
                    .ok_or(ProviderError::Rejected)?;
                self.record_visible_bytes(text.len())?;
                Ok(vec![ProviderEvent::ReasoningSummaryDelta { text }])
            }
            "response.output_item.added" => self.output_item_added(event),
            "response.function_call_arguments.delta" => {
                let item_id = required_string(event, "item_id")?;
                let state = self
                    .function_calls
                    .get_mut(&item_id)
                    .ok_or(ProviderError::Rejected)?;
                let delta = required_string(event, "delta")?;
                if state.arguments.len().saturating_add(delta.len())
                    > MAXIMUM_RESPONSES_TOOL_ARGUMENT_BYTES
                {
                    return Err(ProviderError::Rejected);
                }
                state.arguments.push_str(&delta);
                self.held_tool_events
                    .push(ProviderEvent::ToolArgumentsDelta {
                        call_id: state.call_id.clone(),
                        delta,
                    });
                Ok(Vec::new())
            }
            "response.function_call_arguments.done" => {
                let item_id = required_string(event, "item_id")?;
                let arguments = required_string(event, "arguments")?;
                self.complete_function(&item_id, &arguments)
            }
            "response.output_item.done" => self.output_item_done(event),
            "response.output_text.annotation.added" => {
                let annotation = event.get("annotation").ok_or(ProviderError::Rejected)?;
                if annotation.get("type").and_then(Value::as_str) == Some("url_citation") {
                    let item_id = required_string(event, "item_id")?;
                    let output_index = required_u32(event, "output_index")?;
                    if self.message_output_indices.get(&item_id) != Some(&output_index) {
                        return Err(ProviderError::Rejected);
                    }
                    Ok(vec![ProviderEvent::Citation {
                        citation: normalize_openai_citation(
                            annotation,
                            &item_id,
                            output_index,
                            required_u32(event, "content_index")?,
                            None,
                        )?,
                    }])
                } else {
                    Ok(vec![ProviderEvent::Unknown {
                        event_type: event_type.to_owned(),
                    }])
                }
            }
            "response.web_search_call.completed"
            | "response.file_search_call.completed"
            | "response.code_interpreter_call.completed"
            | "response.image_generation_call.completed" => self.complete_builtin(event),
            "response.completed" => self.response_completed(event),
            "response.incomplete" => self.response_incomplete(event),
            _ => Ok(vec![ProviderEvent::Unknown {
                event_type: event_type.to_owned(),
            }]),
        }
    }

    fn response_created(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let response = event.get("response").ok_or(ProviderError::Rejected)?;
        let response_id = required_string(response, "id")?;
        if self.started
            || self.completed
            || !valid_responses_reference(&response_id)
            || !response
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| super::http::echoed_model_matches(&self.expected_model, model))
        {
            return Err(ProviderError::Rejected);
        }
        self.started = true;
        self.response_id = Some(response_id.clone());
        Ok(vec![ProviderEvent::ResponseStarted {
            response_id: Some(response_id),
        }])
    }

    fn response_completed(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let response = event.get("response").ok_or(ProviderError::Rejected)?;
        let response_id = required_string(response, "id")?;
        if response_id != self.response_id.as_deref().ok_or(ProviderError::Rejected)?
            || !response
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| super::http::echoed_model_matches(&self.expected_model, model))
            || response.get("status").and_then(Value::as_str) != Some("completed")
            || self
                .function_calls
                .values()
                .any(|state| !self.completed_calls.contains(&state.call_id))
            || self
                .builtin_calls
                .values()
                .any(|(call_id, _)| !self.completed_calls.contains(call_id))
        {
            return Err(ProviderError::Rejected);
        }
        let terminal = self.terminal_events(response, response_id)?;
        // Every request finished in a completed response, so the held
        // requests are released in their original order.
        let mut events = std::mem::take(&mut self.held_tool_events);
        events.extend(terminal);
        self.completed = true;
        Ok(events)
    }

    /// Completes a response that stopped at the output-token limit.
    ///
    /// The provider spent the tokens and ended the response early, so the
    /// turn completes metered with what was said and a visible notice that
    /// counts against the visible-text bound. Every function-call request in
    /// it is dropped and never dispatched: the stop can cut its arguments off,
    /// and a stored response that holds such a call is never continued from,
    /// because no tool result can follow a turn without tool calls. Any other
    /// incomplete reason, such as a content filter, is refused, as is a
    /// provider-run built-in call that did not finish.
    fn response_incomplete(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let response = event.get("response").ok_or(ProviderError::Rejected)?;
        let response_id = required_string(response, "id")?;
        if response_id != self.response_id.as_deref().ok_or(ProviderError::Rejected)?
            || !response
                .get("model")
                .and_then(Value::as_str)
                .is_some_and(|model| super::http::echoed_model_matches(&self.expected_model, model))
            || response.get("status").and_then(Value::as_str) != Some("incomplete")
            || response
                .pointer("/incomplete_details/reason")
                .and_then(Value::as_str)
                != Some("max_output_tokens")
            || self
                .builtin_calls
                .values()
                .any(|(call_id, _)| !self.completed_calls.contains(call_id))
        {
            return Err(ProviderError::Rejected);
        }
        let terminal = self.terminal_events(response, response_id)?;
        let dropped = !self.function_calls.is_empty();
        self.held_tool_events.clear();
        let mut text = String::new();
        if self.answered_text {
            text.push_str("\n\n");
        }
        text.push_str(OUTPUT_LIMIT_NOTICE);
        if dropped {
            text.push_str(DROPPED_TOOL_NOTICE);
        }
        // The notice is visible text and counts against the same bound.
        self.record_visible_bytes(text.len())?;
        self.completed = true;
        let mut events = vec![ProviderEvent::TextDelta { text }];
        events.extend(terminal);
        Ok(events)
    }

    /// Exact usage and the terminal event of a finished response.
    fn terminal_events(
        &self,
        response: &Value,
        response_id: String,
    ) -> Result<[ProviderEvent; 2], ProviderError> {
        let usage = response.get("usage").ok_or(ProviderError::Rejected)?;
        let input_tokens = required_u64(usage, "input_tokens")?;
        let output_tokens = required_u64(usage, "output_tokens")?;
        let cached_input_tokens =
            optional_nested_u64(usage, &["input_tokens_details", "cached_tokens"])?;
        if cached_input_tokens > input_tokens
            || self
                .maximum_output_tokens
                .is_some_and(|maximum| output_tokens > maximum)
        {
            return Err(ProviderError::Rejected);
        }
        Ok([
            ProviderEvent::Usage {
                input_tokens,
                output_tokens,
                cached_input_tokens,
            },
            ProviderEvent::ResponseCompleted {
                response_id: Some(response_id),
            },
        ])
    }

    fn record_visible_bytes(&mut self, additional: usize) -> Result<(), ProviderError> {
        self.visible_bytes = self
            .visible_bytes
            .checked_add(additional)
            .filter(|bytes| *bytes <= MAXIMUM_RESPONSES_VISIBLE_BYTES)
            .ok_or(ProviderError::Rejected)?;
        Ok(())
    }

    fn finish(&self) -> Result<(), ProviderError> {
        if self.started && self.completed {
            Ok(())
        } else {
            Err(ProviderError::Unavailable)
        }
    }

    fn output_item_added(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let item = event.get("item").ok_or(ProviderError::Rejected)?;
        let item_type = required_string(item, "type")?;
        let item_id = required_string(item, "id")?;
        if !valid_responses_reference(&item_id)
            || self.function_calls.contains_key(&item_id)
            || self.builtin_calls.contains_key(&item_id)
            || self.message_output_indices.contains_key(&item_id)
        {
            return Err(ProviderError::Rejected);
        }
        if item_type == "function_call" {
            let provider_name = required_string(item, "name")?;
            let binding = self
                .tool_bindings
                .get(&provider_name)
                .ok_or(ProviderError::Rejected)?
                .clone();
            let call_id = required_string(item, "call_id")?;
            if self.seen_call_ids.len() >= MAXIMUM_RESPONSES_TOOL_CALLS
                || !valid_responses_reference(&call_id)
                || !self.seen_call_ids.insert(call_id.clone())
            {
                return Err(ProviderError::Rejected);
            }
            self.function_calls.insert(
                item_id,
                FunctionCallState {
                    call_id: call_id.clone(),
                    arguments: match item.get("arguments") {
                        None => String::new(),
                        Some(value) => value
                            .as_str()
                            .filter(|value| value.len() <= MAXIMUM_RESPONSES_TOOL_ARGUMENT_BYTES)
                            .ok_or(ProviderError::Rejected)?
                            .to_owned(),
                    },
                    projection: binding.projection,
                },
            );
            self.held_tool_events.push(ProviderEvent::ToolCallStarted {
                call_id,
                tool_id: binding.tool_id,
            });
            return Ok(Vec::new());
        }
        if item_type == "message" {
            if item.get("role").and_then(Value::as_str) != Some("assistant") {
                return Err(ProviderError::Rejected);
            }
            self.message_output_indices
                .insert(item_id, required_u32(event, "output_index")?);
            return Ok(Vec::new());
        }
        if let Some(kind) = builtin_kind(&item_type) {
            if !self.allowed_builtin_kinds.contains(kind) {
                return Err(ProviderError::Rejected);
            }
            let call_id = item
                .get("call_id")
                .or_else(|| item.get("id"))
                .and_then(Value::as_str)
                .ok_or(ProviderError::Rejected)?
                .to_owned();
            if self.seen_call_ids.len() >= MAXIMUM_RESPONSES_TOOL_CALLS
                || !valid_responses_reference(&call_id)
                || !self.seen_call_ids.insert(call_id.clone())
            {
                return Err(ProviderError::Rejected);
            }
            self.builtin_calls
                .insert(item_id, (call_id.clone(), kind.to_owned()));
            return Ok(vec![ProviderEvent::BuiltinToolStarted {
                call_id,
                kind: kind.to_owned(),
            }]);
        }
        Ok(Vec::new())
    }

    fn output_item_done(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let item = event.get("item").ok_or(ProviderError::Rejected)?;
        match item.get("type").and_then(Value::as_str) {
            Some("function_call") => {
                let item_id = required_string(item, "id")?;
                let arguments = required_string(item, "arguments")?;
                self.complete_function(&item_id, &arguments)
            }
            Some(item_type) if builtin_kind(item_type).is_some() => {
                self.complete_builtin_item(item)
            }
            _ => Ok(Vec::new()),
        }
    }

    fn complete_function(
        &mut self,
        item_id: &str,
        arguments: &str,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let state = self
            .function_calls
            .get(item_id)
            .ok_or(ProviderError::Rejected)?;
        if arguments.len() > MAXIMUM_RESPONSES_TOOL_ARGUMENT_BYTES
            || (!state.arguments.is_empty() && state.arguments != arguments)
        {
            return Err(ProviderError::Rejected);
        }
        let arguments: Value =
            serde_json::from_str(arguments).map_err(|_| ProviderError::Rejected)?;
        if !arguments.is_object() {
            return Err(ProviderError::Rejected);
        }
        let arguments = state
            .projection
            .as_ref()
            .map_or(Ok(arguments.clone()), |projection| {
                projection.normalize_arguments(&arguments)
            })?;
        if !self.completed_calls.insert(state.call_id.clone()) {
            return Ok(Vec::new());
        }
        self.held_tool_events
            .push(ProviderEvent::ToolCallCompleted {
                call_id: state.call_id.clone(),
                arguments,
            });
        Ok(Vec::new())
    }

    fn complete_builtin(&mut self, event: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let item_id = event
            .get("item_id")
            .or_else(|| event.get("id"))
            .and_then(Value::as_str)
            .ok_or(ProviderError::Rejected)?;
        self.emit_builtin_completion(item_id)
    }

    fn complete_builtin_item(&mut self, item: &Value) -> Result<Vec<ProviderEvent>, ProviderError> {
        let item_id = required_string(item, "id")?;
        self.emit_builtin_completion(&item_id)
    }

    fn emit_builtin_completion(
        &mut self,
        item_id: &str,
    ) -> Result<Vec<ProviderEvent>, ProviderError> {
        let (call_id, kind) = self
            .builtin_calls
            .get(item_id)
            .ok_or(ProviderError::Rejected)?;
        if !self.completed_calls.insert(call_id.clone()) {
            return Ok(Vec::new());
        }
        Ok(vec![ProviderEvent::BuiltinToolCompleted {
            call_id: call_id.clone(),
            result: json!({"kind": kind, "status": "completed"}),
        }])
    }
}

fn required_string(value: &Value, field: &str) -> Result<String, ProviderError> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(ProviderError::Rejected)
}

fn required_u64(value: &Value, field: &str) -> Result<u64, ProviderError> {
    value
        .get(field)
        .and_then(Value::as_u64)
        .ok_or(ProviderError::Rejected)
}

fn required_u32(value: &Value, field: &str) -> Result<u32, ProviderError> {
    let value = required_u64(value, field)?;
    u32::try_from(value).map_err(|_| ProviderError::Rejected)
}

fn normalize_openai_citation(
    annotation: &Value,
    output_item_id: &str,
    output_index: u32,
    content_index: u32,
    maximum_end: Option<u32>,
) -> Result<ProviderCitation, ProviderError> {
    let title = match annotation.get("title") {
        None | Some(Value::Null) => None,
        Some(Value::String(title)) => Some(title.clone()),
        _ => return Err(ProviderError::Rejected),
    };
    let start_index = required_u32(annotation, "start_index")?;
    let end_index = required_u32(annotation, "end_index")?;
    if maximum_end.is_some_and(|maximum| end_index > maximum) {
        return Err(ProviderError::Rejected);
    }
    ProviderCitation::new(
        required_string(annotation, "url")?,
        title,
        output_item_id.to_owned(),
        output_index,
        content_index,
        start_index,
        end_index,
    )
}

fn optional_nested_u64(value: &Value, path: &[&str]) -> Result<u64, ProviderError> {
    let mut current = value;
    for segment in path {
        let object = current.as_object().ok_or(ProviderError::Rejected)?;
        let Some(next) = object.get(*segment) else {
            return Ok(0);
        };
        if next.is_null() {
            return Ok(0);
        }
        current = next;
    }
    current.as_u64().ok_or(ProviderError::Rejected)
}

fn valid_responses_reference(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1_024
        && value
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'"' | b'\\'))
}

fn valid_responses_event_type(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 200
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
}

fn openai_stream_error(event: &Value) -> ProviderError {
    match event
        .pointer("/response/error/code")
        .or_else(|| event.pointer("/error/code"))
        .or_else(|| event.get("code"))
        .and_then(Value::as_str)
    {
        Some("rate_limit_exceeded" | "insufficient_quota") => ProviderError::RateLimited,
        _ => ProviderError::Rejected,
    }
}

fn builtin_kind(item_type: &str) -> Option<&'static str> {
    match item_type {
        "web_search_call" => Some("web_search"),
        "file_search_call" => Some("file_search"),
        "code_interpreter_call" => Some("code_interpreter"),
        "image_generation_call" => Some("image_generation"),
        _ => None,
    }
}

fn model_builtin_kind(tool: &ModelBuiltinTool) -> &'static str {
    match tool {
        ModelBuiltinTool::WebSearch { .. } => "web_search",
        ModelBuiltinTool::FileSearch { .. } => "file_search",
        ModelBuiltinTool::CodeInterpreter => "code_interpreter",
        ModelBuiltinTool::ImageGeneration => "image_generation",
    }
}

#[cfg(all(test, feature = "provider-openai-core"))]
mod tests {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use async_trait::async_trait;
    use futures::TryStreamExt;
    use secrecy::SecretString;
    use sha2::Digest;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;
    use crate::{
        AI_EGRESS_RETENTION_PROVIDER_RESPONSE, AiBudgetAmounts, AiBudgetReservation,
        AiBudgetReservationId, AiDataSourceRef, AiDestinationTrust, AiEgressCapability,
        AiEgressDecision, AiEgressManifest, AiRunId, AiScope, AiSessionId, AiSourceTrust,
        DataClassification, SecretError,
    };

    struct TestSecrets(SecretRef, String);

    struct CountingSecrets {
        reference: SecretRef,
        resolves: AtomicUsize,
    }

    struct LiveFileSecrets(SecretRef, PathBuf);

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

    async fn mock_server(body: &'static str) -> (String, tokio::task::JoinHandle<()>) {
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

    async fn file_mock_server(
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

    async fn background_mock_server(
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

    async fn background_retrieval_mock_server(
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

    fn background_retrieval_binding(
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

    fn background_retrieval_context(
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

    fn background_context(model: &str, estimated_bytes: u64) -> ProviderRequestContext {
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

    #[tokio::test]
    async fn exact_background_submission_is_bounded_and_metadata_bound() {
        let reference =
            SecretRef::parse("openai/background-test").expect("test secret reference should parse");
        let (endpoint, server) = background_mock_server(false).await;
        let provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("background provider should build");
        let request = ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Respond eventually.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic background input".to_owned(),
            }],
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
        let submission_id = uuid::Uuid::new_v4();
        let binding =
            ProviderBackgroundBinding::new(submission_id, "a".repeat(64), "profile-1".to_owned());
        let debug = format!("{binding:?}");
        assert!(!debug.contains(&submission_id.to_string()));
        assert!(!debug.contains(&"a".repeat(64)));
        let estimated_bytes = request.conservative_egress_bytes();
        let acknowledgement = provider
            .submit_background(
                request.into(),
                background_context("test-model", estimated_bytes),
                binding,
            )
            .await
            .expect("exact background request should be accepted");
        assert_eq!(acknowledgement.response_id(), "resp_background_exact_1");
        assert_eq!(acknowledgement.status(), "queued");
        assert_eq!(acknowledgement.provider_model(), "test-model");
        assert_eq!(acknowledgement.maximum_output_tokens(), 32);
        assert!(!acknowledgement.provider_store());
        assert!(!format!("{acknowledgement:?}").contains("resp_background_exact_1"));
        let body = server.await.expect("background server should finish");
        assert_eq!(body["background"], true);
        assert_eq!(body["stream"], false);
        assert_eq!(body["store"], false);
        assert_eq!(
            body["metadata"]["graphql_orm_ai_submission"],
            submission_id.to_string()
        );
        assert_eq!(body["metadata"]["graphql_orm_ai_binding"], "a".repeat(64));
    }

    #[tokio::test]
    async fn background_submission_rejects_swapped_storage_acknowledgement() {
        let reference = SecretRef::parse("openai/background-storage-swap-test")
            .expect("test secret reference should parse");
        let (endpoint, server) = background_mock_server(true).await;
        let provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("background provider should build");
        let request = ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Respond eventually.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic background input".to_owned(),
            }],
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
        let binding = ProviderBackgroundBinding::new(
            uuid::Uuid::new_v4(),
            "b".repeat(64),
            "profile-1".to_owned(),
        );
        let estimated_bytes = request.conservative_egress_bytes();

        assert!(matches!(
            provider
                .submit_background(
                    request.into(),
                    background_context("test-model", estimated_bytes),
                    binding,
                )
                .await,
            Err(ProviderError::Rejected)
        ));
        server.await.expect("background server should finish");
    }

    #[tokio::test]
    async fn exact_background_retrieval_uses_bound_get_and_normalizes_visible_output() {
        let binding = background_retrieval_binding(64 * 1024, 16 * 1024);
        let response = json!({
            "id": binding.response_id(),
            "object": "response",
            "created_at": binding.provider_created_at(),
            "status": "completed",
            "background": true,
            "model": binding.provider_model(),
            "max_output_tokens": binding.maximum_output_tokens(),
            "store": binding.provider_store(),
            "metadata": {
                "graphql_orm_ai_submission": binding.submission_id().to_string(),
                "graphql_orm_ai_binding": binding.submission_key(),
            },
            "output": [
                {
                    "type": "reasoning",
                    "id": "rs_background_1",
                    "summary": [{"type": "summary_text", "text": "Visible summary."}]
                },
                {
                    "type": "message",
                    "id": "msg_background_1",
                    "status": "completed",
                    "role": "assistant",
                    "content": [{
                        "type": "output_text",
                        "text": "Bound answer.",
                        "annotations": [{
                            "type": "url_citation",
                            "start_index": 0,
                            "end_index": 5,
                            "url": "https://example.invalid/source",
                            "title": "Synthetic source"
                        }]
                    }]
                }
            ],
            "usage": {
                "input_tokens": 12,
                "output_tokens": 7,
                "total_tokens": 19,
                "input_tokens_details": {"cached_tokens": 2},
                "output_tokens_details": {"reasoning_tokens": 3}
            }
        });
        let (endpoint, server) = background_retrieval_mock_server(response).await;
        let reference = SecretRef::parse("openai/background-retrieval-test")
            .expect("test secret reference should parse");
        let provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("background provider should build");
        let observation = provider
            .retrieve_background(
                binding.clone(),
                background_retrieval_context(&binding, "profile-1"),
            )
            .await
            .expect("exact background response should normalize");

        assert_eq!(observation.status(), ProviderBackgroundStatus::Completed);
        assert_eq!(
            observation.usage(),
            Some(ProviderBackgroundUsage::new(12, 7, 2))
        );
        assert_eq!(
            observation.events(),
            &[
                ProviderEvent::ResponseStarted {
                    response_id: Some("resp_background_exact_1".to_owned()),
                },
                ProviderEvent::ReasoningSummaryDelta {
                    text: "Visible summary.".to_owned(),
                },
                ProviderEvent::TextDelta {
                    text: "Bound answer.".to_owned(),
                },
                ProviderEvent::Citation {
                    citation: ProviderCitation::new(
                        "https://example.invalid/source".to_owned(),
                        Some("Synthetic source".to_owned()),
                        "msg_background_1".to_owned(),
                        1,
                        0,
                        0,
                        5,
                    )
                    .expect("background citation should validate"),
                },
                ProviderEvent::Usage {
                    input_tokens: 12,
                    output_tokens: 7,
                    cached_input_tokens: 2,
                },
                ProviderEvent::ResponseCompleted {
                    response_id: Some("resp_background_exact_1".to_owned()),
                },
            ]
        );
        assert_eq!(
            server.await.expect("retrieval server should finish"),
            "GET /v1/responses/resp_background_exact_1 HTTP/1.1"
        );
        let debug = format!("{observation:?}");
        assert!(!debug.contains("Bound answer."));
        assert!(!format!("{binding:?}").contains("resp_background_exact_1"));
    }

    #[tokio::test]
    async fn background_retrieval_rejects_profile_swap_before_credential_resolution() {
        let reference = SecretRef::parse("openai/background-retrieval-profile-swap")
            .expect("test secret reference should parse");
        let secrets = Arc::new(CountingSecrets {
            reference: reference.clone(),
            resolves: AtomicUsize::new(0),
        });
        let provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference),
            secrets.clone(),
            "http://127.0.0.1:1/v1/responses".to_owned(),
        )
        .expect("background provider should build");
        let binding = background_retrieval_binding(64 * 1024, 16 * 1024);

        assert!(matches!(
            provider
                .retrieve_background(
                    binding.clone(),
                    background_retrieval_context(&binding, "profile-swapped"),
                )
                .await,
            Err(ProviderError::EgressDenied)
        ));
        assert_eq!(secrets.resolves.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn background_retrieval_rejects_full_body_overflow() {
        let binding = background_retrieval_binding(128, 64);
        let response = json!({
            "id": binding.response_id(),
            "object": "response",
            "created_at": binding.provider_created_at(),
            "status": "queued",
            "background": true,
            "model": binding.provider_model(),
            "max_output_tokens": binding.maximum_output_tokens(),
            "store": binding.provider_store(),
            "metadata": {
                "graphql_orm_ai_submission": binding.submission_id().to_string(),
                "graphql_orm_ai_binding": binding.submission_key(),
            },
            "output": [],
            "usage": null
        });
        let (endpoint, server) = background_retrieval_mock_server(response).await;
        let reference = SecretRef::parse("openai/background-retrieval-body-bound")
            .expect("test secret reference should parse");
        let provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("background provider should build");

        assert!(matches!(
            provider
                .retrieve_background(
                    binding.clone(),
                    background_retrieval_context(&binding, "profile-1"),
                )
                .await,
            Err(ProviderError::Rejected)
        ));
        assert_eq!(
            server.await.expect("retrieval server should finish"),
            "GET /v1/responses/resp_background_exact_1 HTTP/1.1"
        );
    }

    #[test]
    fn background_retrieval_rejects_unreviewed_output_and_usage_or_visible_overflow() {
        let binding = background_retrieval_binding(64 * 1024, 8);
        let base = json!({
            "id": binding.response_id(),
            "object": "response",
            "created_at": binding.provider_created_at(),
            "status": "completed",
            "background": true,
            "model": binding.provider_model(),
            "max_output_tokens": binding.maximum_output_tokens(),
            "store": binding.provider_store(),
            "metadata": {
                "graphql_orm_ai_submission": binding.submission_id().to_string(),
                "graphql_orm_ai_binding": binding.submission_key(),
            },
            "output": [{
                "type": "function_call",
                "id": "fc_background_1",
                "call_id": "call_background_1",
                "name": "unreviewed",
                "arguments": "{}"
            }],
            "usage": {
                "input_tokens": 2,
                "output_tokens": 1,
                "total_tokens": 3,
                "input_tokens_details": {"cached_tokens": 0},
                "output_tokens_details": {"reasoning_tokens": 0}
            }
        });
        assert!(matches!(
            normalize_background_response(&base, &binding),
            Err(ProviderError::Rejected)
        ));

        let mut oversized = base;
        oversized["output"] = json!([{
            "type": "message",
            "id": "msg_background_oversized",
            "status": "completed",
            "role": "assistant",
            "content": [{
                "type": "output_text",
                "text": "more-than-eight",
                "annotations": []
            }]
        }]);
        assert!(matches!(
            normalize_background_response(&oversized, &binding),
            Err(ProviderError::Rejected)
        ));

        let mut malformed_usage = oversized;
        malformed_usage["output"] = json!([]);
        malformed_usage["usage"]["input_tokens_details"]["cached_tokens"] = json!(3);
        assert!(matches!(
            normalize_background_response(&malformed_usage, &binding),
            Err(ProviderError::Rejected)
        ));
    }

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
        let reference = SecretRef::parse("openai/continuation-test")
            .expect("test secret reference should parse");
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
        let reference = SecretRef::parse("openai/builtin-limit-test")
            .expect("test secret reference should parse");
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
        let reference = SecretRef::parse("openai/mixed-tools-test")
            .expect("test secret reference should parse");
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
    fn stream_normalizer_accepts_a_dated_snapshot_echo_of_the_requested_model() {
        let normalizer = || {
            OpenAiEventNormalizer::new(
                "test-model".to_owned(),
                Some(32),
                BTreeMap::new(),
                BTreeSet::new(),
                None,
            )
        };
        let mut dated = normalizer();
        dated
            .normalize(&json!({
                "type": "response.created",
                "response": {"id": "resp-test", "model": "test-model-2025-01-01"}
            }))
            .expect("a dated snapshot of the requested model starts the response");
        let events = dated
            .normalize(&json!({
                "type": "response.completed",
                "response": {
                    "id": "resp-test",
                    "model": "test-model-2025-01-01",
                    "status": "completed",
                    "usage": {"input_tokens": 2, "output_tokens": 1}
                }
            }))
            .expect("and completes it");
        assert!(matches!(
            events.last(),
            Some(ProviderEvent::ResponseCompleted { .. })
        ));
        for other in ["test-model-mini", "other-model", "test-model-2025-01"] {
            assert!(matches!(
                normalizer().normalize(&json!({
                    "type": "response.created",
                    "response": {"id": "resp-test", "model": other}
                })),
                Err(ProviderError::Rejected)
            ));
        }
    }

    #[test]
    fn stream_normalizer_bounds_requested_summaries_and_citation_provenance() {
        let created = json!({
            "type": "response.created",
            "response": {"id": "resp-test", "model": "test-model"}
        });
        let summary = json!({
            "type": "response.reasoning_summary_text.delta",
            "delta": "brief"
        });
        let mut disabled = OpenAiEventNormalizer::new(
            "test-model".to_owned(),
            Some(32),
            BTreeMap::new(),
            BTreeSet::new(),
            None,
        );
        disabled
            .normalize(&created)
            .expect("response start should normalize");
        assert!(matches!(
            disabled.normalize(&summary),
            Err(ProviderError::Rejected)
        ));

        let mut bounded = OpenAiEventNormalizer::new(
            "test-model".to_owned(),
            Some(32),
            BTreeMap::new(),
            BTreeSet::new(),
            Some(4),
        );
        bounded
            .normalize(&created)
            .expect("response start should normalize");
        assert!(matches!(
            bounded.normalize(&summary),
            Err(ProviderError::Rejected)
        ));

        let mut citation_normalizer = OpenAiEventNormalizer::new(
            "test-model".to_owned(),
            Some(32),
            BTreeMap::new(),
            BTreeSet::new(),
            None,
        );
        citation_normalizer
            .normalize(&created)
            .expect("response start should normalize");
        citation_normalizer
            .normalize(&json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": {
                    "type": "message",
                    "id": "msg-test",
                    "role": "assistant"
                }
            }))
            .expect("assistant item should bind citation provenance");
        let invalid = json!({
            "type": "response.output_text.annotation.added",
            "item_id": "msg-test",
            "output_index": 0,
            "content_index": 0,
            "annotation": {
                "type": "url_citation",
                "url": "http://example.com/source",
                "title": "Unsafe source",
                "start_index": 0,
                "end_index": 5
            }
        });
        assert!(matches!(
            citation_normalizer.normalize(&invalid),
            Err(ProviderError::Rejected)
        ));
        let valid = json!({
            "type": "response.output_text.annotation.added",
            "item_id": "msg-test",
            "output_index": 0,
            "content_index": 0,
            "annotation": {
                "type": "url_citation",
                "url": "https://example.com/source",
                "title": "Reviewed display source",
                "start_index": 0,
                "end_index": 5
            }
        });
        let events = citation_normalizer
            .normalize(&valid)
            .expect("safe exact citation should normalize");
        let [ProviderEvent::Citation { citation }] = events.as_slice() else {
            panic!("expected one citation event");
        };
        assert_eq!(citation.source_url(), "https://example.com/source");
        assert_eq!(citation.output_item_id(), "msg-test");
        assert_eq!(citation.output_index(), 0);
        assert_eq!(citation.content_index(), 0);
        assert_eq!((citation.start_index(), citation.end_index()), (0, 5));
    }

    #[tokio::test]
    async fn exact_file_deletion_requires_authoritative_absence() {
        let file_id = "file-maintenance_test";
        let deleted = format!(r#"{{"id":"{file_id}","object":"file","deleted":true}}"#);
        let (endpoint, server) = file_mock_server(vec![
            ("200 OK".to_owned(), deleted),
            (
                "404 Not Found".to_owned(),
                r#"{"error":{"code":"not_found"}}"#.to_owned(),
            ),
        ])
        .await;
        let reference = SecretRef::parse("openai/file-maintenance-test")
            .expect("test secret reference should parse");
        let service = OpenAiFileDeletionService::for_loopback_test(
            "profile-openai",
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("file deletion service should build");
        let request = AiProviderFileDeletionRequest::new(
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            "provider_file".to_owned(),
            ProviderKind::OpenAi,
            "profile-openai".to_owned(),
            file_id.to_owned(),
        );
        let request_debug = format!("{request:?}");
        assert!(!request_debug.contains("profile-openai"));
        assert!(!request_debug.contains(file_id));

        service
            .delete_and_confirm_absent(&request)
            .await
            .expect("exact deletion plus not-found retrieval should confirm absence");
        let requests = server.await.expect("file server should finish");
        assert_eq!(
            requests,
            vec![
                format!("DELETE /v1/files/{file_id} HTTP/1.1"),
                format!("GET /v1/files/{file_id} HTTP/1.1"),
            ]
        );
        let debug = format!("{service:?}");
        assert!(!debug.contains("profile-openai"));
        assert!(!debug.contains("file-maintenance-test"));
        assert!(!debug.contains("not-a-real-key"));
    }

    #[tokio::test]
    async fn a_file_404_never_proves_absence_even_after_recorded_expiry() {
        // A credential that now addresses another project gets the same 404
        // while the file still exists, whatever the local record says.
        for (previous, expires) in [
            (true, Some(101)),
            (true, Some(100)),
            (true, None),
            (false, Some(100)),
            (false, Some(99)),
            (false, Some(101)),
            (false, None),
        ] {
            let (endpoint, server) = file_mock_server(vec![(
                "404 Not Found".to_owned(),
                r#"{"error":{"code":"not_found"}}"#.to_owned(),
            )])
            .await;
            let reference = SecretRef::parse("openai/file-proof-test").unwrap();
            let service = OpenAiFileDeletionService::for_loopback_test(
                "profile-openai",
                OpenAiProviderConfig::new(reference.clone()),
                Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
                endpoint,
            )
            .unwrap();
            let request = AiProviderFileDeletionRequest::new(
                uuid::Uuid::new_v4(),
                uuid::Uuid::new_v4(),
                "provider_file".to_owned(),
                ProviderKind::OpenAi,
                "profile-openai".to_owned(),
                "file-proof".to_owned(),
            )
            .with_cleanup_evidence(previous, expires, 100);
            assert!(
                service.delete_and_confirm_absent(&request).await.is_err(),
                "previous={previous}, expiry={expires:?}"
            );
            assert_eq!(
                server.await.unwrap(),
                vec!["DELETE /v1/files/file-proof HTTP/1.1"]
            );
        }
    }

    fn stored_response_service(files_endpoint: &str) -> OpenAiStoredResponseDeletionService {
        let reference =
            SecretRef::parse("openai/response-delete-test").expect("test reference should parse");
        OpenAiStoredResponseDeletionService::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            files_endpoint.replace("/v1/files", "/v1/responses"),
        )
        .expect("stored-response deletion service should build")
    }

    #[tokio::test]
    async fn stored_response_deletion_requires_acknowledgement_and_confirmed_absence() {
        let (endpoint, server) = file_mock_server(vec![
            (
                "200 OK".to_owned(),
                r#"{"id":"resp_stored_1","object":"response","deleted":true}"#.to_owned(),
            ),
            (
                "404 Not Found".to_owned(),
                r#"{"error":{"code":"not_found"}}"#.to_owned(),
            ),
        ])
        .await;
        let service = stored_response_service(&endpoint);
        assert!(matches!(
            service.delete_and_confirm_absent("resp_stored_1").await,
            Ok(OpenAiStoredResponseDeletion::DeletedAndConfirmedAbsent)
        ));
        assert_eq!(
            server.await.expect("server should finish"),
            vec![
                "DELETE /v1/responses/resp_stored_1 HTTP/1.1",
                "GET /v1/responses/resp_stored_1 HTTP/1.1",
            ]
        );
        assert!(!format!("{service:?}").contains("not-a-real-key"));
    }

    #[tokio::test]
    async fn stored_response_deletion_never_reports_unproven_absence() {
        // A first not-found is reported as unconfirmed, not as deleted.
        let (endpoint, server) = file_mock_server(vec![(
            "404 Not Found".to_owned(),
            r#"{"error":{"code":"not_found"}}"#.to_owned(),
        )])
        .await;
        assert!(matches!(
            stored_response_service(&endpoint)
                .delete_and_confirm_absent("resp_stored_1")
                .await,
            Ok(OpenAiStoredResponseDeletion::NotFoundUnconfirmed)
        ));
        assert_eq!(
            server.await.expect("server should finish"),
            vec!["DELETE /v1/responses/resp_stored_1 HTTP/1.1"]
        );

        // A mismatched or negative acknowledgement, and a response that is
        // still retrievable, all fail.
        for (acknowledgement, retrieval) in [
            (r#"{"id":"resp_other","deleted":true}"#, None),
            (r#"{"id":"resp_stored_1","deleted":false}"#, None),
            (
                r#"{"id":"resp_stored_1","deleted":true}"#,
                Some(("200 OK", r#"{"id":"resp_stored_1"}"#)),
            ),
        ] {
            let mut responses = vec![("200 OK".to_owned(), acknowledgement.to_owned())];
            if let Some((status, body)) = retrieval {
                responses.push((status.to_owned(), body.to_owned()));
            }
            let (endpoint, server) = file_mock_server(responses).await;
            assert!(matches!(
                stored_response_service(&endpoint)
                    .delete_and_confirm_absent("resp_stored_1")
                    .await,
                Err(AiError::ProviderFailed)
            ));
            server.await.expect("server should finish");
        }

        // A value that is not a response identifier never leaves the process.
        let service = stored_response_service("http://127.0.0.1:9/v1/files");
        for invalid in ["", "resp_", "file-abc", "resp_a/../b", "resp_a?x=1"] {
            assert!(matches!(
                service.delete_and_confirm_absent(invalid).await,
                Err(AiError::InvalidInput(_))
            ));
        }
    }

    #[tokio::test]
    async fn the_ledger_boundary_deletes_only_its_own_profile_and_never_trusts_a_404() {
        async fn ledger_delete(
            service: OpenAiStoredResponseDeletionService,
            request: crate::AiStoredProviderResponseDeletionRequest,
        ) -> Result<(), AiError> {
            crate::AiStoredProviderResponseDeletionService::delete_and_confirm_absent(
                &service, &request,
            )
            .await
        }
        let request = |profile: &str| {
            crate::AiStoredProviderResponseDeletionRequest::new(
                ProviderKind::OpenAi,
                profile.to_owned(),
                "resp_stored_1".to_owned(),
                false,
            )
        };
        let bound = |endpoint: &str| {
            stored_response_service(endpoint)
                .with_provider_profile_id("profile-openai")
                .expect("profile should validate")
        };
        // Unbound, or bound to another profile: refused before any request.
        let unbound = stored_response_service("http://127.0.0.1:9/v1/files");
        assert!(matches!(
            ledger_delete(unbound, request("profile-openai")).await,
            Err(AiError::InvalidConfiguration(_))
        ));
        assert!(
            ledger_delete(
                bound("http://127.0.0.1:9/v1/files"),
                request("profile-other")
            )
            .await
            .is_err()
        );
        for invalid in ["", " ", "a\nb"] {
            assert!(
                stored_response_service("http://127.0.0.1:9/v1/files")
                    .with_provider_profile_id(invalid)
                    .is_err()
            );
        }
        let other_kind = crate::AiStoredProviderResponseDeletionRequest::new(
            ProviderKind::Anthropic,
            "profile-openai".to_owned(),
            "resp_stored_1".to_owned(),
            false,
        );
        assert!(
            ledger_delete(bound("http://127.0.0.1:9/v1/files"), other_kind)
                .await
                .is_err()
        );

        // The owned profile: acknowledged delete plus not-found retrieval.
        let (endpoint, server) = file_mock_server(vec![
            (
                "200 OK".to_owned(),
                r#"{"id":"resp_stored_1","object":"response","deleted":true}"#.to_owned(),
            ),
            (
                "404 Not Found".to_owned(),
                r#"{"error":{"code":"not_found"}}"#.to_owned(),
            ),
        ])
        .await;
        ledger_delete(bound(&endpoint), request("profile-openai"))
            .await
            .expect("confirmed deletion");
        assert_eq!(
            server.await.unwrap(),
            vec![
                "DELETE /v1/responses/resp_stored_1 HTTP/1.1",
                "GET /v1/responses/resp_stored_1 HTTP/1.1",
            ]
        );

        // A not-found answer to the delete is not proof of absence.
        let (endpoint, server) = file_mock_server(vec![(
            "404 Not Found".to_owned(),
            r#"{"error":{"code":"not_found"}}"#.to_owned(),
        )])
        .await;
        assert!(
            ledger_delete(bound(&endpoint), request("profile-openai"))
                .await
                .is_err()
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn first_file_404_does_not_prove_absence() {
        let (endpoint, server) = file_mock_server(vec![(
            "404 Not Found".to_owned(),
            r#"{"error":{"code":"not_found"}}"#.to_owned(),
        )])
        .await;
        let reference =
            SecretRef::parse("openai/file-absent-test").expect("test reference should parse");
        let service = OpenAiFileDeletionService::for_loopback_test(
            "profile-openai",
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("file deletion service should build");
        let request = AiProviderFileDeletionRequest::new(
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            "provider_file".to_owned(),
            ProviderKind::OpenAi,
            "profile-openai".to_owned(),
            "file-already_absent".to_owned(),
        );
        assert!(service.delete_and_confirm_absent(&request).await.is_err());
        assert_eq!(
            server.await.expect("file server should finish"),
            vec!["DELETE /v1/files/file-already_absent HTTP/1.1"]
        );
    }

    #[tokio::test]
    async fn wrong_file_owner_fails_before_credential_resolution() {
        let reference =
            SecretRef::parse("openai/file-owner-test").expect("test reference should parse");
        let secrets = Arc::new(CountingSecrets {
            reference: reference.clone(),
            resolves: AtomicUsize::new(0),
        });
        let service = OpenAiFileDeletionService::for_loopback_test(
            "profile-openai",
            OpenAiProviderConfig::new(reference),
            secrets.clone(),
            "http://127.0.0.1:9/v1/files".to_owned(),
        )
        .expect("file deletion service should build");

        let wrong_provider = AiProviderFileDeletionRequest::new(
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            "provider_file".to_owned(),
            ProviderKind::Xai,
            "profile-openai".to_owned(),
            "file-wrong_provider".to_owned(),
        );
        assert!(matches!(
            service.delete_and_confirm_absent(&wrong_provider).await,
            Err(AiError::ProviderFailed)
        ));

        let wrong_profile = AiProviderFileDeletionRequest::new(
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            "provider_file".to_owned(),
            ProviderKind::OpenAi,
            "profile-other".to_owned(),
            "file-wrong_profile".to_owned(),
        );
        assert!(matches!(
            service.delete_and_confirm_absent(&wrong_profile).await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(secrets.resolves.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn ambiguous_file_deletion_responses_fail_closed() {
        let file_id = "file-ambiguous_test";
        let reference =
            SecretRef::parse("openai/file-ambiguous-test").expect("test reference should parse");
        let (endpoint, server) = file_mock_server(vec![(
            "200 OK".to_owned(),
            r#"{"id":"file-other","object":"file","deleted":true}"#.to_owned(),
        )])
        .await;
        let service = OpenAiFileDeletionService::for_loopback_test(
            "profile-openai",
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("file deletion service should build");
        let request = AiProviderFileDeletionRequest::new(
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            "provider_file".to_owned(),
            ProviderKind::OpenAi,
            "profile-openai".to_owned(),
            file_id.to_owned(),
        );
        assert!(matches!(
            service.delete_and_confirm_absent(&request).await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(
            server.await.expect("file server should finish"),
            vec![format!("DELETE /v1/files/{file_id} HTTP/1.1")]
        );

        let deleted = format!(r#"{{"id":"{file_id}","object":"file","deleted":true}}"#);
        let (endpoint, server) = file_mock_server(vec![
            ("200 OK".to_owned(), deleted),
            (
                "200 OK".to_owned(),
                r#"{"id":"file-ambiguous_test"}"#.to_owned(),
            ),
        ])
        .await;
        let reference = SecretRef::parse("openai/file-still-present-test")
            .expect("test reference should parse");
        let service = OpenAiFileDeletionService::for_loopback_test(
            "profile-openai",
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("file deletion service should build");
        assert!(matches!(
            service.delete_and_confirm_absent(&request).await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(server.await.expect("file server should finish").len(), 2);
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

    #[tokio::test]
    async fn retained_response_transport_requires_matching_egress_retention() {
        let reference =
            SecretRef::parse("openai/retention-test").expect("test secret reference should parse");
        let secrets: Arc<dyn AiSecretStore> =
            Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned()));
        let mut config = OpenAiProviderConfig::new(reference);
        config.store_responses = true;
        let provider =
            OpenAiProvider::new(config, secrets).expect("retained-response provider should build");
        let request = ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Respond briefly.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic hello".to_owned(),
            }],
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

        let estimated_bytes = request.conservative_egress_bytes();
        assert!(matches!(
            provider
                .stream(request.into(), context("test-model", estimated_bytes))
                .await,
            Err(ProviderError::EgressDenied)
        ));
    }

    #[tokio::test]
    async fn stateless_turns_surface_no_provider_response_id() {
        let sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_test\",\"model\":\"test-model\"}}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_test\",\"model\":\"test-model\",\"status\":\"completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":1}}}\n\n"
        );
        let (endpoint, server) = mock_server(sse).await;
        let reference = SecretRef::parse("openai/test").expect("reference should parse");
        let provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("provider should build");
        let request = ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Respond briefly.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic hello".to_owned(),
            }],
            continuation: None,
            continuation_mode: crate::ModelContinuationMode::StatelessReplay,
            tools: vec![],
            builtin_tools: vec![],
            maximum_builtin_tool_calls: None,
            reasoning_summary: ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(32),
        };
        let estimated_bytes = request.conservative_egress_bytes();
        let events = provider
            .stream(request.into(), context("test-model", estimated_bytes))
            .await
            .expect("stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("stream should normalize");
        server.await.expect("server task should finish");
        assert_eq!(
            events.first(),
            Some(&ProviderEvent::ResponseStarted { response_id: None })
        );
        assert_eq!(
            events.last(),
            Some(&ProviderEvent::ResponseCompleted { response_id: None })
        );
    }

    #[tokio::test]
    async fn responses_sse_is_normalized_without_retaining_secret_or_raw_body() {
        let sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_test\",\"model\":\"test-model\"}}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_test\",\"model\":\"test-model\",\"status\":\"completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":1,\"input_tokens_details\":{\"cached_tokens\":1}}}}\n\n"
        );
        let (endpoint, server) = mock_server(sse).await;
        let reference = SecretRef::parse("openai/test").expect("reference should parse");
        let provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("provider should build");
        let request = ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Respond briefly.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic hello".to_owned(),
            }],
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
        let estimated_bytes = request.conservative_egress_bytes();
        let events = provider
            .stream(request.into(), context("test-model", estimated_bytes))
            .await
            .expect("stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("stream should normalize");
        server.await.expect("server task should finish");

        assert_eq!(
            events,
            vec![
                ProviderEvent::ResponseStarted {
                    response_id: Some("resp_test".to_owned())
                },
                ProviderEvent::TextDelta {
                    text: "hello".to_owned()
                },
                ProviderEvent::Usage {
                    input_tokens: 3,
                    output_tokens: 1,
                    cached_input_tokens: 1
                },
                ProviderEvent::ResponseCompleted {
                    response_id: Some("resp_test".to_owned())
                }
            ]
        );
    }

    #[tokio::test]
    #[ignore = "explicit opt-in live OpenAI smoke test; synthetic text only"]
    async fn live_openai_synthetic_text_smoke_test() {
        let key_file = std::env::var_os("GRAPHQL_ORM_AI_OPENAI_KEY_FILE")
            .map(PathBuf::from)
            .expect("set GRAPHQL_ORM_AI_OPENAI_KEY_FILE for the ignored live test");
        let model =
            std::env::var("GRAPHQL_ORM_AI_OPENAI_MODEL").unwrap_or_else(|_| "gpt-5.4".to_owned());
        let reference = SecretRef::parse("openai/live-smoke").expect("reference should parse");
        let provider = OpenAiProvider::new(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(LiveFileSecrets(reference, key_file)),
        )
        .expect("provider should build");
        let request = ModelRequest {
            model: model.clone(),
            instructions: vec!["Reply with exactly the uppercase word OK.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "This is a synthetic provider smoke test.".to_owned(),
            }],
            continuation: None,
            continuation_mode: crate::ModelContinuationMode::ProviderRetained,
            tools: vec![],
            builtin_tools: vec![],
            maximum_builtin_tool_calls: None,
            reasoning_summary: ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(64),
        };
        let estimated_bytes = request.conservative_egress_bytes();
        let events = provider
            .stream(request.into(), context(&model, estimated_bytes))
            .await
            .expect("live stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("live stream should complete");

        assert!(events.iter().any(|event| matches!(
            event,
            ProviderEvent::ResponseCompleted {
                response_id: Some(_)
            }
        )));
        assert!(events.iter().any(|event| matches!(
            event,
            ProviderEvent::TextDelta { text } if !text.is_empty()
        )));
    }

    #[test]
    fn sse_decoder_handles_chunk_boundaries_and_crlf() {
        let mut decoder = SseDecoder::new(MAXIMUM_SSE_EVENT_BYTES);
        assert!(
            decoder
                .push(b"event: x\r\ndata: {\"type\":\"x\"")
                .expect("partial frame should buffer")
                .is_empty()
        );
        assert_eq!(
            decoder
                .push(b"}\r\n\r\n")
                .expect("completed frame should decode"),
            vec!["{\"type\":\"x\"}"]
        );
        assert!(decoder.finish().is_ok());
    }

    #[test]
    fn stream_quota_errors_are_safely_classified_as_rate_limited() {
        let event = json!({
            "type": "error",
            "error": {"code": "insufficient_quota", "message": "not retained"}
        });
        assert!(matches!(
            openai_stream_error(&event),
            ProviderError::RateLimited
        ));
    }

    #[test]
    fn unauthorized_http_status_is_safely_classified_as_credential_unavailable() {
        assert!(matches!(
            openai_http_error(reqwest::StatusCode::UNAUTHORIZED),
            Some(ProviderError::CredentialUnavailable)
        ));
    }

    /// #749 fixtures: a normalizer offering one function tool.
    fn incomplete_normalizer() -> OpenAiEventNormalizer {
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

    fn incomplete_event(reason: &str, output_tokens: u64) -> Value {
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

    fn normalize_sequence(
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

    fn visible_text(events: &[ProviderEvent]) -> String {
        events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn created_event() -> Value {
        json!({
            "type": "response.created",
            "response": {"id": "resp-cut", "model": "test-model"}
        })
    }

    #[test]
    fn an_output_limit_stop_completes_metered_with_a_visible_notice() {
        let events = normalize_sequence(
            &mut incomplete_normalizer(),
            &[
                created_event(),
                json!({"type": "response.output_text.delta", "delta": "partial answer"}),
                incomplete_event("max_output_tokens", 32),
            ],
        )
        .expect("an output-limit stop completes the turn");
        let text = visible_text(&events);
        assert!(text.starts_with("partial answer\n\n"), "{text:?}");
        assert!(text.contains("may be incomplete"), "{text:?}");
        assert!(!text.contains("no tool was run"), "{text:?}");
        assert_eq!(
            events[events.len() - 2..],
            [
                ProviderEvent::Usage {
                    input_tokens: 7,
                    output_tokens: 32,
                    cached_input_tokens: 2,
                },
                ProviderEvent::ResponseCompleted {
                    response_id: Some("resp-cut".to_owned()),
                },
            ]
        );
    }

    #[test]
    fn a_function_call_cut_off_by_the_output_limit_is_never_dispatched() {
        // One call whose arguments finished and one cut off mid-arguments:
        // the turn did not finish, so neither may run.
        let events = normalize_sequence(
            &mut incomplete_normalizer(),
            &[
                created_event(),
                json!({
                    "type": "response.output_item.added",
                    "output_index": 0,
                    "item": {"type": "function_call", "id": "fc-1", "call_id": "call-1", "name": "records_read"}
                }),
                json!({"type": "response.function_call_arguments.delta", "item_id": "fc-1", "delta": "{\"id\":1}"}),
                json!({"type": "response.function_call_arguments.done", "item_id": "fc-1", "arguments": "{\"id\":1}"}),
                json!({
                    "type": "response.output_item.added",
                    "output_index": 1,
                    "item": {"type": "function_call", "id": "fc-2", "call_id": "call-2", "name": "records_read"}
                }),
                json!({"type": "response.function_call_arguments.delta", "item_id": "fc-2", "delta": "{\"id\":"}),
                incomplete_event("max_output_tokens", 32),
            ],
        )
        .expect("a cut-off tool turn completes without the tool");
        assert!(
            !events.iter().any(|event| matches!(
                event,
                ProviderEvent::ToolCallStarted { .. }
                    | ProviderEvent::ToolArgumentsDelta { .. }
                    | ProviderEvent::ToolCallCompleted { .. }
            )),
            "{events:?}"
        );
        let text = visible_text(&events);
        assert!(text.contains("may be incomplete"), "{text:?}");
        assert!(text.contains("no tool was run"), "{text:?}");
        assert!(matches!(
            events.last(),
            Some(ProviderEvent::ResponseCompleted {
                response_id: Some(id)
            }) if id == "resp-cut"
        ));
    }

    #[test]
    fn complete_function_calls_are_released_in_order_only_on_completion() {
        let mut normalizer = incomplete_normalizer();
        let mut events = Vec::new();
        for event in [
            created_event(),
            json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": {"type": "function_call", "id": "fc-1", "call_id": "call-1", "name": "records_read"}
            }),
            json!({"type": "response.function_call_arguments.delta", "item_id": "fc-1", "delta": "{\"id\":1}"}),
            json!({"type": "response.function_call_arguments.done", "item_id": "fc-1", "arguments": "{\"id\":1}"}),
        ] {
            events.extend(normalizer.normalize(&event).expect("event normalizes"));
        }
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, ProviderEvent::ToolCallStarted { .. })),
            "a request is held until the response completes: {events:?}"
        );
        events.extend(
            normalizer
                .normalize(&json!({
                    "type": "response.completed",
                    "response": {
                        "id": "resp-cut",
                        "model": "test-model",
                        "status": "completed",
                        "usage": {"input_tokens": 7, "output_tokens": 5}
                    }
                }))
                .expect("a complete tool turn completes"),
        );
        normalizer.finish().expect("stream finished");
        assert!(matches!(
            events.as_slice(),
            [
                ProviderEvent::ResponseStarted { .. },
                ProviderEvent::ToolCallStarted { call_id: started, tool_id },
                ProviderEvent::ToolArgumentsDelta { call_id: delta, .. },
                ProviderEvent::ToolCallCompleted { call_id: completed, arguments },
                ProviderEvent::Usage { output_tokens: 5, .. },
                ProviderEvent::ResponseCompleted { .. },
            ] if started == "call-1"
                && delta == "call-1"
                && completed == "call-1"
                && tool_id == "records.read"
                && arguments == &json!({"id": 1})
        ));
    }

    #[test]
    fn other_incomplete_responses_and_overspent_usage_are_refused() {
        for reason in ["content_filter", "unknown_reason"] {
            assert!(matches!(
                normalize_sequence(
                    &mut incomplete_normalizer(),
                    &[created_event(), incomplete_event(reason, 3)],
                ),
                Err(ProviderError::Rejected)
            ));
        }
        // The output-limit stop still enforces the requested token bound.
        assert!(matches!(
            normalize_sequence(
                &mut incomplete_normalizer(),
                &[created_event(), incomplete_event("max_output_tokens", 33)],
            ),
            Err(ProviderError::Rejected)
        ));
        // A provider-run built-in call that did not finish is not metered by
        // guesswork; the turn is refused as before.
        let mut builtin = OpenAiEventNormalizer::new(
            "test-model".to_owned(),
            Some(32),
            BTreeMap::new(),
            BTreeSet::from(["web_search".to_owned()]),
            None,
        );
        assert!(matches!(
            normalize_sequence(
                &mut builtin,
                &[
                    created_event(),
                    json!({
                        "type": "response.output_item.added",
                        "output_index": 0,
                        "item": {"type": "web_search_call", "id": "ws-1"}
                    }),
                    incomplete_event("max_output_tokens", 3),
                ],
            ),
            Err(ProviderError::Rejected)
        ));
    }

    #[test]
    fn the_incomplete_notice_counts_against_the_visible_text_bound() {
        let mut normalizer = incomplete_normalizer();
        normalizer
            .normalize(&created_event())
            .expect("response starts");
        normalizer.visible_bytes = MAXIMUM_RESPONSES_VISIBLE_BYTES - 8;
        assert!(matches!(
            normalizer.normalize(&incomplete_event("max_output_tokens", 3)),
            Err(ProviderError::Rejected)
        ));
    }

    async fn incomplete_stream(
        store_responses: bool,
        continuation_mode: crate::ModelContinuationMode,
    ) -> Vec<ProviderEvent> {
        let sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_cut\",\"model\":\"test-model\"}}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"partial\"}\n\n",
            "event: response.incomplete\n",
            "data: {\"type\":\"response.incomplete\",\"response\":{\"id\":\"resp_cut\",\"model\":\"test-model\",\"status\":\"incomplete\",\"incomplete_details\":{\"reason\":\"max_output_tokens\"},\"usage\":{\"input_tokens\":3,\"output_tokens\":32}}}\n\n"
        );
        let (endpoint, server) = mock_server(sse).await;
        let reference = SecretRef::parse("openai/test").expect("reference should parse");
        let mut config = OpenAiProviderConfig::new(reference.clone());
        config.store_responses = store_responses;
        let provider = OpenAiProvider::for_loopback_test(
            config,
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("provider should build");
        let request = ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Respond briefly.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic hello".to_owned(),
            }],
            continuation: None,
            continuation_mode,
            tools: vec![],
            builtin_tools: vec![],
            maximum_builtin_tool_calls: None,
            reasoning_summary: ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(32),
        };
        let estimated_bytes = request.conservative_egress_bytes();
        let context = if store_responses {
            background_context("test-model", estimated_bytes)
        } else {
            context("test-model", estimated_bytes)
        };
        let events = provider
            .stream(request.into(), context)
            .await
            .expect("stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("an output-limit stop completes the stream");
        server.await.expect("server task should finish");
        events
    }

    #[tokio::test]
    async fn an_output_limit_stop_completes_in_both_continuation_modes() {
        // Provider-retained: the stored response keeps its ID, so the
        // stored-response ledger records it for deletion.
        let stored = incomplete_stream(true, crate::ModelContinuationMode::ProviderRetained).await;
        assert!(visible_text(&stored).contains("may be incomplete"));
        assert!(stored.contains(&ProviderEvent::Usage {
            input_tokens: 3,
            output_tokens: 32,
            cached_input_tokens: 0,
        }));
        assert_eq!(
            stored.last(),
            Some(&ProviderEvent::ResponseCompleted {
                response_id: Some("resp_cut".to_owned())
            })
        );
        // Stateless replay surfaces no response reference at all.
        let stateless =
            incomplete_stream(false, crate::ModelContinuationMode::StatelessReplay).await;
        assert!(visible_text(&stateless).contains("may be incomplete"));
        assert_eq!(
            stateless.last(),
            Some(&ProviderEvent::ResponseCompleted { response_id: None })
        );
        assert!(!stateless.iter().any(|event| matches!(
            event,
            ProviderEvent::ResponseStarted {
                response_id: Some(_)
            }
        )));
    }

    async fn mock_server_capturing(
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

    #[tokio::test]
    async fn empty_and_whitespace_secrets_are_refused() {
        let reference = SecretRef::parse("openai/empty-test").expect("reference should parse");
        let request = ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Respond briefly.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic hello".to_owned(),
            }],
            continuation: None,
            continuation_mode: crate::ModelContinuationMode::StatelessReplay,
            tools: vec![],
            builtin_tools: vec![],
            maximum_builtin_tool_calls: None,
            reasoning_summary: ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(32),
        };
        for bad_secret in ["", "   ", "\t "] {
            let (endpoint, _rx, server) =
                mock_server_capturing("text/event-stream", String::new()).await;
            let provider = OpenAiProvider::for_loopback_test(
                OpenAiProviderConfig::new(reference.clone()),
                Arc::new(TestSecrets(reference.clone(), bad_secret.to_owned())),
                endpoint,
            )
            .expect("provider should build");
            let ctx = context("test-model", request.conservative_egress_bytes());
            let result = provider.stream(request.clone().into(), ctx).await;
            server.abort();
            assert!(
                matches!(result, Err(ProviderError::InvalidConfiguration(_))),
                "empty or whitespace secret {bad_secret:?} must be refused"
            );
        }
    }

    #[tokio::test]
    async fn expired_entity_reference_deadline_sends_unavailable_marker() {
        let sse = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_ref\",\"model\":\"test-model\"}}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_ref\",\"model\":\"test-model\",\"status\":\"completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}}\n\n"
        )
        .to_owned();
        let base_request = ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Respond briefly.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic hello".to_owned(),
            }],
            continuation: None,
            continuation_mode: crate::ModelContinuationMode::StatelessReplay,
            tools: vec![],
            builtin_tools: vec![],
            maximum_builtin_tool_calls: None,
            reasoning_summary: ModelReasoningSummaryRequest::Disabled,
            reasoning_effort: crate::ModelReasoningEffort::Unspecified,
            output_schema: None,
            maximum_output_tokens: Some(32),
        };
        let mut dispatch = crate::ModelDispatchRequest::resolved_for_test(
            base_request,
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-1".to_owned(),
            },
            json!({"secret_note": "openai-resolved-sentinel"}),
        )
        .await;
        dispatch.expire_for_test();
        // 1. Default adapter (no opt-in) withholds even a fresh resolved entity
        // reference and sends the unavailable marker instead.
        let default_fresh_dispatch = crate::ModelDispatchRequest::resolved_for_test(
            ModelRequest {
                model: "test-model".to_owned(),
                instructions: vec!["Respond briefly.".to_owned()],
                input: vec![ModelInputBlock::Text {
                    text: "synthetic hello".to_owned(),
                }],
                continuation: None,
                continuation_mode: crate::ModelContinuationMode::StatelessReplay,
                tools: vec![],
                builtin_tools: vec![],
                maximum_builtin_tool_calls: None,
                reasoning_summary: ModelReasoningSummaryRequest::Disabled,
                reasoning_effort: crate::ModelReasoningEffort::Unspecified,
                output_schema: None,
                maximum_output_tokens: Some(32),
            },
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-default".to_owned(),
            },
            json!({"secret_note": "openai-default-off-sentinel"}),
        )
        .await;
        let (default_endpoint, default_rx, default_server) =
            mock_server_capturing("text/event-stream", sse.clone()).await;
        let reference = SecretRef::parse("openai/ref-test").expect("reference should parse");
        let default_provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
            default_endpoint,
        )
        .expect("provider should build");
        assert_eq!(default_provider.resolved_entity_reference_delivery(), None);
        let default_ctx = context(
            "test-model",
            default_fresh_dispatch.request().conservative_egress_bytes(),
        );
        let _events = default_provider
            .stream(default_fresh_dispatch, default_ctx)
            .await
            .expect("default provider sends unavailable marker")
            .try_collect::<Vec<_>>()
            .await
            .expect("stream completes");
        let default_captured = default_rx.await.expect("captured");
        default_server.await.expect("server completes");
        assert!(
            !default_captured.contains("openai-default-off-sentinel"),
            "default OpenAI provider must withhold resolved entity references: {default_captured}"
        );
        assert!(
            default_captured.contains("unavailable"),
            "default OpenAI provider must send unavailable marker: {default_captured}"
        );
        assert!(
            default_captured.contains("rec-default"),
            "default OpenAI unavailable marker must preserve reference id: {default_captured}"
        );
        assert!(
            default_captured.contains("Do not guess"),
            "default OpenAI unavailable marker must include handling instruction: {default_captured}"
        );

        // 2. Opted-in adapter degrades expired entity references to unavailable markers.
        let (endpoint, rx, server) = mock_server_capturing("text/event-stream", sse).await;
        let provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("provider should build")
        .with_resolved_entity_reference_delivery(Duration::from_secs(30))
        .expect("delivery age should validate");
        assert_eq!(
            provider.resolved_entity_reference_delivery(),
            Some(Duration::from_secs(30))
        );
        let ctx = context("test-model", dispatch.request().conservative_egress_bytes());
        let _events = provider
            .stream(dispatch, ctx)
            .await
            .expect("expired reference falls back to unavailable marker")
            .try_collect::<Vec<_>>()
            .await
            .expect("stream completes");
        let captured = rx.await.expect("captured");
        server.await.expect("server completes");
        assert!(
            !captured.contains("openai-resolved-sentinel"),
            "expired entity reference data must not be sent: {captured}"
        );
        assert!(
            captured.contains("unavailable"),
            "expired entity reference must degrade to unavailable marker: {captured}"
        );
        assert!(
            captured.contains("rec-1"),
            "expired OpenAI unavailable marker must preserve reference id: {captured}"
        );
        assert!(
            captured.contains("Do not guess"),
            "expired OpenAI unavailable marker must include handling instruction: {captured}"
        );

        // 3. Opted-in adapter delivers fresh resolved data.
        let fresh_dispatch = crate::ModelDispatchRequest::resolved_for_test(
            ModelRequest {
                model: "test-model".to_owned(),
                instructions: vec!["Respond briefly.".to_owned()],
                input: vec![ModelInputBlock::Text {
                    text: "synthetic hello".to_owned(),
                }],
                continuation: None,
                continuation_mode: crate::ModelContinuationMode::StatelessReplay,
                tools: vec![],
                builtin_tools: vec![],
                maximum_builtin_tool_calls: None,
                reasoning_summary: ModelReasoningSummaryRequest::Disabled,
                reasoning_effort: crate::ModelReasoningEffort::Unspecified,
                output_schema: None,
                maximum_output_tokens: Some(32),
            },
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-1".to_owned(),
            },
            json!({"secret_note": "openai-fresh-sentinel"}),
        )
        .await;
        let sse_fresh = concat!(
            "event: response.created\n",
            "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_fresh\",\"model\":\"test-model\"}}\n\n",
            "event: response.output_text.delta\n",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ok\"}\n\n",
            "event: response.completed\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_fresh\",\"model\":\"test-model\",\"status\":\"completed\",\"usage\":{\"input_tokens\":3,\"output_tokens\":2}}}\n\n"
        )
        .to_owned();
        let (endpoint, rx, server) = mock_server_capturing("text/event-stream", sse_fresh).await;
        let reference = SecretRef::parse("openai/ref-fresh").expect("reference should parse");
        let provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
            endpoint,
        )
        .expect("provider should build")
        .with_resolved_entity_reference_delivery(Duration::from_secs(30))
        .expect("delivery age should validate");
        let ctx = context(
            "test-model",
            fresh_dispatch.request().conservative_egress_bytes(),
        );
        let _events = provider
            .stream(fresh_dispatch, ctx)
            .await
            .expect("fresh reference should stream")
            .try_collect::<Vec<_>>()
            .await
            .expect("stream completes");
        let fresh_captured = rx.await.expect("captured");
        server.await.expect("server completes");
        assert!(
            fresh_captured.contains("openai-fresh-sentinel"),
            "opted-in fresh entity reference data must be sent: {fresh_captured}"
        );

        // 4. Background submission defaults to withholding resolved data and
        // honors explicit opt-in plus freshness expiration.
        let submission_id = uuid::Uuid::new_v4();
        let binding =
            ProviderBackgroundBinding::new(submission_id, "b".repeat(64), "profile-1".to_owned());
        let ack_body = json!({
            "id": "resp_bg_expired_1",
            "object": "response",
            "status": "queued",
            "created_at": 1_760_000_000,
            "model": "test-model",
            "background": true,
            "store": false,
            "max_output_tokens": 32,
            "metadata": {
                "graphql_orm_ai_submission": submission_id.to_string(),
                "graphql_orm_ai_binding": binding.submission_key(),
            }
        })
        .to_string();
        let (bg_default_endpoint, bg_default_rx, bg_default_server) =
            mock_server_capturing("application/json", ack_body.clone()).await;
        let bg_default_provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
            bg_default_endpoint,
        )
        .expect("background provider should build");
        let bg_default_dispatch = crate::ModelDispatchRequest::resolved_for_test(
            ModelRequest {
                model: "test-model".to_owned(),
                instructions: vec!["Respond eventually.".to_owned()],
                input: vec![ModelInputBlock::Text {
                    text: "synthetic background input".to_owned(),
                }],
                continuation: None,
                continuation_mode: crate::ModelContinuationMode::ProviderRetained,
                tools: vec![],
                builtin_tools: vec![],
                maximum_builtin_tool_calls: None,
                reasoning_summary: ModelReasoningSummaryRequest::Disabled,
                reasoning_effort: crate::ModelReasoningEffort::Unspecified,
                output_schema: None,
                maximum_output_tokens: Some(32),
            },
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-bg-default".to_owned(),
            },
            json!({"secret_note": "openai-bg-default-off-sentinel"}),
        )
        .await;
        let bg_default_bytes = bg_default_dispatch.request().conservative_egress_bytes();
        bg_default_provider
            .submit_background(
                bg_default_dispatch,
                background_context("test-model", bg_default_bytes),
                binding.clone(),
            )
            .await
            .expect("default background provider sends unavailable marker");
        let bg_default_captured = bg_default_rx.await.expect("captured");
        bg_default_server.await.expect("server completes");
        assert!(
            !bg_default_captured.contains("openai-bg-default-off-sentinel"),
            "default background provider must withhold resolved data: {bg_default_captured}"
        );
        assert!(
            bg_default_captured.contains("unavailable"),
            "default background provider must send unavailable marker: {bg_default_captured}"
        );
        assert!(
            bg_default_captured.contains("rec-bg-default"),
            "default background unavailable marker must preserve reference id: {bg_default_captured}"
        );
        assert!(
            bg_default_captured.contains("Do not guess"),
            "default background unavailable marker must include handling instruction: {bg_default_captured}"
        );

        let (bg_endpoint, bg_rx, bg_server) =
            mock_server_capturing("application/json", ack_body).await;
        let bg_provider = OpenAiProvider::for_loopback_test(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
            bg_endpoint,
        )
        .expect("background provider should build")
        .with_resolved_entity_reference_delivery(Duration::from_secs(30))
        .expect("delivery age should validate");
        let mut bg_dispatch = crate::ModelDispatchRequest::resolved_for_test(
            ModelRequest {
                model: "test-model".to_owned(),
                instructions: vec!["Respond eventually.".to_owned()],
                input: vec![ModelInputBlock::Text {
                    text: "synthetic background input".to_owned(),
                }],
                continuation: None,
                continuation_mode: crate::ModelContinuationMode::ProviderRetained,
                tools: vec![],
                builtin_tools: vec![],
                maximum_builtin_tool_calls: None,
                reasoning_summary: ModelReasoningSummaryRequest::Disabled,
                reasoning_effort: crate::ModelReasoningEffort::Unspecified,
                output_schema: None,
                maximum_output_tokens: Some(32),
            },
            crate::AiEntityReferenceInput {
                kind: "record".to_owned(),
                id: "rec-bg-1".to_owned(),
            },
            json!({"secret_note": "openai-bg-expired-sentinel"}),
        )
        .await;
        bg_dispatch.expire_for_test();
        let bg_bytes = bg_dispatch.request().conservative_egress_bytes();
        bg_provider
            .submit_background(
                bg_dispatch,
                background_context("test-model", bg_bytes),
                binding,
            )
            .await
            .expect("expired background reference falls back to unavailable marker");
        let bg_captured = bg_rx.await.expect("captured");
        bg_server.await.expect("server completes");
        assert!(
            !bg_captured.contains("openai-bg-expired-sentinel"),
            "expired background entity reference data must not be sent: {bg_captured}"
        );
        assert!(
            bg_captured.contains("unavailable"),
            "expired background entity reference must degrade to unavailable marker: {bg_captured}"
        );
        assert!(
            bg_captured.contains("rec-bg-1"),
            "expired background unavailable marker must preserve reference id: {bg_captured}"
        );
        assert!(
            bg_captured.contains("Do not guess"),
            "expired background unavailable marker must include handling instruction: {bg_captured}"
        );

        // Delivery-age validation rejects zero and > 60s, and deprecated alias
        // continues to opt in with the requested freshness bound.
        #[allow(deprecated)]
        let alias_checked = bg_default_provider
            .with_entity_reference_delivery_age(Duration::from_secs(15))
            .expect("deprecated alias must still opt in");
        assert_eq!(
            alias_checked.resolved_entity_reference_delivery(),
            Some(Duration::from_secs(15))
        );
        assert!(matches!(
            bg_provider.with_resolved_entity_reference_delivery(Duration::ZERO),
            Err(ProviderError::InvalidConfiguration(_))
        ));
        assert!(matches!(
            alias_checked.with_resolved_entity_reference_delivery(
                crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE + Duration::from_secs(1)
            ),
            Err(ProviderError::InvalidConfiguration(_))
        ));
    }

    #[tokio::test]
    async fn dns_resolver_hook_is_invoked_and_refuses_openai_provider_and_deletion_services() {
        struct DenyResolver(tokio::sync::Mutex<Vec<String>>);

        #[async_trait]
        impl AiProviderDnsResolver for DenyResolver {
            async fn resolve_host(
                &self,
                host: &str,
            ) -> Result<Vec<std::net::SocketAddr>, ProviderError> {
                self.0.lock().await.push(host.to_owned());
                Err(ProviderError::EgressDenied)
            }
        }

        let reference = SecretRef::parse("openai/dns-test").expect("reference should parse");
        let provider_resolver = Arc::new(DenyResolver(tokio::sync::Mutex::new(Vec::new())));
        let provider = OpenAiProvider::new(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
        )
        .expect("OpenAI provider should build")
        .with_dns_resolver(Arc::clone(&provider_resolver) as Arc<dyn AiProviderDnsResolver>)
        .expect("dns resolver should attach");
        let req = ModelRequest {
            model: "test-model".to_owned(),
            instructions: vec!["Respond briefly.".to_owned()],
            input: vec![ModelInputBlock::Text {
                text: "synthetic hello".to_owned(),
            }],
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
        let estimated_bytes = req.conservative_egress_bytes();
        let result = provider
            .stream(req.into(), context("test-model", estimated_bytes))
            .await;
        assert!(matches!(result, Err(ProviderError::EgressDenied)));
        assert_eq!(*provider_resolver.0.lock().await, vec!["api.openai.com"]);

        let file_resolver = Arc::new(DenyResolver(tokio::sync::Mutex::new(Vec::new())));
        let file_service = OpenAiFileDeletionService::new(
            "openai-profile",
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
        )
        .expect("file deletion service should build")
        .with_dns_resolver(Arc::clone(&file_resolver) as Arc<dyn AiProviderDnsResolver>)
        .expect("dns resolver should attach");
        let file_request = AiProviderFileDeletionRequest::new(
            uuid::Uuid::new_v4(),
            uuid::Uuid::new_v4(),
            "provider_file".to_owned(),
            ProviderKind::OpenAi,
            "openai-profile".to_owned(),
            "file-abc123".to_owned(),
        );
        assert!(matches!(
            file_service.delete_and_confirm_absent(&file_request).await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(*file_resolver.0.lock().await, vec!["api.openai.com"]);

        let response_resolver = Arc::new(DenyResolver(tokio::sync::Mutex::new(Vec::new())));
        let response_service = OpenAiStoredResponseDeletionService::new(
            OpenAiProviderConfig::new(reference.clone()),
            Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
        )
        .expect("stored-response deletion service should build")
        .with_dns_resolver(Arc::clone(&response_resolver) as Arc<dyn AiProviderDnsResolver>)
        .expect("dns resolver should attach");
        assert!(matches!(
            response_service
                .delete_and_confirm_absent("resp_abc123")
                .await,
            Err(AiError::ProviderFailed)
        ));
        assert_eq!(*response_resolver.0.lock().await, vec!["api.openai.com"]);
    }
}
