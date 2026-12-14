//! Behaviour the router keeps no matter which engine or HTTP server release it
//! is built on.
//!
//! Each case drives the router over loopback and checks what a client or a
//! subgraph observes, so it fails if an upgraded dependency changes a limit, a
//! cancellation path, or what reaches a subgraph.

use std::sync::mpsc::{Receiver, channel};

use super::*;

/// Products with the operations the literal and input-value cases need.
const PRODUCTS_INPUTS: &str = r#"
    extend schema @link(url: "https://specs.apollo.dev/federation/v2.7", import: ["@key"])
    type Query {
        product(id: ID!): Product
        products(filter: ProductFilter, after: Int): Product
    }
    type Product @key(fields: "id") { id: ID!, name: String! }
    input ProductFilter { count: Int! = 5, name: String }
"#;

/// A subgraph that records every request head and body.
///
/// A request whose query contains `slow` is never answered: the handler waits
/// for the router to close the connection and reports that instead.
struct RecordingSubgraph {
    address: SocketAddr,
    requests: Receiver<(String, Value)>,
    closed: Receiver<()>,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl RecordingSubgraph {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("recording subgraph bind");
        let address = listener.local_addr().expect("recording subgraph address");
        let (request_sender, requests) = channel();
        let (closed_sender, closed) = channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let thread_stopping = stopping.clone();
        let thread = thread::spawn(move || {
            while let Ok((stream, _)) = listener.accept() {
                if thread_stopping.load(Ordering::Acquire) {
                    return;
                }
                let request_sender = request_sender.clone();
                let closed_sender = closed_sender.clone();
                thread::spawn(move || {
                    let Ok(mut request) = read_http_request(stream) else {
                        return;
                    };
                    let body: Value =
                        serde_json::from_slice(&request.body).expect("subgraph request JSON");
                    let slow = body["query"]
                        .as_str()
                        .is_some_and(|query| query.contains("slow"));
                    // The parent may have finished with this fixture.
                    let _ = request_sender.send((request.head.clone(), body));
                    if slow {
                        let mut byte = [0_u8; 1];
                        if matches!(request.stream.read(&mut byte), Ok(0)) {
                            let _ = closed_sender.send(());
                        }
                        return;
                    }
                    // The client may close this fixture connection early.
                    let _ = write_http_response(
                        request.stream,
                        200,
                        br#"{"data":{"product":{"id":"p1","name":"desk"},"products":{"id":"p1","name":"desk"}}}"#,
                    );
                });
            }
        });
        Self {
            address,
            requests,
            closed,
            stopping,
            thread: Some(thread),
        }
    }

    fn endpoint(&self) -> String {
        format!("http://{}/graphql", self.address)
    }

    fn next_request(&self) -> (String, Value) {
        self.requests
            .recv_timeout(TEST_TIMEOUT)
            .expect("the subgraph must receive the request")
    }
}

impl Drop for RecordingSubgraph {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        // Wake the blocking listener so it observes `stopping`.
        let _ = TcpStream::connect(self.address);
        if let Some(thread) = self.thread.take() {
            // Join the fixture worker during best-effort teardown.
            let _ = thread.join();
        }
    }
}

struct Fixture {
    products: RecordingSubgraph,
    router: TestRouter,
    _endpoints: Box<dyn std::any::Any>,
}

impl Fixture {
    fn start() -> Self {
        let products = RecordingSubgraph::start();
        let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
        let products_sdl = LoopbackSdl::start(PRODUCTS_INPUTS);
        let reviews_sdl = LoopbackSdl::start(REVIEWS);
        let mut router = TestRouter::spawn_static(
            products.endpoint(),
            reviews.endpoint(),
            products_sdl.endpoint(),
            reviews_sdl.endpoint(),
        );
        router.wait_until_ready();
        Self {
            products,
            router,
            _endpoints: Box::new((reviews, products_sdl, reviews_sdl)),
        }
    }

