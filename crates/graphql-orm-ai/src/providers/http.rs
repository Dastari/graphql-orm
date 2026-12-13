//! Shared HTTP client construction for provider adapters.
//!
//! The TLS stack is chosen at compile time by exactly one `provider-tls-*`
//! feature. With `provider-tls-aws-lc`, `rustls` enables `prefer-post-quantum`
//! so outbound handshakes prefer hybrid `X25519MLKEM768` key exchange with
//! classical fallback. With `provider-tls-ring` the client is built from an
//! explicit `ring` crypto provider and the platform certificate verifier, so
//! the process-wide default rustls provider is neither read nor installed;
//! because `ring` has no ML-KEM implementation, `provider-tls-ring` cannot
//! negotiate post-quantum key exchange.

use std::sync::Arc;

use crate::ProviderError;

#[cfg(any(
    all(feature = "provider-tls-aws-lc", feature = "provider-tls-ring"),
    all(feature = "provider-tls-aws-lc", feature = "provider-tls-native"),
    all(feature = "provider-tls-ring", feature = "provider-tls-native"),
))]
compile_error!(
    "graphql-orm-ai provider adapters require exactly one TLS feature: \
     provider-tls-aws-lc, provider-tls-ring or provider-tls-native"
);

#[cfg(not(any(
    feature = "provider-tls-aws-lc",
    feature = "provider-tls-ring",
    feature = "provider-tls-native",
)))]
compile_error!(
    "graphql-orm-ai provider adapters (`provider-*-core` features) require one TLS feature: \
     provider-tls-aws-lc, provider-tls-ring or provider-tls-native"
);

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

fn provider_connect_timeout(timeout: std::time::Duration) -> std::time::Duration {
    #[cfg(test)]
    let ceiling = TEST_CONNECT_TIMEOUT_CEILING
        .get()
        .unwrap_or(PROVIDER_CONNECT_TIMEOUT_CEILING);
    #[cfg(not(test))]
    let ceiling = PROVIDER_CONNECT_TIMEOUT_CEILING;
    timeout.min(ceiling)
}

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

struct HostDnsResolver(Arc<dyn crate::AiProviderDnsResolver>);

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

/// Validates an HTTP provider's resolved entity-reference freshness bound.
pub(crate) fn validate_entity_reference_delivery_age(
    maximum_age: std::time::Duration,
) -> Result<std::time::Duration, ProviderError> {
    if maximum_age.is_zero() || maximum_age > crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE {
        return Err(ProviderError::InvalidConfiguration(
            "invalid entity-reference delivery age".to_owned(),
        ));
    }
    Ok(maximum_age)
}

/// Builds a sensitive HTTP header value from a resolved provider credential.
///
/// Refuses empty or whitespace-only secrets and invalid header values with a
/// typed configuration error, and marks the resulting header sensitive so
/// `Debug` formatters redact it.
#[cfg(feature = "provider-anthropic-core")]
pub(crate) fn sensitive_header_secret(
    secret: &secrecy::SecretString,
) -> Result<reqwest::header::HeaderValue, ProviderError> {
    use secrecy::ExposeSecret;

    let raw = secret.expose_secret();
    if raw.trim().is_empty() {
        return Err(ProviderError::InvalidConfiguration(
            "provider credential must not be empty".to_owned(),
        ));
    }
    let mut value = reqwest::header::HeaderValue::from_str(raw).map_err(|_| {
        ProviderError::InvalidConfiguration(
            "provider credential contains invalid header characters".to_owned(),
        )
    })?;
    value.set_sensitive(true);
    Ok(value)
}

/// Builds a sensitive `Authorization: Bearer <secret>` header value from a
/// resolved provider credential.
///
/// Refuses empty or whitespace-only secrets and invalid header values with a
/// typed configuration error, and marks the resulting header sensitive.
#[cfg(any(
    feature = "provider-openai-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
pub(crate) fn sensitive_bearer_secret(
    secret: &secrecy::SecretString,
) -> Result<reqwest::header::HeaderValue, ProviderError> {
    use secrecy::ExposeSecret;

    let raw = secret.expose_secret();
    if raw.trim().is_empty() {
        return Err(ProviderError::InvalidConfiguration(
            "provider credential must not be empty".to_owned(),
        ));
    }
    let mut value =
        reqwest::header::HeaderValue::from_str(&format!("Bearer {raw}")).map_err(|_| {
            ProviderError::InvalidConfiguration(
                "provider credential contains invalid header characters".to_owned(),
            )
        })?;
    value.set_sensitive(true);
    Ok(value)
}

