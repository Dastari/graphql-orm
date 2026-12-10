//! Configuration, client construction, and redacting debug formatting for
//! OpenAI file deletion.

use std::sync::Arc;
use std::time::Duration;

use super::super::config::OpenAiProviderConfig;
use super::super::constants::OPENAI_FILES_ENDPOINT;
use super::super::transport::{openai_client, validate_optional_header};
use crate::{AiProviderDnsResolver, AiSecretStore, ProviderError};

/// Native OpenAI exact-reference file deletion boundary.
///
/// This adapter implements only the host maintenance capability selected by
/// [`crate::AiAttachmentCleanupService`]. It cannot list, upload, search, or
/// retrieve file content. Each call resolves credentials just in time, sends
/// an exact fixed-endpoint delete, validates the exact deletion response, and
/// then requires authoritative retrieval to report the same file as absent.
pub struct OpenAiFileDeletionService {
    pub(super) provider_profile_id: String,
    pub(super) config: OpenAiProviderConfig,
    pub(super) secrets: Arc<dyn AiSecretStore>,
    pub(super) client: reqwest::Client,
    pub(super) files_endpoint: String,
    proxy: crate::providers::http::ProviderProxy,
    pub(super) dns_resolver: Option<Arc<dyn AiProviderDnsResolver>>,
}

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

impl OpenAiFileDeletionService {
    /// Builds a deletion service fixed to OpenAI's official Files endpoint
    /// with redirects disabled.
    ///
    /// The `store_responses` setting is irrelevant to file maintenance; the
    /// remaining credential, organization/project, and timeout settings are
    /// shared with [`OpenAiProvider`](super::super::OpenAiProvider).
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

    pub(super) fn build(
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
        let proxy = crate::providers::http::ProviderProxy::Disabled;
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
        self.proxy = crate::providers::http::ProviderProxy::Environment;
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
}
