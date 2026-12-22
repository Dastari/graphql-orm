//! Unix end-to-end smoke tests for the `graphql-orm-router` executable covering HTTP, WebSocket, and signal shutdown.

#![cfg(target_family = "unix")]

use std::{
    env, fs,
    io::{Read, Write},
    net::{SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use base64::Engine;
use graphql_orm_router_protocol::{
    AdvertisedEndpoint, ArgumentDescriptor, AuthorizationRequirement, CapabilitySet,
    DescriptorFingerprints, Fingerprint, GraphqlEndpoints, OperationDescriptor, ProtocolVersion,
    RootOperationType, SchemaAdvertisement, SubgraphDescriptor, SubgraphId, SubgraphIdentity,
    SubgraphName,
};
use jsonwebtoken::{
    Algorithm, EncodingKey, Header, encode,
    jwk::{Jwk, JwkSet, PublicKeyUse},
};
use serde_json::{Value, json};
use sha1::{Digest, Sha1};

#[path = "fixtures/ordinary_operations.rs"]
mod ordinary_operations;
#[cfg(feature = "auth-agql")]
#[path = "binary_smoke/role_scopes_at_start.rs"]
mod role_scopes_at_start;

const TIMEOUT: Duration = Duration::from_secs(10);
const SDL: &str = r#"
    type Query {
        hello: String! slot(site: String!, name: String!, key: SlotKeyInput): Slot
        item: Item items: ItemConnection
    }
    type Slot @key(fields: "site name") { site: String! name: String! }
    input SlotKeyInput { site: String! name: String! }
    enum SlotOrder { SITE NAME }
    interface SlotIdentity { site: String! name: String! }
    type SlotChange { cursor: String started: Boolean! }
    interface Item { id: ID title: String related: Item owner: User meta: Meta }
    interface Named { name: String related: Item }
    type Book implements Item & Named {
        id: ID title: String name: String related: Item owner: User meta: Meta
        field0: String field1: String field2: String field3: String field4: String
        field5: String field6: String field7: String field8: String field9: String
    }
    type Film implements Item & Named {
        id: ID title: String name: String related: Item owner: User meta: Meta
    }
    type Song implements Item & Named {
        id: ID title: String name: String related: Item owner: User meta: Meta
    }
    type User { id: ID name: String email: String avatar(size: Int): Image }
    type Image { url: String width: Int height: Int }
    type Meta { createdAt: String updatedAt: String }
    type ItemConnection { edges: [ItemEdge] pageInfo: PageInfo }
    type ItemEdge { cursor: String node: Item }
    type PageInfo { hasNextPage: Boolean endCursor: String }
    type Subscription { itemChanged: Item tick: String! ended: String! slotChanged(after: String): SlotChange! }
"#;
const RSA_PRIVATE_KEY: &str = include_str!("fixtures/test-rsa-private.pem");
const TOKEN_ISSUER: &str = "https://binary-smoke.test";
const TOKEN_AUDIENCE: &str = "graphql-router";
const TOKEN_KID: &str = "binary-smoke-key";

#[test]
fn executable_routes_http_and_websocket_then_handles_sigterm() {
    let mut subgraph = FixtureSubgraph::start();
    let token = bearer_token();
    // Use a non-default loopback address on Linux to reduce overlap with
    // parallel tests binding 127.0.0.1:0 (does not exclude concurrent users of
    // this address or macOS fallback).
    let listener = TcpListener::bind((std::net::Ipv4Addr::new(127, 0, 1, 2), 0))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .unwrap();
    let router_address = listener.local_addr().unwrap();
    let config = TemporaryConfig::new(format!(
        r#"{{
          "listener": "{router_address}",
          "graphqlPath": "/graphql",
          "introspection": true,
          "authentication": {{
            "jwksUrl": "{}/jwks",
            "issuer": "{TOKEN_ISSUER}",
            "audiences": ["{TOKEN_AUDIENCE}"],
            "allowInsecureLoopbackJwks": true
          }},
          "gracefulShutdownTimeoutSeconds": 1,
          "publicRequestTimeoutMs": 10000,
          "subgraphRequestTimeoutMs": 2000,
          "subgraphs": [{{
            "name": "hello",
            "graphqlUrl": "{}/graphql",
            "sdlUrl": "{}/sdl",
            "protocolUrl": "{}/.well-known/graphql-router"
          }}],
          "subscriptions": {{
            "maxConnections": 4,
            "maxOperationsPerConnection": 4,
            "broadcastCapacity": 4,
            "subgraphBufferCapacity": 4
          }},
          "telemetry": {{"logLevel": "debug", "textLogsForDevelopment": true}}
        }}"#,
        subgraph.origin(),
        subgraph.origin(),
        subgraph.origin(),
        subgraph.origin(),
    ));
    let checked = Command::new(env!("CARGO_BIN_EXE_graphql-orm-router"))
        .arg("--config")
        .arg(config.path())
        .arg("--check")
        .output()
        .expect("router executable check should run");
    assert!(
        checked.status.success(),
        "check failed: {}",
        String::from_utf8_lossy(&checked.stderr)
    );
    let check_stdout = String::from_utf8_lossy(&checked.stdout);
    assert!(
        check_stdout.contains("configuration ready"),
        "{check_stdout}"
    );
    assert!(
        check_stdout.contains("websocket_max_result_bytes=1048576"),
        "--check must report the configured WebSocket result bound: {check_stdout}"
    );
    assert!(
        TcpListener::bind(router_address).is_err(),
        "the test must retain its listener throughout --check"
    );

    let mut runtime_json: Value =
        serde_json::from_slice(&fs::read(config.path()).unwrap()).unwrap();
    runtime_json["listener"] = json!("127.0.0.1:0");
    let runtime_config = TemporaryConfig::new(serde_json::to_string(&runtime_json).unwrap());
    // Stdio duplicates the owned socket into the child before closing the
    // parent's copy. There is no release-before-bind window.
    let child = Command::new(env!("CARGO_BIN_EXE_graphql-orm-router"))
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(listener)))
        .arg("--listen-stdin")
        .arg("--config")
        .arg(runtime_config.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("router executable should start");

    let mut child = KillOnDrop(child);
    wait_until_ready(router_address, &mut child.0);
    let authorization = format!("Bearer {token}");
    let timed_out = http(
        router_address,
        "POST",
        "/graphql",
        &[("authorization", authorization.as_str())],
        br#"{"query":"query { hello }"}"#,
    )
    .expect("timed-out router GraphQL response");
    assert_eq!(timed_out.0, 200);
    let timed_out: Value = serde_json::from_slice(&timed_out.1).unwrap();
    assert!(
        timed_out["errors"].is_array(),
        "the delayed subgraph should time out: {timed_out}"
    );
    subgraph.release_held();

    let response = http(
        router_address,
        "POST",
        "/graphql",
        &[("authorization", authorization.as_str())],
        br#"{"query":"query { hello }"}"#,
    )
    .expect("router GraphQL response");
    assert_eq!(response.0, 200, "{}", String::from_utf8_lossy(&response.1));
    let body: serde_json::Value = serde_json::from_slice(&response.1)
        .unwrap_or_else(|error| panic!("invalid router JSON {error}: {:?}", response.1));
    assert_eq!(body["data"]["hello"], "world", "{body}");

    // Enabled introspection on an authenticated router still needs a caller.
    let anonymous = http(
        router_address,
        "POST",
        "/graphql",
        &[],
        br#"{"query":"{ __type(name: \"Query\") { name } }"}"#,
    )
    .expect("anonymous introspection response");
    let anonymous_body: Value = serde_json::from_slice(&anonymous.1).unwrap();
    assert_eq!(anonymous.0, 401, "{anonymous_body}");
    assert!(anonymous_body["data"].is_null(), "{anonymous_body}");
    assert_eq!(
        anonymous_body["errors"][0]["extensions"]["code"], "UNAUTHENTICATED",
        "{anonymous_body}"
    );

    // Composite key order must survive the complete SDL-fetch, composition,
    // runtime-schema and HTTP introspection path. graphql-orm-client also pins
    // this contract in conformance/orm.mjs.
    let response = http(
        router_address,
        "POST",
        "/graphql",
        &[("authorization", authorization.as_str())],
        &serde_json::to_vec(&json!({"query": r#"{
            key: __type(name: "SlotKeyInput") { inputFields { name } }
            slot: __type(name: "Slot") { fields { name } }
            identity: __type(name: "SlotIdentity") { fields { name } }
            order: __type(name: "SlotOrder") { enumValues { name } }
            root: __type(name: "Query") { fields { name args { name } } }
        }"#}))
        .unwrap(),
    )
    .expect("introspection response");
    assert_eq!(response.0, 200);
    let body: Value = serde_json::from_slice(&response.1).unwrap();
    assert!(body.get("errors").is_none(), "{body}");
    let names = |members: &Value| -> Vec<String> {
        members
            .as_array()
            .unwrap()
            .iter()
            .map(|member| member["name"].as_str().unwrap().to_owned())
            .collect()
    };
    assert_eq!(names(&body["data"]["key"]["inputFields"]), ["site", "name"]);
    assert_eq!(names(&body["data"]["slot"]["fields"]), ["site", "name"]);
    assert_eq!(names(&body["data"]["identity"]["fields"]), ["site", "name"]);
    assert_eq!(
        names(&body["data"]["order"]["enumValues"]),
        ["SITE", "NAME"]
    );
    let fields = &body["data"]["root"]["fields"];
    assert_eq!(names(fields), ["hello", "slot", "item", "items"]);
    assert_eq!(names(&fields[1]["args"]), ["site", "name", "key"]);

    // Browser-like HTML GET requests against /graphql and / must serve neither
    // Hive Laboratory nor GraphiQL while laboratory is disabled.
    for (path, accept, expected_status, expected_code) in [
        ("/graphql", "text/html", 406, Some("NOT_ACCEPTABLE")),
        (
            "/graphql",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            400,
            Some("MISSING_QUERY_PARAM"),
        ),
        ("/", "text/html", 404, None),
        (
            "/",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            404,
            None,
        ),
    ] {
        let (status, content_type, body) = http_with_content_type(
            router_address,
            "GET",
            path,
            &[
                ("accept", accept),
                ("authorization", authorization.as_str()),
            ],
            &[],
        )
        .expect("browser GET response");
        assert_eq!(
            status,
            expected_status,
            "GET {path} Accept={accept}: {}",
            String::from_utf8_lossy(&body)
        );
        let text = String::from_utf8_lossy(&body);
        let lower = text.to_ascii_lowercase();
        assert!(!lower.contains("<html"), "GET {path} returned HTML: {text}");
        assert!(
            !lower.contains("laboratory") && !lower.contains("graphiql"),
            "GET {path} returned browser UI content: {text}"
        );
        if let Some(code) = expected_code {
            assert!(
                content_type.as_deref().is_some_and(|value| value
                    .to_ascii_lowercase()
                    .starts_with("application/json")),
                "GET {path} Accept={accept} expected JSON content type, got {content_type:?}"
            );
            let parsed: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(parsed["errors"][0]["extensions"]["code"], code, "{parsed}");
        } else {
            assert!(
                body.is_empty(),
                "GET {path} expected empty 404 body: {text}"
            );
        }
    }

    let mut websocket = TestWebSocket::connect(router_address);
    websocket.send_json(&json!({
        "type": "connection_init",
        "payload": {"authorization": format!("Bearer {token}")}
    }));
    assert_eq!(websocket.next_json()["type"], "connection_ack");
    websocket.send_json(&json!({
        "id": "smoke",
        "type": "subscribe",
        "payload": {"query": "subscription { tick }"}
    }));
    let event = websocket.next_json();
    assert_eq!(event["id"], "smoke");
    assert_eq!(event["type"], "next");
    assert_eq!(event["payload"]["data"]["tick"], "world");

    // A subgraph stream that ends with an error item reaches the client as a
    // `next` frame carrying the error, then `complete`; never an `error` frame.
    websocket.send_json(&json!({
        "id": "lost",
        "type": "subscribe",
        "payload": {"query": "subscription { ended }"}
    }));
    let lost = websocket.next_json();
    assert_eq!(lost["id"], "lost", "{lost}");
    assert_eq!(lost["type"], "next", "{lost}");
    assert_eq!(
        lost["payload"]["errors"][0]["extensions"]["code"], "SUBSCRIPTION_CONTINUITY_LOST",
        "{lost}"
    );
    let completed = websocket.next_json();
    assert_eq!(completed["id"], "lost", "{completed}");
    assert_eq!(completed["type"], "complete", "{completed}");
    websocket.send_json(&json!({
        "id": "revoked", "type": "subscribe",
        "payload": {"query": "subscription { endedRevoked: ended }"}
    }));
    let denied = websocket.next_json();
    assert_eq!(denied["id"], "revoked");
    assert_eq!(denied["type"], "next");
    assert_eq!(
        denied["payload"]["errors"][0]["extensions"]["code"],
        "FORBIDDEN"
    );
    assert_eq!(denied["payload"]["errors"][0]["message"], "forbidden");
    let completed = websocket.next_json();
    assert_eq!(completed["id"], "revoked");
    assert_eq!(completed["type"], "complete");
    for (cursor, id) in [("event-cursor", "resume"), ("stale-cursor", "reset")] {
        websocket.send_json(&json!({
            "id": id, "type": "subscribe",
            "payload": {
                "query": "subscription($after: String) { slotChanged(after: $after) { cursor started } }",
                "variables": {"after": cursor}
            }
        }));
        let frame = websocket.next_json();
        assert_eq!(frame["id"], id, "{frame}");
        assert_eq!(frame["type"], "next", "{frame}");
        if id == "resume" {
            assert_eq!(
                frame["payload"]["data"]["slotChanged"],
                json!({
                    "cursor": "next-cursor", "started": false
                })
            );
            let started = websocket.next_json();
            assert_eq!(started["id"], id, "{started}");
            assert_eq!(started["type"], "next", "{started}");
            assert_eq!(
                started["payload"]["data"]["slotChanged"],
                json!({
                    "cursor": null, "started": true
                })
            );
        } else {
            assert_eq!(frame["payload"]["data"], Value::Null);
            assert_eq!(
                frame["payload"]["errors"][0]["extensions"]["code"],
                "SUBSCRIPTION_REPLAY_RESET"
            );
        }
        assert_eq!(websocket.next_json(), json!({"id": id, "type": "complete"}));
    }
    websocket.close();

    let signal = Command::new("kill")
        .arg("-TERM")
        .arg(child.0.id().to_string())
        .status()
        .expect("SIGTERM command should run");
    assert!(signal.success());
    let status = wait_for_exit(&mut child.0);
    assert!(status.success(), "router exited with {status}");
    // Confirm the listener address can be freshly bound again after the router
    // process exits, retrying briefly while the kernel finishes closing it.
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Ok(rebound) = TcpListener::bind(router_address) {
            drop(rebound);
            break;
        }
        assert!(
            Instant::now() < deadline,
            "router listener address {router_address} remained bound after exit"
        );
        thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn executable_serves_neither_laboratory_nor_graphiql_to_browser_get() {
    let subgraph = FixtureSubgraph::start();
    let listener = TcpListener::bind((std::net::Ipv4Addr::new(127, 0, 1, 4), 0))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .unwrap();
    let router_address = listener.local_addr().unwrap();
    // Use anonymous development mode so requests reach Hive's negotiation path
    // directly without authentication rejecting them first.
    let runtime_config = TemporaryConfig::new(format!(
        r#"{{
          "listener": "127.0.0.1:0",
          "graphqlPath": "/graphql",
          "anonymousDevelopment": true,
          "introspection": true,
          "gracefulShutdownTimeoutSeconds": 1,
          "publicRequestTimeoutMs": 1000,
          "subgraphRequestTimeoutMs": 100,
          "subgraphs": [{{
            "name": "hello",
            "graphqlUrl": "{}/graphql",
            "sdlUrl": "{}/sdl"
          }}]
        }}"#,
        subgraph.origin(),
        subgraph.origin(),
    ));
    let child = Command::new(env!("CARGO_BIN_EXE_graphql-orm-router"))
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(listener)))
        .arg("--listen-stdin")
        .arg("--config")
        .arg(runtime_config.path())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("router executable should start");

    let mut child = KillOnDrop(child);
    wait_until_ready(router_address, &mut child.0);
    for (path, accept, expected_status, expected_code) in [
        ("/graphql", "text/html", 406, Some("NOT_ACCEPTABLE")),
        (
            "/graphql",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            400,
            Some("MISSING_QUERY_PARAM"),
        ),
        ("/", "text/html", 404, None),
        (
            "/",
            "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8",
            404,
            None,
        ),
    ] {
        let (status, content_type, body) =
            http_with_content_type(router_address, "GET", path, &[("accept", accept)], &[])
                .expect("browser GET response");
        assert_eq!(
            status,
            expected_status,
            "GET {path} Accept={accept}: {}",
            String::from_utf8_lossy(&body)
        );
        let text = String::from_utf8_lossy(&body);
        let lower = text.to_ascii_lowercase();
        assert!(!lower.contains("<html"), "GET {path} returned HTML: {text}");
        assert!(
            !lower.contains("laboratory") && !lower.contains("graphiql"),
            "GET {path} returned browser UI content: {text}"
        );
        if let Some(code) = expected_code {
            assert!(
                content_type.as_deref().is_some_and(|value| value
                    .to_ascii_lowercase()
                    .starts_with("application/json")),
                "GET {path} Accept={accept} expected JSON content type, got {content_type:?}"
            );
            let parsed: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(parsed["errors"][0]["extensions"]["code"], code, "{parsed}");
        } else {
            assert!(
                body.is_empty(),
                "GET {path} expected empty 404 body: {text}"
            );
        }
    }

    let signal = Command::new("kill")
        .arg("-TERM")
        .arg(child.0.id().to_string())
        .status()
        .expect("SIGTERM command should run");
    assert!(signal.success());
    let status = wait_for_exit(&mut child.0);
    assert!(status.success(), "router exited with {status}");
}