/// An encoded HTTP provider request body bound to the dispatch's entity-reference
/// freshness deadline.
///
/// Matches the local-process adapters' pre-write freshness rule: resolved
/// entity-reference data is serialized only when its [`write_deadline`] has not
/// elapsed, and is re-checked immediately before HTTP transport dispatch (after
/// async secret resolution and endpoint rechecks). Once the deadline passes,
/// every entity reference degrades to the unavailable marker.
///
/// [`write_deadline`]: crate::ModelDispatchReferences::write_deadline
pub(crate) struct PreparedHttpBody {
    body: serde_json::Value,
    resolved_deadline: Option<std::time::Instant>,
}

impl PreparedHttpBody {
    /// Encodes `request` using resolved entity references only when the adapter
    /// opted in (`maximum_age` is `Some`) and `maximum_age` has not elapsed.
    ///
    /// When `maximum_age` is `None` (the default for HTTP providers), every
    /// entity reference is encoded as its unavailable marker and the resolved
    /// table is dropped immediately.
    pub(crate) fn encode<F>(
        request: &crate::ModelRequest,
        references: crate::ModelDispatchReferences,
        maximum_age: Option<std::time::Duration>,
        mut build_body: F,
    ) -> Result<Self, ProviderError>
    where
        F: FnMut(&crate::ModelDispatchReferences) -> Result<serde_json::Value, ProviderError>,
    {
        let Some(maximum_age) = maximum_age else {
            drop(references);
            let (_, withheld) =
                crate::ModelDispatchRequest::withholding(request.clone()).into_parts();
            let body = build_body(&withheld)?;
            return Ok(Self {
                body,
                resolved_deadline: None,
            });
        };
        match references.write_deadline(maximum_age) {
            Some(deadline) if std::time::Instant::now() < deadline => {
                let body = build_body(&references)?;
                drop(references);
                Ok(Self {
                    body,
                    resolved_deadline: Some(deadline),
                })
            }
            Some(_) => {
                drop(references);
                let (_, withheld) =
                    crate::ModelDispatchRequest::withholding(request.clone()).into_parts();
                let body = build_body(&withheld)?;
                Ok(Self {
                    body,
                    resolved_deadline: None,
                })
            }
            None => {
                let body = build_body(&references)?;
                Ok(Self {
                    body,
                    resolved_deadline: None,
                })
            }
        }
    }

    /// Re-checks the freshness deadline immediately before HTTP dispatch and
    /// replaces the body with the all-marker form if the deadline has passed.
    pub(crate) fn finalize_before_send<F>(
        self,
        request: &crate::ModelRequest,
        mut build_body: F,
    ) -> Result<serde_json::Value, ProviderError>
    where
        F: FnMut(&crate::ModelDispatchReferences) -> Result<serde_json::Value, ProviderError>,
    {
        if let Some(deadline) = self.resolved_deadline {
            #[cfg(test)]
            {
                let delay = crate::entity_references::DELAY_BEFORE_RESOLVED_WRITE.get();
                if !delay.is_zero() {
                    std::thread::sleep(delay);
                }
            }
            if std::time::Instant::now() >= deadline {
                drop(self.body);
                let (_, withheld) =
                    crate::ModelDispatchRequest::withholding(request.clone()).into_parts();
                return build_body(&withheld);
            }
        }
        Ok(self.body)
    }
}

