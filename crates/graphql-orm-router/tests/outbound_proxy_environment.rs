//! Static outbound clients ignore proxy environment variables by default.
//!
//! A child process receives its proxy configuration before any client starts.

use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

use graphql_orm_router::{
    AuthenticationProvider, JwksAuthenticationConfig, JwksAuthenticationProvider, RouterConfig,
    StaticSubgraph,
};
use hive_router::ntex;
use jsonwebtoken::{
    Algorithm, EncodingKey,
    jwk::{Jwk, JwkSet, PublicKeyUse},
};

const RSA_PRIVATE_KEY: &str = include_str!("fixtures/test-rsa-private.pem");
const CHILD: &str = "GRAPHQL_ORM_ROUTER_PROXY_TEST_CHILD";
const COMPLETED: &str = "router proxy assertions completed";
const PROXY_VARIABLES: [&str; 6] = [
    "HTTP_PROXY",
    "http_proxy",
    "HTTPS_PROXY",
    "https_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// A loopback listener that answers every request with one fixed body.
struct Fixture {
    address: SocketAddr,
    connections: Arc<AtomicUsize>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Fixture {
    fn start(content_type: &'static str, body: String) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let connections = Arc::new(AtomicUsize::new(0));
        let stopping = Arc::new(AtomicBool::new(false));
        let thread_connections = connections.clone();
        let thread_stopping = stopping.clone();
        let thread = thread::spawn(move || {
            // Blocking accept; `Drop` sets `stopping` and connects to wake it.
            while let Ok((mut stream, _)) = listener.accept() {
                if thread_stopping.load(Ordering::Acquire) {
                    return;
                }
                thread_connections.fetch_add(1, Ordering::AcqRel);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut request = Vec::new();
                let mut buffer = [0_u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    match stream.read(&mut buffer) {
                        Ok(0) | Err(_) => break,
                        Ok(count) => request.extend_from_slice(&buffer[..count]),
                    }
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Self {
            address,
            connections,
            stopping,
            thread: Some(thread),
        }
    }

    fn origin(&self) -> String {
        format!("http://{}", self.address)
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::Acquire)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        // Wake the blocking listener so it observes `stopping`.
        let _ = TcpStream::connect(self.address);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn jwks() -> String {
    let key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
    let mut jwk = Jwk::from_encoding_key(&key, Algorithm::RS256).unwrap();
    jwk.common.key_id = Some("proxy-test-key".to_owned());
    jwk.common.public_key_use = Some(PublicKeyUse::Signature);
    serde_json::to_string(&JwkSet { keys: vec![jwk] }).unwrap()
}

#[ntex::test]
async fn static_outbound_clients_ignore_proxy_environment_unless_opted_in() {
    if std::env::var_os(CHILD).is_some() {
        assert_proxy_behavior().await;
        println!("\n{COMPLETED}");
        return;
    }

    // The "proxy" answers with a body no client accepts, so a proxied request
    // is visible both as a connection and as a failure.
    let proxy = Fixture::start("text/plain", "proxied".to_owned());
    let output = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "static_outbound_clients_ignore_proxy_environment_unless_opted_in",
            "--nocapture",
        ])
        .env(CHILD, "1")
        .envs(PROXY_VARIABLES.map(|name| (name, proxy.origin())))
        .env_remove("NO_PROXY")
        .env_remove("no_proxy")
        .output()
        .expect("run the proxy assertions in the child process");
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.lines().any(|line| line == COMPLETED),
        "proxy child exited with {}\n{stdout}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(proxy.connections(), 2);
}

async fn assert_proxy_behavior() {
    let sdl = Fixture::start(
        "application/graphql",
        "type Query { value: String }".to_owned(),
    );
    let keys = Fixture::start("application/json", jwks());

    let router = || {
        RouterConfig::new("127.0.0.1:0".parse().unwrap())
            .allow_anonymous_development(true)
            .with_subgraph(StaticSubgraph::new(
                "values",
                format!("{}/graphql", sdl.origin()),
                format!("{}/sdl", sdl.origin()),
            ))
    };
    router()
        .prepare()
        .await
        .expect("the schema client must connect directly");
    assert_eq!(sdl.connections(), 1);

    let authentication = || {
        JwksAuthenticationConfig::new(
            format!("{}/jwks", keys.origin()),
            "https://issuer.test",
            ["graphql-router"],
        )
        .unwrap()
        .allow_insecure_loopback_http_for_development(true)
    };
    JwksAuthenticationProvider::new(authentication())
        .unwrap()
        .initialize()
        .await
        .expect("the JWKS client must connect directly");
    assert_eq!(keys.connections(), 1);

    // The explicit opt-in restores the environment proxy for both clients.
    assert!(
        router()
            .use_environment_proxy(true)
            .prepare()
            .await
            .is_err()
    );
    assert!(
        JwksAuthenticationProvider::new(authentication().use_environment_proxy(true))
            .unwrap()
            .initialize()
            .await
            .is_err()
    );
    assert_eq!(sdl.connections(), 1);
    assert_eq!(keys.connections(), 1);
}