#[test]
fn inherited_listener_refuses_non_socket_stdin_and_check_combination() {
    let config = TemporaryConfig::new(
        r#"{"listener":"127.0.0.1:0","anonymousDevelopment":true,"subgraphs":[]}"#.to_owned(),
    );
    for (check, expected) in [
        (false, "failed to read public listener address"),
        (true, "--check cannot be combined with --listen-stdin"),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_graphql-orm-router"));
        command
            .arg("--config")
            .arg(config.path())
            .arg("--listen-stdin")
            .stdin(Stdio::null());
        if check {
            command.arg("--check");
        }
        let output = command.output().unwrap();
        assert!(!output.status.success());
        assert!(
            String::from_utf8_lossy(&output.stderr).contains(expected),
            "{:?}",
            output
        );
    }
}

#[test]
fn executable_keeps_working_when_standard_output_is_closed() {
    let closed_stdout = || {
        let (reader, writer) = std::io::pipe().expect("pipe for closed stdout");
        drop(reader);
        writer
    };

    // `--help` writes to stdout; a closed pipe must not make it panic or fail.
    let help = Command::new(env!("CARGO_BIN_EXE_graphql-orm-router"))
        .arg("--help")
        .stdout(closed_stdout())
        .stderr(Stdio::piped())
        .output()
        .expect("router --help should run with closed stdout");
    assert!(
        help.status.success(),
        "--help failed with closed stdout: {} stderr={}",
        help.status,
        String::from_utf8_lossy(&help.stderr)
    );

    let mut subgraph = FixtureSubgraph::start();
    let token = bearer_token();
    let listener = TcpListener::bind((std::net::Ipv4Addr::new(127, 0, 1, 3), 0))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .unwrap();
    let router_address = listener.local_addr().unwrap();
    let config = TemporaryConfig::new(format!(
        r#"{{
          "listener": "{router_address}",
          "graphqlPath": "/graphql",
          "authentication": {{
            "jwksUrl": "{}/jwks",
            "issuer": "{TOKEN_ISSUER}",
            "audiences": ["{TOKEN_AUDIENCE}"],
            "allowInsecureLoopbackJwks": true
          }},
          "gracefulShutdownTimeoutSeconds": 1,
          "publicRequestTimeoutMs": 10000,
          "subgraphRequestTimeoutMs": 2000,
          "subgraphs": [{{
            "name": "hello",
            "graphqlUrl": "{}/graphql",
            "sdlUrl": "{}/sdl",
            "protocolUrl": "{}/.well-known/graphql-router"
          }}],
          "telemetry": {{"logLevel": "debug", "textLogsForDevelopment": true}}
        }}"#,
        subgraph.origin(),
        subgraph.origin(),
        subgraph.origin(),
        subgraph.origin(),
    ));

    // `--check` writes the readiness summary to stdout; it must succeed with
    // nobody reading standard output.
    let checked = Command::new(env!("CARGO_BIN_EXE_graphql-orm-router"))
        .arg("--config")
        .arg(config.path())
        .arg("--check")
        .stdout(closed_stdout())
        .stderr(Stdio::piped())
        .output()
        .expect("router --check should run with closed stdout");
    assert!(
        checked.status.success(),
        "--check failed with closed stdout: {} stderr={}",
        checked.status,
        String::from_utf8_lossy(&checked.stderr)
    );

    // Live serving writes debug logs to stdout; it must answer requests and
    // shut down cleanly when standard output is closed.
    let mut runtime_json: Value =
        serde_json::from_slice(&fs::read(config.path()).unwrap()).unwrap();
    runtime_json["listener"] = json!("127.0.0.1:0");
    let runtime_config = TemporaryConfig::new(serde_json::to_string(&runtime_json).unwrap());
    let child = Command::new(env!("CARGO_BIN_EXE_graphql-orm-router"))
        .stdin(Stdio::from(std::os::fd::OwnedFd::from(listener)))
        .arg("--listen-stdin")
        .arg("--config")
        .arg(runtime_config.path())
        .stdout(closed_stdout())
        .stderr(Stdio::piped())
        .spawn()
        .expect("router executable should start with closed stdout");

    let mut child = KillOnDrop(child);
    wait_until_ready(router_address, &mut child.0);
    let authorization = format!("Bearer {token}");
    // The fixture holds the first GraphQL request so the subgraph timeout logs;
    // subsequent requests must still be answered normally.
    let first = http(
        router_address,
        "POST",
        "/graphql",
        &[("authorization", authorization.as_str())],
        br#"{"query":"query { hello }"}"#,
    )
    .expect("first GraphQL response");
    assert_eq!(first.0, 200);
    subgraph.release_held();
    for _ in 0..3 {
        let response = http(
            router_address,
            "POST",
            "/graphql",
            &[("authorization", authorization.as_str())],
            br#"{"query":"query { hello }"}"#,
        )
        .expect("GraphQL response with closed stdout");
        assert_eq!(response.0, 200, "{}", String::from_utf8_lossy(&response.1));
        let body: Value = serde_json::from_slice(&response.1).unwrap();
        assert_eq!(body["data"]["hello"], "world", "{body}");
    }

    let signal = Command::new("kill")
        .arg("-TERM")
        .arg(child.0.id().to_string())
        .status()
        .expect("SIGTERM command should run");
    assert!(signal.success());
    let status = wait_for_exit(&mut child.0);
    assert!(
        status.success(),
        "router exited with {status} when stdout was closed"
    );
}

