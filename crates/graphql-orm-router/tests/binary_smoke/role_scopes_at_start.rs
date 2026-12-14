//! The executable loads its role-scope catalogue before it accepts requests,
//! and starts without one when the catalogue is unavailable.

use agql_auth::{
    RoleScopeCatalogue, RoleScopeCatalogueClaims, RoleScopeDefinition, RoleScopeGrant,
    SignedRoleScopeCatalogue,
};

use super::*;

const CATALOGUE_AUDIENCE: &str = "role-catalogue-clients";
const ROLE: &str = "smoke-operator";

/// Serves the signed catalogue, or 503 while it is marked unavailable.
struct CatalogueServer {
    address: SocketAddr,
    available: Arc<AtomicBool>,
    requests: Arc<AtomicUsize>,
    /// Requests answered with the catalogue.
    served: Arc<AtomicUsize>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl CatalogueServer {
    fn start(available: bool) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let available = Arc::new(AtomicBool::new(available));
        let requests = Arc::new(AtomicUsize::new(0));
        let served = Arc::new(AtomicUsize::new(0));
        let stopping = Arc::new(AtomicBool::new(false));
        let thread = {
            let (available, requests, served, stopping) = (
                available.clone(),
                requests.clone(),
                served.clone(),
                stopping.clone(),
            );
            let body = signed_catalogue();
            thread::spawn(move || {
                // Blocking accept; `Drop` sets `stopping` and connects to wake it.
                while let Ok((mut stream, _)) = listener.accept() {
                    if stopping.load(Ordering::Acquire) {
                        return;
                    }
                    requests.fetch_add(1, Ordering::AcqRel);
                    let _ = stream.set_read_timeout(Some(TIMEOUT));
                    if read_http_head(&mut stream).is_err() {
                        continue;
                    }
                    let status = if available.load(Ordering::Acquire) {
                        served.fetch_add(1, Ordering::AcqRel);
                        "200 OK"
                    } else {
                        "503 Service Unavailable"
                    };
                    let _ = write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                }
            })
        };
        Self {
            address,
            available,
            requests,
            served,
            stopping,
            thread: Some(thread),
        }
    }
}

impl Drop for CatalogueServer {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        // Wake the blocking listener so it observes `stopping`.
        let _ = TcpStream::connect(self.address);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn signed_catalogue() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let catalogue = RoleScopeCatalogue::new(
        "revision-1",
        [RoleScopeDefinition::new("router.smoke")],
        [RoleScopeGrant::new(
            ROLE,
            "Smoke operator",
            ["router.smoke"],
        )],
    );
    let claims = RoleScopeCatalogueClaims::new(
        catalogue.clone(),
        TOKEN_ISSUER,
        CATALOGUE_AUDIENCE,
        now - 10,
        now + 3_600,
    );
    let signature = signed_token(&serde_json::to_value(claims).unwrap());
    serde_json::to_string(&SignedRoleScopeCatalogue::new(catalogue, signature)).unwrap()
}

fn role_token() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    signed_token(&json!({
        "sub": "role-only-client",
        "iss": TOKEN_ISSUER,
        "aud": [TOKEN_AUDIENCE],
        "exp": now + 3_600,
        "authorization_roles": [ROLE]
    }))
}

/// A subgraph that answers its first request too.
fn answering_subgraph() -> FixtureSubgraph {
    let mut subgraph = FixtureSubgraph::start();
    drop(subgraph.release_held.take());
    subgraph
}