/// Whether the model a provider names in its response is the model requested.
///
/// Providers answer a request for a model alias with the dated snapshot the
/// alias resolves to. This accepts the requested identifier itself, the
/// requested identifier followed by `-YYYYMMDD` or `-YYYY-MM-DD`, and, for a
/// request ending in `-latest`, the part before `-latest` followed by such a
/// date. Every other answer is refused, including another model that shares a
/// prefix, so a response can never be attributed to a different family.
/// Budgets, pricing and usage stay keyed by the requested identifier.
#[cfg(any(
    feature = "provider-openai-core",
    feature = "provider-anthropic-core",
    feature = "provider-xai-core",
    feature = "provider-openai-compatible-core",
    feature = "provider-chat-completions-core"
))]
pub(crate) fn echoed_model_matches(requested: &str, echoed: &str) -> bool {
    fn is_snapshot_date(value: &str) -> bool {
        let bytes = value.as_bytes();
        match bytes.len() {
            8 => bytes.iter().all(u8::is_ascii_digit),
            10 => bytes.iter().enumerate().all(|(index, byte)| {
                if index == 4 || index == 7 {
                    *byte == b'-'
                } else {
                    byte.is_ascii_digit()
                }
            }),
            _ => false,
        }
    }
    let dated = |base: &str| {
        !base.is_empty()
            && echoed
                .strip_prefix(base)
                .and_then(|rest| rest.strip_prefix('-'))
                .is_some_and(is_snapshot_date)
    };
    !requested.is_empty()
        && (echoed == requested
            || dated(requested)
            || requested.strip_suffix("-latest").is_some_and(dated))
}

#[cfg(all(
    test,
    any(
        feature = "provider-openai-core",
        feature = "provider-anthropic-core",
        feature = "provider-xai-core",
        feature = "provider-openai-compatible-core",
        feature = "provider-chat-completions-core"
    )
))]
mod model_echo_tests {
    use super::echoed_model_matches;

    #[test]
    fn only_the_requested_model_or_its_dated_snapshot_matches() {
        for (requested, echoed) in [
            ("model-a", "model-a"),
            ("model-a", "model-a-20250101"),
            ("model-a", "model-a-2025-01-01"),
            ("model-a-latest", "model-a-20250101"),
            ("model-a-latest", "model-a-latest"),
            ("model-a-20250101", "model-a-20250101"),
        ] {
            assert!(
                echoed_model_matches(requested, echoed),
                "{requested} {echoed}"
            );
        }
        for (requested, echoed) in [
            ("model-a", "model-b"),
            ("model-a", "model-ab"),
            ("model-a", "model-a-2025010"),
            ("model-a", "model-a-202501011"),
            ("model-a", "model-a-2025_01_01"),
            ("model-a", "model-a-20250101-mini"),
            ("model-a", "model-a-mini-20250101"),
            ("model-a", "model-a20250101"),
            ("model-a", ""),
            ("model-a-20250101", "model-a-20250202"),
            ("model-a-latest", "model-b-20250101"),
            ("-latest", "-20250101"),
            ("", ""),
        ] {
            assert!(
                !echoed_model_matches(requested, echoed),
                "{requested} {echoed}"
            );
        }
    }
}

#[cfg(feature = "provider-tls-ring")]
fn ring_client_config() -> Result<rustls::ClientConfig, ProviderError> {
    use rustls_platform_verifier::BuilderVerifierExt;

    let unavailable = || {
        ProviderError::InvalidConfiguration("provider TLS configuration is unavailable".to_owned())
    };
    let provider = std::sync::Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|_| unavailable())?
        .with_platform_verifier()
        .map_err(|_| unavailable())?
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    Ok(config)
}

#[cfg(all(test, feature = "provider-tls-ring"))]
mod tests {
    #[test]
    fn ring_client_uses_an_explicit_provider_without_a_process_default() {
        let config = super::ring_client_config().expect("ring TLS config");
        assert_eq!(
            config.alpn_protocols,
            [b"h2".to_vec(), b"http/1.1".to_vec()]
        );
        super::client_builder()
            .expect("builder")
            .build()
            .expect("client should build without a process default provider");
        assert!(rustls::crypto::CryptoProvider::get_default().is_none());
    }

    /// A local rustls server records the client's ALPN offer, then presents a
    /// self-signed certificate that the platform verifier must refuse.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn ring_client_offers_h2_and_refuses_an_untrusted_certificate() {
        use std::io::Write;
        use std::sync::Arc;

