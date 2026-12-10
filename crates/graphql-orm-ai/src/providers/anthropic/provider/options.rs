//! Transport, freshness, and model-snapshot option builders for
//! [`AnthropicProvider`].

use std::sync::Arc;
use std::time::Duration;

use super::AnthropicProvider;
use crate::providers::http;
use crate::{AiProviderDnsResolver, ProviderError};

impl AnthropicProvider {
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
            http::validate_entity_reference_delivery_age(maximum_age)?;
        Ok(self)
    }

    /// Declares the one pinned snapshot a requested model identifier may
    /// resolve to.
    ///
    /// Without a pin, a response may name the requested identifier or a dated
    /// snapshot of it (`-YYYYMMDD` or `-YYYY-MM-DD`, or the base of a
    /// `-latest` alias followed by such a date). Declaring a pin replaces that
    /// rule for this requested identifier: a response must then name exactly
    /// the requested identifier or the pinned one. Any other returned model is
    /// refused, including a newer dated snapshot the alias moved to.
    ///
    /// Budget reservations, pricing and usage stay keyed by the requested
    /// identifier. Declaring a mapping asserts that the host prices the
    /// requested identifier at the pinned snapshot's rate; the adapter cannot
    /// check that.
    ///
    /// # Errors
    ///
    /// Returns [`ProviderError::InvalidConfiguration`] when either identifier
    /// is empty, longer than 128 bytes or not ASCII letters, digits, `-`, `_`,
    /// `.` or `:`, when both are equal, or when the requested identifier is
    /// already mapped.
    pub fn with_model_snapshot(
        mut self,
        requested_model: impl Into<String>,
        pinned_snapshot: impl Into<String>,
    ) -> Result<Self, ProviderError> {
        let requested_model = requested_model.into();
        let pinned_snapshot = pinned_snapshot.into();
        let valid = |model: &str| {
            !model.is_empty()
                && model.len() <= 128
                && model.bytes().all(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b':')
                })
        };
        if !valid(&requested_model)
            || !valid(&pinned_snapshot)
            || requested_model == pinned_snapshot
            || self.model_snapshots.contains_key(&requested_model)
        {
            return Err(ProviderError::InvalidConfiguration(
                "invalid Anthropic model snapshot mapping".to_owned(),
            ));
        }
        self.model_snapshots
            .insert(requested_model, pinned_snapshot);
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
        self.proxy = http::ProviderProxy::Environment;
        self.client = Self::client(
            &self.config,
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
        self.client = Self::client(
            &self.config,
            &self.endpoint,
            self.proxy,
            self.dns_resolver.clone(),
        )?;
        Ok(self)
    }
}
