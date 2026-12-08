use async_graphql::Enum;
use async_trait::async_trait;

/// Deployment-owned validation for configurable provider endpoints.
///
/// The library performs basic URL safety validation first: an `http` or
/// `https` URL with a host and no user information, query or fragment. Plain
/// `http` is accepted only for a loopback host (`127.0.0.0/8`, `::1` or
/// `localhost`, which provider clients resolve to loopback only) unless
/// [`Self::authorize_plaintext_endpoint`] opts in. This policy then enforces
/// network zones, allowed hosts/ports, local-provider rules, and any SSRF
/// protections specific to the deployment.
///
/// Providers ask the policy again immediately before every request, so a
/// policy can withdraw an endpoint without rebuilding the provider. String
/// authorization alone cannot prevent DNS rebinding; install an
/// [`AiProviderDnsResolver`] on the HTTP provider adapter or enforce outbound
/// network policy at the transport/network layer as well.
pub trait AiProviderEndpointPolicy: Send + Sync {
    /// Authorizes a normalized endpoint for a provider kind.
    fn authorize_endpoint(&self, provider_kind: AiProviderKindInput, normalized_url: &str) -> bool;

    /// Explicitly allows a plaintext `http` endpoint whose host is not
    /// loopback, such as a local-network model server.
    ///
    /// Requests, including any credential and all prompt content, then cross
    /// the network unencrypted. The default refuses every such endpoint.
    /// [`Self::authorize_endpoint`] must still approve the endpoint.
    fn authorize_plaintext_endpoint(
        &self,
        provider_kind: AiProviderKindInput,
        normalized_url: &str,
    ) -> bool {
        let _ = (provider_kind, normalized_url);
        false
    }
}

/// Host-owned DNS resolver and outbound socket-address policy for HTTP
/// provider adapters.
///
/// By default, HTTP provider adapters resolve hostnames through the system
/// resolver (with `localhost` pinned to loopback). Installing an
/// `AiProviderDnsResolver` through an adapter's `with_dns_resolver` method
/// replaces system DNS resolution for that adapter's HTTP client so the exact
/// [`std::net::SocketAddr`] values validated and returned by the host are the
/// addresses the TCP connector dials, without a second DNS lookup.
///
/// This closes the TOCTOU / DNS-rebinding window between host-side address
/// validation and outbound TCP connect. Redirects remain disabled on every
/// built-in HTTP provider client, and process proxy settings remain ignored
/// unless the host explicitly opts in with `with_environment_proxy`.
///
/// When a custom resolver is installed:
/// - `localhost` is routed through the resolver instead of the default
///   loopback override.
/// - For hostname endpoints, the resolver is consulted **per new connection**,
///   not per request. Idle pooled connections may still be reused after a host
///   revokes an address (up to the 60-second `pool_idle_timeout` cap installed
///   alongside a custom resolver, or while active on HTTP/2). To drop pooled
///   connections immediately upon revocation, withdraw the endpoint in
///   [`AiProviderEndpointPolicy`] or rebuild the adapter.
/// - For IP-literal endpoints (where the underlying HTTP connector skips DNS
///   resolution), the adapter validates the literal IP string through
///   [`Self::resolve_host`] immediately before every request (bounded by the
///   client connect timeout and before entity-reference freshness finalization)
///   and refuses the request unless the returned list is non-empty and
///   contains that exact IP.
/// - Returning an empty address list or an error refuses the connection
///   before any socket is opened. Resolver errors are mapped to
///   [`crate::ProviderError::EgressDenied`], [`crate::ProviderError::Rejected`],
///   or [`crate::ProviderError::Unavailable`] without forwarding free-form
///   error text.
/// - Enabling `with_environment_proxy` routes matching non-loopback requests
///   through the configured proxy, delegating target-host resolution and
///   address enforcement to the proxy: this resolver then checks **only the
///   proxy hostname**, and is **not consulted at all** if the proxy address is
///   an IP literal. Direct connections (loopback endpoints, `NO_PROXY` hosts,
///   or adapters without `with_environment_proxy`) continue to use this
///   resolver for the target host.
///
/// This trait does not enforce any hard-coded IP or CIDR policy on its own;
/// deployments define their own permitted network zones and SSRF rules.
/// Implementers should normalize every [`std::net::IpAddr`] with
/// [`std::net::IpAddr::to_canonical`] before classifying addresses (so
/// IPv4-mapped IPv6 literals such as `::ffff:127.0.0.1` and mapped AAAA
/// answers are classified as their canonical IPv4 addresses) and apply their
/// own policy to NAT64/6to4 embeddings.
#[async_trait]
pub trait AiProviderDnsResolver: Send + Sync {
    /// Resolves and validates `host`, returning the exact socket addresses the
    /// HTTP client may connect to.
    ///
    /// Port handling:
    /// - When the endpoint URL specifies an explicit port, the HTTP connector
    ///   overrides the port of each returned [`std::net::SocketAddr`] with the
    ///   URL's port.
    /// - When the endpoint URL has no explicit port, a returned port of `0` is
    ///   replaced by the scheme's default port (`443` for `https`, `80` for
    ///   `http`), whereas a **non-zero** port returned by the resolver is kept.
    ///   Resolvers that do not intend to override the port should return port
    ///   `0`.
    ///
    /// Returning an empty vector or an error refuses the connection without
    /// opening a socket. Normalize addresses with
    /// [`std::net::IpAddr::to_canonical`] before applying IP/CIDR policy.
    ///
    /// # Errors
    ///
    /// Return [`crate::ProviderError::EgressDenied`] when deployment policy
    /// refuses `host` or its resolved addresses,
    /// [`crate::ProviderError::Rejected`] to signal rejection, or
    /// [`crate::ProviderError::Unavailable`] for a transient resolution
    /// failure. Other error variants are mapped to
    /// [`crate::ProviderError::Unavailable`] without retaining message text.
    async fn resolve_host(
        &self,
        host: &str,
    ) -> Result<Vec<std::net::SocketAddr>, crate::ProviderError>;
}

