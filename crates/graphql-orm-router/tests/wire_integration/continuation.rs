//! The private client must run through the same authentication and plan as HTTP.
use super::*;
use sha2::Sha256;

mod budgets;

const PAGE: &str = "query Page($id: ID!) { product(id: $id) { id } }";
const NESTED: &str = r#"
    query Page($id: ID!, $details: Boolean!) {
        item: product(id: $id) {
            rows: related {
                key: id
                ...Details @include(if: $details)
            }
        }
    }
    fragment Details on Product { label: note }
"#;

fn nested_cases() -> Vec<(bool, Value, bool)> {
    vec![
        (true, json!([[{"key":"1","label":null},null],[]]), true),
        (false, json!([[{"key":"1"}]]), true),
        (true, json!(null), true),
        (true, json!([[{"key":"1"}]]), false),
        (true, json!([[{"key":null,"label":null}]]), false),
        (true, json!([[{"key":false,"label":null}]]), false),
        (true, json!([[{"key":"1","label":{}}]]), false),
        (true, json!([[{"id":"1","label":"a"}]]), false),
        (true, json!([null]), false),
        (true, json!([[false]]), false),
        (true, json!([{"key":"1","label":null}]), false),
        (true, json!({"key":"1","label":null}), false),
    ]
}

const MEDIA: &str = "application/vnd.graphql-orm.continuation.v1+json";

#[test]
fn private_pages_are_bound_to_one_authenticated_fetch() {
    isolated(
        "private_pages_are_bound_to_one_authenticated_fetch",
        Case::Pages,
    );
}

#[test]
fn clients_and_public_requests_share_one_origin_slot() {
    isolated(
        "clients_and_public_requests_share_one_origin_slot",
        Case::SharedSlot,
    );
}

#[test]
fn ordinary_fetch_shares_one_deadline_across_queue_and_body() {
    isolated(
        "ordinary_fetch_shares_one_deadline_across_queue_and_body",
        Case::Deadline,
    );
}

#[test]
fn private_pages_keep_the_ordinary_outer_deadline() {
    isolated(
        "private_pages_keep_the_ordinary_outer_deadline",
        Case::Outer,
    );
}

#[test]
fn scoped_fetches_include_shared_admission_in_both_budgets() {
    isolated(
        "scoped_fetches_include_shared_admission_in_both_budgets",
        Case::Budgets,
    );
}

#[test]
fn shutdown_waits_for_an_accepted_private_query_and_refuses_new_ones() {
    isolated(
        "shutdown_waits_for_an_accepted_private_query_and_refuses_new_ones",
        Case::Shutdown,
    );
}

enum Case {
    Shutdown,
    Outer,
    Budgets,
    Pages,
    SharedSlot,
    Deadline,
}

fn isolated(test: &str, case: Case) {
    // Isolate process-global telemetry and the Ntex system from the other fixtures.
    if env::var_os("ROUTER_CONTINUATION_CHILD").is_none() {
        let output = Command::new(env::current_exe().unwrap())
            .args(["--exact", &format!("continuation::{test}"), "--nocapture"])
            .env("ROUTER_CONTINUATION_CHILD", "1")
            .output()
            .unwrap();
        let logs = format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.status.success(), "{logs}");
        assert!(logs.contains("1 passed"));
        for private in [
            "private upstream failure",
            "7,7,7,7,7,7",
            "previous",
            "evidence",
        ] {
            assert!(!logs.contains(private), "private material in logs");
        }
        return;
    }
    ntex::rt::System::build()
        .build(ntex::rt::DefaultRuntime)
        .block_on(exercise(case));
}