fn wait_for_exit(child: &mut Child) -> std::process::ExitStatus {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().expect("router child status") {
            return status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            let mut stdout = String::new();
            let mut stderr = String::new();
            if let Some(mut output) = child.stdout.take() {
                let _ = output.read_to_string(&mut stdout);
            }
            if let Some(mut output) = child.stderr.take() {
                let _ = output.read_to_string(&mut stderr);
            }
            panic!(
                "router did not exit within {TIMEOUT:?} after SIGTERM\nstdout: {stdout}\nstderr: {stderr}"
            );
        }
        // Kept: a child process offers no exit notification short of a
        // blocking wait, so this polls it against the deadline above.
        thread::sleep(Duration::from_millis(25));
    }
}

fn wait_until_ready(address: SocketAddr, child: &mut Child) {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if http(address, "GET", "/readiness", &[], &[]).is_ok_and(|response| response.0 == 200) {
            return;
        }
        if let Some(status) = child.try_wait().expect("router child status") {
            panic!("router exited before readiness with {status}");
        }
        assert!(Instant::now() < deadline, "router readiness timed out");
        // Kept: readiness is only observable through the probe, polled
        // against the deadline above.
        thread::sleep(Duration::from_millis(25));
    }
}

fn http(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<(u16, Vec<u8>)> {
    let (status, _, body) = http_with_content_type(address, method, path, headers, body)?;
    Ok((status, body))
}

fn http_with_content_type(
    address: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> std::io::Result<(u16, Option<String>, Vec<u8>)> {
    let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(1))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    write!(
        stream,
        "{method} {path} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    )?;
    if !body.is_empty() {
        stream.write_all(b"Content-Type: application/json\r\n")?;
    }
    for (name, value) in headers {
        write!(stream, "{name}: {value}\r\n")?;
    }
    stream.write_all(b"\r\n")?;
    stream.write_all(body)?;
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes)?;
    let split = bytes
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| std::io::Error::other("HTTP response has no header boundary"))?;
    let head = std::str::from_utf8(&bytes[..split])
        .map_err(|_| std::io::Error::other("HTTP response head is not UTF-8"))?;
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| std::io::Error::other("HTTP response status is invalid"))?;
    let content_type = header_value(head, "content-type").map(str::to_owned);
    let body = &bytes[split + 4..];
    let body = if head.lines().any(|line| {
        line.split_once(':').is_some_and(|(name, value)| {
            name.eq_ignore_ascii_case("transfer-encoding")
                && value.trim().eq_ignore_ascii_case("chunked")
        })
    }) {
        decode_chunked(body)?
    } else {
        let length = head.lines().find_map(|line| {
            line.split_once(':').and_then(|(name, value)| {
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
        });
        body[..length.unwrap_or(body.len()).min(body.len())].to_vec()
    };
    Ok((status, content_type, body))
}

fn bearer_token() -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    signed_token(&json!({
        "sub": "binary-smoke-client",
        "iss": TOKEN_ISSUER,
        "aud": [TOKEN_AUDIENCE],
        "nbf": now.saturating_sub(10),
        "exp": now + 3_600,
        "scope": "router.smoke"
    }))
}

