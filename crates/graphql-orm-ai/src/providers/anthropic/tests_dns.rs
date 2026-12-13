use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::TryStreamExt;
use serde_json::json;
use tokio::net::TcpListener;

use super::tests_support::{LoopbackPolicy, TestSecrets, context, initial_request, mock_server};
use super::{AnthropicProvider, AnthropicProviderConfig};
use crate::{
    AiProvider, AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput,
    ProviderError, ProviderEvent, SecretRef,
};

#[tokio::test]
async fn dns_resolver_pins_and_refuses_anthropic_outbound_connections() {
    struct PlaintextAnthropicPolicy(String);

    impl AiProviderEndpointPolicy for PlaintextAnthropicPolicy {
        fn authorize_endpoint(&self, kind: AiProviderKindInput, normalized_url: &str) -> bool {
            kind == AiProviderKindInput::Anthropic && normalized_url == self.0
        }

        fn authorize_plaintext_endpoint(
            &self,
            kind: AiProviderKindInput,
            normalized_url: &str,
        ) -> bool {
            kind == AiProviderKindInput::Anthropic && normalized_url == self.0
        }
    }

    struct TestDnsResolver {
        calls: tokio::sync::Mutex<Vec<String>>,
        target: Option<std::net::SocketAddr>,
    }

    #[async_trait]
    impl AiProviderDnsResolver for TestDnsResolver {
        async fn resolve_host(
            &self,
            host: &str,
        ) -> Result<Vec<std::net::SocketAddr>, ProviderError> {
            self.calls.lock().await.push(host.to_owned());
            self.target
                .map(|addr| vec![addr])
                .ok_or(ProviderError::EgressDenied)
        }
    }

    let sse_body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-dns\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"usage\":{\"input_tokens\":4,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"pinned\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    )
    .to_owned();
    let (loopback_endpoint, _rx, server) =
        mock_server("200 OK", "text/event-stream", sse_body).await;
    let parsed = url::Url::parse(&loopback_endpoint).expect("loopback url parses");
    let port = parsed.port().expect("port");
    let target_addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));

    let hostname_endpoint = format!("http://anthropic-gateway.invalid:{port}/v1/messages");
    let reference = SecretRef::parse("anthropic/dns-test").expect("reference should parse");
    let allow_resolver = Arc::new(TestDnsResolver {
        calls: tokio::sync::Mutex::new(Vec::new()),
        target: Some(target_addr),
    });
    let provider = AnthropicProvider::with_endpoint(
        AnthropicProviderConfig::new(reference.clone()),
        Arc::new(PlaintextAnthropicPolicy(hostname_endpoint.clone())),
        Arc::new(TestSecrets(
            reference.clone(),
            "synthetic-anthropic-key".to_owned(),
        )),
        &hostname_endpoint,
    )
    .expect("provider should build")
    .with_dns_resolver(Arc::clone(&allow_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");

    let request = initial_request();
    let events = provider
        .stream(
            request.clone().into(),
            context(&request, &hostname_endpoint),
        )
        .await
        .expect("pinned Anthropic stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("pinned Anthropic stream should normalize");
    server.await.expect("server completes");
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderEvent::TextDelta { text } if text == "pinned"
    )));
    assert_eq!(
        *allow_resolver.calls.lock().await,
        vec!["anthropic-gateway.invalid"]
    );

    // Refused host and refused IP literal both fail with EgressDenied without connecting.
    let blocked_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("blocked listener binds");
    let blocked_addr = blocked_listener.local_addr().expect("blocked addr");
    let blocked_endpoint = format!("http://{blocked_addr}/v1/messages");
    let deny_resolver = Arc::new(TestDnsResolver {
        calls: tokio::sync::Mutex::new(Vec::new()),
        target: None,
    });
    let denied_provider = AnthropicProvider::with_endpoint(
        AnthropicProviderConfig::new(reference.clone()),
        Arc::new(LoopbackPolicy(blocked_endpoint.clone())),
        Arc::new(TestSecrets(reference, "synthetic-anthropic-key".to_owned())),
        &blocked_endpoint,
    )
    .expect("provider should build")
    .with_dns_resolver(Arc::clone(&deny_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");
    assert!(matches!(
        denied_provider
            .stream(request.clone().into(), context(&request, &blocked_endpoint))
            .await,
        Err(ProviderError::EgressDenied)
    ));
    assert_eq!(*deny_resolver.calls.lock().await, vec!["127.0.0.1"]);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), blocked_listener.accept())
            .await
            .is_err(),
        "refused Anthropic address must not connect"
    );
}