        let generated =
            rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).expect("test cert");
        let certificate = rustls::pki_types::CertificateDer::from(generated.cert.der().to_vec());
        let key =
            rustls::pki_types::PrivateKeyDer::Pkcs8(generated.key_pair.serialize_der().into());
        let server_config = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .expect("server protocol versions")
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .expect("server certificate"),
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("client connects");
            let mut acceptor = rustls::server::Acceptor::default();
            let accepted = loop {
                acceptor.read_tls(&mut stream).expect("client hello");
                if let Some(accepted) = acceptor.accept().map_err(|_| ()).expect("valid hello") {
                    break accepted;
                }
            };
            let offered = accepted
                .client_hello()
                .alpn()
                .map(|protocols| protocols.map(<[u8]>::to_vec).collect::<Vec<_>>())
                .unwrap_or_default();
            let mut connection = accepted
                .into_connection(server_config)
                .map_err(|_| ())
                .expect("server connection");
            // The client aborts after it sees the untrusted certificate.
            let _ = connection.complete_io(&mut stream);
            let _ = stream.flush();
            offered
        });
        let client = super::client_builder()
            .expect("builder")
            .build()
            .expect("ring client");
        let result = client
            .get(format!("https://127.0.0.1:{port}/"))
            .send()
            .await;
        assert!(result.is_err(), "an untrusted certificate must be refused");
        let offered = server.join().expect("server thread");
        assert!(offered.contains(&b"h2".to_vec()), "{offered:?}");
        assert!(offered.contains(&b"http/1.1".to_vec()), "{offered:?}");
    }
}

#[cfg(all(test, feature = "provider-tls-aws-lc"))]
mod aws_lc_pqc_tests {
    use std::io::{Read, Write};
    use std::sync::Arc;
    use std::time::Duration;

    use rustls::NamedGroup;
    use rustls::crypto::{CryptoProvider, SupportedKxGroup};

    async fn negotiate_against_local_server(
        server_kx_groups: Vec<&'static dyn SupportedKxGroup>,
    ) -> NamedGroup {
        let generated =
            rcgen::generate_simple_self_signed(vec!["127.0.0.1".to_owned()]).expect("test cert");
        let cert_der = generated.cert.der().to_vec();
        let certificate = rustls::pki_types::CertificateDer::from(cert_der.clone());
        let key =
            rustls::pki_types::PrivateKeyDer::Pkcs8(generated.key_pair.serialize_der().into());
        let provider = CryptoProvider {
            kx_groups: server_kx_groups,
            ..rustls::crypto::aws_lc_rs::default_provider()
        };
        let mut server_config = rustls::ServerConfig::builder_with_provider(Arc::new(provider))
            .with_safe_default_protocol_versions()
            .expect("server protocol versions")
            .with_no_client_auth()
            .with_single_cert(vec![certificate], key)
            .expect("server certificate");
        server_config.alpn_protocols = vec![b"http/1.1".to_vec()];
        let server_config = Arc::new(server_config);

        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("listener");
        let port = listener.local_addr().expect("address").port();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("client connects");
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .expect("read timeout");
            stream
                .set_write_timeout(Some(Duration::from_secs(5)))
                .expect("write timeout");
            let mut connection =
                rustls::ServerConnection::new(server_config).expect("server connection");
            let mut tls = rustls::Stream::new(&mut connection, &mut stream);
            let mut request = Vec::new();
            let mut buf = [0_u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let count = tls.read(&mut buf).expect("read HTTP request over TLS");
                assert!(count > 0, "unexpected EOF before HTTP request headers");
                request.extend_from_slice(&buf[..count]);
            }
            tls.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .expect("write HTTP response over TLS");
            tls.flush().expect("flush HTTP response over TLS");
            connection
                .negotiated_key_exchange_group()
                .expect("negotiated key exchange group")
                .name()
        });

        let root_cert = reqwest::Certificate::from_der(&cert_der).expect("reqwest root cert");
        let client = super::client_builder()
            .expect("builder")
            .add_root_certificate(root_cert)
            .timeout(Duration::from_secs(5))
            .build()
            .expect("aws-lc client");
        let response = client
            .get(format!("https://127.0.0.1:{port}/"))
            .send()
            .await
            .expect("HTTPS request against local rustls server");
        assert_eq!(response.status(), reqwest::StatusCode::OK);
        assert_eq!(response.text().await.expect("response body"), "ok");

        server.join().expect("server thread")
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn aws_lc_client_prefers_x25519mlkem768_key_exchange() {
        // Put classical X25519 first on the server with default client-order
        // preference so X25519MLKEM768 is negotiated only when the client
        // prefers it over X25519.
        let negotiated = negotiate_against_local_server(vec![
            rustls::crypto::aws_lc_rs::kx_group::X25519,
            rustls::crypto::aws_lc_rs::kx_group::X25519MLKEM768,
        ])
        .await;
        assert_eq!(negotiated, NamedGroup::X25519MLKEM768);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn aws_lc_client_falls_back_to_classical_x25519_key_exchange() {
        let negotiated =
            negotiate_against_local_server(vec![rustls::crypto::aws_lc_rs::kx_group::X25519]).await;
        assert_eq!(negotiated, NamedGroup::X25519);
    }
}