fn signed_token(claims: &Value) -> String {
    let mut header = Header::new(Algorithm::RS256);
    header.kid = Some(TOKEN_KID.to_owned());
    encode(
        &header,
        claims,
        &EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap(),
    )
    .unwrap()
}

fn jwks_document() -> Vec<u8> {
    let key = EncodingKey::from_rsa_pem(RSA_PRIVATE_KEY.as_bytes()).unwrap();
    let mut jwk = Jwk::from_encoding_key(&key, Algorithm::RS256).unwrap();
    jwk.common.key_id = Some(TOKEN_KID.to_owned());
    jwk.common.public_key_use = Some(PublicKeyUse::Signature);
    serde_json::to_vec(&JwkSet { keys: vec![jwk] }).unwrap()
}

fn descriptor_document(address: SocketAddr) -> Vec<u8> {
    let endpoint = |path: &str| {
        AdvertisedEndpoint::try_from(format!("http://{address}{path}"))
            .expect("fixture endpoint is valid")
    };
    let mut descriptor = SubgraphDescriptor {
        protocol_version: ProtocolVersion { major: 1, minor: 0 },
        subgraph: SubgraphIdentity {
            id: SubgraphId::try_from("hello-service".to_owned()).unwrap(),
            name: SubgraphName::try_from("hello".to_owned()).unwrap(),
        },
        graphql: GraphqlEndpoints {
            http: endpoint("/graphql"),
            websocket: None,
        },
        schema: SchemaAdvertisement {
            url: endpoint("/sdl"),
        },
        capabilities: CapabilitySet {
            subscriptions: true,
            authorization_metadata: true,
            schema_fingerprints: true,
        },
        required_semantics: vec!["authorizationMetadata".to_owned()],
        operations: vec![
            OperationDescriptor {
                root_type: RootOperationType::Query,
                field_name: "hello".to_owned(),
                arguments: Vec::<ArgumentDescriptor>::new(),
                authorization: AuthorizationRequirement::Public,
            },
            OperationDescriptor {
                root_type: RootOperationType::Query,
                field_name: "item".to_owned(),
                arguments: Vec::<ArgumentDescriptor>::new(),
                authorization: AuthorizationRequirement::Public,
            },
            OperationDescriptor {
                root_type: RootOperationType::Query,
                field_name: "items".to_owned(),
                arguments: Vec::<ArgumentDescriptor>::new(),
                authorization: AuthorizationRequirement::Public,
            },
            OperationDescriptor {
                root_type: RootOperationType::Subscription,
                field_name: "itemChanged".to_owned(),
                arguments: Vec::<ArgumentDescriptor>::new(),
                authorization: AuthorizationRequirement::Authenticated,
            },
            OperationDescriptor {
                root_type: RootOperationType::Query,
                field_name: "slot".to_owned(),
                arguments: [
                    ("site", "String!", true),
                    ("name", "String!", true),
                    ("key", "SlotKeyInput", false),
                ]
                .into_iter()
                .map(|(name, graphql_type, required)| ArgumentDescriptor {
                    name: name.to_owned(),
                    graphql_type: graphql_type.to_owned(),
                    required,
                })
                .collect(),
                authorization: AuthorizationRequirement::Public,
            },
            OperationDescriptor {
                root_type: RootOperationType::Subscription,
                field_name: "tick".to_owned(),
                arguments: Vec::<ArgumentDescriptor>::new(),
                authorization: AuthorizationRequirement::Authenticated,
            },
            OperationDescriptor {
                root_type: RootOperationType::Subscription,
                field_name: "ended".to_owned(),
                arguments: Vec::<ArgumentDescriptor>::new(),
                authorization: AuthorizationRequirement::Authenticated,
            },
            OperationDescriptor {
                root_type: RootOperationType::Subscription,
                field_name: "slotChanged".to_owned(),
                arguments: vec![ArgumentDescriptor {
                    name: "after".to_owned(),
                    graphql_type: "String".to_owned(),
                    required: false,
                }],
                authorization: AuthorizationRequirement::Authenticated,
            },
        ],
        extensions: Vec::new(),
        fingerprints: DescriptorFingerprints {
            schema: Fingerprint::sha256(SDL),
            authorization: Fingerprint::sha256("pending"),
            combined: Fingerprint::sha256("pending"),
        },
    };
    descriptor.fingerprints.authorization = descriptor.authorization_fingerprint();
    descriptor.fingerprints.combined = descriptor.combined_fingerprint();
    serde_json::to_vec(&descriptor).unwrap()
}