    fn connect(&self) -> TcpStream {
        let stream = TcpStream::connect_timeout(&self.router.address, Duration::from_secs(2))
            .expect("router connection");
        stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TEST_TIMEOUT)).unwrap();
        stream
    }

    /// Sends a query that the subgraph never answers, and waits for it there.
    fn send_slow_query(&self, method: &str, headers: &str) -> TcpStream {
        let mut client = self.connect();
        if method == "GET" {
            write!(
                client,
                "GET /api/graphql?query=%7Bproduct(id:%22slow%22)%7Bid%7D%7D HTTP/1.1\r\nHost: router.test\r\n{headers}\r\n"
            )
            .unwrap();
        } else {
            let body = br#"{"query":"{ product(id: \"slow\") { id } }"}"#;
            write!(
                client,
                "POST /api/graphql HTTP/1.1\r\nHost: router.test\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\n\r\n",
                body.len()
            )
            .unwrap();
            client.write_all(body).unwrap();
        }
        let (_, request) = self.products.next_request();
        assert!(request["query"].as_str().unwrap().contains("slow"));
        client
    }
}

/// An abandoned operation must stop its subgraph request at once. Nothing else
/// ends it before the 30-second subgraph timeout, which the 10-second wait
/// here does not reach.
///
/// Some ordinary clients offer `Upgrade: h2c` on every request. That header
/// must not keep the operation running.
#[test]
fn client_disconnect_cancels_the_subgraph_request_in_flight() {
    let fixture = Fixture::start();
    for (method, headers) in [
        ("POST", ""),
        ("POST", "Connection: Upgrade\r\nUpgrade: h2c\r\n"),
        ("GET", ""),
    ] {
        for half_close in [false, true] {
            let client = fixture.send_slow_query(method, headers);
            if half_close {
                client.shutdown(std::net::Shutdown::Write).unwrap();
            } else {
                drop(client);
            }
            fixture
                .products
                .closed
                .recv_timeout(TEST_TIMEOUT)
                .unwrap_or_else(|_| {
                    panic!(
                        "{method} {headers:?} half_close={half_close}: the abandoned subgraph request kept running"
                    )
                });
        }
    }

    // The worker that dropped those requests still serves others.
    let response = fixture.router.graphql_at(
        "/api/graphql",
        json!({"query": "{ product(id: \"p1\") { id } }"}),
        &[],
    );
    assert_eq!(response["data"]["product"]["id"], "p1", "{response}");
}

/// Awaiting a router on a runtime it cannot use is an error that says what the
/// host has to change. Only serving needs ntex, so a Tokio host can prepare.
#[test]
fn unsupported_host_runtimes_are_reported_as_errors() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
    let config = || {
        RouterConfig::new(std::net::SocketAddr::from(([127, 0, 0, 1], 0)))
            .allow_anonymous_development(true)
            .with_subgraph(
                StaticSubgraph::new("products", products.endpoint(), products_sdl.endpoint())
                    .with_schema_header("authorization", "Bearer schema-secret"),
            )
    };
    let assert_reported = |error: RouterError| {
        assert_eq!(error.kind(), RouterErrorKind::Runtime, "{error}");
        assert!(
            error.to_string().contains("`ntex` dependency to 4"),
            "{error}"
        );
    };

    assert_reported(
        futures::executor::block_on(config().prepare())
            .err()
            .expect("preparation needs a Tokio runtime"),
    );

    let tokio = hive_router::tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let prepare = || {
        tokio
            .block_on(config().prepare())
            .expect("a Tokio host can prepare")
    };
    assert_reported(tokio.block_on(prepare().run()).unwrap_err());
    assert_reported(
        tokio
            .block_on(prepare().run_until_shutdown(std::future::ready(())))
            .unwrap_err(),
    );
}

/// The header limit, 64 KiB by default, is the only bound on a `GET` target.
#[test]
fn get_targets_are_bounded_by_the_header_limit_alone() {
    let fixture = Fixture::start();
    let get = |padding: usize| {
        let path = format!(
            "/api/graphql?query=%7B{}product(id:%22p1%22)%7Bid%7D%7D",
            "%20".repeat(padding / 3)
        );
        raw_http(
            fixture.router.address,
            "GET",
            &path,
            &[("accept", "application/json")],
            None,
        )
    };
    let accepted = get(40 * 1024).expect("a 40 KiB target is under the header limit");
    let body = expect_graphql_json(&accepted, 200, "40 KiB GET target");
    assert_eq!(body["data"]["product"]["id"], "p1", "{body}");
    fixture.products.next_request();

    // A connection closed while the client still writes is a refusal too.
    if let Ok(refused) = get(80 * 1024) {
        assert!(
            (400..500).contains(&refused.status),
            "status {}",
            refused.status
        );
    }
    assert!(fixture.products.requests.try_recv().is_err());
}

