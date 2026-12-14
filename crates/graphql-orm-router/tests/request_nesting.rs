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

#[path = "fixtures/ordinary_operations.rs"]
mod ordinary_operations;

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
        Self::start_with(&[SDL], subgraph_response, stack, json!({}))
    }

    /// Starts the executable in front of one subgraph for each of `sdls`.
    fn start_with(
        sdls: &[&str],
        subgraph_response: String,
        stack: Option<usize>,
        request_limits: Value,
    ) -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let subgraphs = sdls
            .iter()
            .enumerate()
            .map(|(index, sdl)| {
                let subgraph = serve_subgraph((*sdl).to_owned(), subgraph_response.clone());
                json!({
                    "name": format!("subgraph{index}"),
                    "graphqlUrl": format!("http://{subgraph}/graphql"),
                    "sdlUrl": format!("http://{subgraph}/sdl"),
                })
            })
            .collect::<Vec<_>>();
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
                "requestLimits": request_limits,
                "subgraphs": subgraphs,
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

    fn assert_accepted(&self, case: &str, query: &str, operation_name: Option<&str>) {
        let body = json!({"query": query, "operationName": operation_name}).to_string();
        let (status, response) = self.answer(case, "POST", "/graphql", &body);
        assert_eq!(status, 200, "{case}: {response}");
        assert!(response["data"].is_object(), "{case}: {response}");
        assert!(response["errors"].is_null(), "{case}: {response}");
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

fn serve_subgraph(sdl: String, response: String) -> SocketAddr {
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let (sdl, response) = (sdl.clone(), response.clone());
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
                    ("text/plain", sdl.as_str())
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
        "...F ".repeat(3_000)
    );
    let message = "GraphQL operation exceeds the size limit for expanded fragments";
    router.assert_operation_refused(&query, message, "OPERATION_LIMIT_EXCEEDED");

    // A fragment on an interface counts for each type it can apply to.
    let books = format!("{{ {} }}", "... on Book { id } ".repeat(600));
    let nested = (0..4).fold(books, |inner, _| {
        format!("{{ ... on Named {{ related {inner} }} }}")
    });
    let query = format!("{{ item {nested} }}");
    router.assert_operation_refused(&query, message, "OPERATION_LIMIT_EXCEEDED");
}