fn decode_chunked(mut input: &[u8]) -> std::io::Result<Vec<u8>> {
    let mut output = Vec::new();
    loop {
        let boundary = input
            .windows(2)
            .position(|window| window == b"\r\n")
            .ok_or_else(|| std::io::Error::other("chunk size is incomplete"))?;
        let size = std::str::from_utf8(&input[..boundary])
            .ok()
            .and_then(|value| usize::from_str_radix(value, 16).ok())
            .ok_or_else(|| std::io::Error::other("chunk size is invalid"))?;
        input = &input[boundary + 2..];
        if size == 0 {
            return Ok(output);
        }
        if input.len() < size + 2 || &input[size..size + 2] != b"\r\n" {
            return Err(std::io::Error::other("chunk body is incomplete"));
        }
        output.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
}

struct FixtureSubgraph {
    address: SocketAddr,
    graphql_requests: Arc<AtomicUsize>,
    stopping: Arc<AtomicBool>,
    /// Dropping it answers the held first GraphQL request.
    release_held: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl FixtureSubgraph {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let stopping = Arc::new(AtomicBool::new(false));
        let graphql_requests = Arc::new(AtomicUsize::new(0));
        let (release_held, held) = mpsc::channel::<()>();
        let held = Arc::new(Mutex::new(Some(held)));
        let thread_stopping = stopping.clone();
        let thread_graphql_requests = graphql_requests.clone();
        let thread = thread::spawn(move || {
            // Blocking accept; `Drop` sets `stopping` and connects to wake it.
            while let Ok((stream, _)) = listener.accept() {
                if thread_stopping.load(Ordering::Acquire) {
                    break;
                }
                let requests = thread_graphql_requests.clone();
                let held = held.clone();
                // A deliberately timed-out request must not serialize the
                // following independent request behind the fixture listener.
                thread::spawn(move || handle_fixture_request(stream, address, requests, held));
            }
        });
        Self {
            address,
            graphql_requests,
            stopping,
            release_held: Some(release_held),
            thread: Some(thread),
        }
    }

    fn origin(&self) -> String {
        format!("http://{}", self.address)
    }

    /// Answers every request from here on. The fixture holds the request it
    /// counts first. On a busy machine the router can give up on a request
    /// before the fixture has counted it, and the next one would be held.
    fn release_held(&mut self) {
        drop(self.release_held.take());
    }

    fn wait_for_graphql_request(&self) {
        let started = Instant::now();
        while self.graphql_requests.load(Ordering::Acquire) == 0 {
            assert!(started.elapsed() < TIMEOUT, "no GraphQL request arrived");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for FixtureSubgraph {
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.release_held();
        // Wake the blocking listener so it observes `stopping`.
        let _ = TcpStream::connect(self.address);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn handle_fixture_request(
    mut stream: TcpStream,
    address: SocketAddr,
    graphql_requests: Arc<AtomicUsize>,
    held: Arc<Mutex<Option<mpsc::Receiver<()>>>>,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let Ok(request) = read_http_head(&mut stream) else {
        return;
    };
    if request.starts_with("GET /graphql ")
        && header_value(&request, "upgrade")
            .is_some_and(|value| value.eq_ignore_ascii_case("websocket"))
    {
        let _ = handle_upstream_websocket(stream, &request);
        return;
    }
    let (content_type, body) = if request.starts_with("GET /sdl ") {
        ("text/plain", SDL.as_bytes().to_vec())
    } else if request.starts_with("GET /jwks ") {
        ("application/json", jwks_document())
    } else if request.starts_with("GET /.well-known/graphql-router ") {
        ("application/json", descriptor_document(address))
    } else if request.starts_with("POST /graphql ") {
        if graphql_requests.fetch_add(1, Ordering::AcqRel) == 0 {
            // The first answer is held until the fixture drops, so the
            // router's subgraph timeout fires whatever the machine load.
            let held = held.lock().unwrap().take();
            if let Some(held) = held {
                let _ = held.recv();
            }
        }
        (
            "application/json",
            br#"{"data":{"hello":"world"}}"#.to_vec(),
        )
    } else {
        ("text/plain", b"not found".to_vec())
    };
    let status = if request.starts_with("GET /sdl ")
        || request.starts_with("GET /jwks ")
        || request.starts_with("GET /.well-known/graphql-router ")
        || request.starts_with("POST /graphql ")
    {
        "200 OK"
    } else {
        "404 Not Found"
    };
    let _ = write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(&body);
}

fn read_http_head(stream: &mut TcpStream) -> std::io::Result<String> {
    let mut bytes = Vec::new();
    let mut buffer = [0_u8; 1024];
    loop {
        let read = stream.read(&mut buffer)?;
        if read == 0 {
            return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof));
        }
        bytes.extend_from_slice(&buffer[..read]);
        if let Some(boundary) = bytes.windows(4).position(|value| value == b"\r\n\r\n") {
            let head = String::from_utf8(bytes[..boundary].to_vec())
                .map_err(|_| std::io::Error::other("HTTP head is not UTF-8"))?;
            // Read the body too. Closing a socket with unread data resets it, and
            // the client can then lose the answer.
            let length = header_value(&head, "content-length")
                .and_then(|value| value.parse::<usize>().ok())
                .unwrap_or(0);
            let unread = (boundary + 4 + length).saturating_sub(bytes.len());
            std::io::copy(&mut stream.take(unread as u64), &mut std::io::sink())?;
            return Ok(head);
        }
        if bytes.len() > 64 * 1024 {
            return Err(std::io::Error::other("HTTP head is too large"));
        }
    }
}

fn header_value<'a>(head: &'a str, expected: &str) -> Option<&'a str> {
    head.lines().skip(1).find_map(|line| {
        line.split_once(':')
            .and_then(|(name, value)| name.eq_ignore_ascii_case(expected).then_some(value.trim()))
    })
}

fn handle_upstream_websocket(mut stream: TcpStream, request: &str) -> std::io::Result<()> {
    let key = header_value(request, "sec-websocket-key")
        .ok_or_else(|| std::io::Error::other("WebSocket key is missing"))?;
    let mut digest = Sha1::new();
    digest.update(key.as_bytes());
    digest.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
    let accept = base64::engine::general_purpose::STANDARD.encode(digest.finalize());
    write!(
        stream,
        "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: {accept}\r\nSec-WebSocket-Protocol: graphql-transport-ws\r\n\r\n"
    )?;
    stream.flush()?;

    loop {
        let (opcode, payload) = read_websocket_frame(&mut stream, true)?;
        match opcode {
            0x1 => {
                let message: Value = serde_json::from_slice(&payload)
                    .map_err(|_| std::io::Error::other("invalid WebSocket JSON"))?;
                match message["type"].as_str() {
                    Some("connection_init") => write_websocket_frame(
                        &mut stream,
                        0x1,
                        serde_json::to_string(&json!({"type": "connection_ack"}))?.as_bytes(),
                        false,
                    )?,
                    Some("subscribe")
                        if message["payload"]["query"]
                            .as_str()
                            .is_some_and(|query| query.contains("ended")) =>
                    {
                        // The frames an ORM subgraph sends when a generated
                        // Changed stream loses continuity: one item whose
                        // response carries the error, then the end of the stream.
                        let id = message["id"].clone();
                        let revoked = message["payload"]["query"]
                            .as_str()
                            .unwrap()
                            .contains("Revoked");
                        let (code, text) = if revoked {
                            ("FORBIDDEN", "forbidden")
                        } else {
                            (
                                "SUBSCRIPTION_CONTINUITY_LOST",
                                "subscription lost event continuity; subscribe again, then refetch",
                            )
                        };
                        for event in [
                            json!({
                                "id": id,
                                "type": "next",
                                "payload": {
                                    "data": null,
                                    "errors": [{
                                        "message": text,
                                        "extensions": {"code": code}
                                    }]
                                }
                            }),
                            json!({"id": id, "type": "complete"}),
                        ] {
                            write_websocket_frame(
                                &mut stream,
                                0x1,
                                serde_json::to_string(&event)?.as_bytes(),
                                false,
                            )?;
                        }
                    }
                    Some("subscribe")
                        if message["payload"]["query"]
                            .as_str()
                            .is_some_and(|query| query.contains("slotChanged")) =>
                    {
                        let id = message["id"].clone();
                        let payloads = match message["payload"]["variables"]["after"].as_str() {
                            Some("event-cursor") => vec![
                                json!({"data": {"slotChanged": {"cursor": "next-cursor", "started": false}}}),
                                json!({"data": {"slotChanged": {"cursor": null, "started": true}}}),
                            ],
                            Some("stale-cursor") => vec![json!({
                                "data": null,
                                "errors": [{
                                    "message": "subscription replay is unavailable",
                                    "extensions": {"code": "SUBSCRIPTION_REPLAY_RESET"}
                                }]
                            })],
                            other => {
                                return Err(std::io::Error::other(format!(
                                    "unexpected After: {other:?}"
                                )));
                            }
                        };
                        for payload in payloads {
                            let next = json!({"id": id, "type": "next", "payload": payload});
                            write_websocket_frame(
                                &mut stream,
                                0x1,
                                &serde_json::to_vec(&next)?,
                                false,
                            )?;
                        }
                        let complete = json!({"id": id, "type": "complete"});
                        write_websocket_frame(
                            &mut stream,
                            0x1,
                            &serde_json::to_vec(&complete)?,
                            false,
                        )?;
                    }
                    Some("subscribe") => {
                        let id = message["id"].as_str().unwrap_or("smoke");
                        let event = json!({
                            "id": id,
                            "type": "next",
                            "payload": {"data": {"tick": "world"}}
                        });
                        write_websocket_frame(
                            &mut stream,
                            0x1,
                            serde_json::to_string(&event)?.as_bytes(),
                            false,
                        )?;
                    }
                    Some("complete") => {
                        let event = json!({"id": message["id"], "type": "complete"});
                        write_websocket_frame(
                            &mut stream,
                            0x1,
                            serde_json::to_string(&event)?.as_bytes(),
                            false,
                        )?;
                    }
                    _ => {}
                }
            }
            0x8 => {
                write_websocket_frame(&mut stream, 0x8, &payload, false)?;
                return Ok(());
            }
            0x9 => write_websocket_frame(&mut stream, 0xA, &payload, false)?,
            _ => {}
        }
    }
}

struct TestWebSocket {
    stream: TcpStream,
}

impl TestWebSocket {
    fn connect(address: SocketAddr) -> Self {
        let mut stream = TcpStream::connect_timeout(&address, Duration::from_secs(2)).unwrap();
        stream.set_read_timeout(Some(TIMEOUT)).unwrap();
        stream.set_write_timeout(Some(TIMEOUT)).unwrap();
        write!(
            stream,
            "GET /graphql HTTP/1.1\r\nHost: {address}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Protocol: graphql-transport-ws\r\n\r\n"
        )
        .unwrap();
        let head = read_http_head(&mut stream).unwrap();
        assert!(head.starts_with("HTTP/1.1 101 "), "{head}");
        Self { stream }
    }

    fn send_json(&mut self, value: &Value) {
        write_websocket_frame(
            &mut self.stream,
            0x1,
            serde_json::to_string(value).unwrap().as_bytes(),
            true,
        )
        .unwrap();
    }

    fn next_json(&mut self) -> Value {
        loop {
            let (opcode, payload) = read_websocket_frame(&mut self.stream, false).unwrap();
            match opcode {
                0x1 => return serde_json::from_slice(&payload).unwrap(),
                0x9 => write_websocket_frame(&mut self.stream, 0xA, &payload, true).unwrap(),
                0x8 => panic!("router closed before the expected WebSocket message"),
                _ => {}
            }
        }
    }

    fn close(&mut self) {
        let _ = write_websocket_frame(&mut self.stream, 0x8, &[], true);
    }
}

fn write_websocket_frame(
    stream: &mut TcpStream,
    opcode: u8,
    payload: &[u8],
    masked: bool,
) -> std::io::Result<()> {
    const MASK: [u8; 4] = [0x13, 0x37, 0xc0, 0xde];
    stream.write_all(&[0x80 | opcode])?;
    let mask_bit = if masked { 0x80 } else { 0 };
    match payload.len() {
        0..=125 => stream.write_all(&[mask_bit | payload.len() as u8])?,
        126..=65_535 => {
            stream.write_all(&[mask_bit | 126])?;
            stream.write_all(&(payload.len() as u16).to_be_bytes())?;
        }
        _ => {
            stream.write_all(&[mask_bit | 127])?;
            stream.write_all(&(payload.len() as u64).to_be_bytes())?;
        }
    }
    if masked {
        stream.write_all(&MASK)?;
        let encoded = payload
            .iter()
            .enumerate()
            .map(|(index, byte)| byte ^ MASK[index % MASK.len()])
            .collect::<Vec<_>>();
        stream.write_all(&encoded)?;
    } else {
        stream.write_all(payload)?;
    }
    stream.flush()
}

fn read_websocket_frame(
    stream: &mut TcpStream,
    expected_masked: bool,
) -> std::io::Result<(u8, Vec<u8>)> {
    let mut header = [0_u8; 2];
    stream.read_exact(&mut header)?;
    if header[0] & 0x80 == 0 || (header[1] & 0x80 != 0) != expected_masked {
        return Err(std::io::Error::other("invalid WebSocket frame flags"));
    }
    let length = match header[1] & 0x7f {
        value @ 0..=125 => usize::from(value),
        126 => {
            let mut value = [0_u8; 2];
            stream.read_exact(&mut value)?;
            usize::from(u16::from_be_bytes(value))
        }
        127 => {
            let mut value = [0_u8; 8];
            stream.read_exact(&mut value)?;
            usize::try_from(u64::from_be_bytes(value))
                .map_err(|_| std::io::Error::other("WebSocket frame is too large"))?
        }
        _ => unreachable!(),
    };
    let mut mask = [0_u8; 4];
    if expected_masked {
        stream.read_exact(&mut mask)?;
    }
    let mut payload = vec![0_u8; length];
    stream.read_exact(&mut payload)?;
    if expected_masked {
        for (index, byte) in payload.iter_mut().enumerate() {
            *byte ^= mask[index % mask.len()];
        }
    }
    Ok((header[0] & 0x0f, payload))
}

#[test]
fn executable_refuses_websocket_operations_beyond_the_document_limits() {
    let subgraph = FixtureSubgraph::start();
    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let origin = subgraph.origin();
    let config = TemporaryConfig::new(
        json!({
            "listener": "127.0.0.1:0",
            "graphqlPath": "/graphql",
            "authentication": {
                "jwksUrl": format!("{origin}/jwks"),
                "issuer": TOKEN_ISSUER,
                "audiences": [TOKEN_AUDIENCE],
                "allowInsecureLoopbackJwks": true
            },
            "subgraphs": [{
                "name": "hello",
                "graphqlUrl": format!("{origin}/graphql"),
                "sdlUrl": format!("{origin}/sdl"),
                "protocolUrl": format!("{origin}/.well-known/graphql-router")
            }],
            "refusalOutcome": true,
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

    let mut websocket = TestWebSocket::connect(address);
    websocket.send_json(&json!({
        "type": "connection_init",
        "payload": {"authorization": format!("Bearer {}", bearer_token())}
    }));
    assert_eq!(websocket.next_json()["type"], "connection_ack");
    // Every object type gets its own copy of a fragment on an interface.
    let related = |levels: usize, fields: &str| {
        (0..levels).fold(format!("{{ {fields} }}"), |inner, _| {
            format!("{{ ... on Named {{ related {inner} }} }}")
        })
    };
    // `related` is planned for every object type and for one of them, at each level.
    let overlapping = (0..14).fold("id".to_owned(), |inner, _| {
        format!("related {{ {inner} }} ... on Book {{ related {{ id }} }}")
    });
    let size = "GraphQL operation exceeds the size limit for expanded fragments";
    let fields = "GraphQL operation exceeds the configured field limit";
    let limit = "OPERATION_LIMIT_EXCEEDED";
    for (query, message, code) in [
        (
            "subscription { ...A } fragment A on Subscription { ...B } \
             fragment B on Subscription { ...A }"
                .to_owned(),
            "GraphQL fragments must not spread themselves",
            "GRAPHQL_VALIDATION_FAILED",
        ),
        (
            format!(
                "subscription {{ {} }} fragment F on Subscription {{ {} }}",
                "...F ".repeat(3_000),
                "tick ".repeat(40)
            ),
            size,
            limit,
        ),
        (
            format!("subscription {{ {} }}", "tick ".repeat(1_000)),
            "GraphQL operation exceeds the limit for overlapping selections",
            limit,
        ),
        (
            format!("subscription {{ {} }}", "a: tick a: ended ".repeat(150)),
            "GraphQL document exceeds the limit for conflicting selections",
            limit,
        ),
        (format!("{{ item {} }}", related(7, "id")), fields, limit),
        (
            format!("subscription {{ itemChanged {} }}", related(7, "id")),
            fields,
            limit,
        ),
        (
            format!(
                "{{ item {} }}",
                related(4, &"... on Book { id } ".repeat(600))
            ),
            size,
            limit,
        ),
        (format!("{{ item {{ {overlapping} }} }}"), size, limit),
        (
            format!("subscription {{ itemChanged {{ {overlapping} }} }}"),
            size,
            limit,
        ),
        (
            format!(
                "{{ {} }}",
                (0..500)
                    .map(|index| format!("a{index}: hello "))
                    .collect::<String>()
            ),
            fields,
            limit,
        ),
    ] {
        websocket.send_json(&json!({
            "id": "refused", "type": "subscribe", "payload": {"query": query}
        }));
        let refused = websocket.next_json();
        assert_eq!(
            refused,
            json!({"id": "refused", "type": "error", "payload": [{
                "message": message, "extensions": {"code": code, "outcome": "refused"}
            }]})
        );
        // The connection and the router keep working.
        websocket.send_json(&json!({
            "id": "next", "type": "subscribe",
            "payload": {
                "query": "subscription { ...T ...T } fragment T on Subscription { tick }"
            }
        }));
        let event = websocket.next_json();
        assert_eq!(event["id"], "next", "{event}");
        assert_eq!(event["payload"]["data"]["tick"], "world", "{event}");
        while websocket.next_json()["type"] != "complete" {}
    }

    // Ordinary operations that are large or reuse fragments are forwarded.
    let wait_for_data = |websocket: &mut TestWebSocket| {
        let result = websocket.next_json();
        assert_eq!(result["type"], "next", "{result}");
        assert!(result["payload"]["errors"].is_null(), "{result}");
        while websocket.next_json()["type"] != "complete" {}
    };
    // The fixture holds its first answer, so take that one here.
    let mut held = TcpStream::connect(subgraph.address).unwrap();
    held.write_all(b"POST /graphql HTTP/1.1\r\n\r\n").unwrap();
    subgraph.wait_for_graphql_request();
    for (query, name) in [
        (ordinary_operations::screen(6, 10, "items"), None),
        (
            format!(
                "query Small {{ hello }} query Large {{ item {} }}",
                related(7, "id")
            ),
            Some("Small"),
        ),
    ] {
        websocket.send_json(&json!({
            "id": "ordinary", "type": "subscribe",
            "payload": {"query": query, "operationName": name}
        }));
        wait_for_data(&mut websocket);
    }
}

struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        // The child may have exited already.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct TemporaryConfig {
    directory: PathBuf,
    path: PathBuf,
}

impl TemporaryConfig {
    fn new(contents: String) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let directory = env::temp_dir().join(format!(
            "graphql-orm-router-binary-smoke-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("router.json");
        fs::write(&path, contents).unwrap();
        Self { directory, path }
    }

    fn path(&self) -> &PathBuf {
        &self.path
    }
}

impl Drop for TemporaryConfig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}