/// A body over the limit is refused without collecting it: from its declared
/// length after a small drained part, and from its chunks once they exceed it.
#[test]
fn oversized_bodies_are_refused_before_they_are_collected() {
    let fixture = Fixture::start();
    let head = "POST /api/graphql HTTP/1.1\r\nHost: router.test\r\nContent-Type: application/json\r\nConnection: close\r\n";

    // The engine drains a little, so that the client reads a response instead
    // of a connection reset, and then refuses the declared gibibyte.
    let mut declared = fixture.connect();
    write!(declared, "{head}Content-Length: 1073741824\r\n\r\n").unwrap();
    // The router may already have refused and closed the connection.
    let _ = declared.write_all(&vec![b' '; 256 * 1024]);
    let (response, _) = read_head_and_body(&mut declared).expect("declared length response");
    assert!(response.starts_with("HTTP/1.1 413"), "{response}");

    let mut chunked = fixture.connect();
    write!(chunked, "{head}Transfer-Encoding: chunked\r\n\r\n").unwrap();
    let chunk = vec![b' '; 64 * 1024];
    for _ in 0..17 {
        // The router may already have refused and closed the connection.
        let written = write!(chunked, "{:x}\r\n", chunk.len())
            .and_then(|()| chunked.write_all(&chunk))
            .and_then(|()| chunked.write_all(b"\r\n"));
        if written.is_err() {
            break;
        }
    }
    // The terminating chunk is never sent, so only the limit can answer.
    let (response, _) = read_head_and_body(&mut chunked).expect("chunked response");
    assert!(response.starts_with("HTTP/1.1 413"), "{response}");
    assert!(fixture.products.requests.try_recv().is_err());
}

/// Only configured headers reach a subgraph, whatever the client marks as
/// connection-scoped.
#[test]
fn transport_and_internal_headers_never_reach_a_subgraph() {
    let fixture = Fixture::start();
    let response = fixture.router.graphql_at(
        "/api/graphql",
        json!({"query": "{ product(id: \"p1\") { id } }"}),
        &[
            ("x-approved", "yes"),
            ("x-blocked", "no"),
            ("authorization", "Bearer client"),
            ("proxy-authorization", "Basic client"),
            ("proxy-connection", "client"),
            ("te", "trailers"),
            ("trailer", "client"),
            ("keep-alive", "timeout=99"),
            ("cookie", "client=1"),
            ("x-forwarded-for", "203.0.113.9"),
            (INTERNAL_SUBSCRIPTION_CONNECTION_HEADER, "client"),
        ],
    );
    assert_eq!(response["data"]["product"]["id"], "p1", "{response}");
    let (head, _) = fixture.products.next_request();
    assert!(has_header(&head, "x-approved", "yes"), "{head}");
    let mut names = head
        .lines()
        .skip(1)
        .filter_map(|line| line.split_once(':'))
        .map(|(name, _)| name.trim().to_ascii_lowercase())
        .filter(|name| !["accept", "accept-encoding", "x-approved"].contains(&name.as_str()))
        .collect::<Vec<_>>();
    names.sort();
    assert_eq!(
        names,
        ["connection", "content-length", "content-type", "host"],
        "unexpected subgraph request headers: {head}"
    );
}

/// The subgraph that owns a type judges its input values. Generated schemas
/// expose 64-bit columns as `Int`, and an omitted field may have a default.
#[test]
fn input_values_and_literals_reach_the_subgraph_as_the_client_wrote_them() {
    let fixture = Fixture::start();
    let filter_query = "query($filter: ProductFilter, $after: Int) { products(filter: $filter, after: $after) { id } }";
    for variables in [
        json!({"after": 5_000_000_000_i64}),
        json!({"filter": {}}),
        json!({"filter": {"count": 5_000_000_000_i64}}),
        json!({"filter": {"count": 1, "addedLater": true}}),
    ] {
        let response = fixture.router.graphql_at(
            "/api/graphql",
            json!({"query": filter_query, "variables": variables}),
            &[],
        );
        assert_eq!(
            response["data"]["products"]["id"], "p1",
            "{variables}: {response}"
        );
        let (_, request) = fixture.products.next_request();
        for (name, value) in variables.as_object().unwrap() {
            assert_eq!(&request["variables"][name], value, "{request}");
        }
    }

    let response = fixture.router.graphql_at(
        "/api/graphql",
        json!({"query": "{ products(after: 5000000000, filter: {name: \"literal\"}) { id } }"}),
        &[],
    );
    assert_eq!(response["data"]["products"]["id"], "p1", "{response}");
    let (_, request) = fixture.products.next_request();
    let query = request["query"].as_str().unwrap();
    assert!(
        query.contains("5000000000") && query.contains("\"literal\""),
        "{request}"
    );
    assert!(
        request
            .get("variables")
            .is_none_or(|variables| variables.as_object().is_none_or(serde_json::Map::is_empty)),
        "{request}"
    );
}