/// Proxy environment variables are process-wide, so the probe runs in a child
/// copy of this test binary instead of mutating the parent environment.
#[cfg(test)]
mod proxy_environment_tests {
    const CHILD_MODE: &str = "GRAPHQL_ORM_AI_PROXY_PROBE";
    const CHILD_TEST: &str = "providers::http::proxy_environment_tests::proxy_environment_probe";

    /// Sends one request through a provider client. Runs only when spawned by
    /// [`run_probe`].
    #[tokio::test]
    #[ignore = "spawned by the proxy environment tests"]
    async fn proxy_environment_probe() {
        let Some(mode) = std::env::var_os(CHILD_MODE) else {
            return;
        };
        let builder = if mode == "environment" {
            super::client_builder_with_proxy(super::ProviderProxy::Environment)
        } else {
            super::client_builder()
        };
        let client = builder
            .expect("builder")
            .timeout(std::time::Duration::from_secs(2))
            .build()
            .expect("client");
        let _ = client.get("http://proxy-probe.invalid/").send().await;
    }

    /// Returns whether the child's request reached the proxy named in its
    /// environment.
    fn run_probe(mode: &str) -> bool {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("proxy listener");
        let proxy = format!("http://{}", listener.local_addr().expect("proxy address"));
        let status = std::process::Command::new(std::env::current_exe().expect("test binary"))
            .args([
                CHILD_TEST,
                "--exact",
                "--ignored",
                "--test-threads=1",
                "--quiet",
            ])
            .env(CHILD_MODE, mode)
            .env("HTTP_PROXY", &proxy)
            .env("http_proxy", &proxy)
            .env("ALL_PROXY", &proxy)
            .env("all_proxy", &proxy)
            .env_remove("NO_PROXY")
            .env_remove("no_proxy")
            .status()
            .expect("probe child should run");
        assert!(status.success(), "probe child failed: {status}");
        listener
            .set_nonblocking(true)
            .expect("non-blocking listener");
        listener.accept().is_ok()
    }

    #[test]
    fn provider_clients_ignore_proxy_environment_by_default() {
        assert!(
            !run_probe("default"),
            "a provider client followed the proxy environment"
        );
    }

    #[test]
    fn provider_clients_follow_proxy_environment_only_when_opted_in() {
        assert!(
            run_probe("environment"),
            "an opted-in provider client should use the proxy environment"
        );
    }
}

#[cfg(test)]
mod connect_timeout_tests {
    use std::net::{IpAddr, Ipv4Addr, SocketAddr};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use crate::{AiProviderDnsResolver, ProviderError};

    struct StallingDnsResolver;

    #[async_trait]
    impl AiProviderDnsResolver for StallingDnsResolver {
        async fn resolve_host(&self, _host: &str) -> Result<Vec<SocketAddr>, ProviderError> {
            tokio::time::sleep(Duration::from_secs(30)).await;
            Ok(vec![SocketAddr::from((Ipv4Addr::LOCALHOST, 0))])
        }
    }

    struct DynamicTestResolver {
        calls: tokio::sync::Mutex<Vec<String>>,
        allow: AtomicBool,
        target: SocketAddr,
        empty_on_allow: AtomicBool,
    }

    impl DynamicTestResolver {
        fn allowing(target: SocketAddr) -> Self {
            Self {
                calls: tokio::sync::Mutex::new(Vec::new()),
                allow: AtomicBool::new(true),
                target,
                empty_on_allow: AtomicBool::new(false),
            }
        }