async fn exercise(case: Case) {
    let products = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = format!("http://{}/graphql", products.local_addr().unwrap());
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let sdl = LoopbackSdl::start(&format!(
        r#"{PRODUCTS_V1}
        extend type Product {{ related: [[Product]!], note: String, custom: Custom }}
        scalar Custom
    "#
    ));
    let other = LoopbackSdl::start(REVIEWS);
    let mut operations = authenticated_product_operations(false);
    operations[0].authorization = AuthorizationRequirement::AllScopes {
        scopes: vec![scope("products.admin")],
    };
    let protocol = LoopbackProtocol::start(protocol_descriptor(
        "products",
        endpoint.clone(),
        sdl.endpoint(),
        operations,
    ));
    let reviews_endpoint = if matches!(case, Case::Budgets) {
        format!("http://{}/reviews", products.local_addr().unwrap())
    } else {
        reviews.endpoint()
    };
    let other_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews_endpoint.clone(),
        other.endpoint(),
        vec![],
    ));
    let listener = preparation_listener();
    let address = listener.local_addr().unwrap();
    let config = RouterConfig::new(address);
    let config = match case {
        Case::Outer | Case::Budgets => budgets::configure(config, &case),
        Case::Pages | Case::Shutdown => config.with_max_subgraph_connections_per_host(100),
        Case::SharedSlot => config.with_max_subgraph_connections_per_host(1),
        Case::Deadline => config
            .with_max_subgraph_connections_per_host(1)
            .with_subgraph_request_timeout(Duration::from_secs(1))
            .with_public_request_timeout(Duration::from_secs(5))
            .with_refusal_outcome(true),
    };
    let prepared = config
        .with_authentication_provider(Arc::new(TestAuthenticationProvider))
        .with_subgraph(
            StaticSubgraph::new("products", endpoint, sdl.endpoint())
                .with_protocol_url(protocol.endpoint())
                .with_schema_header("authorization", "Bearer schema-secret"),
        )
        .with_subgraph(
            StaticSubgraph::new("reviews", reviews_endpoint, other.endpoint())
                .with_protocol_url(other_protocol.endpoint())
                .with_schema_header("authorization", "Bearer schema-secret"),
        )
        .prepare()
        .await
        .unwrap();
    if matches!(case, Case::Outer | Case::Budgets) {
        budgets::exercise(case, prepared, listener, products, address).await;
        return;
    }
    if matches!(case, Case::Deadline) {
        exercise_deadline(prepared, listener, products, address).await;
        return;
    }
    if matches!(case, Case::Shutdown) {
        exercise_shutdown(prepared, listener, products).await;
        return;
    }
    if matches!(case, Case::SharedSlot) {
        exercise_single_slot(prepared, listener, products, address).await;
        return;
    }
    let client = prepared.continuation_client("products").unwrap();
    assert!(prepared.continuation_client("missing").is_err());
    let wrong = prepared.continuation_client("reviews").unwrap();
    let fixture = thread::spawn(move || {
        let receive = || read_http_request(products.accept().unwrap().0).unwrap();
        let first = receive();
        let nonce = respond(first, "p1", None, 7);
        let next = receive();
        assert_ne!(nonce, respond(next, "p2", Some(7), 7));
        // Both must arrive before either reply, even for identical queries.
        let a = receive();
        let b = receive();
        let answer = |r: HttpRequest| {
            let value: Value = serde_json::from_slice(&r.body).unwrap();
            let n = value["previous"][0].as_u64().unwrap() as u8;
            respond(r, "same", Some(n), n)
        };
        assert_ne!(answer(b), answer(a));
        respond(receive(), "changed", Some(7), 8);
        respond(receive(), "partial", None, 9);
        respond(receive(), "mixed", None, 9);
        respond(receive(), "wrong-shape", None, 9);
        for (details, rows, _) in nested_cases() {
            let request = receive();
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            let operation: Value =
                serde_json::from_str(body["operation"].as_str().unwrap()).unwrap();
            assert_eq!(operation["query"], NESTED);
            assert_eq!(operation["variables"]["details"], details);
            attest(request, json!({"data":{"item":{"rows":rows}}}), 9, false);
        }
        let ordinary = receive();
        assert!(!has_header(&ordinary.head, "content-type", MEDIA));
        let body: Value = serde_json::from_slice(&ordinary.body).unwrap();
        assert!(body.get("previous").is_none() && body.get("invocation").is_none());
        write_http_response(
            ordinary.stream,
            200,
            br#"{"data":{"product":{"id":"public"}}}"#,
        )
        .unwrap();
    });
    let outside = || {
        client.query(
            "product-admin",
            "test-subject",
            PAGE,
            "Page",
            json!({"id":"p1"}),
            None,
        )
    };
    assert!(outside().await.is_err());
    let run = async {
        let vars = |id| json!({"id":id});
        for (target, token, subject, query) in [
            (&client, "invalid", "test-subject", PAGE),
            (&client, "product-admin", "other", PAGE),
            (&client, "product-p1", "test-subject", PAGE),
            (&wrong, "product-admin", "test-subject", PAGE),
            (
                &client,
                "product-admin",
                "test-subject",
                "query Page($id: ID!) { product(id: $id) { custom } }",
            ),
            (
                &client,
                "product-admin",
                "test-subject",
                "query Page($id: ID!) { product(id: $id) { id reviews { body } } }",
            ),
            (
                &client,
                "product-admin",
                "test-subject",
                "mutation Page($id: ID!) { renameProduct(id: $id, name:\"x\") { id } }",
            ),
        ] {
            assert!(
                target
                    .query(token, subject, query, "Page", vars("p1"), None)
                    .await
                    .is_err()
            );
        }
        let page = |id, previous| {
            client.query(
                "product-admin",
                "test-subject",
                PAGE,
                "Page",
                vars(id),
                previous,
            )
        };
        let first = page("p1", None).await.unwrap();
        assert_eq!(first.response(), &json!({"data":{"product":{"id":"p1"}}}));
        assert_eq!(first.revision(), &[7; 32]);
        let second = page("p2", Some(*first.revision())).await.unwrap();
        assert_eq!(second.revision(), first.revision());
        let (a, b) = futures::join!(page("same", Some([11; 32])), page("same", Some([22; 32])));
        assert_eq!(a.unwrap().revision(), &[11; 32]);
        assert_eq!(b.unwrap().revision(), &[22; 32]);
        for (id, previous) in [
            ("changed", Some([7; 32])),
            ("partial", None),
            ("mixed", None),
            ("wrong-shape", None),
        ] {
            let failure = page(id, previous)
                .await
                .err()
                .unwrap_or_else(|| panic!("accepted {id}"));
            assert_eq!(failure.to_string(), "private query failed");
        }
        for (details, rows, valid) in nested_cases() {
            let result = client
                .query(
                    "product-admin",
                    "test-subject",
                    NESTED,
                    "Page",
                    json!({"id":"nested","details":details}),
                    None,
                )
                .await;
            assert_eq!(result.is_ok(), valid, "details={details} rows={rows}");
            if let Ok(page) = result {
                assert_eq!(page.response(), &json!({"data":{"item":{"rows":rows}}}));
                assert_eq!(page.revision(), &[9; 32]);
            }
        }
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let injection = http.post(format!("http://{address}/graphql")).bearer_auth("product-admin")
            .header("content-type", MEDIA)
            .body(json!({"query":PAGE,"variables":vars("public"),"previous":[3],"invocation":"forged"}).to_string())
            .send().await.unwrap();
        assert_eq!(injection.status(), 415);
        let public = http
            .post(format!("http://{address}/graphql")).bearer_auth("product-admin")
            .header("x-continuation","forged")
            .header("content-type","application/json").body(json!({"query":PAGE,"variables":vars("public"),"extensions":{"previous":[3],"invocation":"forged"}}).to_string())
            .send().await.unwrap().bytes().await.unwrap();
        let public: Value = serde_json::from_slice(&public).unwrap();
        assert_eq!(public, json!({"data":{"product":{"id":"public"}}}));
        assert_eq!(reviews.opens(), 0);
        fixture.join().unwrap();
    };
    prepared
        .run_until_shutdown_with_listener(
            async {
                hive_router::tokio::time::timeout(TEST_TIMEOUT, run)
                    .await
                    .unwrap()
            },
            listener,
        )
        .await
        .unwrap();
    assert!(outside().await.is_err());
}