/// A router that serves subscriptions from a products subgraph that stays quiet.
struct SubscriptionFixture {
    products: LoopbackSubgraph,
    router: TestRouter,
    _endpoints: Box<dyn std::any::Any>,
}

impl SubscriptionFixture {
    fn start(mode: &str) -> Self {
        let products = LoopbackSubgraph::start(SubgraphKind::Products);
        products.quiet.enabled.store(true, Ordering::Release);
        let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
        let products_sdl = LoopbackSdl::start(PRODUCTS_V1);
        let reviews_sdl = LoopbackSdl::start(REVIEWS);
        let products_protocol = LoopbackProtocol::start(protocol_descriptor(
            "products",
            products.endpoint(),
            products_sdl.endpoint(),
            authenticated_product_operations(false),
        ));
        let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
            "reviews",
            reviews.endpoint(),
            reviews_sdl.endpoint(),
            Vec::new(),
        ));
        let mut router = TestRouter::spawn_authenticated_mode(
            mode,
            products.endpoint(),
            reviews.endpoint(),
            products_sdl.endpoint(),
            reviews_sdl.endpoint(),
            products_protocol.endpoint(),
            reviews_protocol.endpoint(),
        );
        router.wait_until_ready();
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

    fn connect(&self) -> TestWebSocket {
        TestWebSocket::connect_at(self.router.address, "/api/graphql")
    }
}

/// The router refuses this token itself. Handed to the provider, it would close
/// the connection with 1011 instead.
#[test]
fn connection_init_refuses_a_bearer_outside_ascii() {
    let fixture = SubscriptionFixture::start("auth-subscriptions");
    let mut socket = fixture.connect();
    socket.send_json(&json!({
        "type": "connection_init",
        "payload": {"authorization": "Bearer op\u{e9}rator"}
    }));
    let (opcode, payload) = read_websocket_frame(&mut socket.stream).expect("router reply");
    assert_eq!(opcode, 0x8, "{}", String::from_utf8_lossy(&payload));
    assert_eq!(u16::from_be_bytes([payload[0], payload[1]]), 4401);
}

/// Neither an open subscription nor a silent socket holds a graceful shutdown
/// until its deadline (30 seconds by default).
#[test]
fn graceful_shutdown_ends_open_subscriptions() {
    let fixture = SubscriptionFixture::start("auth-subscriptions-graceful");
    let mut silent = fixture.connect();
    silent.connection_init_bearer("product-events");
    let mut socket = fixture.connect();
    socket.connection_init_bearer("product-events");
    socket.subscribe(
        "quiet",
        "subscription { productChanged(id: \"p1\") { id } }",
    );
    let quiet = &fixture.products.quiet;
    wait_until("the subscription to reach its subgraph", || {
        quiet.active.load(Ordering::Acquire) == 1
    });

    let started = Instant::now();
    let mut child = lock_child(&fixture.router.child).take().unwrap();
    // Closing stdin is the child's shutdown signal.
    drop(child.stdin.take());
    let status = child.wait().expect("graceful child should exit");
    let elapsed = started.elapsed();
    assert!(status.success());
    assert!(elapsed < TEST_TIMEOUT, "shutdown took {elapsed:?}");
    println!("graceful shutdown with open sockets took {elapsed:?}");
    wait_until("the upstream subscription to end", || {
        quiet.active.load(Ordering::Acquire) == 0
    });
}