fn start_router(
    subgraph: &FixtureSubgraph,
    catalogue: &CatalogueServer,
) -> (SocketAddr, KillOnDrop) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let origin = subgraph.origin();
    let config = TemporaryConfig::new(
        json!({
            "listener": SocketAddr::from(([127, 0, 0, 1], 0)).to_string(),
            "graphqlPath": "/graphql",
            "authentication": {
                "jwksUrl": format!("{origin}/jwks"),
                "issuer": TOKEN_ISSUER,
                "audiences": [TOKEN_AUDIENCE],
                "allowInsecureLoopbackJwks": true,
                "roleScopeCatalogue": {
                    "url": format!("http://{}/catalogue", catalogue.address),
                    "audience": CATALOGUE_AUDIENCE,
                    "allowInsecureLoopbackHttp": true,
                    "retryBackoffSeconds": 1,
                    "maximumRetryBackoffSeconds": 1
                }
            },
            "subgraphs": [{
                "name": "hello",
                "graphqlUrl": format!("{origin}/graphql"),
                "sdlUrl": format!("{origin}/sdl"),
                "protocolUrl": format!("{origin}/.well-known/graphql-router")
            }],
            "subscriptions": {}
        })
        .to_string(),
    );
    let child = Command::new(env!("CARGO_BIN_EXE_graphql-orm-router"))
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(listener)))
        .arg("--listen-stdin")
        .arg("--config")
        .arg(config.path())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("router executable should start");
    let mut child = KillOnDrop(child);
    wait_until_ready(address, &mut child.0);
    (address, child)
}

fn query_status(address: SocketAddr, token: &str) -> u16 {
    let authorization = format!("Bearer {token}");
    http(
        address,
        "POST",
        "/graphql",
        &[("authorization", authorization.as_str())],
        br#"{"query":"{ hello }"}"#,
    )
    .expect("router GraphQL response")
    .0
}

/// Whether the router acknowledges `connection_init` instead of closing.
fn websocket_is_acknowledged(address: SocketAddr, token: &str) -> bool {
    let mut websocket = TestWebSocket::connect(address);
    websocket.send_json(&json!({
        "type": "connection_init",
        "payload": {"authorization": format!("Bearer {token}")}
    }));
    loop {
        let (opcode, payload) = read_websocket_frame(&mut websocket.stream, false).unwrap();
        match opcode {
            0x1 => {
                let message: Value = serde_json::from_slice(&payload).unwrap();
                return message["type"] == "connection_ack";
            }
            0x8 => return false,
            _ => {}
        }
    }
}

#[test]
fn first_role_request_after_start_is_accepted() {
    for websocket_first in [false, true] {
        let subgraph = answering_subgraph();
        let catalogue = CatalogueServer::start(true);
        let (address, _router) = start_router(&subgraph, &catalogue);
        let token = role_token();
        if websocket_first {
            assert!(websocket_is_acknowledged(address, &token));
        } else {
            assert_eq!(query_status(address, &token), 200);
        }
        assert_eq!(catalogue.requests.load(Ordering::Acquire), 1);
    }
}

#[test]
fn router_starts_without_its_catalogue_and_recovers_without_a_role_request() {
    let subgraph = answering_subgraph();
    let catalogue = CatalogueServer::start(false);
    // Returns only after `/readiness` answers 200, with the catalogue down.
    let (address, _router) = start_router(&subgraph, &catalogue);
    let (role, direct) = (role_token(), bearer_token());
    assert_eq!(query_status(address, &role), 503);
    assert!(!websocket_is_acknowledged(address, &role));
    assert_eq!(query_status(address, &direct), 200);
    assert!(websocket_is_acknowledged(address, &direct));

    // No role request from here on: only the router's own retry can ask again.
    catalogue.available.store(true, Ordering::Release);
    let deadline = Instant::now() + TIMEOUT;
    while catalogue.served.load(Ordering::Acquire) == 0 {
        assert!(Instant::now() < deadline, "the catalogue was not retried");
        thread::sleep(Duration::from_millis(25));
    }
    while query_status(address, &role) != 200 {
        assert!(Instant::now() < deadline, "role requests did not recover");
        thread::sleep(Duration::from_millis(25));
    }
    assert!(websocket_is_acknowledged(address, &role));
}

