//! Short, scaled waits on test-owned listeners. Check results and dispatch
//! counts rather than trying to measure the scheduler's timing.
use super::*;

pub(super) const CONFIG: &str = "WIRE_DEADLINES";
const READ: &str = r#"query Read { product(id: "p1") { name } }"#;
const WRITE: &str = r#"mutation Write { renameProduct(id: "p1", name: "new") { name } }"#;
const JOIN: &str = r#"query Joined { product(id: "p1") { reviews { body } } }"#;
const MULTI: &str =
    r#"query Read { product(id: "p1") { name } } query Other { product(id: "p1") { name } }"#;
const PARTIAL: &str =
    r#"mutation Partial { renameProduct(id: "p1", name: "new") { reviews { body } } }"#;
const WRONG: &str = r#"query Wrong { product(id: "p1") { name } }"#;

fn hash(text: &str) -> String {
    format!("{:x}", sha2::Sha256::digest(text.as_bytes()))
}

fn config() -> Value {
    let rule = |text: &str, name: &str, subgraphs: &[&str]| {
        json!({
            "documentSha256": hash(text), "operationName":name, "subgraphs":subgraphs,
            "publicRequestTimeoutMs": 2200, "subgraphRequestTimeoutMs": 1700,
            "returnTransportMs": 200
        })
    };
    json!({
        "subgraphs": [], "refusalOutcome": true,
        "publicRequestTimeoutMs": 900, "subgraphRequestTimeoutMs": 750,
        "operationDeadlines": [
            rule(READ, "Read", &["products"]),
            rule(WRITE, "Write", &["products"]),
            rule(MULTI, "Read", &["products"]),
            rule(PARTIAL, "Partial", &["products"]),
            rule(WRONG, "Wrong", &["reviews"]),
            rule(JOIN, "Joined", &["products", "reviews"])
        ]
    })
}

fn fixture(test: impl FnOnce(&TestRouter, &LoopbackSubgraph, &LoopbackSubgraph)) {
    let products = LoopbackSubgraph::start(SubgraphKind::Products);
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
    let temp = TemporaryConfig::new();
    let manifest = temp.directory.join("operations.json");
    fs::write(&manifest, json!({ (hash(READ)): READ }).to_string()).unwrap();
    let mut config = config();
    config["persistedDocuments"] = json!({"path": manifest,"strict":false});
    let mut router = TestRouter::spawn_authenticated_mode_with_env(
        "auth",
        products.endpoint(),
        reviews.endpoint(),
        products_sdl.endpoint(),
        reviews_sdl.endpoint(),
        products_protocol.endpoint(),
        reviews_protocol.endpoint(),
        &[(CONFIG, &config.to_string())],
    );
    router.wait_until_ready();
    test(&router, &products, &reviews);
}

fn send(router: &TestRouter, body: Value) -> Value {
    router
        .graphql_response_at(
            "/api/graphql",
            body,
            &[("authorization", "Bearer product-p1")],
        )
        .1
}

fn timeout(value: Value, code: &str) {
    assert_eq!(value["errors"][0]["extensions"]["code"], code, "{value}");
    assert!(
        value["errors"][0]["extensions"].get("outcome").is_none(),
        "{value}"
    );
}

#[test]
fn scoped_query_exceeds_ordinary_fetch_limit() {
    fixture(|router, products, _| {
        products.delay_ms.store(1100, Ordering::Release);
        let (_, denied) = router.graphql_response_at("/api/graphql", json!({"query":READ}), &[]);
        assert_eq!(
            denied["errors"][0]["extensions"]["outcome"], "refused",
            "{denied}"
        );
        assert_eq!(products.opens(), 0);
        for request in [
            json!({"query":READ}),
            json!({"documentId":hash(READ)}),
            json!({"query":MULTI,"operationName":"Read"}),
        ] {
            let result = send(router, request);
            assert_eq!(result["data"]["product"]["name"], "desk", "{result}");
        }
    });
}

#[test]
fn scoped_mutation_exceeds_both_limits_and_expiry_never_retries_or_marks_refused() {
    fixture(|router, products, _| {
        products.delay_ms.store(1250, Ordering::Release);
        let result = send(router, json!({"query":WRITE,"operationName":"Write"}));
        assert_eq!(
            result["data"]["renameProduct"]["name"], "renamed",
            "{result}"
        );
        products.delay_ms.store(1900, Ordering::Release);
        timeout(
            send(router, json!({"query":WRITE})),
            "SUBGRAPH_REQUEST_TIMEOUT",
        );
        assert_eq!(products.opens(), 2);
    });
}

#[test]
fn ordinary_and_near_matches_keep_fetch_deadline() {
    fixture(|router, products, _| {
        products.delay_ms.store(1100, Ordering::Release);
        for body in [
            json!({"query": "{ product(id:\"p1\") { name } }"}),
            json!({"query":format!("{READ} "), "operationName":"Read","extensions":{"persistedQuery":{"version":1,"sha256Hash":hash(READ)}}}),
            json!({"query":MULTI, "operationName":"Other"}),
            json!({"query":WRONG}),
        ] {
            timeout(send(router, body), "SUBGRAPH_REQUEST_TIMEOUT");
        }
        assert_eq!(products.opens(), 4);
    });
}

#[test]
fn unlisted_join_keeps_ordinary_mutation_deadline_and_unknown_outcome() {
    fixture(|router, products, reviews| {
        for graph in [products, reviews] {
            graph.delay_ms.store(560, Ordering::Release);
        }
        timeout(send(router, json!({"query":PARTIAL})), "GATEWAY_TIMEOUT");
        assert_eq!(products.opens(), 1);
        assert_eq!(reviews.opens(), 1);
    });
}

#[test]
fn sequential_fetches_share_one_outer_deadline() {
    fixture(|router, products, reviews| {
        for graph in [products, reviews] {
            graph.delay_ms.store(560, Ordering::Release);
        }
        let (status, result) = router.graphql_response_at(
            "/api/graphql",
            json!({"query":format!("{JOIN} ")}),
            &[("authorization", "Bearer product-p1")],
        );
        assert_eq!(status, 504);
        timeout(result, "GATEWAY_TIMEOUT");
        for graph in [products, reviews] {
            graph.delay_ms.store(1300, Ordering::Release);
        }
        timeout(
            send(router, json!({"query":JOIN})),
            "SUBGRAPH_REQUEST_TIMEOUT",
        );
        assert_eq!(reviews.opens(), 2);
    });
}