/// Forty object types whose fields are copied for each of them, because the
/// second subgraph defines the interface without all of its fields.
fn item_schemas() -> (String, String) {
    let link = "extend schema @link(url: \"https://specs.apollo.dev/federation/v2.7\", \
                import: [\"@key\", \"@external\", \"@requires\"])";
    let objects = |fields: &str| {
        (0..40)
            .map(|index| {
                format!(
                    " type Item{index} implements Item @key(fields: \"id\") \
                     {{ id: ID! {fields} }}"
                )
            })
            .collect::<String>()
    };
    let items = format!(
        "{link} type Query {{ item: Item }} \
         type Mutation {{ changeReport: Report changeStock: Stock }} \
         type Report @key(fields: \"id\") {{ id: ID! next: Report }} \
         type Stock @key(fields: \"id\") {{ \
             id: ID! sku: ID! count: Int @external value: Int @requires(fields: \"count\") }} \
         type Subscription {{ itemChanged: Item }} \
         interface Item {{ id: ID! related: Item }}{}",
        objects("related: Item")
    );
    let ratings = format!(
        "{link} type Report @key(fields: \"id\") {{ id: ID! rating: Int }} \
         type Stock @key(fields: \"sku\") {{ sku: ID! count: Int }} \
         interface Item {{ id: ID! rating: Int }}{}",
        objects("rating: Int")
    );
    (items, ratings)
}

