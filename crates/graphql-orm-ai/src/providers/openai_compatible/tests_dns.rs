//! DNS resolver pinning, redirect blocking, and proxy/resolver builder-order
//! tests for the OpenAI-compatible Responses adapter.

use std::sync::Arc;
use std::time::Duration;

use futures::TryStreamExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use super::tests_support::{
    PlaintextEndpointPolicy, TestEndpointPolicy, TestSecrets, ToggleDnsResolver, context, request,
};
use super::{OpenAiCompatibleProvider, OpenAiCompatibleProviderConfig};
use crate::{AiProvider, AiProviderDnsResolver, ProviderError, ProviderEvent, SecretRef};

#[tokio::test]
async fn dns_resolver_pins_host_reuses_validated_connection_refuses_rebind_and_blocks_redirects() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    // 1. Keep-alive server handles two requests on one TCP connection, then closes.
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener should bind");
    let address = listener.local_addr().expect("listener address");
    let accepts = Arc::new(AtomicUsize::new(0));
    let accepts_server = Arc::clone(&accepts);
    let sse_body = concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp-dns\",\"model\":\"compatible-test\"}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"pinned\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp-dns\",\"model\":\"compatible-test\",\"status\":\"completed\",\"usage\":{\"input_tokens\":2,\"output_tokens\":1}}}\n\n"
    );
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.expect("client connects");
        accepts_server.fetch_add(1, Ordering::SeqCst);
        let mut buffer = vec![0_u8; 64 * 1024];
        for index in 0..2 {
            let mut received = Vec::new();
            loop {
                let count = socket.read(&mut buffer).await.expect("request reads");
                if count == 0 {
                    return;
                }
                received.extend_from_slice(&buffer[..count]);
                let text = String::from_utf8_lossy(&received);
                if let Some(split) = text.find("\r\n\r\n") {
                    let content_length = text[..split]
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap_or(0))
                        })
                        .unwrap_or(0);
                    if received.len() >= split + 4 + content_length {
                        break;
                    }
                }
            }
            let connection_header = if index == 0 { "keep-alive" } else { "close" };
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: {connection_header}\r\n\r\n{sse_body}",
                sse_body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("response writes");
        }
    });

    let endpoint = format!(
        "http://model-gateway.invalid:{}/v1/responses",
        address.port()
    );
    let reference = SecretRef::parse("compatible/dns-test").expect("reference should parse");
    let resolver = Arc::new(ToggleDnsResolver::new(address, true));
    let provider = OpenAiCompatibleProvider::new(
        OpenAiCompatibleProviderConfig::new(
            "compatible-profile",
            endpoint.clone(),
            reference.clone(),
            "deployment-reviewed",
        ),
        Arc::new(PlaintextEndpointPolicy(endpoint.clone())),
        Arc::new(TestSecrets(reference.clone())),
    )
    .expect("compatible provider should build")
    .with_dns_resolver(Arc::clone(&resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");

    let model_request = request();
    for _ in 0..2 {
        let events = provider
            .stream(
                model_request.clone().into(),
                context(&model_request, &endpoint),
            )
            .await
            .expect("pinned compatible stream should start")
            .try_collect::<Vec<_>>()
            .await
            .expect("pinned compatible stream should normalize");
        assert!(events.iter().any(|event| matches!(
            event,
            ProviderEvent::TextDelta { text } if text == "pinned"
        )));
    }
    server.await.expect("server completes");
    assert_eq!(
        accepts.load(Ordering::SeqCst),
        1,
        "two sequential requests must reuse the single host-validated TCP connection"
    );
    assert_eq!(*resolver.calls.lock().await, vec!["model-gateway.invalid"]);

    // 2. After connection close, simulated DNS rebind refusal prevents any new TCP connect.
    let rebound_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("rebound listener binds");
    resolver.allow.store(false, Ordering::SeqCst);
    let refused = provider
        .stream(
            model_request.clone().into(),
            context(&model_request, &endpoint),
        )
        .await;
    assert!(matches!(refused, Err(ProviderError::EgressDenied)));
    assert_eq!(
        resolver.calls.lock().await.len(),
        2,
        "fresh connection after close must re-invoke the host resolver"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(50), rebound_listener.accept())
            .await
            .is_err(),
        "refused address must prevent any outbound connection"
    );

    // 3. Redirects remain disabled: a 302 to another listener is never followed.
    let redirect_target = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("redirect target binds");
    let target_addr = redirect_target.local_addr().expect("target addr");
    let redirect_origin = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("redirect origin binds");
    let origin_addr = redirect_origin.local_addr().expect("origin addr");
    let redirect_server = tokio::spawn(async move {
        let (mut socket, _) = redirect_origin.accept().await.expect("client connects");
        let mut buffer = [0_u8; 4096];
        let _ = socket.read(&mut buffer).await;
        let reply = format!(
            "HTTP/1.1 302 Found\r\nlocation: http://127.0.0.1:{}/v1/responses\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
            target_addr.port()
        );
        socket
            .write_all(reply.as_bytes())
            .await
            .expect("redirect writes");
    });
    let redirect_endpoint = format!(
        "http://redirect-origin.invalid:{}/v1/responses",
        origin_addr.port()
    );
    let redirect_resolver = Arc::new(ToggleDnsResolver::new(origin_addr, true));
    let redirect_provider = OpenAiCompatibleProvider::new(
        OpenAiCompatibleProviderConfig::new(
            "compatible-profile",
            redirect_endpoint.clone(),
            reference.clone(),
            "deployment-reviewed",
        ),
        Arc::new(PlaintextEndpointPolicy(redirect_endpoint.clone())),
        Arc::new(TestSecrets(reference.clone())),
    )
    .expect("redirect provider should build")
    .with_dns_resolver(Arc::clone(&redirect_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");
    let redirect_result = redirect_provider
        .stream(
            model_request.clone().into(),
            context(&model_request, &redirect_endpoint),
        )
        .await;
    redirect_server.await.expect("redirect server completes");
    assert!(matches!(redirect_result, Err(ProviderError::Rejected)));
    assert!(
        tokio::time::timeout(Duration::from_millis(50), redirect_target.accept())
            .await
            .is_err(),
        "redirect target must never receive a connection"
    );

    // 4. IP-literal endpoint is also validated through the host resolver before connect.
    let literal_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("literal listener binds");
    let literal_addr = literal_listener.local_addr().expect("literal addr");
    let literal_endpoint = format!("http://{literal_addr}/v1/responses");
    let literal_refuser = Arc::new(ToggleDnsResolver::new(literal_addr, false));
    let literal_provider = OpenAiCompatibleProvider::new(
        OpenAiCompatibleProviderConfig::new(
            "compatible-profile",
            literal_endpoint.clone(),
            reference.clone(),
            "deployment-reviewed",
        ),
        Arc::new(TestEndpointPolicy(literal_endpoint.clone(), true)),
        Arc::new(TestSecrets(reference)),
    )
    .expect("literal provider should build")
    .with_dns_resolver(Arc::clone(&literal_refuser) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");
    let literal_result = literal_provider
        .stream(
            model_request.clone().into(),
            context(&model_request, &literal_endpoint),
        )
        .await;
    assert!(matches!(literal_result, Err(ProviderError::EgressDenied)));
    assert_eq!(*literal_refuser.calls.lock().await, vec!["127.0.0.1"]);
    assert!(
        tokio::time::timeout(Duration::from_millis(50), literal_listener.accept())
            .await
            .is_err(),
        "refused IP-literal endpoint must never open a socket"
    );
}

#[test]
fn with_dns_resolver_and_with_environment_proxy_preserve_each_other_in_both_orders() {
    let endpoint = "https://compatible.example/v1/responses".to_owned();
    let reference = SecretRef::parse("compatible/order-test").expect("reference should parse");
    let resolver: Arc<dyn AiProviderDnsResolver> = Arc::new(ToggleDnsResolver::new(
        std::net::SocketAddr::from(([127, 0, 0, 1], 443)),
        false,
    ));

    let resolver_then_proxy = OpenAiCompatibleProvider::new(
        OpenAiCompatibleProviderConfig::new(
            "compatible-profile",
            endpoint.clone(),
            reference.clone(),
            "deployment-reviewed",
        ),
        Arc::new(TestEndpointPolicy(endpoint.clone(), true)),
        Arc::new(TestSecrets(reference.clone())),
    )
    .expect("provider builds")
    .with_dns_resolver(Arc::clone(&resolver))
    .expect("resolver attaches")
    .with_environment_proxy()
    .expect("proxy attaches");
    assert!(resolver_then_proxy.has_dns_resolver_for_test());
    assert!(resolver_then_proxy.uses_environment_proxy_for_test());

    let proxy_then_resolver = OpenAiCompatibleProvider::new(
        OpenAiCompatibleProviderConfig::new(
            "compatible-profile",
            endpoint.clone(),
            reference.clone(),
            "deployment-reviewed",
        ),
        Arc::new(TestEndpointPolicy(endpoint, true)),
        Arc::new(TestSecrets(reference)),
    )
    .expect("provider builds")
    .with_environment_proxy()
    .expect("proxy attaches")
    .with_dns_resolver(resolver)
    .expect("resolver attaches");
    assert!(proxy_then_resolver.has_dns_resolver_for_test());
    assert!(proxy_then_resolver.uses_environment_proxy_for_test());
}