        fn refusing() -> Self {
            Self {
                calls: tokio::sync::Mutex::new(Vec::new()),
                allow: AtomicBool::new(false),
                target: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
                empty_on_allow: AtomicBool::new(false),
            }
        }

        async fn recorded_hosts(&self) -> Vec<String> {
            self.calls.lock().await.clone()
        }
    }

    #[async_trait]
    impl AiProviderDnsResolver for DynamicTestResolver {
        async fn resolve_host(&self, host: &str) -> Result<Vec<SocketAddr>, ProviderError> {
            self.calls.lock().await.push(host.to_owned());
            if !self.allow.load(Ordering::SeqCst) {
                return Err(ProviderError::EgressDenied);
            }
            if self.empty_on_allow.load(Ordering::SeqCst) {
                return Ok(Vec::new());
            }
            Ok(vec![self.target])
        }
    }

    #[test]
    fn provider_connect_timeout_is_capped_by_delivery_age() {
        assert_eq!(
            super::provider_connect_timeout(Duration::from_secs(120)),
            crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE
        );
        assert_eq!(
            super::provider_connect_timeout(Duration::from_secs(15)),
            Duration::from_secs(15)
        );
    }

    /// A blackholed local TLS listener accepts TCP and never replies to the
    /// TLS ClientHello, keeping the request inside the connect phase. The
    /// client-level connect timeout must fire well before the overall timeout.
    #[tokio::test]
    async fn connect_timeout_fires_before_total_timeout_against_blackholed_connect() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("blackhole listener should bind");
        let address = listener.local_addr().expect("listener address");
        let blackhole = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.expect("client connects");
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let endpoint = url::Url::parse(&format!("https://{address}/v1/test"))
            .expect("endpoint URL should parse");
        let client = {
            let _ceiling = super::TestConnectTimeoutCeilingGuard::set(Duration::from_millis(150));
            super::provider_client(
                "ConnectTimeoutTest",
                Duration::from_secs(15),
                Some(&endpoint),
                super::ProviderProxy::Disabled,
                None,
            )
            .expect("provider client should build")
        };

        let started = Instant::now();
        let error = client
            .post(endpoint)
            .send()
            .await
            .expect_err("blackholed TLS handshake must time out");
        let elapsed = started.elapsed();
        blackhole.abort();