#[tokio::test]
async fn literal_endpoint_resolver_is_bounded_by_connect_timeout_and_runs_before_freshness_check() {
    struct DelayedLiteralResolver {
        delay: Duration,
        target: std::net::SocketAddr,
    }

    #[async_trait]
    impl AiProviderDnsResolver for DelayedLiteralResolver {
        async fn resolve_host(
            &self,
            _host: &str,
        ) -> Result<Vec<std::net::SocketAddr>, ProviderError> {
            tokio::time::sleep(self.delay).await;
            Ok(vec![self.target])
        }
    }

    let sse_body = concat!(
        "event: message_start\n",
        "data: {\"type\":\"message_start\",\"message\":{\"id\":\"msg-lit\",\"role\":\"assistant\",\"model\":\"test-model\",\"content\":[],\"usage\":{\"input_tokens\":4,\"output_tokens\":1}}}\n\n",
        "event: content_block_start\n",
        "data: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
        "event: content_block_delta\n",
        "data: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ok\"}}\n\n",
        "event: content_block_stop\n",
        "data: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: message_delta\n",
        "data: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\",\"stop_sequence\":null},\"usage\":{\"output_tokens\":2}}\n\n",
        "event: message_stop\n",
        "data: {\"type\":\"message_stop\"}\n\n"
    )
    .to_owned();

    // (a) Slow resolver on an IP-literal endpoint must fail within the
    // connect timeout instead of waiting past config.timeout.
    let (slow_endpoint, _rx, slow_server) =
        mock_server("200 OK", "text/event-stream", sse_body.clone()).await;
    let slow_port = url::Url::parse(&slow_endpoint)
        .expect("url parses")
        .port()
        .expect("port");
    let reference = SecretRef::parse("anthropic/literal-m1").expect("reference parses");
    let mut slow_config = AnthropicProviderConfig::new(reference.clone());
    slow_config.timeout = Duration::from_millis(250);
    let slow_provider = AnthropicProvider::with_endpoint(
        slow_config,
        Arc::new(LoopbackPolicy(slow_endpoint.clone())),
        Arc::new(TestSecrets(
            reference.clone(),
            "synthetic-anthropic-key".to_owned(),
        )),
        &slow_endpoint,
    )
    .expect("provider builds")
    .with_dns_resolver(Arc::new(DelayedLiteralResolver {
        delay: Duration::from_secs(15),
        target: std::net::SocketAddr::from(([127, 0, 0, 1], slow_port)),
    }))
    .expect("resolver attaches");

    let req = initial_request();
    let started = std::time::Instant::now();
    let timed_out = slow_provider
        .stream(req.clone().into(), context(&req, &slow_endpoint))
        .await;
    let elapsed = started.elapsed();
    slow_server.abort();
    assert!(
        matches!(timed_out, Err(ProviderError::Unavailable)),
        "slow literal resolver must fail with Unavailable"
    );
    assert!(
        elapsed < Duration::from_secs(5),
        "literal resolver must be bounded by connect timeout; elapsed={elapsed:?}"
    );

    // (b) Literal validation must run before finalize_before_send so an
    // entity-reference delivery deadline that elapses during resolver I/O
    // degrades resolved data to unavailable markers.
    let (fresh_endpoint, fresh_rx, fresh_server) =
        mock_server("200 OK", "text/event-stream", sse_body).await;
    let fresh_port = url::Url::parse(&fresh_endpoint)
        .expect("url parses")
        .port()
        .expect("port");
    let fresh_provider = AnthropicProvider::with_endpoint(
        AnthropicProviderConfig::new(reference.clone()),
        Arc::new(LoopbackPolicy(fresh_endpoint.clone())),
        Arc::new(TestSecrets(reference, "synthetic-anthropic-key".to_owned())),
        &fresh_endpoint,
    )
    .expect("provider builds")
    .with_resolved_entity_reference_delivery(Duration::from_millis(80))
    .expect("delivery age valid")
    .with_dns_resolver(Arc::new(DelayedLiteralResolver {
        delay: Duration::from_millis(160),
        target: std::net::SocketAddr::from(([127, 0, 0, 1], fresh_port)),
    }))
    .expect("resolver attaches");

    let dispatch = crate::ModelDispatchRequest::resolved_for_test(
        initial_request(),
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-m1".to_owned(),
        },
        json!({"secret_note": "anthropic-literal-freshness-sentinel"}),
    )
    .await;
    let ctx = context(dispatch.request(), &fresh_endpoint);
    let _events = fresh_provider
        .stream(dispatch, ctx)
        .await
        .expect("stream completes with degraded marker")
        .try_collect::<Vec<_>>()
        .await
        .expect("events normalize");
    let captured = String::from_utf8(fresh_rx.await.expect("captured")).expect("utf8");
    fresh_server.await.expect("server completes");
    assert!(
        !captured.contains("anthropic-literal-freshness-sentinel"),
        "resolved entity reference must not be sent after deadline elapsed during literal resolver check: {captured}"
    );
    assert!(
        captured.contains("unavailable"),
        "stale entity reference must degrade to unavailable marker: {captured}"
    );
    assert!(
        captured.contains("rec-m1"),
        "post-delay Anthropic unavailable marker must preserve reference id: {captured}"
    );
    assert!(
        captured.contains("Do not guess"),
        "post-delay Anthropic unavailable marker must include handling instruction: {captured}"
    );
}
