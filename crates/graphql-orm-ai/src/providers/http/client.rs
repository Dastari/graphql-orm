//! HTTP client construction, proxy policy, and connect-timeout ceilings for
//! provider adapters.

use std::sync::Arc;

use crate::ProviderError;

use super::dns::HostDnsResolver;
#[cfg(feature = "provider-tls-ring")]
use super::tls::ring_client_config;

/// Whether a provider client may use proxies from the process environment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ProviderProxy {
    /// Ignore `HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY` and platform proxy
    /// settings. The default.
    #[default]
    Disabled,
    /// Host opt-in: use the process proxy environment.
    Environment,
}

/// Returns a client builder using the compiled provider TLS stack, with the
/// process proxy environment ignored.
///
/// Callers add their own redirect policy, timeouts and limits.
#[cfg(test)]
pub(crate) fn client_builder() -> Result<reqwest::ClientBuilder, ProviderError> {
    client_builder_with_proxy(ProviderProxy::Disabled)
}

/// Returns a client builder using the compiled provider TLS stack and the
/// given proxy mode.
pub(crate) fn client_builder_with_proxy(
    proxy: ProviderProxy,
) -> Result<reqwest::ClientBuilder, ProviderError> {
    let builder = reqwest::Client::builder();
    let builder = match proxy {
        ProviderProxy::Disabled => builder.no_proxy(),
        ProviderProxy::Environment => builder,
    };
    #[cfg(feature = "provider-tls-ring")]
    let builder = builder.tls_backend_preconfigured(ring_client_config()?);
    Ok(builder)
}

/// Static client-level ceiling on DNS resolution, TCP connect, and TLS
/// handshake for HTTP provider adapters.
///
/// Bounded by [`crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE`] (60 seconds)
/// so connect stalls cannot outlive the entity-reference delivery window while
/// keeping connection pooling intact.
pub(crate) const PROVIDER_CONNECT_TIMEOUT_CEILING: std::time::Duration =
    crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE;

#[cfg(test)]
std::thread_local! {
    static TEST_CONNECT_TIMEOUT_CEILING: std::cell::Cell<Option<std::time::Duration>> =
        const { std::cell::Cell::new(None) };
}

#[cfg(test)]
pub(crate) struct TestConnectTimeoutCeilingGuard(Option<std::time::Duration>);

#[cfg(test)]
impl TestConnectTimeoutCeilingGuard {
    pub(crate) fn set(ceiling: std::time::Duration) -> Self {
        let previous = TEST_CONNECT_TIMEOUT_CEILING.replace(Some(ceiling));
        Self(previous)
    }
}

#[cfg(test)]
impl Drop for TestConnectTimeoutCeilingGuard {
    fn drop(&mut self) {
        TEST_CONNECT_TIMEOUT_CEILING.set(self.0);
    }
}

pub(super) fn provider_connect_timeout(timeout: std::time::Duration) -> std::time::Duration {
    #[cfg(test)]
    let ceiling = TEST_CONNECT_TIMEOUT_CEILING
        .get()
        .unwrap_or(PROVIDER_CONNECT_TIMEOUT_CEILING);
    #[cfg(not(test))]
    let ceiling = PROVIDER_CONNECT_TIMEOUT_CEILING;
    timeout.min(ceiling)
}

/// Builds one provider client: redirects disabled, a static client-level
/// connect timeout, an overall timeout, the requested proxy mode, and an
/// optional host-injected DNS resolver.
///
/// A loopback endpoint never goes through a proxy. Unless a custom
/// [`crate::AiProviderDnsResolver`] is installed, `localhost` is pinned to the
/// loopback addresses rather than resolved through the system resolver; with a
/// custom resolver installed, `localhost` is routed through that resolver so
/// host policy cannot be bypassed, and `pool_idle_timeout` is capped at
/// [`PROVIDER_CONNECT_TIMEOUT_CEILING`] (60 seconds).
///
/// # Errors
///
/// Returns [`ProviderError::InvalidConfiguration`] naming `provider` when the
/// client cannot be built.
pub(crate) fn provider_client(
    provider: &str,
    timeout: std::time::Duration,
    endpoint: Option<&url::Url>,
    proxy: ProviderProxy,
    dns_resolver: Option<Arc<dyn crate::AiProviderDnsResolver>>,
) -> Result<reqwest::Client, ProviderError> {
    let loopback = endpoint.is_some_and(crate::configuration::provider_endpoint_is_loopback);
    let proxy = if loopback {
        ProviderProxy::Disabled
    } else {
        proxy
    };
    let connect_timeout = provider_connect_timeout(timeout);
    let mut builder = client_builder_with_proxy(proxy)?
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(connect_timeout)
        .timeout(timeout);
    if let Some(resolver) = dns_resolver {
        builder = builder
            .pool_idle_timeout(Some(PROVIDER_CONNECT_TIMEOUT_CEILING))
            .dns_resolver(Arc::new(HostDnsResolver(resolver)));
    } else if endpoint
        .and_then(url::Url::host_str)
        .is_some_and(|host| host.eq_ignore_ascii_case("localhost"))
    {
        builder = builder.resolve_to_addrs(
            "localhost",
            &[
                std::net::SocketAddr::from((std::net::Ipv4Addr::LOCALHOST, 0)),
                std::net::SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, 0)),
            ],
        );
    }
    builder.build().map_err(|_| {
        ProviderError::InvalidConfiguration(format!(
            "{provider} HTTP client could not be constructed"
        ))
    })
}