/// The log names the catalogue that is missing even when no retry is due for a
/// minute and only warnings are logged.
#[test]
fn executable_warns_when_it_starts_without_its_catalogues() {
    const STARTED_WITHOUT: &str = "starting without a role-scope catalogue";
    const NOT_LOADED: &str = "role-scope catalogue could not be loaded";
    for available in [false, true] {
        let subgraph = answering_subgraph();
        let origin = subgraph.origin();
        let catalogue = CatalogueServer::start(available);
        let authentication = |audience: &str| {
            json!({
                "jwksUrl": format!("{origin}/jwks"),
                "issuer": TOKEN_ISSUER,
                "audiences": [audience],
                "allowInsecureLoopbackJwks": true,
                "roleScopeCatalogue": {
                    "url": format!("http://{}/catalogue", catalogue.address),
                    "audience": CATALOGUE_AUDIENCE,
                    "allowInsecureLoopbackHttp": true,
                    "retryBackoffSeconds": 60
                }
            })
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        // The administrative listener needs a known port. A non-default
        // loopback address keeps parallel tests from taking it meanwhile.
        let admin = TcpListener::bind((std::net::Ipv4Addr::new(127, 0, 1, 4), 0))
            .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
            .unwrap()
            .local_addr()
            .unwrap();
        let config = TemporaryConfig::new(
            json!({
                "listener": SocketAddr::from(([127, 0, 0, 1], 0)).to_string(),
                "graphqlPath": "/graphql",
                "authentication": authentication(TOKEN_AUDIENCE),
                "admin": {
                    "listener": admin.to_string(),
                    "authentication": authentication("router-operators"),
                    "network": {}
                },
                "subgraphs": [{
                    "name": "hello",
                    "graphqlUrl": format!("{origin}/graphql"),
                    "sdlUrl": format!("{origin}/sdl"),
                    "protocolUrl": format!("{origin}/.well-known/graphql-router")
                }],
                "telemetry": {"logLevel": "warn"}
            })
            .to_string(),
        );

        let checked = Command::new(env!("CARGO_BIN_EXE_graphql-orm-router"))
            .arg("--config")
            .arg(config.path())
            .arg("--check")
            .output()
            .expect("router executable check should run");
        let (stdout, stderr) = (
            String::from_utf8_lossy(&checked.stdout),
            String::from_utf8_lossy(&checked.stderr),
        );
        assert!(checked.status.success(), "{stderr}");
        assert!(stdout.contains("configuration ready"), "{stdout}");
        let warnings = stderr.lines().collect::<Vec<_>>();
        if available {
            assert!(warnings.is_empty(), "{stderr}");
        } else {
            assert_eq!(warnings.len(), 2, "{stderr}");
            for (warning, audience) in warnings.iter().zip([TOKEN_AUDIENCE, "router-operators"]) {
                assert!(warning.contains(NOT_LOADED), "{stderr}");
                assert!(warning.contains("unsuccessful status"), "{stderr}");
                assert!(warning.contains(audience), "{stderr}");
            }
        }

        let child = Command::new(env!("CARGO_BIN_EXE_graphql-orm-router"))
            .stdin(Stdio::from(std::os::fd::OwnedFd::from(listener)))
            .arg("--listen-stdin")
            .arg("--config")
            .arg(config.path())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("router executable should start");
        let mut child = KillOnDrop(child);
        wait_until_ready(address, &mut child.0);
        let mut output = String::new();
        child.0.kill().unwrap();
        let (mut stdout, mut stderr) = (
            child.0.stdout.take().unwrap(),
            child.0.stderr.take().unwrap(),
        );
        stdout.read_to_string(&mut output).unwrap();
        stderr.read_to_string(&mut output).unwrap();
        let warnings = output
            .lines()
            .filter(|line| line.contains(STARTED_WITHOUT))
            .collect::<Vec<_>>();
        if available {
            assert!(warnings.is_empty(), "{output}");
        } else {
            assert_eq!(warnings.len(), 2, "{output}");
            assert!(warnings[0].contains("public"), "{output}");
            assert!(warnings[1].contains("administrative"), "{output}");
        }
    }
}
