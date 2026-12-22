//! Hold real upstream sockets open and use admission events and ordinary
//! timeouts as barriers. Every dispatch must arrive in the expected order.
use super::*;
use futures::future::{Either, select};
use graphql_orm_router::{OperationDeadline, PreparedRouter};
use hive_router::tokio::{net, task, time::timeout};

const WRITE: &str = r#"mutation Write($id: ID!) { renameProduct(id: $id, name: "new") { id } }"#;
const JOIN: &str = "query Join($id: ID!) { product(id: $id) { reviews { body } } }";

/// Far above the ordinary outer limit of `Case::Outer` and far below the limits
/// of its rule.
const OUTER_WINDOW: Duration = Duration::from_secs(10);

pub(super) fn configure(config: RouterConfig, case: &Case) -> RouterConfig {
    let config = config
        .with_max_subgraph_connections_per_host(1)
        .with_refusal_outcome(true);
    let hash = |text: &str| format!("{:x}", Sha256::digest(text));
    if matches!(case, Case::Outer) {
        // Only the ordinary outer timer can expire during the observation
        // window.
        return config
            .with_public_request_timeout(Duration::from_secs(3))
            .with_subgraph_request_timeout(Duration::from_secs(20))
            .with_operation_deadline(OperationDeadline::new(
                hash(PAGE),
                "Page",
                ["products"],
                30_000,
                25_000,
                500,
            ));
    }
    config
        .with_public_request_timeout(Duration::from_millis(1800))
        .with_subgraph_request_timeout(Duration::from_secs(1))
        .with_operation_deadline(OperationDeadline::new(
            hash(PAGE),
            "Page",
            ["products"],
            6000,
            2600,
            500,
        ))
        .with_operation_deadline(OperationDeadline::new(
            hash(WRITE),
            "Write",
            ["products"],
            4000,
            1300,
            500,
        ))
        .with_operation_deadline(OperationDeadline::new(
            hash(JOIN),
            "Join",
            ["products", "reviews"],
            4000,
            2600,
            1400,
        ))
}

struct Origin(net::TcpListener);

impl Origin {
    async fn receive(&self) -> HttpRequest {
        self.arrival().await.unwrap()
    }

    /// The next connection's request, or an error if it ends before that.
    async fn arrival(&self) -> io::Result<HttpRequest> {
        let stream = self.0.accept().await.unwrap().0.into_std().unwrap();
        stream.set_nonblocking(false).unwrap();
        task::spawn_blocking(move || read_http_request(stream))
            .await
            .unwrap()
    }

    async fn public(&self, id: &str) -> HttpRequest {
        let request = self.receive().await;
        assert!(!has_header(&request.head, "content-type", MEDIA));
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["variables"]["id"], id, "{body}");
        assert!(body.get("previous").is_none() && body.get("invocation").is_none());
        request
    }
}

fn reply(request: HttpRequest, id: &str) {
    let body = json!({"data":{"product":{"id":id,"__typename":"Product"}}});
    write_http_response(request.stream, 200, body.to_string().as_bytes()).unwrap();
}

fn timed_out(result: Value, code: &str) {
    assert_eq!(result["errors"][0]["extensions"]["code"], code, "{result}");
    assert_not_refused_by_router("origin deadline", &result, None);
}

