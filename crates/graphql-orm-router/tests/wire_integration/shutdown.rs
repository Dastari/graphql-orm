//! A graceful shutdown finishes the work it accepted.
//!
//! Workers share one pool of subgraph connections, and the worker that opened a
//! connection keeps driving it. Every test here makes one worker open the
//! connection and another one use it when the shutdown starts. The fixture
//! subgraph answers over kept connections and reports one that closes while it
//! still owes an answer.
use super::*;

const READ: &str = "query Held($id: ID!) { product(id: $id) { name } }";
const WRITE: &str = r#"mutation Held($id: ID!) { renameProduct(id: $id, name: "held") { name } }"#;
const WARM: &str = r#"{ product(id: "warm") { name } }"#;
const BEARER: (&str, &str) = ("authorization", "Bearer product-p1");
/// How long idle workers get to stop while an answer is held back. They need a
/// small part of it.
const WORKERS_STOP: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct PoolState {
    /// The connection of each request, in order of arrival.
    requests: Mutex<Vec<usize>>,
    /// Requests whose connection closed before the answer.
    broken: AtomicUsize,
    released: AtomicBool,
    stopped: AtomicBool,
}

/// Products and files over kept connections. Requests for the product or the
/// file `held` wait.
struct PooledSubgraph {
    address: SocketAddr,
    state: Arc<PoolState>,
    accept: Option<JoinHandle<()>>,
}

impl PooledSubgraph {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let state = Arc::new(PoolState::default());
        let shared = state.clone();
        let accept = thread::spawn(move || {
            for (connection, stream) in listener.incoming().enumerate() {
                if shared.stopped.load(Ordering::Acquire) {
                    return;
                }
                let state = shared.clone();
                thread::spawn(move || serve(stream.unwrap(), connection, &state));
            }
        });
        Self {
            address,
            state,
            accept: Some(accept),
        }
    }

    fn requests(&self) -> Vec<usize> {
        self.state.requests.lock().unwrap().clone()
    }

    fn release(&self) {
        self.state.released.store(true, Ordering::Release);
    }

    fn broken(&self) -> usize {
        self.state.broken.load(Ordering::Acquire)
    }
}

impl Drop for PooledSubgraph {
    fn drop(&mut self) {
        self.release();
        self.state.stopped.store(true, Ordering::Release);
        // Wakes the accept loop. The listener may already be gone.
        let _ = TcpStream::connect(self.address);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
    }
}