#[test]
fn rejects_fragments_that_take_too_long_to_plan() {
    let objects = (0..150)
        .map(|index| format!("type Item{index} implements Item {{ id: ID! related: Item }} "))
        .collect::<String>();
    let sdl =
        format!("type Query {{ item: Item }} interface Item {{ id: ID! related: Item }} {objects}");
    let router = Router::start_with(&[&sdl], r#"{"data":{}}"#.to_owned(), None, json!({}));
    let query = |doublings: usize, overlapping: usize| {
        let fragments = (1..=doublings)
            .map(|index| {
                format!(
                    "fragment F{index} on Item {{ ...F{0} ...F{0} }} ",
                    index - 1
                )
            })
            .collect::<String>();
        let selected = (0..overlapping).fold("id".to_owned(), |inner, _| {
            format!("related {{ {inner} }} ... on Item0 {{ related {{ id }} }}")
        });
        format!(
            "query($a: Boolean = true, $b: Boolean = true) {{ item {{ {selected} \
             ... @include(if: $a) {{ ... on Item @include(if: $b) {{ \
                 id ... on Item0 {{ ...F{doublings} }} }} }} }} }} \
             fragment F0 on Item {{ related {{ related {{ related {{ id }} }} }} }} {fragments}"
        )
    };
    router.assert_accepted("small", &query(1, 1), None);
    // The first one copies a large fragment for every object type, and drops it again for all but
    // one of them. The second one plans `related` for every object type at each level.
    for query in [query(12, 0), query(0, 5)] {
        router.assert_operation_refused(
            &query,
            "GraphQL operation exceeds the size limit for expanded fragments",
            "OPERATION_LIMIT_EXCEEDED",
        );
    }
}

#[test]
fn rejects_operations_beyond_the_other_document_limits() {
    let router = Router::start(HELLO.to_owned(), None);
    router.assert_operation_refused(
        &format!("{{ {} }}", "hello ".repeat(1_000)),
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
fn rejects_documents_with_too_many_conflicts() {
    let router = Router::start(HELLO.to_owned(), None);
    let query = |blocks: usize| {
        let set = "a: hello a: __typename ".repeat(10);
        format!("{{ {} }}", format!("self {{ {set} }} ").repeat(blocks))
    };
    router.assert_operation_refused(
        &query(14),
        "GraphQL document exceeds the limit for conflicting selections",
        "OPERATION_LIMIT_EXCEEDED",
    );
    // Within the limit validation reports the conflicts, in a bounded response.
    let body = json!({"query": query(2)}).to_string();
    let (status, response) = router.answer("conflicts", "POST", "/graphql", &body);
    assert_eq!(status, 200, "{response}");
    let errors = response["errors"].as_array().unwrap();
    assert!(!errors.is_empty() && errors.len() <= 100, "{response}");
    for error in errors {
        assert_eq!(
            error["extensions"]["code"], "OverlappingFieldsCanBeMerged",
            "{error}"
        );
        assert!(error["message"].as_str().unwrap().len() <= 1_024);
    }
    assert!(response.to_string().len() <= 128 * 1_024);
}

#[test]
fn reports_a_bounded_number_of_validation_errors() {
    let router = Router::start(HELLO.to_owned(), None);
    for (unknown, reported) in [(2, 2), (150, 100)] {
        let fields = (0..unknown)
            .map(|index| format!("missing{index} "))
            .collect::<String>();
        let body = json!({"query": format!("{{ {fields} }}")}).to_string();
        let (status, response) = router.answer("unknown fields", "POST", "/graphql", &body);
        assert_eq!(status, 200, "{response}");
        let errors = response["errors"].as_array().unwrap();
        assert_eq!(errors.len(), reported, "{unknown} unknown fields");
    }
}

/// The types that the ordinary operations select from.
fn ordinary_types() -> String {
    let fields = (0..40)
        .map(|index| format!("field{index}: String "))
        .collect::<String>();
    let item = "id: ID title: String name: String related: Item owner: User meta: Meta";
    format!(
        "interface Item {{ id: ID title: String related: Item owner: User meta: Meta }} \
         interface Named {{ name: String related: Item }} \
         type Book implements Item & Named @key(fields: \"id\") {{ {item} {fields} }} \
         type Film implements Item & Named @key(fields: \"id\") {{ {item} }} \
         type Song implements Item & Named @key(fields: \"id\") {{ {item} }} \
         type User {{ id: ID name: String email: String avatar(size: Int): Image }} \
         type Image {{ url: String width: Int height: Int }} \
         type Meta {{ createdAt: String updatedAt: String }} \
         type ItemConnection {{ edges: [ItemEdge] pageInfo: PageInfo }} \
         type ItemEdge {{ cursor: String node: Item }} \
         type PageInfo {{ hasNextPage: Boolean endCursor: String }} "
    )
}

/// Defines `Item` without all of the fields in `ordinary_types`, so those are
/// copied for each object type.
const RATINGS: &str = "interface Item { id: ID rating: Int } \
    type Book implements Item @key(fields: \"id\") { id: ID rating: Int } \
    type Film implements Item @key(fields: \"id\") { id: ID rating: Int } \
    type Song implements Item @key(fields: \"id\") { id: ID rating: Int }";

/// Many operations in one document, as a client bundle sends them, with the
/// fragments they share.
fn bundle(operations: usize) -> String {
    let operations = (0..operations)
        .map(|index| format!("query Op{index}($size: Int) {{ item {{ ...SharedA ...SharedB }} }} "))
        .collect::<String>();
    let fields = |range: std::ops::Range<usize>| {
        range
            .map(|index| format!("field{index} "))
            .collect::<String>()
    };
    format!(
        "{operations} fragment SharedA on Item {{ id title ... on Book {{ {} }} }} \
         fragment SharedB on Item {{ id owner {{ name avatar(size: $size) {{ url }} }} \
         ... on Book {{ {} }} }}",
        fields(0..18),
        fields(18..35)
    )
}

#[test]
fn accepts_screens_that_reuse_components() {
    let sdl = format!(
        "type Query {{ items(first: Int): ItemConnection item: Item }} {}",
        ordinary_types()
    );
    let router = Router::start_with(&[&sdl], r#"{"data":{}}"#.to_owned(), None, json!({}));
    for (lists, components) in [(6, 25), (4, 30), (5, 30), (3, 40), (4, 40)] {
        let query = ordinary_operations::screen(lists, components, "items(first: 20)");
        router.assert_accepted(&format!("{lists}x{components}"), &query, None);
    }
    let federated = Router::start_with(
        &[&sdl, RATINGS],
        r#"{"data":{}}"#.to_owned(),
        None,
        json!({}),
    );
    federated.assert_accepted(
        "two subgraphs",
        &ordinary_operations::screen(4, 40, "items(first: 20)"),
        None,
    );
    let bundle = bundle(150);
    for name in ["Op0", "Op149"] {
        router.assert_accepted("bundle", &bundle, Some(name));
    }
    for (case, query) in [
        (
            "one fragment often",
            format!(
                "{{ item {{ {} }} }} fragment F on Item {{ id title }}",
                "...F ".repeat(100)
            ),
        ),
        (
            "one fragment below aliases",
            format!(
                "{{ {} }} fragment F on Item {{ id title owner {{ id }} }}",
                (0..50)
                    .map(|index| format!("a{index}: item {{ ...F }} "))
                    .collect::<String>()
            ),
        ),
        (
            // One response name for different fields of types that cannot both
            // apply.
            "aliases on object types",
            format!(
                "{{ {} }} {}",
                "item { ...Books0 ...Films0 ...Books1 ...Films1 } ".repeat(4),
                (0..2)
                    .map(|index| {
                        format!(
                            "fragment Books{index} on Book {{ label: title by: owner {{ label: name }} }} \
                             fragment Films{index} on Film {{ label: name by: meta {{ label: createdAt }} }} "
                        )
                    })
                    .collect::<String>()
            ),
        ),
    ] {
        router.assert_accepted(case, &query, None);
    }
}

#[test]
fn accepts_large_arguments_next_to_expansion() {
    let sdl = format!(
        "type Query {{ item: Item }} \
         type Mutation {{ save(title: String, body: String): Result }} \
         type Result {{ id: ID ok: Boolean item: Item }} {}",
        ordinary_types()
    );
    let router = Router::start_with(&[&sdl], r#"{"data":{}}"#.to_owned(), None, json!({}));
    for bytes in [600_000, 640_000, 700_000, 1_000_000] {
        let save = format!("save(title: \"t\", body: \"{}\")", "a".repeat(bytes));
        for query in [
            format!("mutation {{ {save} {{ id item {{ ... on Named {{ name }} }} }} }}"),
            format!("mutation {{ {save} {{ ...R ...R }} }} fragment R on Result {{ id ok }}"),
        ] {
            router.assert_accepted(&format!("{bytes} bytes"), &query, None);
        }
    }
}

#[test]
fn accepts_operations_on_wide_unions_and_interfaces() {
    let types = |kind: &str| {
        (0..200)
            .map(|index| {
                let implements = if kind == "Part" {
                    "implements Wide "
                } else {
                    ""
                };
                format!("type {kind}{index} {implements}{{ id: ID name: String }} ")
            })
            .collect::<String>()
    };
    let members = (0..200).map(|index| format!("Member{index}"));
    let sdl = format!(
        "type Query {{ hello: String union: Union wide: Wide }} \
         interface Wide {{ id: ID name: String }} union Union = {} {} {}",
        members.collect::<Vec<_>>().join(" | "),
        types("Member"),
        types("Part")
    );
    let selections = |kind: &str, fields: &str| {
        (0..200)
            .map(|index| format!("... on {kind}{index} {{ {fields} }} "))
            .collect::<String>()
    };
    let wide = format!(
        "{{ wide {{ {} }} }}",
        selections("Part", "__typename id name")
    );
    let limits = json!({
        "maxFields": 1000, "maxParserTokens": 50_000, "maxDepth": 30,
        "maxAliases": 200, "maxDirectives": 200
    });
    let start = |limits| Router::start_with(&[&sdl], r#"{"data":{}}"#.to_owned(), None, limits);
    let router = start(limits);
    router.assert_accepted("interface", &wide, None);
    let union = format!(
        "{{ union {{ {} }} }}",
        selections("Member", "__typename id name")
    );
    router.assert_accepted("union", &union, None);
    let named = format!(
        "{{ union {{ {} }} }} {}",
        (0..200)
            .map(|index| format!("...F{index} "))
            .collect::<String>(),
        (0..200)
            .map(|index| format!("fragment F{index} on Member{index} {{ id name }} "))
            .collect::<String>()
    );
    router.assert_accepted("named fragments", &named, None);

    // A large operation does not stop a small one in the same document.
    let router = start(json!({}));
    let both = format!("query Small {{ hello }} query Large {wide}");
    router.assert_accepted("small", &both, Some("Small"));
}

#[test]
fn accepts_selections_that_constant_conditions_drop() {
    let items = format!(
        "type Query {{ hello: String item: Item }} {}",
        ordinary_types()
    );
    let router = Router::start_with(
        &[&items, RATINGS],
        r#"{"data":{}}"#.to_owned(),
        None,
        json!({}),
    );
    let related = |levels: usize, inner: &str| {
        (0..levels).fold(format!("{{ {inner} }}"), |inner, _| {
            format!("{{ related {inner} }}")
        })
    };
    for condition in ["@skip(if: true)", "@include(if: false)"] {
        for query in [
            format!(
                "{{ item {} }}",
                related(7, &format!("... on Book {{ id {condition} }}"))
            ),
            format!(
                "{{ hello item {condition} {} }}",
                related(9, &"id ".repeat(50))
            ),
        ] {
            router.assert_accepted(condition, &query, None);
        }
    }
    // What is dropped still takes work when there are very many copies around it.
    router.assert_operation_refused(
        &format!(
            "{{ item {} }}",
            related(9, "... on Book { id @skip(if: true) }")
        ),
        "GraphQL operation exceeds the size limit for expanded fragments",
        "OPERATION_LIMIT_EXCEEDED",
    );
    // The same operation counts in full when the condition keeps it.
    router.assert_operation_refused(
        &format!("{{ hello item @skip(if: false) {} }}", related(9, "id")),
        "GraphQL operation exceeds the configured field limit",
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