#[derive(Clone, Copy)]
pub(crate) enum ProviderEndpointError {
    InvalidUrl,
    UnsafeShape,
}

/// Parses the endpoint shape shared by every configurable provider: `http`
/// or `https`, a host, and no user information, query or fragment. The
/// adapter path contract is checked separately.
pub(crate) fn parse_provider_endpoint(value: &str) -> Result<url::Url, ProviderEndpointError> {
    let mut url = url::Url::parse(value).map_err(|_| ProviderEndpointError::InvalidUrl)?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(ProviderEndpointError::UnsafeShape);
    }
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

/// Returns whether an endpoint names a loopback host.
pub(crate) fn provider_endpoint_is_loopback(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(address)) => address.is_loopback(),
        Some(url::Host::Ipv6(address)) => {
            address.is_loopback()
                || address
                    .to_ipv4_mapped()
                    .is_some_and(|address| address.is_loopback())
        }
        Some(url::Host::Domain(domain)) => domain.eq_ignore_ascii_case("localhost"),
        None => false,
    }
}

/// Applies the transport rule and then the deployment policy to one parsed
/// endpoint. Used at configuration time, at provider construction and
/// before every provider request.
pub(crate) fn provider_endpoint_permitted(
    policy: &dyn AiProviderEndpointPolicy,
    provider_kind: AiProviderKindInput,
    url: &url::Url,
) -> bool {
    let normalized = url.as_str();
    let transport = match url.scheme() {
        "https" => true,
        "http" => {
            provider_endpoint_is_loopback(url)
                || policy.authorize_plaintext_endpoint(provider_kind, normalized)
        }
        _ => false,
    };
    transport && policy.authorize_endpoint(provider_kind, normalized)
}

/// Provider family accepted by GraphQL configuration.
///
/// Non-exhaustive: new provider families may be added in minor releases.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Enum)]
#[cfg_attr(graphql_case_pascal, graphql(rename_items = "PascalCase"))]
#[non_exhaustive]
pub enum AiProviderKindInput {
    /// OpenAI native Responses API.
    OpenAi,
    /// Anthropic native API.
    Anthropic,
    /// xAI native API.
    Xai,
    /// Local/native Ollama API.
    Ollama,
    /// Explicit capability-profiled compatible endpoint.
    OpenAiCompatible,
    /// Deployment-registered installed local harness.
    LocalHarness,
    /// Explicit capability-profiled Chat Completions endpoint.
    ChatCompletions,
}

#[derive(Clone, Copy)]
pub(crate) enum ProviderEndpointPathContract {
    Origin,
    Exact,
}

impl ProviderEndpointPathContract {
    pub(crate) fn validate(self, url: &url::Url) -> Result<(), crate::AiProviderEndpointPathError> {
        use crate::AiProviderEndpointPathError;

        let path = url.path();
        let root = matches!(path, "" | "/");
        match self {
            Self::Origin if !root => Err(AiProviderEndpointPathError::OriginRequired),
            Self::Exact if root || path.len() > 2_048 => {
                Err(AiProviderEndpointPathError::ExactEndpointRequired)
            }
            _ => Ok(()),
        }
    }
}

impl AiProviderKindInput {
    pub(crate) const fn endpoint_path_contract(self) -> Option<ProviderEndpointPathContract> {
        match self {
            Self::Ollama => Some(ProviderEndpointPathContract::Origin),
            Self::Anthropic | Self::OpenAiCompatible | Self::ChatCompletions => {
                Some(ProviderEndpointPathContract::Exact)
            }
            Self::OpenAi | Self::Xai | Self::LocalHarness => None,
        }
    }

    /// Stable persistence/configuration value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::OpenAi => "openai",
            Self::Anthropic => "anthropic",
            Self::Xai => "xai",
            Self::Ollama => "ollama",
            Self::OpenAiCompatible => "openai_compatible",
            Self::LocalHarness => "local_harness",
            Self::ChatCompletions => "chat_completions",
        }
    }
}
