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
        super::client::provider_connect_timeout(Duration::from_secs(120)),
        crate::AI_MAXIMUM_ENTITY_REFERENCE_DELIVERY_AGE
    );
    assert_eq!(
        super::client::provider_connect_timeout(Duration::from_secs(15)),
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

    let endpoint =
        url::Url::parse(&format!("https://{address}/v1/test")).expect("endpoint URL should parse");
    let client = {
        let _ceiling =
            super::client::TestConnectTimeoutCeilingGuard::set(Duration::from_millis(150));
        super::provider_client(
            "ConnectTimeoutTest",
            Duration::from_secs(5),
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
        elapsed < Duration::from_secs(2),
        "connect timeout must fire before the 5s total timeout; elapsed={elapsed:?}, error={error}"
    );
}

#[tokio::test]
async fn connect_timeout_fires_when_dns_resolution_stalls() {
    let endpoint =
        url::Url::parse("http://stalled-dns.invalid:8080/v1/test").expect("endpoint parses");
    let client = {
        let _ceiling =
            super::client::TestConnectTimeoutCeilingGuard::set(Duration::from_millis(150));
        super::provider_client(
            "ConnectTimeoutDnsTest",
            Duration::from_secs(5),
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
        elapsed < Duration::from_secs(2),
        "connect timeout must bound stalled DNS without waiting for 5s total timeout; elapsed={elapsed:?}, error={error}"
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

    let endpoint = url::Url::parse(&format!("http://pinned.invalid:{}/v1/test", address.port()))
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

    let no_connection = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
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
    let no_connection = tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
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
    super::dns::validate_literal_endpoint_address(Some(&allowed), &literal_url, timeout)
        .await
        .expect("matching literal IP must pass");

    let mismatched: Arc<dyn AiProviderDnsResolver> = Arc::new(DynamicTestResolver::allowing(
        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 1)), 0),
    ));
    assert!(matches!(
        super::dns::validate_literal_endpoint_address(Some(&mismatched), &literal_url, timeout)
            .await,
        Err(ProviderError::EgressDenied)
    ));

    let refused: Arc<dyn AiProviderDnsResolver> = Arc::new(DynamicTestResolver::refusing());
    assert!(matches!(
        super::dns::validate_literal_endpoint_address(Some(&refused), &literal_url, timeout).await,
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
        super::dns::validate_literal_endpoint_address(Some(&leaked_config), &literal_url, timeout)
            .await,
        Err(ProviderError::Unavailable)
    ));

    let cred_err: Arc<dyn AiProviderDnsResolver> =
        Arc::new(CustomErrorResolver(|| ProviderError::CredentialUnavailable));
    assert!(matches!(
        super::dns::validate_literal_endpoint_address(Some(&cred_err), &literal_url, timeout).await,
        Err(ProviderError::Unavailable)
    ));

    let rejected: Arc<dyn AiProviderDnsResolver> =
        Arc::new(CustomErrorResolver(|| ProviderError::Rejected));
    assert!(matches!(
        super::dns::validate_literal_endpoint_address(Some(&rejected), &literal_url, timeout).await,
        Err(ProviderError::Rejected)
    ));

    let stalling: Arc<dyn AiProviderDnsResolver> = Arc::new(StallingDnsResolver);
    let started = Instant::now();
    let timed_out = super::dns::validate_literal_endpoint_address(
        Some(&stalling),
        &literal_url,
        Duration::from_millis(150),
    )
    .await;
    assert!(matches!(timed_out, Err(ProviderError::Unavailable)));
    assert!(
        started.elapsed() < Duration::from_secs(1),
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