/// Hive prepares an operation before the router authorizes it, so the document
/// limits are what bounds that work for a caller without credentials.
#[test]
fn costly_operations_are_refused_before_authorization_and_planning() {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let (items, ratings) = item_schemas();
    let products_sdl = LoopbackSdl::start(&items);
    let reviews_sdl = LoopbackSdl::start(&ratings);
    let write = AuthorizationRequirement::AllScopes {
        scopes: vec![scope("products.write")],
    };
    let root = |root_type, field_name: &str, authorization| OperationDescriptor {
        root_type,
        field_name: field_name.to_owned(),
        arguments: Vec::new(),
        authorization,
    };
    let products_protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        products.endpoint(),
        products_sdl.endpoint(),
        vec![
            root(RootOperationType::Query, "item", write.clone()),
            root(RootOperationType::Subscription, "itemChanged", write),
            root(
                RootOperationType::Mutation,
                "changeReport",
                AuthorizationRequirement::Authenticated,
            ),
            root(
                RootOperationType::Mutation,
                "changeStock",
                AuthorizationRequirement::Authenticated,
            ),
        ],
    ));
    let reviews_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        reviews_sdl.endpoint(),
        Vec::new(),
    ));
    let mut router = TestRouter::spawn_authenticated_subscriptions(
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
    );
    router.wait_until_ready();
    let opens_before = products.opens() + reviews.opens();

    // Nothing is left in the innermost fragment, so no field counts.
    let item = |levels: usize, conditions: usize| {
        (0..levels).fold(
            "{ ... on Item0 { id @skip(if: true) } }".to_owned(),
            |inner, _| {
                let fragments = "... @include(if: $v) { ".repeat(conditions);
                format!(
                    "{{ {fragments} related {inner} {} }}",
                    "} ".repeat(conditions)
                )
            },
        )
    };
    let around = |conditions: usize, inner: String| {
        format!(
            "{{ {} {inner} {} }}",
            "... @include(if: $v) { ".repeat(conditions),
            "} ".repeat(conditions)
        )
    };
    // Conditional fragments in each other. The parser nests less than this, so
    // they go on in other definitions.
    let nested = |root: &str| {
        let fragments = "... @include(if: $v) { ".repeat(30);
        let end = "} ".repeat(30);
        format!(
            "{{ {root} {{ ...A }} }} \
             fragment A on Item {{ {fragments} ...B {end} }} \
             fragment B on Item {{ {fragments} ...C {end} }} \
             fragment C on Item {{ {fragments} {} {end} }}",
            "id ".repeat(1_000)
        )
    };
    // What is for one object type, in fragments that are for all of them. Hive
    // copies it for each type first. Few fields are left of it.
    let narrowed = |root: &str| {
        let doubled = (1..=11)
            .map(|index| {
                format!(
                    "fragment F{index} on Item {{ ...F{0} ...F{0} }} ",
                    index - 1
                )
            })
            .collect::<String>();
        let fragments = "... @include(if: $v) { ... on Item @skip(if: $v) { id ".repeat(3);
        format!(
            "{{ {root} {{ {fragments} ... on Item0 {{ ...F11 }} {} }} }} \
             fragment F0 on Item {{ id }} {doubled}",
            "} } ".repeat(3),
        )
    };
    let small = "item { related { id } }".to_owned();
    let costly = [
        nested("item"),
        narrowed("item"),
        around(0, format!("item {}", item(6, 0))),
        around(10, format!("item {}", item(5, 0))),
        around(0, format!("item {}", item(5, 2))),
    ];
    let refused = "GraphQL operation exceeds the size limit for expanded fragments";
    for (bearer, code) in [
        (None, "UNAUTHENTICATED"),
        (Some("Bearer product-p1"), "FORBIDDEN"),
    ] {
        let headers = bearer.map(|bearer| ("authorization", bearer));
        let send = |selected: &str| {
            let query = format!("query($v: Boolean!) {selected}");
            let body = json!({"query": query, "variables": {"v": true}});
            router.graphql_response_at("/api/graphql", body, headers.as_slice())
        };
        let (status, response) = send(&around(1, small.clone()));
        assert_eq!(status, 200, "{response}");
        assert_eq!(
            response["errors"][0]["extensions"]["code"], code,
            "{response}"
        );
        for selected in &costly {
            let (status, response) = send(selected);
            assert_eq!(status, 400, "{response}");
            assert_eq!(response["errors"][0]["message"], refused, "{response}");
            assert_eq!(
                response["errors"][0]["extensions"]["code"], "OPERATION_LIMIT_EXCEEDED",
                "{response}"
            );
        }
    }

    // The WebSocket gateway applies the same limit to every operation type.
    let mut socket = TestWebSocket::connect_at(router.address, "/api/graphql");
    socket.connection_init_bearer("product-events");
    let variables = json!({"v": true});
    let subscription = format!("itemChanged {}", item(5, 2));
    for (index, (kind, selected)) in costly
        .iter()
        .map(|selected| ("query", selected.clone()))
        .chain([
            ("subscription", around(0, subscription)),
            ("subscription", nested("itemChanged")),
            ("subscription", narrowed("itemChanged")),
        ])
        .enumerate()
    {
        let id = index.to_string();
        let query = format!("{kind}($v: Boolean!) {selected}");
        socket.subscribe_with_variables(&id, &query, variables.clone());
        let response = socket.next_message();
        assert_eq!(response["id"], id, "{response}");
        assert_eq!(response["type"], "error", "{response}");
        assert_eq!(response["payload"][0]["message"], refused, "{response}");
    }
    // The connection stays open.
    let query = format!("query($v: Boolean!) {}", around(1, small));
    socket.subscribe_with_variables("small", &query, variables);
    let response = socket.next_message();
    assert_eq!(response["id"], "small", "{response}");
    assert!(response.to_string().contains("FORBIDDEN"), "{response}");

    assert_eq!(socket.next_message()["type"], "complete");

    // What Hive cannot plan in a bounded time: too many ways through the
    // requests of a mutation, and `@requires` on a type with more than one key.
    // This caller may run both mutations.
    let mutation = |fields: usize, selected: &str| {
        let fields = (0..fields)
            .map(|index| format!("m{index}: changeReport {{ {selected} }} "))
            .collect::<String>();
        format!("mutation {{ {fields} }}")
    };
    let headers = [("authorization", "Bearer product-p1")];
    for (id, query, refused) in [
        (
            "long",
            mutation(20, "rating next { rating }"),
            "GraphQL mutation has too many root fields that need several subgraph requests",
        ),
        (
            "requires",
            "mutation { changeStock { value } }".to_owned(),
            "GraphQL operation selects a field with @requires on a type with more than one key",
        ),
    ] {
        let body = json!({"query": query});
        let (status, response) = router.graphql_response_at("/api/graphql", body.clone(), &headers);
        assert_eq!(status, 400, "{response}");
        assert_eq!(response["errors"][0]["message"], refused, "{response}");
        assert_eq!(
            response["errors"][0]["extensions"]["code"], "OPERATION_LIMIT_EXCEEDED",
            "{response}"
        );
        // The caller still has to be allowed to run it.
        let (_, response) = router.graphql_response_at("/api/graphql", body, &[]);
        assert_eq!(
            response["errors"][0]["extensions"]["code"], "UNAUTHENTICATED",
            "{response}"
        );
        socket.subscribe_with_variables(id, &query, json!({}));
        let response = socket.next_message();
        assert_eq!(response["id"], id, "{response}");
        assert_eq!(response["type"], "error", "{response}");
        assert_eq!(response["payload"][0]["message"], refused, "{response}");
    }
    socket.close();
    assert_eq!(products.opens() + reviews.opens(), opens_before);

    // As many fields that need no other request go to the subgraph.
    let short = mutation(20, "id");
    router.graphql_response_at("/api/graphql", json!({"query": short}), &headers);
    assert!(products.opens() > opens_before);
    router.stop();
}
