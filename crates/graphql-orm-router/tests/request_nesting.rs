//! Request JSON and document limits, checked against the `graphql-orm-router` executable, which
//! runs as a child process.

#![cfg(target_family = "unix")]

use std::{
    fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

use serde_json::{Value, json};

const TIMEOUT: Duration = Duration::from_secs(20);
const SDL: &str = r#"
    scalar JSON
    type Query { hello(value: JSON): String self: Query item: Item }
    interface Item { id: ID! related: Item }
    interface Named { id: ID! related: Item }
    type Book implements Item & Named { id: ID! related: Item }
    type Film implements Item & Named { id: ID! related: Item }
    type Song implements Item & Named { id: ID! related: Item }
"#;
const HELLO: &str = r#"{"data":{"hello":"world"}}"#;

struct Router {
    address: SocketAddr,
    child: Child,
    config: PathBuf,
}

impl Router {
    /// Starts the executable in front of a subgraph that always answers with
    /// `subgraph_response`. `stack` sets the worker stack size for tests that
    /// decode nested values in an unoptimized build.
    fn start(subgraph_response: String, stack: Option<usize>) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let subgraph = serve_subgraph(subgraph_response);
        let config = std::env::temp_dir().join(format!(
            "graphql-orm-router-nesting-{}-{}.json",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::write(
            &config,
            json!({
                "listener": SocketAddr::from(([127, 0, 0, 1], 0)),
                "graphqlPath": "/graphql",
                "anonymousDevelopment": true,
                "subgraphs": [{
                    "name": "hello",
                    "graphqlUrl": format!("http://{subgraph}/graphql"),
                    "sdlUrl": format!("http://{subgraph}/sdl"),
                }],
            })
            .to_string(),
        )
        .unwrap();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphql-orm-router"));
        command
            .stdin(Stdio::from(std::os::fd::OwnedFd::from(listener)))
            .arg("--listen-stdin")
            .arg("--config")
            .arg(&config)
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        if let Some(stack) = stack {
            command.env("RUST_MIN_STACK", stack.to_string());
        }
        let mut router = Self {
            address,
            child: command.spawn().expect("router executable should start"),
            config,
        };
        let started = Instant::now();
        while !matches!(router.send("GET", "/readiness", ""), Ok((200, _))) {
            assert!(
                router.child.try_wait().unwrap().is_none() && started.elapsed() < TIMEOUT,
                "the router should become ready"
            );
            thread::sleep(Duration::from_millis(50));
        }
        router
    }

    fn send(&self, method: &str, target: &str, body: &str) -> std::io::Result<(u16, String)> {
        let mut stream = TcpStream::connect(self.address)?;
        stream.set_read_timeout(Some(TIMEOUT))?;
        stream.write_all(
            format!(
                "{method} {target} HTTP/1.1\r\nhost: router.test\r\naccept: application/json\r\n\
                 content-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n\
                 {body}",
                body.len()
            )
            .as_bytes(),
        )?;
        let mut response = String::new();
        stream.read_to_string(&mut response)?;
        let status = response
            .split(' ')
            .nth(1)
            .and_then(|status| status.parse().ok())
            .ok_or_else(|| std::io::Error::other("the router sent no response"))?;
        let body = response
            .split_once("\r\n\r\n")
            .map(|(_, body)| body.to_owned())
            .unwrap_or_default();
        Ok((status, body))
    }

    /// Sends one request and checks that the router still serves the next one.
    fn answer(&self, case: &str, method: &str, target: &str, body: &str) -> (u16, Value) {
        let (status, body) = self
            .send(method, target, body)
            .unwrap_or_else(|error| panic!("{case}: no response: {error}"));
        assert!(
            matches!(self.send("GET", "/readiness", ""), Ok((200, _))),
            "{case}: the router should serve the next request"
        );
        (status, serde_json::from_str(&body).unwrap_or(Value::Null))
    }

    fn assert_refused(
        &self,
        case: &str,
        method: &str,
        target: &str,
        body: &str,
        code: &str,
    ) -> Value {
        let (status, response) = self.answer(case, method, target, body);
        assert_eq!(status, 400, "{case}: {response}");
        assert_eq!(
            response["errors"][0]["extensions"]["code"], code,
            "{case}: {response}"
        );
        response
    }

    /// Checks that `query` is refused with only `message`.
    fn assert_operation_refused(&self, query: &str, message: &str, code: &str) {
        let body = json!({"query": query}).to_string();
        let response = self.assert_refused(message, "POST", "/graphql", &body, code);
        assert_eq!(response["errors"][0]["message"], message, "{response}");
        assert_eq!(response["errors"].as_array().unwrap().len(), 1);
    }
}

impl Drop for Router {
    fn drop(&mut self) {
        // The child may have exited already.
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = fs::remove_file(&self.config);
    }
}

fn serve_subgraph(response: String) -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let response = response.clone();
            thread::spawn(move || {
                let mut request = Vec::new();
                let mut buffer = [0_u8; 4096];
                while !request_is_complete(&request) {
                    match stream.read(&mut buffer) {
                        Ok(count) if count > 0 => request.extend_from_slice(&buffer[..count]),
                        _ => return,
                    }
                }
                let (content_type, body) = if request.starts_with(b"GET ") {
                    ("text/plain", SDL)
                } else {
                    ("application/json", response.as_str())
                };
                // The router may drop the connection first.
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\n\
                     connection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    address
}

fn request_is_complete(request: &[u8]) -> bool {
    let text = String::from_utf8_lossy(request).to_ascii_lowercase();
    let Some((head, body)) = text.split_once("\r\n\r\n") else {
        return false;
    };
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .map_or(0, |length| length.trim().parse::<usize>().unwrap());
    body.len() >= length
}

fn arrays(levels: usize) -> String {
    format!("{}{}", "[".repeat(levels), "]".repeat(levels))
}

#[test]
fn rejects_request_json_nested_beyond_the_limit() {
    let router = Router::start(HELLO.to_owned(), None);
    let nested = arrays(400);
    let objects = format!("{}1{}", r#"{"a":"#.repeat(400), "}".repeat(400));
    for field in ["variables", "extensions", "other"] {
        for value in [&nested, &objects] {
            let body = format!(r#"{{"query":"{{ hello }}","{field}":{{"value":{value}}}}}"#);
            router.assert_refused(field, "POST", "/graphql", &body, "BAD_REQUEST");
        }
    }
    let batch = format!(r#"[{{"query":"{{ hello }}","variables":{{"value":{nested}}}}}]"#);
    router.assert_refused("batch", "POST", "/graphql", &batch, "BAD_REQUEST");
    for parameter in ["variables", "extensions"] {
        let target = format!("/graphql?query=%7Bhello%7D&{parameter}=%7B%22value%22:{nested}%7D");
        router.assert_refused(parameter, "GET", &target, "", "BAD_REQUEST");
    }
}

#[test]
fn rejects_operations_nested_beyond_the_limit() {
    let router = Router::start(HELLO.to_owned(), None);
    let mut query = String::from("query { ...F0 }");
    for index in 0..400 {
        query.push_str(&format!(
            " fragment F{index} on Query {{ ...F{} }}",
            index + 1
        ));
    }
    query.push_str(" fragment F400 on Query { hello }");
    let body = json!({"query": query}).to_string();
    router.assert_refused(
        "fragments",
        "POST",
        "/graphql",
        &body,
        "OPERATION_LIMIT_EXCEEDED",
    );
}

#[test]
fn rejects_fragments_that_spread_themselves() {
    let router = Router::start(HELLO.to_owned(), None);
    for query in [
        "{ ...A } fragment A on Query { ...B } fragment B on Query { ...A }",
        "{ hello } fragment A on Query { hello ...A }",
    ] {
        router.assert_operation_refused(
            query,
            "GraphQL fragments must not spread themselves",
            "GRAPHQL_VALIDATION_FAILED",
        );
    }
}

#[test]
fn rejects_operations_beyond_the_expanded_size_limit() {
    let router = Router::start(HELLO.to_owned(), None);
    let fields = "hello ".repeat(40);
    let query = format!(
        "{{ {} }} fragment F on Query {{ {fields} }}",
        "...F ".repeat(400)
    );
    let message = "GraphQL operation exceeds the size limit for expanded fragments";
    router.assert_operation_refused(&query, message, "OPERATION_LIMIT_EXCEEDED");

    // A fragment on an interface counts for each type it can apply to.
    let fields = fields.replace("hello", "id");
    let nested = (0..5).fold(format!("{{ {fields} }}"), |inner, _| {
        format!("{{ related {{ ... on Named {inner} }} }}")
    });
    let query = format!("{{ item {{ ... on Named {nested} }} }}");
    router.assert_operation_refused(&query, message, "OPERATION_LIMIT_EXCEEDED");
}

#[test]
fn rejects_operations_beyond_the_other_document_limits() {
    let router = Router::start(HELLO.to_owned(), None);
    router.assert_operation_refused(
        &format!("{{ {} }}", "hello ".repeat(400)),
        "GraphQL operation exceeds the limit for overlapping selections",
        "OPERATION_LIMIT_EXCEEDED",
    );
    router.assert_operation_refused(
        &format!("query {} {{ hello }}", "a".repeat(2_000)),
        "GraphQL document contains a name that is too long",
        "OPERATION_LIMIT_EXCEEDED",
    );
    router.assert_operation_refused(
        "{ __schema { types { fields { type { fields { type { fields { name } } } } } } } }",
        "GraphQL introspection exceeds the nesting limit",
        "OPERATION_LIMIT_EXCEEDED",
    );
}

#[test]
fn accepts_operations_that_reuse_fragments() {
    let router = Router::start(HELLO.to_owned(), None);
    let query = format!(
        "{{ {} }} {} fragment Shared on Query {{ hello self {{ __typename }} }}",
        (0..20)
            .map(|index| format!("...F{index}"))
            .collect::<Vec<_>>()
            .join(" "),
        (0..20)
            .map(|index| format!("fragment F{index} on Query {{ hello ...Shared }}"))
            .collect::<Vec<_>>()
            .join(" ")
    );
    let body = json!({"query": query}).to_string();
    let (status, response) = router.answer("reuse", "POST", "/graphql", &body);
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["data"]["hello"], "world", "{response}");
}

#[test]
fn accepts_nesting_within_the_limits() {
    let router = Router::start(HELLO.to_owned(), Some(64 * 1024 * 1024));
    let body = format!(
        r#"{{"query":"query($value: JSON) {{ ...F }} fragment F on Query {{ ... {{ hello(value: $value) }} }}","variables":{{"value":{}}}}}"#,
        arrays(150)
    );
    let (status, response) = router.answer("within", "POST", "/graphql", &body);
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["data"]["hello"], "world", "{response}");
}

#[test]
fn reports_a_subgraph_error_when_response_json_is_nested_beyond_the_parser_limit() {
    let response = format!(
        r#"{{"data":{{"hello":null}},"errors":[{{"message":"failed","extensions":{{"value":{}}}}}]}}"#,
        arrays(10_000)
    );
    let router = Router::start(response, Some(64 * 1024 * 1024));
    let (status, response) =
        router.answer("response", "POST", "/graphql", r#"{"query":"{ hello }"}"#);
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["data"]["hello"], Value::Null, "{response}");
    assert_eq!(
        response["errors"][0]["extensions"]["code"], "SUBREQUEST_MALFORMED_RESPONSE",
        "{response}"
    );
}