        assert!(
            elapsed < Duration::from_secs(5),
            "connect timeout must fire before the 15s total timeout; elapsed={elapsed:?}, error={error}"
        );
    }

    #[tokio::test]
    async fn connect_timeout_fires_when_dns_resolution_stalls() {
        let endpoint =
            url::Url::parse("http://stalled-dns.invalid:8080/v1/test").expect("endpoint parses");
        let client = {
            let _ceiling = super::TestConnectTimeoutCeilingGuard::set(Duration::from_millis(150));
            super::provider_client(
                "ConnectTimeoutDnsTest",
                Duration::from_secs(15),
                Some(&endpoint),
                super::ProviderProxy::Disabled,
                Some(Arc::new(StallingDnsResolver)),
            )
            .expect("provider client should build")
        };

        let started = Instant::now();
        let error = client
            .post(endpoint)
            .send()
            .await
            .expect_err("stalled DNS resolution must time out");
        let elapsed = started.elapsed();

        assert!(
            elapsed < Duration::from_secs(5),
            "connect timeout must bound stalled DNS without waiting for 15s total timeout; elapsed={elapsed:?}, error={error}"
        );
    }

    #[tokio::test]
    async fn dns_resolver_pins_validated_address_and_preserves_keep_alive_reuse() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let address = listener.local_addr().expect("listener address");
        let accepts = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let accepts_server = Arc::clone(&accepts);
        let requests_server = Arc::clone(&requests);

        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("client connects");
            accepts_server.fetch_add(1, Ordering::SeqCst);
            let mut buffer = [0_u8; 4096];
            for _ in 0..2 {
                let count = socket.read(&mut buffer).await.expect("request reads");
                if count == 0 {
                    break;
                }
                requests_server.fetch_add(1, Ordering::SeqCst);
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\nok")
                    .await
                    .expect("response writes");
            }
        });

        let endpoint =
            url::Url::parse(&format!("http://pinned.invalid:{}/v1/test", address.port()))
                .expect("endpoint parses");
        let resolver = Arc::new(DynamicTestResolver::allowing(address));
        let client = super::provider_client(
            "PinnedTest",
            Duration::from_secs(5),
            Some(&endpoint),
            super::ProviderProxy::Disabled,
            Some(Arc::clone(&resolver) as Arc<dyn AiProviderDnsResolver>),
        )
        .expect("provider client should build");

        for _ in 0..2 {
            let response = client
                .post(endpoint.clone())
                .send()
                .await
                .expect("pinned request should succeed");
            assert_eq!(response.status(), reqwest::StatusCode::OK);
            assert_eq!(response.text().await.expect("body reads"), "ok");
        }
        server.await.expect("server completes");

        assert_eq!(resolver.recorded_hosts().await, vec!["pinned.invalid"]);
        assert_eq!(
            accepts.load(Ordering::SeqCst),
            1,
            "keep-alive connection pooling must reuse the single validated connection"
        );
        assert_eq!(requests.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn dns_resolver_refusal_and_empty_addrs_prevent_connection() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let address = listener.local_addr().expect("listener address");
        let endpoint = url::Url::parse(&format!(
            "http://blocked.invalid:{}/v1/test",
            address.port()
        ))
        .expect("endpoint parses");

        let refusing = Arc::new(DynamicTestResolver::refusing());
        let client = super::provider_client(
            "RefusedTest",
            Duration::from_secs(5),
            Some(&endpoint),
            super::ProviderProxy::Disabled,
            Some(Arc::clone(&refusing) as Arc<dyn AiProviderDnsResolver>),
        )
        .expect("provider client should build");
        let err = client
            .post(endpoint.clone())
            .send()
            .await
            .expect_err("refused host must fail");
        assert!(matches!(
            super::classify_transport_error(&err),
            ProviderError::EgressDenied
        ));
        assert_eq!(refusing.recorded_hosts().await, vec!["blocked.invalid"]);

        let empty = Arc::new(DynamicTestResolver::allowing(address));
        empty.empty_on_allow.store(true, Ordering::SeqCst);
        let client = super::provider_client(
            "EmptyAddrsTest",
            Duration::from_secs(5),
            Some(&endpoint),
            super::ProviderProxy::Disabled,
            Some(Arc::clone(&empty) as Arc<dyn AiProviderDnsResolver>),
        )
        .expect("provider client should build");
        let err = client
            .post(endpoint)
            .send()
            .await
            .expect_err("empty address list must fail");
        assert!(matches!(
            super::classify_transport_error(&err),
            ProviderError::EgressDenied
        ));

        let no_connection =
            tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
        assert!(
            no_connection.is_err(),
            "no TCP connection may reach the listener when the resolver refuses"
        );
    }

    #[tokio::test]
    async fn dns_resolver_intercepts_localhost_instead_of_loopback_override() {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("listener should bind");
        let address = listener.local_addr().expect("listener address");
        let endpoint = url::Url::parse(&format!("http://localhost:{}/v1/test", address.port()))
            .expect("endpoint parses");
        let resolver = Arc::new(DynamicTestResolver::refusing());
        let client = super::provider_client(
            "LocalhostOverrideTest",
            Duration::from_secs(5),
            Some(&endpoint),
            super::ProviderProxy::Disabled,
            Some(Arc::clone(&resolver) as Arc<dyn AiProviderDnsResolver>),
        )
        .expect("provider client should build");

        let err = client
            .post(endpoint)
            .send()
            .await
            .expect_err("custom resolver must intercept localhost");
        assert!(matches!(
            super::classify_transport_error(&err),
            ProviderError::EgressDenied
        ));
        assert_eq!(resolver.recorded_hosts().await, vec!["localhost"]);
        let no_connection =
            tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
        assert!(
            no_connection.is_err(),
            "refused localhost must not connect to loopback listener"
        );
    }

    #[tokio::test]
    async fn dns_resolver_validates_ip_literal_endpoints() {
        let literal_url = url::Url::parse("http://127.0.0.1:8080/v1/test").expect("url parses");
        let timeout = Duration::from_secs(5);

        let allowed: Arc<dyn AiProviderDnsResolver> = Arc::new(DynamicTestResolver::allowing(
            SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        ));
        super::validate_literal_endpoint_address(Some(&allowed), &literal_url, timeout)
            .await
            .expect("matching literal IP must pass");

        let mismatched: Arc<dyn AiProviderDnsResolver> = Arc::new(DynamicTestResolver::allowing(
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1)), 0),
        ));
        assert!(matches!(
            super::validate_literal_endpoint_address(Some(&mismatched), &literal_url, timeout)
                .await,
            Err(ProviderError::EgressDenied)
        ));

        let refused: Arc<dyn AiProviderDnsResolver> = Arc::new(DynamicTestResolver::refusing());
        assert!(matches!(
            super::validate_literal_endpoint_address(Some(&refused), &literal_url, timeout).await,
            Err(ProviderError::EgressDenied)
        ));

        struct CustomErrorResolver(fn() -> ProviderError);

        #[async_trait]
        impl AiProviderDnsResolver for CustomErrorResolver {
            async fn resolve_host(&self, _host: &str) -> Result<Vec<SocketAddr>, ProviderError> {
                Err((self.0)())
            }
        }

        let leaked_config: Arc<dyn AiProviderDnsResolver> = Arc::new(CustomErrorResolver(|| {
            ProviderError::InvalidConfiguration("secret internal detail".to_owned())
        }));
        assert!(matches!(
            super::validate_literal_endpoint_address(Some(&leaked_config), &literal_url, timeout)
                .await,
            Err(ProviderError::Unavailable)
        ));

        let cred_err: Arc<dyn AiProviderDnsResolver> =
            Arc::new(CustomErrorResolver(|| ProviderError::CredentialUnavailable));
        assert!(matches!(
            super::validate_literal_endpoint_address(Some(&cred_err), &literal_url, timeout).await,
            Err(ProviderError::Unavailable)
        ));

        let rejected: Arc<dyn AiProviderDnsResolver> =
            Arc::new(CustomErrorResolver(|| ProviderError::Rejected));
        assert!(matches!(
            super::validate_literal_endpoint_address(Some(&rejected), &literal_url, timeout).await,
            Err(ProviderError::Rejected)
        ));

        let stalling: Arc<dyn AiProviderDnsResolver> = Arc::new(StallingDnsResolver);
        let started = Instant::now();
        let timed_out = super::validate_literal_endpoint_address(
            Some(&stalling),
            &literal_url,
            Duration::from_millis(150),
        )
        .await;
        assert!(matches!(timed_out, Err(ProviderError::Unavailable)));
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "literal validation must time out within connect_timeout; elapsed={:?}",
            started.elapsed()
        );
    }

    #[tokio::test]
    async fn provider_client_refuses_redirects_to_disallowed_target() {
        let target_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("redirect target listener should bind");
        let target_addr = target_listener.local_addr().expect("target addr");

        let initial_listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("initial listener should bind");
        let initial_addr = initial_listener.local_addr().expect("initial addr");

        let server = tokio::spawn(async move {
            let (mut socket, _) = initial_listener.accept().await.expect("client connects");
            let mut buffer = [0_u8; 4096];
            let _ = socket.read(&mut buffer).await;
            let response = format!(
                "HTTP/1.1 302 Found\r\nlocation: http://redirect-target.invalid:{}/secret\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                target_addr.port()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("redirect writes");
        });

        let endpoint = url::Url::parse(&format!(
            "http://initial.invalid:{}/v1/test",
            initial_addr.port()
        ))
        .expect("endpoint parses");
        let resolver = Arc::new(DynamicTestResolver::allowing(initial_addr));
        let client = super::provider_client(
            "RedirectTest",
            Duration::from_secs(5),
            Some(&endpoint),
            super::ProviderProxy::Disabled,
            Some(Arc::clone(&resolver) as Arc<dyn AiProviderDnsResolver>),
        )
        .expect("provider client should build");

        let response = client
            .post(endpoint)
            .send()
            .await
            .expect("redirect response returned without following");
        assert_eq!(response.status(), reqwest::StatusCode::FOUND);
        server.await.expect("server completes");

        assert_eq!(resolver.recorded_hosts().await, vec!["initial.invalid"]);
        let no_redirect_connection =
            tokio::time::timeout(Duration::from_millis(50), target_listener.accept()).await;
        assert!(
            no_redirect_connection.is_err(),
            "redirect target must never be contacted"
        );
    }
}