fn serve(mut stream: TcpStream, connection: usize, state: &PoolState) {
    // An idle connection ends with the router, not with a timeout.
    while let Ok((head, mut body)) = read_head_and_body(&mut stream) {
        if read_http_body(&mut stream, &head, &mut body).is_err() {
            return;
        }
        let body = String::from_utf8(body).unwrap();
        state.requests.lock().unwrap().push(connection);
        if body.contains("\"held\"")
            || body.contains(r#"\"held\""#)
            || head.starts_with("GET /files/held ")
        {
            stream
                .set_read_timeout(Some(Duration::from_millis(10)))
                .unwrap();
            while !state.released.load(Ordering::Acquire) {
                // Nothing but the end of the connection can arrive here.
                if matches!(stream.peek(&mut [0]), Ok(0)) {
                    state.broken.fetch_add(1, Ordering::AcqRel);
                    return;
                }
            }
            stream.set_read_timeout(None).unwrap();
        }
        let field = if body.contains("renameProduct") {
            "renameProduct"
        } else {
            "product"
        };
        let answer =
            json!({"data": {field: {"__typename": "Product", "id": "p1", "name": "desk"}}})
                .to_string();
        if write!(
            stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{answer}",
            answer.len()
        )
        .is_err()
        {
            return;
        }
    }
}

struct Fixture {
    products: PooledSubgraph,
    router: TestRouter,
    _endpoints: Box<dyn std::any::Any>,
}

impl Fixture {
    /// Starts a router and lets one worker open the subgraph connection.
    fn start(grace_seconds: u64) -> Self {
        let products = PooledSubgraph::start();
        let endpoint = format!("http://{}/graphql", products.address);
        let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
        let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
        let reviews_sdl = LoopbackSdl::start(REVIEWS);
        let products_protocol = LoopbackProtocol::start(protocol_descriptor(
            "products",
            endpoint.clone(),
            products_sdl.endpoint(),
            authenticated_product_operations(false),
        ));
        let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
            "reviews",
            reviews.endpoint(),
            reviews_sdl.endpoint(),
            Vec::new(),
        ));
        let config = json!({
            "subgraphs": [],
            "gracefulShutdownTimeoutSeconds": grace_seconds,
            "byteRoutes": [{
                "prefix": "/files",
                "upstream": format!("http://{}/files", products.address),
                "public": true,
            }],
        });
        let mut router = TestRouter::spawn_authenticated_mode_with_env(
            "auth-subscriptions-graceful",
            endpoint,
            reviews.endpoint(),
            products_sdl.endpoint(),
            reviews_sdl.endpoint(),
            products_protocol.endpoint(),
            reviews_protocol.endpoint(),
            &[(deadlines::CONFIG, &config.to_string())],
        );
        router.wait_until_ready();
        let warm = router.graphql_at("/api/graphql", json!({"query": WARM}), &[BEARER]);
        assert_eq!(warm["data"]["product"]["name"], "desk", "{warm}");
        Self {
            products,
            router,
            _endpoints: Box::new((
                reviews,
                products_sdl,
                reviews_sdl,
                products_protocol,
                reviews_protocol,
            )),
        }
    }

    /// Sends an operation that the subgraph holds, over a new connection and
    /// so on another worker than the one that opened the subgraph connection.
    fn hold(&self, query: &'static str) -> JoinHandle<io::Result<HttpResponse>> {
        let body = json!({"query": query, "variables": {"id": "held"}}).to_string();
        let held = self.send("POST", "/api/graphql", Some(body));
        self.wait_for_requests(&[0, 0]);
        held
    }

    fn send(
        &self,
        method: &'static str,
        path: &'static str,
        body: Option<String>,
    ) -> JoinHandle<io::Result<HttpResponse>> {
        let address = self.router.address;
        thread::spawn(move || {
            raw_http_within(
                address,
                method,
                path,
                &[BEARER],
                body.as_deref().map(str::as_bytes),
                Duration::from_secs(30),
            )
        })
    }

    /// Waits for these requests, each given as the connection it came over.
    fn wait_for_requests(&self, connections: &[usize]) {
        wait_until("the held upstream request", || {
            self.products.requests().len() == connections.len()
        });
        assert_eq!(
            self.products.requests(),
            connections,
            "both workers must use the one pooled connection"
        );
    }

    /// Closing stdin is the child's shutdown signal.
    fn shut_down(&self) -> Instant {
        drop(
            lock_child(&self.router.child)
                .as_mut()
                .unwrap()
                .stdin
                .take(),
        );
        let started = Instant::now();
        wait_until("the public listener to close", || {
            TcpStream::connect(self.router.address).is_err()
        });
        started
    }

    fn wait_for_exit(&self) {
        let mut child = lock_child(&self.router.child).take().unwrap();
        assert!(child.wait().unwrap().success(), "graceful exit code");
    }
}

fn assert_http_operation_finishes(query: &'static str, field: &str) {
    let fixture = Fixture::start(10);
    let held = fixture.hold(query);
    fixture.shut_down();
    thread::sleep(WORKERS_STOP);
    assert_eq!(
        fixture.products.broken(),
        0,
        "an idle worker closed the subgraph connection of a running operation"
    );
    fixture.products.release();
    let response = held.join().unwrap().expect("the answer must arrive");
    let body = expect_graphql_json(&response, 200, "held operation");
    assert_eq!(body, json!({"data": {field: {"name": "desk"}}}));
    fixture.wait_for_exit();
    assert_eq!(fixture.products.requests().len(), 2, "nothing is replayed");
}

#[test]
fn accepted_mutation_finishes_after_idle_workers_would_have_stopped() {
    assert_http_operation_finishes(WRITE, "renameProduct");
}

#[test]
fn accepted_query_finishes_after_idle_workers_would_have_stopped() {
    assert_http_operation_finishes(READ, "product");
}