pub(super) async fn exercise(
    case: Case,
    prepared: PreparedRouter,
    listener: TcpListener,
    products: TcpListener,
    address: SocketAddr,
) {
    let limit = match case {
        Case::Outer => OUTER_WINDOW * 4,
        _ => TEST_TIMEOUT,
    };
    let client = prepared.continuation_client("products").unwrap();
    let handle = prepared.handle();
    products.set_nonblocking(true).unwrap();
    let origin = Origin(net::TcpListener::from_std(products).unwrap());
    let run = async {
        let http = reqwest::Client::builder().no_proxy().build().unwrap();
        let approved = |id| ordinary_query(&http, address, id);
        let near_miss = format!("{PAGE} ");
        let ordinary = |id| public_query(&http, address, &near_miss, id);
        let private = |id| {
            client.query(
                "product-admin",
                "test-subject",
                PAGE,
                "Page",
                json!({"id":id}),
                Some([7; 32]),
            )
        };
        let count = || handle.metrics().subgraph_requests_total();

        if matches!(case, Case::Outer) {
            let (result, ()) = futures::join!(approved("held"), async {
                let held = origin.public("held").await;
                // Same approved document on the embedded path, plus a public
                // near miss. Neither may inherit the extended outer clock.
                let (page, public) = futures::join!(
                    timeout(OUTER_WINDOW, private("waiting")),
                    ordinary("waiting-public")
                );
                timed_out(public, "GATEWAY_TIMEOUT");
                assert!(
                    page.expect("private waiter outlived the ordinary public deadline")
                        .is_err()
                );
                assert_eq!(count(), 3);
                reply(held, "held");
            });
            assert_eq!(result, json!({"data":{"product":{"id":"held"}}}));

            // Expiry must also drop an active private exchange. On a busy
            // machine the deadline can pass before the origin has read the
            // request. That exchange shows nothing, so start another.
            let stalled = loop {
                let before = count();
                let page = Box::pin(timeout(OUTER_WINDOW, private("active")));
                let (page, request) = match select(page, Box::pin(origin.arrival())).await {
                    Either::Left((page, arrival)) => {
                        (page, timeout(Duration::from_secs(1), arrival).await.ok())
                    }
                    Either::Right((request, page)) => (page.await, Some(request)),
                };
                assert!(
                    page.expect("private exchange inherited the public extension")
                        .is_err()
                );
                if let Some(Ok(request)) = request {
                    assert_eq!(count(), before + 1);
                    break request;
                }
            };
            assert!(has_header(&stalled.head, "content-type", MEDIA));
            let body: Value = serde_json::from_slice(&stalled.body).unwrap();
            let operation: Value =
                serde_json::from_str(body["operation"].as_str().unwrap()).unwrap();
            assert_eq!(operation["variables"]["id"], "active");
            let before = count();
            let (public, ()) = futures::join!(approved("after"), async {
                reply(origin.public("after").await, "after");
            });
            assert_eq!(public, json!({"data":{"product":{"id":"after"}}}));
            assert_eq!(count(), before + 1);
        } else {
            // Both scoped operations spend at least one second queued.
            // Page has 2600 ms per fetch and ample overall time. Join has
            // 2600 ms across both fetches after reserving return transport.
            for (document, id) in [(PAGE, "single"), (JOIN, "serial")] {
                let before = count();
                let (held, ()) = futures::join!(approved("held"), async {
                    let holder = origin.public("held").await;
                    let queued = Box::pin(public_query(&http, address, document, id));
                    let barrier = async {
                        while count() < before + 2 {
                            task::yield_now().await;
                        }
                        // The shorter approved mutation also expires in the
                        // queue. It must never reach the wire or be retried.
                        let (public, page, write) = futures::join!(
                            ordinary("ordinary"),
                            private("private"),
                            public_query(&http, address, WRITE, "write")
                        );
                        timed_out(public, "SUBGRAPH_REQUEST_SLOT_TIMEOUT");
                        timed_out(write, "SUBGRAPH_REQUEST_TIMEOUT");
                        assert!(page.is_err());
                    };
                    let Either::Right(((), queued)) = select(queued, Box::pin(barrier)).await
                    else {
                        panic!("approved waiter lost its extension");
                    };
                    reply(holder, "held");
                    let dispatch = async {
                        let request = origin.public(id).await;
                        if document == JOIN {
                            reply(request, id);
                            let reviews = origin.receive().await;
                            assert!(reviews.head.starts_with("POST /reviews "));
                            reviews
                        } else {
                            request
                        }
                    };
                    // At most 1600 ms remain. A restarted 2600 ms budget
                    // cannot produce the expected timeout in this window.
                    let (result, _unanswered) = timeout(Duration::from_millis(2100), async {
                        futures::join!(queued, dispatch)
                    })
                    .await
                    .expect("shared admission time was refunded");
                    timed_out(result, "SUBGRAPH_REQUEST_TIMEOUT");
                });
                assert_eq!(held["data"]["product"]["id"], "held", "{held}");
                assert_eq!(count() - before, if document == JOIN { 6 } else { 5 });
            }

            // Drop a scoped caller while the fixture still owns its socket.
            let Either::Right((_open, active)) = select(
                Box::pin(approved("cancel")),
                Box::pin(origin.public("cancel")),
            )
            .await
            else {
                panic!("scoped fetch completed without a reply");
            };
            drop(active);
            let (page, _) = futures::join!(private("recovered"), async {
                respond(origin.receive().await, "recovered", Some(7), 7)
            });
            assert_eq!(page.unwrap().revision(), &[7; 32]);
            assert_eq!(count(), 13);
        }
        let listener = origin.0.into_std().unwrap();
        assert_eq!(
            listener.accept().unwrap_err().kind(),
            io::ErrorKind::WouldBlock
        );
    };
    prepared
        .run_until_shutdown_with_listener(async { timeout(limit, run).await.unwrap() }, listener)
        .await
        .unwrap();
}
