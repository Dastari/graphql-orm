//! Exact provider file and stored-response deletion services.

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use reqwest::header::{AUTHORIZATION, HeaderMap, HeaderName};
use serde_json::Value;

use super::config::OpenAiProviderConfig;
use super::transport::{
    OPENAI_FILES_ENDPOINT, OPENAI_RESPONSES_ENDPOINT, insert_optional_header, openai_client,
    valid_provider_identifier, validate_optional_header,
};
use crate::{
    AiError, AiProviderDnsResolver, AiProviderFileDeletionRequest, AiProviderFileDeletionService,
    AiSecretStore, ProviderError, ProviderKind,
};

#[cfg(feature = "provider-openai-core")]
const MAXIMUM_FILE_DELETE_RESPONSE_BYTES: usize = 16 * 1024;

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
    proxy: super::super::http::ProviderProxy,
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
    /// shared with [`OpenAiProvider`](super::OpenAiProvider).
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
        let proxy = super::super::http::ProviderProxy::Disabled;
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
        self.proxy = super::super::http::ProviderProxy::Environment;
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
        super::super::http::validate_literal_endpoint_str(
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
        let authorization = super::super::http::sensitive_bearer_secret(&secret)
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
