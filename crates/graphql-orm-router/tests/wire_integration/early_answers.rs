//! Answers that the router makes without reading the request body.
//!
//! The connection goes on only if the rest of a body was read; otherwise it
//! closes after the answer. The rule does not depend on the kind of answer, so
//! the cases here cover each listener and each layer that can make one.

use super::{byte_routes::Fixture, *};

/// More than the server reads ahead.
const ORDINARY_BODY: usize = 80_000;
/// More than the router accepts, or reads of a body that nothing asked for.
const LARGE_BODY: usize = 1_600_000;

#[derive(Clone, Copy, PartialEq)]
enum Layer {
    /// In front of the engine, on the public listener.
    Public,
    /// The engine, which reads a body of acceptable size before it answers.
    Engine,
    Admin,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Framing {
    ContentLength,
    Chunked,
}

struct Case {
    layer: Layer,
    request: &'static str,
    headers: &'static [&'static str],
    status: u16,
}

const fn public(request: &'static str, headers: &'static [&'static str], status: u16) -> Case {
    Case {
        layer: Layer::Public,
        request,
        headers,
        status,
    }
}

const fn admin(request: &'static str, headers: &'static [&'static str], status: u16) -> Case {
    Case {
        layer: Layer::Admin,
        request,
        headers,
        status,
    }
}

const fn engine(request: &'static str, headers: &'static [&'static str], status: u16) -> Case {
    Case {
        layer: Layer::Engine,
        request,
        headers,
        status,
    }
}

const JSON: &str = "Content-Type: application/json";
const READER: &str = "Authorization: Bearer product-p1";
const OPERATOR: &str = "Authorization: Bearer admin";

const CASES: &[Case] = &[
    // Authentication, before the engine runs.
    public(
        "POST /api/graphql",
        &[JSON, "Authorization: Bearer unknown"],
        401,
    ),
    public("POST /api/graphql", &[JSON, READER, OPERATOR], 401),
    public(
        "POST /api/graphql",
        &[JSON, "Authorization: Bearer panicking"],
        500,
    ),
    // The engine's own refusals and answers.
    engine(
        "POST /api/graphql",
        &["Content-Type: text/plain", READER],
        415,
    ),
    engine("PUT /api/graphql", &[JSON, READER], 405),
    engine("OPTIONS /api/graphql", &[JSON, READER], 405),
    engine(
        "OPTIONS /api/graphql",
        &[
            "Origin: https://app.example",
            "Access-Control-Request-Method: POST",
        ],
        405,
    ),
    engine("GET /api/graphql?query={__typename}", &[JSON, READER], 200),
    // Routing and health.
    public("POST /missing", &[JSON], 404),
    public("POST /health", &[JSON], 200),
    public("POST /readiness", &[JSON], 200),
    // Byte routes.
    public("POST /files/plain", &[READER], 405),
    public("GET /files/plain", &[READER], 400),
    // The administrative listener.
    admin("POST /_router/refresh", &[JSON], 401),
    admin("POST /_router/refresh", &[JSON, OPERATOR], 200),
    admin("PUT /_router/refresh", &[JSON, OPERATOR], 405),
    admin("GET /_router/status", &[JSON, OPERATOR], 200),
    admin("POST /_router/subgraphs", &[JSON, OPERATOR], 413),
    admin("DELETE /_router/subgraphs/missing", &[JSON, OPERATOR], 409),
    admin("POST /missing", &[JSON], 404),
];

impl Case {
    fn name(&self, framing: Framing) -> String {
        format!("{} {:?} {framing:?}", self.request, self.headers)
    }

    fn connect(&self, fixture: &Fixture) -> TcpStream {
        let address = match self.layer {
            Layer::Public | Layer::Engine => fixture.router.address,
            Layer::Admin => fixture.admin,
        };
        let stream = TcpStream::connect_timeout(&address, TEST_TIMEOUT).unwrap();
        stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TEST_TIMEOUT)).unwrap();
        stream
    }

    fn head(&self, framing: Framing, length: usize, extra: &str) -> String {
        let framing = match framing {
            Framing::ContentLength => format!("Content-Length: {length}"),
            Framing::Chunked => "Transfer-Encoding: chunked".to_owned(),
        };
        let headers = self.headers.join("\r\n");
        format!(
            "{} HTTP/1.1\r\nHost: router\r\n{headers}\r\n{framing}\r\n{extra}\r\n",
            self.request
        )
    }
}

/// A body of `length` bytes as it appears on the wire.
fn body(framing: Framing, length: usize) -> Vec<u8> {
    let content = "lorem ipsum dolor\r\n".repeat(length / 19 + 1);
    let content = &content.as_bytes()[..length];
    match framing {
        Framing::ContentLength => content.to_vec(),
        Framing::Chunked => {
            let mut body = Vec::new();
            for chunk in content.chunks(10_000) {
                body.extend_from_slice(format!("{:x}\r\n", chunk.len()).as_bytes());
                body.extend_from_slice(chunk);
                body.extend_from_slice(b"\r\n");
            }
            body.extend_from_slice(b"0\r\n\r\n");
            body
        }
    }
}

/// Reads answers from a connection, keeping what was read past one of them.
struct Reader {
    stream: TcpStream,
    buffered: Vec<u8>,
}

impl Reader {
    fn new(stream: &TcpStream) -> Self {
        Self {
            stream: stream.try_clone().unwrap(),
            buffered: Vec::new(),
        }
    }

    fn fill(&mut self) -> bool {
        read_more(&mut self.stream, &mut self.buffered).is_ok()
    }

    /// The status and head of the next answer, or `None` if there is none.
    fn next(&mut self) -> Option<(u16, String)> {
        let end = loop {
            let head = self.buffered.windows(4).position(|end| end == b"\r\n\r\n");
            match head {
                Some(head) => break head + 4,
                None if !self.fill() => return None,
                None => {}
            }
        };
        let head = String::from_utf8(self.buffered.drain(..end).collect()).unwrap();
        let status = head.split_whitespace().nth(1).unwrap().parse().unwrap();
        if status != 100 {
            let length = content_length(&head).unwrap();
            while self.buffered.len() < length {
                assert!(self.fill(), "the answer is complete: {head}");
            }
            self.buffered.drain(..length);
        }
        Some((status, head))
    }
}

/// Runs `check` for every case and framing at once, because most of the time
/// is spent waiting.
fn for_each_case(check: impl Fn(&Fixture, &Case, Framing) + Sync) {
    let fixture = Fixture::start();
    thread::scope(|scope| {
        for case in CASES {
            let (fixture, check) = (&fixture, &check);
            scope.spawn(move || {
                for framing in [Framing::ContentLength, Framing::Chunked] {
                    check(fixture, case, framing);
                }
            });
        }
    });
}

fn closes(head: &str) -> bool {
    has_header(head, "connection", "close")
}

#[test]
fn an_answer_before_the_whole_body_arrived_closes_the_connection() {
    for_each_case(|fixture, case, framing| {
        if case.layer == Layer::Engine {
            return;
        }
        let name = case.name(framing);
        for extra in ["", "Expect: 100-continue\r\n"] {
            let mut stream = case.connect(fixture);
            let mut answers = Reader::new(&stream);
            let body = body(framing, ORDINARY_BODY);
            let (first, rest) = body.split_at(ORDINARY_BODY / 4);
            let head = case.head(framing, ORDINARY_BODY, extra);
            stream.write_all(head.as_bytes()).unwrap();
            if !extra.is_empty() {
                assert_eq!(answers.next().unwrap().0, 100, "{name}");
            }
            stream.write_all(first).unwrap();
            let (status, head) = answers.next().expect("an answer");
            assert_eq!(status, case.status, "{name}");
            assert!(closes(&head), "{name}: {head}");
            // The router may be gone by now, so this can fail.
            let _ = stream.write_all(rest);
            assert_eq!(answers.next(), None, "{name}");
        }
    });
}

#[test]
fn an_answer_before_a_large_body_closes_the_connection() {
    for_each_case(|fixture, case, framing| {
        let name = case.name(framing);
        let mut stream = case.connect(fixture);
        let mut answers = Reader::new(&stream);
        let head = case.head(framing, LARGE_BODY, "");
        thread::scope(|scope| {
            scope.spawn(move || {
                // The router stops reading at some point, so this can fail.
                let _ = stream.write_all(head.as_bytes());
                let _ = stream.write_all(&body(framing, LARGE_BODY));
            });
            let (status, head) = answers.next().expect("an answer");
            let expected = match case.layer {
                Layer::Engine => 413,
                _ => case.status,
            };
            assert_eq!(status, expected, "{name}");
            assert!(closes(&head), "{name}: {head}");
            assert_eq!(answers.next(), None, "{name}");
        });
    });
}

#[test]
fn an_answer_after_the_whole_body_keeps_the_connection() {
    for_each_case(|fixture, case, framing| {
        let name = case.name(framing);
        let mut stream = case.connect(fixture);
        let mut answers = Reader::new(&stream);
        // Sent together, and answered one after the other.
        let mut requests = Vec::new();
        for length in [1, ORDINARY_BODY, 2_000] {
            requests.extend_from_slice(case.head(framing, length, "").as_bytes());
            requests.extend_from_slice(&body(framing, length));
        }
        thread::scope(|scope| {
            scope.spawn(move || stream.write_all(&requests).unwrap());
            let answers = [(); 3].map(|()| answers.next().expect("an answer"));
            assert_eq!(answers[1].0, case.status, "{name}");
            for (_, head) in &answers {
                assert!(!closes(head), "{name}: {head}");
            }
        });
    });
}

#[test]
fn a_refused_upgrade_closes_the_connection() {
    const UPGRADE: &str = "Connection: Upgrade\r\nUpgrade: websocket\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: graphql-transport-ws\r\n";
    let subgraphs = [SubgraphKind::Products, SubgraphKind::Reviews].map(LoopbackSubgraph::start);
    let schemas = [PRODUCTS_V1, REVIEWS].map(LoopbackSdl::start);
    let protocols = [
        ("products", authenticated_product_operations(false)),
        ("reviews", Vec::new()),
    ];
    let mut index = 0;
    let protocols = protocols.map(|(name, operations)| {
        let (subgraph, schema) = (&subgraphs[index], &schemas[index]);
        index += 1;
        LoopbackProtocol::start(protocol_descriptor(
            name,
            subgraph.endpoint(),
            schema.endpoint(),
            operations,
        ))
    });
    let mut router = TestRouter::spawn_authenticated_subscriptions(
        subgraphs[0].endpoint(),
        subgraphs[1].endpoint(),
        schemas[0].endpoint(),
        schemas[1].endpoint(),
        protocols[0].endpoint(),
        protocols[1].endpoint(),
    );
    router.wait_until_ready();
    let refused = |request: &str, headers: &str, expected: u16| {
        let mut stream = TcpStream::connect(router.address).unwrap();
        stream.set_read_timeout(Some(TEST_TIMEOUT)).unwrap();
        let mut answers = Reader::new(&stream);
        write!(
            stream,
            "{request} HTTP/1.1\r\nHost: router\r\n{headers}\r\n"
        )
        .unwrap();
        stream.write_all(&body(Framing::Chunked, 2_000)).unwrap();
        let (status, head) = answers.next().expect("an answer");
        assert_eq!(status, expected, "{request} {headers}");
        assert!(closes(&head), "{request} {headers}: {head}");
        assert_eq!(answers.next(), None, "{request} {headers}");
    };
    let supported = format!("{UPGRADE}Sec-WebSocket-Version: 13\r\n");
    let path = "GET /api/graphql";
    refused(path, UPGRADE, 400);
    let duplicate = format!("{supported}{READER}\r\n{OPERATOR}\r\n");
    refused(path, &duplicate, 401);
    refused("GET /missing", &supported, 404);
    refused("GET /health", &supported, 200);
    refused("CONNECT router:443", "", 404);
    // Every place for a connection that has not signed in yet is taken.
    let _waiting = [(); 2].map(|()| TestWebSocket::connect_at(router.address, "/api/graphql"));
    refused(path, &supported, 503);
    router.stop();
}