async fn ordinary_query(http: &reqwest::Client, address: SocketAddr, id: &str) -> Value {
    public_query(http, address, PAGE, id).await
}

async fn public_query(
    http: &reqwest::Client,
    address: SocketAddr,
    document: &str,
    id: &str,
) -> Value {
    let bytes = http
        .post(format!("http://{address}/graphql"))
        .bearer_auth("product-admin")
        .header("content-type", "application/json")
        .body(json!({"query":document,"variables":{"id":id}}).to_string())
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

async fn exercise_deadline(
    prepared: graphql_orm_router::PreparedRouter,
    listener: TcpListener,
    products: TcpListener,
    address: SocketAddr,
) {
    // Register this origin but use only ordinary HTTP requests.
    let handle = prepared.handle();
    let _client = prepared.continuation_client("products").unwrap();
    let (arrived, ready) = futures::channel::oneshot::channel();
    let fixture = thread::spawn(move || {
        let receive = || read_http_request(products.accept().unwrap().0).unwrap();
        let first = receive();
        arrived.send(()).unwrap();
        thread::sleep(Duration::from_millis(700));
        write_http_response(first.stream, 200, br#"{"data":{"product":{"id":"first"}}}"#).unwrap();

        // Headers and the first byte arrive within the budget. Each delay
        // fits alone, but the body cannot finish within the original second.
        let mut second = receive();
        let body = br#"{"data":{"product":{"id":"second"}}}"#;
        write!(
            second.stream,
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        ).unwrap();
        second.stream.write_all(&body[..1]).unwrap();
        thread::sleep(Duration::from_millis(700));
        let _ = second.stream.write_all(&body[1..]);
        write_http_response(
            receive().stream,
            200,
            br#"{"data":{"product":{"id":"next"}}}"#,
        )
        .unwrap();
    });
    let run = async {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let query = |id| ordinary_query(&http, address, id);
        let (first, second) = futures::join!(query("first"), async {
            ready.await.unwrap();
            query("second").await
        });
        assert_eq!(first["data"]["product"]["id"], "first");
        assert_eq!(
            second["errors"][0]["extensions"]["code"], "SUBGRAPH_REQUEST_TIMEOUT",
            "{second}"
        );
        assert_not_refused_by_router("subgraph timeout", &second, None);
        assert_eq!(query("next").await["data"]["product"]["id"], "next");
        assert_eq!(handle.metrics().subgraph_requests_total(), 3);
        fixture.join().unwrap();
    };
    prepared
        .run_until_shutdown_with_listener(
            async {
                hive_router::tokio::time::timeout(TEST_TIMEOUT, run)
                    .await
                    .unwrap()
            },
            listener,
        )
        .await
        .unwrap();
}

async fn exercise_shutdown(
    prepared: graphql_orm_router::PreparedRouter,
    listener: TcpListener,
    products: TcpListener,
) {
    let client = prepared.continuation_client("products").unwrap();
    let (serving, started) = futures::channel::oneshot::channel();
    let (arrived, ready) = futures::channel::oneshot::channel();
    let (release, released) = std::sync::mpsc::channel();
    let fixture = thread::spawn(move || {
        let request = read_http_request(products.accept().unwrap().0).unwrap();
        arrived.send(()).unwrap();
        released.recv_timeout(TEST_TIMEOUT).unwrap();
        respond(request, "held", None, 1);
        // The refused query never got here.
        products.set_nonblocking(true).unwrap();
        assert!(products.accept().is_err());
    });
    let query = |id: &str| {
        client.query(
            "product-admin",
            "test-subject",
            PAGE,
            "Page",
            json!({"id": id}),
            None,
        )
    };
    let stopped = std::cell::Cell::new(false);
    let server = async {
        let accepted = async {
            serving.send(()).unwrap();
            ready.await.unwrap();
        };
        prepared
            .run_until_shutdown_with_listener(accepted, listener)
            .await
            .unwrap();
        stopped.set(true);
    };
    let late = async {
        hive_router::tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!stopped.get(), "the router left an accepted query behind");
        assert!(query("late").await.is_err());
        release.send(()).unwrap();
    };
    let (held, (), ()) = hive_router::tokio::time::timeout(TEST_TIMEOUT, async {
        futures::join!(
            async {
                started.await.unwrap();
                query("held").await
            },
            server,
            late
        )
    })
    .await
    .unwrap();
    assert!(held.is_ok());
    fixture.join().unwrap();
}

async fn exercise_single_slot(
    prepared: graphql_orm_router::PreparedRouter,
    listener: TcpListener,
    products: TcpListener,
    address: SocketAddr,
) {
    let handle = prepared.handle();
    let client = prepared.continuation_client("products").unwrap();
    let second = prepared.continuation_client("products").unwrap();
    let (arrived, ready) = futures::channel::oneshot::channel();
    let (public_arrived, public_ready) = futures::channel::oneshot::channel();
    let (cancel, accepted) = futures::channel::oneshot::channel();
    let (disconnect, ordinary_accepted) = futures::channel::oneshot::channel();
    let fixture = thread::spawn(move || {
        let receive = || read_http_request(products.accept().unwrap().0).unwrap();
        let assert_held = || {
            thread::sleep(Duration::from_millis(250));
            products.set_nonblocking(true).unwrap();
            let early = products.accept().is_ok();
            products.set_nonblocking(false).unwrap();
            assert!(!early, "another request arrived before the held reply");
        };
        let first = receive();
        arrived.send(()).unwrap();
        assert_held();
        respond(first, "first", None, 1);
        let mut public_arrived = Some(public_arrived);
        for _ in 0..2 {
            let request = receive();
            if has_header(&request.head, "content-type", MEDIA) {
                respond(request, "second", None, 2);
            } else {
                public_arrived.take().unwrap().send(()).unwrap();
                assert_held();
                write_http_response(
                    request.stream,
                    200,
                    br#"{"data":{"product":{"id":"public"}}}"#,
                )
                .unwrap();
            }
        }
        respond(receive(), "after-public", None, 4);
        // Keep the socket open. Only dropping the first query can free
        // the slot for a replacement before the transport timeout.
        let _unanswered = receive();
        cancel.send(()).unwrap();
        respond(receive(), "replacement", None, 3);
        let _ordinary_unanswered = receive();
        disconnect.send(()).unwrap();
        respond(receive(), "after-disconnect", None, 5);
    });
    let run = async {
        let first = client.query(
            "product-admin",
            "test-subject",
            PAGE,
            "Page",
            json!({"id":"first"}),
            None,
        );
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let waiting = async {
            ready.await.unwrap();
            let next = second.query(
                "product-admin",
                "test-subject",
                PAGE,
                "Page",
                json!({"id":"second"}),
                None,
            );
            futures::join!(next, ordinary_query(&http, address, "public"))
        };
        let after_public = async {
            public_ready.await.unwrap();
            client
                .query(
                    "product-admin",
                    "test-subject",
                    PAGE,
                    "Page",
                    json!({"id":"after-public"}),
                    None,
                )
                .await
        };
        let (first, (next, ordinary), after_public) = futures::join!(first, waiting, after_public);
        assert_eq!(after_public.unwrap().revision(), &[4; 32]);
        let pending = client.query(
            "product-admin",
            "test-subject",
            PAGE,
            "Page",
            json!({"id":"cancel"}),
            None,
        );
        match futures::future::select(Box::pin(pending), accepted).await {
            futures::future::Either::Right((Ok(()), pending)) => {
                // Disconnect a queued ordinary caller. It must never reach the
                // upstream when the active private request is then dropped.
                let before = handle.metrics().subgraph_requests_total();
                let queued = ordinary_query(&http, address, "queued");
                let counted = async {
                    while handle.metrics().subgraph_requests_total() == before {
                        hive_router::tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                };
                match futures::future::select(Box::pin(queued), Box::pin(counted)).await {
                    futures::future::Either::Right(((), queued)) => drop(queued),
                    _ => panic!("queued query completed while the slot was held"),
                }
                hive_router::tokio::time::sleep(Duration::from_millis(100)).await;
                drop(pending);
            }
            _ => panic!("private query completed without a reply"),
        }
        let replacement = second
            .query(
                "product-admin",
                "test-subject",
                PAGE,
                "Page",
                json!({"id":"replacement"}),
                None,
            )
            .await
            .unwrap();
        assert_eq!(replacement.revision(), &[3; 32]);

        // A disconnect during an ordinary fetch must also free the slot
        // while the upstream is still holding the connection open.
        let active = ordinary_query(&http, address, "active");
        match futures::future::select(Box::pin(active), ordinary_accepted).await {
            futures::future::Either::Right((Ok(()), active)) => drop(active),
            _ => panic!("ordinary query completed without a reply"),
        }
        let after = client
            .query(
                "product-admin",
                "test-subject",
                PAGE,
                "Page",
                json!({"id":"after-disconnect"}),
                None,
            )
            .await
            .unwrap();
        assert_eq!(after.revision(), &[5; 32]);
        fixture.join().unwrap();
        assert_eq!(first.unwrap().revision(), &[1; 32]);
        assert_eq!(next.unwrap().revision(), &[2; 32]);
        assert_eq!(ordinary, json!({"data":{"product":{"id":"public"}}}));
    };
    prepared
        .run_until_shutdown_with_listener(
            async {
                hive_router::tokio::time::timeout(TEST_TIMEOUT, run)
                    .await
                    .unwrap()
            },
            listener,
        )
        .await
        .unwrap();
}

fn respond(request: HttpRequest, id: &str, previous: Option<u8>, revision: u8) -> Value {
    assert!(has_header(
        &request.head,
        "authorization",
        "Bearer product-admin"
    ));
    assert!(has_header(&request.head, "content-type", MEDIA));
    let body: Value = serde_json::from_slice(&request.body).unwrap();
    assert_eq!(body["subject"], "test-subject");
    assert_eq!(body["subgraph"], "products");
    assert_eq!(body["previous"], json!(previous.map(|n| [n; 32])));
    let operation: Value = serde_json::from_str(body["operation"].as_str().unwrap()).unwrap();
    assert_eq!(
        operation,
        json!({"query":PAGE,"operationName":"Page","variables":{"id":id}})
    );
    let delegated: Value = serde_json::from_str(body["delegated"].as_str().unwrap()).unwrap();
    assert_eq!(delegated["variables"]["id"], id);
    let mut page = json!({"data":{"product":{"id":id}}});
    if id == "wrong-shape" {
        page["data"]["product"] = json!(true);
    }
    if id == "partial" {
        page["errors"] = json!([{"message":"private upstream failure"}]);
    }
    attest(request, page, revision, id == "mixed");
    body["invocation"].clone()
}

fn attest(mut request: HttpRequest, page: Value, revision: u8, corrupt: bool) {
    let response = page.to_string();
    let revision = [revision; 32];
    let mut evidence: [u8; 32] = Sha256::new()
        .chain_update(&request.body)
        .chain_update(revision)
        .chain_update(response.as_bytes())
        .finalize()
        .into();
    if corrupt {
        evidence[0] ^= 1;
    }
    let result = json!({"evidence":evidence,"revision":revision,"response":response}).to_string();
    write!(request.stream,"HTTP/1.1 200 OK\r\nContent-Type: {MEDIA}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{result}",result.len()).unwrap();
}
