//! Host-injected DNS resolution, transport error classification, and IP-literal
//! endpoint validation for HTTP provider adapters.

use std::sync::Arc;

use crate::ProviderError;

use super::client::provider_connect_timeout;

#[derive(Clone, Copy, Debug)]
enum DnsFailureKind {
    EgressDenied,
    Rejected,
    Unavailable,
}

#[derive(Debug)]
struct DnsResolutionFailure(DnsFailureKind);

impl DnsResolutionFailure {
    fn from_provider_error(error: ProviderError) -> Self {
        let kind = match error {
            ProviderError::EgressDenied => DnsFailureKind::EgressDenied,
            ProviderError::Rejected => DnsFailureKind::Rejected,
            _ => DnsFailureKind::Unavailable,
        };
        Self(kind)
    }

    fn to_provider_error(&self) -> ProviderError {
        match self.0 {
            DnsFailureKind::EgressDenied => ProviderError::EgressDenied,
            DnsFailureKind::Rejected => ProviderError::Rejected,
            DnsFailureKind::Unavailable => ProviderError::Unavailable,
        }
    }
}

impl std::fmt::Display for DnsResolutionFailure {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("provider DNS resolution refused")
    }
}

impl std::error::Error for DnsResolutionFailure {}

pub(super) struct HostDnsResolver(pub(super) Arc<dyn crate::AiProviderDnsResolver>);

impl reqwest::dns::Resolve for HostDnsResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let dns = Arc::clone(&self.0);
        let host = name.as_str().to_owned();
        Box::pin(async move {
            let addrs = dns.resolve_host(&host).await.map_err(|error| {
                Box::new(DnsResolutionFailure::from_provider_error(error))
                    as Box<dyn std::error::Error + Send + Sync>
            })?;
            if addrs.is_empty() {
                return Err(Box::new(DnsResolutionFailure(DnsFailureKind::EgressDenied))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let iter: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(iter)
        })
    }
}

/// Classifies a `reqwest` transport error, preserving policy refusals returned
/// by a host-injected [`crate::AiProviderDnsResolver`].
pub(crate) fn classify_transport_error(error: &reqwest::Error) -> ProviderError {
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(source) = current {
        if let Some(failure) = source.downcast_ref::<DnsResolutionFailure>() {
            return failure.to_provider_error();
        }
        current = source.source();
    }
    ProviderError::Unavailable
}

/// Validates an IP-literal endpoint through the host's DNS resolver before
/// transport, because `hyper`'s HTTP connector skips DNS resolution for IP
/// literals and dials them directly.
///
/// Bounded by [`provider_connect_timeout`] and maps resolver errors through
/// [`DnsResolutionFailure`] so the IP-literal path matches the hostname path's
/// timeout and non-leaking error classification.
pub(crate) async fn validate_literal_endpoint_address(
    dns_resolver: Option<&Arc<dyn crate::AiProviderDnsResolver>>,
    endpoint: &url::Url,
    timeout: std::time::Duration,
) -> Result<(), ProviderError> {
    let Some(dns) = dns_resolver else {
        return Ok(());
    };
    let literal_ip = match endpoint.host() {
        Some(url::Host::Ipv4(ip)) => std::net::IpAddr::V4(ip),
        Some(url::Host::Ipv6(ip)) => std::net::IpAddr::V6(ip),
        Some(url::Host::Domain(_)) | None => return Ok(()),
    };
    let connect_timeout = provider_connect_timeout(timeout);
    let host = literal_ip.to_string();
    let addrs = tokio::time::timeout(connect_timeout, dns.resolve_host(&host))
        .await
        .map_err(|_| ProviderError::Unavailable)?
        .map_err(|error| DnsResolutionFailure::from_provider_error(error).to_provider_error())?;
    if addrs.is_empty() || !addrs.iter().any(|addr| addr.ip() == literal_ip) {
        return Err(ProviderError::EgressDenied);
    }
    Ok(())
}

/// Parses an endpoint URL string and validates any IP-literal host through the
/// host's DNS resolver before transport.
#[cfg(any(
    feature = "provider-anthropic-core",
    feature = "provider-openai-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core",
))]
pub(crate) async fn validate_literal_endpoint_str(
    dns_resolver: Option<&Arc<dyn crate::AiProviderDnsResolver>>,
    endpoint: &str,
    timeout: std::time::Duration,
) -> Result<(), ProviderError> {
    let Some(resolver) = dns_resolver else {
        return Ok(());
    };
    let url = url::Url::parse(endpoint)
        .map_err(|_| ProviderError::InvalidConfiguration("invalid provider endpoint".to_owned()))?;
    validate_literal_endpoint_address(Some(resolver), &url, timeout).await
}