#[test]
fn accepted_byte_route_request_finishes_after_idle_workers_would_have_stopped() {
    let fixture = Fixture::start(10);
    // Byte routes have a connection pool of their own.
    let warm = fixture.send("GET", "/files/warm", None);
    let warm = warm.join().unwrap().unwrap();
    assert_eq!(warm.status, 200);
    let held = fixture.send("GET", "/files/held", None);
    fixture.wait_for_requests(&[0, 1, 1]);
    fixture.shut_down();
    thread::sleep(WORKERS_STOP);
    assert_eq!(
        fixture.products.broken(),
        0,
        "an idle worker closed the upstream connection of a running request"
    );
    fixture.products.release();
    let response = held.join().unwrap().expect("the answer must arrive");
    assert_eq!((response.status, response.body), (200, warm.body));
    fixture.wait_for_exit();
    assert_eq!(fixture.products.requests().len(), 3, "nothing is replayed");
}

#[test]
fn accepted_websocket_mutation_finishes_and_new_operations_are_refused() {
    let fixture = Fixture::start(10);
    let mut socket = TestWebSocket::connect_at(fixture.router.address, "/api/graphql");
    socket.connection_init();
    // An idle session does not wait for the busy one.
    let mut idle = TestWebSocket::connect_at(fixture.router.address, "/api/graphql");
    idle.connection_init();
    socket.subscribe_with_variables("held", WRITE, json!({"id": "held"}));
    fixture.wait_for_requests(&[0, 0]);
    fixture.shut_down();
    assert_eq!(idle.wait_for_close(), 1001);
    socket.subscribe("late", WARM);
    let refused = socket.wait_for_operation_message("late", "error");
    assert_eq!(
        refused["payload"][0]["extensions"]["code"], "ROUTER_SHUTTING_DOWN",
        "{refused}"
    );
    thread::sleep(WORKERS_STOP);
    assert_eq!(fixture.products.broken(), 0);
    fixture.products.release();
    let next = socket.wait_for_operation_message("held", "next");
    assert_eq!(next["payload"]["data"]["renameProduct"]["name"], "desk");
    socket.wait_for_operation_message("held", "complete");
    assert_eq!(socket.wait_for_close(), 1001);
    fixture.wait_for_exit();
    assert_eq!(fixture.products.requests().len(), 2, "nothing is replayed");
}

#[test]
fn operations_that_outlast_the_shutdown_timeout_are_cut_once() {
    let fixture = Fixture::start(2);
    let held = fixture.hold(WRITE);
    let started = fixture.shut_down();
    fixture.wait_for_exit();
    let elapsed = started.elapsed();
    assert!(
        (Duration::from_millis(1500)..Duration::from_secs(8)).contains(&elapsed),
        "shutdown took {elapsed:?}"
    );
    // The client learns only that the outcome is unknown.
    if let Ok(response) = held.join().unwrap() {
        let body: Value = serde_json::from_slice(&response.body).unwrap_or_default();
        assert!(body["data"]["renameProduct"].is_null(), "{body}");
        assert_ne!(body["errors"][0]["extensions"]["outcome"], "refused");
    }
    assert_eq!(fixture.products.requests().len(), 2, "nothing is replayed");
}

#[test]
fn idle_connections_do_not_delay_shutdown() {
    let fixture = Fixture::start(30);
    let mut session = TestWebSocket::connect_at(fixture.router.address, "/api/graphql");
    session.connection_init();
    let mut kept = TcpStream::connect(fixture.router.address).unwrap();
    kept.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
    write!(kept, "GET /health HTTP/1.1\r\nHost: router\r\n\r\n").unwrap();
    let (head, _) = read_head_and_body(&mut kept).unwrap();
    assert!(head.starts_with("HTTP/1.1 200"), "{head}");
    let started = fixture.shut_down();
    // Whether or not this request still gets an answer, it must not hold the
    // router back.
    let body = json!({"query": WARM}).to_string();
    let _ = write!(
        kept,
        "POST /api/graphql HTTP/1.1\r\nHost: router\r\nAuthorization: {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        BEARER.1,
        body.len()
    );
    fixture.wait_for_exit();
    let elapsed = started.elapsed();
    assert!(elapsed < TEST_TIMEOUT, "shutdown took {elapsed:?}");
}
