//! Types, configuration, and redacting debug formatting for OpenAI
//! stored-response deletion.

use std::sync::Arc;

use super::super::config::OpenAiProviderConfig;
use super::super::constants::OPENAI_RESPONSES_ENDPOINT;
use super::files_config::OpenAiFileDeletionService;
use crate::{AiProviderDnsResolver, AiSecretStore, ProviderError};

/// What one stored-response deletion attempt established.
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
pub struct OpenAiStoredResponseDeletionService {
    pub(super) transport: OpenAiFileDeletionService,
    pub(super) provider_profile_id: Option<String>,
}

impl std::fmt::Debug for OpenAiStoredResponseDeletionService {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("OpenAiStoredResponseDeletionService")
            .field("credential", &"[REDACTED]")
            .finish_non_exhaustive()
    }
}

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
}
