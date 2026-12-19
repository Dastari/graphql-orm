//! The private client must run through the same authentication and plan as HTTP.
use super::*;
use sha2::Sha256;

const PAGE: &str = "query Page($id: ID!) { product(id: $id) { id } }";
const MEDIA: &str = "application/vnd.graphql-orm.continuation.v1+json";

#[test]
fn private_pages_are_bound_to_one_authenticated_fetch() {
    // Isolate process-global telemetry and the Ntex system from the other fixtures.
    if env::var_os("ROUTER_CONTINUATION_CHILD").is_none() {
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "continuation::private_pages_are_bound_to_one_authenticated_fetch",
                "--nocapture",
            ])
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
        .block_on(exercise());
}

async fn exercise() {
    let products = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let endpoint = format!("http://{}/graphql", products.local_addr().unwrap());
    let reviews = LoopbackSubgraph::start(SubgraphKind::Reviews);
    let sdl = LoopbackSdl::start(PRODUCTS_V1);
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
    let other_protocol = LoopbackProtocol::start(protocol_descriptor(
        "reviews",
        reviews.endpoint(),
        other.endpoint(),
        vec![],
    ));
    let listener = preparation_listener();
    let address = listener.local_addr().unwrap();
    let prepared = RouterConfig::new(address)
        .with_authentication_provider(Arc::new(TestAuthenticationProvider))
        .with_subgraph(
            StaticSubgraph::new("products", endpoint, sdl.endpoint())
                .with_protocol_url(protocol.endpoint())
                .with_schema_header("authorization", "Bearer schema-secret"),
        )
        .with_subgraph(
            StaticSubgraph::new("reviews", reviews.endpoint(), other.endpoint())
                .with_protocol_url(other_protocol.endpoint())
                .with_schema_header("authorization", "Bearer schema-secret"),
        )
        .prepare()
        .await
        .unwrap();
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
        ] {
            let failure = page(id, previous).await.err().unwrap();
            assert_eq!(failure.to_string(), "private query failed");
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

fn respond(mut request: HttpRequest, id: &str, previous: Option<u8>, revision: u8) -> Value {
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
    if id == "partial" {
        page["errors"] = json!([{"message":"private upstream failure"}]);
    }
    let response = page.to_string();
    let revision = [revision; 32];
    let mut evidence: [u8; 32] = Sha256::new()
        .chain_update(&request.body)
        .chain_update(revision)
        .chain_update(response.as_bytes())
        .finalize()
        .into();
    if id == "mixed" {
        evidence[0] ^= 1;
    }
    let result = json!({"evidence":evidence,"revision":revision,"response":response}).to_string();
    write!(request.stream,"HTTP/1.1 200 OK\r\nContent-Type: {MEDIA}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{result}",result.len()).unwrap();
    body["invocation"].clone()
}
