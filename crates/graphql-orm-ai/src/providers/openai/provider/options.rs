//! Transport option builders, endpoint rechecks, and request headers for
//! [`OpenAiProvider`].

use std::sync::Arc;
use std::time::Duration;

use reqwest::header::{HeaderMap, HeaderName};

use super::super::config::ResponsesFlavor;
use super::super::transport::{insert_optional_header, openai_client};
use super::OpenAiProvider;
use crate::{AiProviderDnsResolver, ProviderError};

impl OpenAiProvider {
    /// Tightens the freshness bound for resolved entity-reference delivery on
    /// this adapter.
    ///
    /// By default HTTP adapters enforce
    /// [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`] (60 seconds).
    /// When the bound passes before HTTP dispatch begins, entity references
    /// are sent as unavailable markers instead of resolved data.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when `maximum_age` is
    /// zero or exceeds [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`].
    pub fn with_entity_reference_delivery_age(
        mut self,
        maximum_age: Duration,
    ) -> Result<Self, ProviderError> {
        self.entity_reference_delivery_age =
            crate::providers::http::validate_entity_reference_delivery_age(maximum_age)?;
        Ok(self)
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
        self.proxy = crate::providers::http::ProviderProxy::Environment;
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
    pub(in crate::providers) fn has_dns_resolver_for_test(&self) -> bool {
        self.dns_resolver.is_some()
    }

    #[cfg(all(test, feature = "provider-openai-compatible-core"))]
    pub(in crate::providers) fn uses_environment_proxy_for_test(&self) -> bool {
        self.proxy == crate::providers::http::ProviderProxy::Environment
    }

    /// Re-applies the deployment endpoint policy for a policy-checked
    /// endpoint immediately before a request. Fixed official endpoints have
    /// no policy to recheck.
    pub(in crate::providers::openai) fn recheck_endpoint(&self) -> Result<(), ProviderError> {
        #[cfg(feature = "provider-openai-compatible-core")]
        if let Some(guard) = &self.endpoint_guard {
            guard.recheck()?;
        }
        Ok(())
    }

    pub(in crate::providers::openai) fn request_headers(&self) -> Result<HeaderMap, ProviderError> {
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
}
