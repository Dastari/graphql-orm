use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use futures::TryStreamExt;
use serde_json::json;
use url::Url;

use super::super::{ChatCompletionsProvider, ChatCompletionsProviderConfig};
use super::support::{
    Secrets, chat_provider, chunk, context, reference, request, serve, sse, usage,
};
use crate::{
    AiProvider, AiProviderDnsResolver, AiProviderEndpointPolicy, AiProviderKindInput,
    ProviderError, ProviderEvent,
};

#[tokio::test]
async fn expired_entity_reference_deadline_sends_unavailable_marker() {
    let mut dispatch = crate::ModelDispatchRequest::resolved_for_test(
        request(),
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-1".to_owned(),
        },
        json!({"secret_note": "chat-completions-resolved-sentinel"}),
    )
    .await;
    dispatch.expire_for_test();
    // 1. Default adapter withholds fresh resolved entity references.
    let default_dispatch = crate::ModelDispatchRequest::resolved_for_test(
        request(),
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-default".to_owned(),
        },
        json!({"secret_note": "chat-completions-default-off-sentinel"}),
    )
    .await;
    let (default_endpoint, default_rx, default_server) = serve(
        "200 OK",
        sse(&[chunk(json!({"content": "ok"}), Some("stop")), usage(4, 2)]),
    )
    .await;
    let default_provider = chat_provider(&default_endpoint, None, false, false);
    assert_eq!(default_provider.resolved_entity_reference_delivery(), None);
    let default_ctx = context(default_dispatch.request(), &default_endpoint, 0);
    let _events = default_provider
        .stream(default_dispatch, default_ctx)
        .await
        .expect("default provider sends unavailable marker")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream completes");
    let default_captured = default_rx.await.expect("captured");
    default_server.await.expect("server completes");
    assert!(
        !default_captured.contains("chat-completions-default-off-sentinel"),
        "default Chat Completions provider must withhold resolved data: {default_captured}"
    );
    assert!(
        default_captured.contains("unavailable"),
        "default Chat Completions provider must send unavailable marker: {default_captured}"
    );
    assert!(
        default_captured.contains("rec-default"),
        "default Chat Completions unavailable marker must preserve reference id: {default_captured}"
    );
    assert!(
        default_captured.contains("Do not guess"),
        "default Chat Completions unavailable marker must include handling instruction: {default_captured}"
    );

    // 2. Opted-in adapter degrades expired references to unavailable markers.
    let (endpoint, rx, server_task) = serve(
        "200 OK",
        sse(&[chunk(json!({"content": "ok"}), Some("stop")), usage(4, 2)]),
    )
    .await;
    let provider = chat_provider(&endpoint, None, false, false)
        .with_resolved_entity_reference_delivery(Duration::from_secs(30))
        .expect("opt-in delivery age validates");
    let ctx = context(dispatch.request(), &endpoint, 0);
    let _events = provider
        .stream(dispatch, ctx)
        .await
        .expect("expired reference falls back to unavailable marker")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream completes");
    let captured = rx.await.expect("captured");
    server_task.await.expect("server completes");
    assert!(
        !captured.contains("chat-completions-resolved-sentinel"),
        "expired entity reference data must not be sent: {captured}"
    );
    assert!(
        captured.contains("unavailable"),
        "expired entity reference must degrade to unavailable marker: {captured}"
    );
    assert!(
        captured.contains("rec-1"),
        "expired Chat Completions unavailable marker must preserve reference id: {captured}"
    );
    assert!(
        captured.contains("Do not guess"),
        "expired Chat Completions unavailable marker must include handling instruction: {captured}"
    );

    // 3. Opted-in adapter delivers fresh resolved data.
    let fresh_dispatch = crate::ModelDispatchRequest::resolved_for_test(
        request(),
        crate::AiEntityReferenceInput {
            kind: "record".to_owned(),
            id: "rec-fresh".to_owned(),
        },
        json!({"secret_note": "chat-completions-fresh-sentinel"}),
    )
    .await;
    let (fresh_endpoint, fresh_rx, fresh_server) = serve(
        "200 OK",
        sse(&[chunk(json!({"content": "ok"}), Some("stop")), usage(4, 2)]),
    )
    .await;
    let fresh_provider = chat_provider(&fresh_endpoint, None, false, false)
        .with_resolved_entity_reference_delivery(Duration::from_secs(30))
        .expect("opt-in delivery age validates");
    let fresh_ctx = context(fresh_dispatch.request(), &fresh_endpoint, 0);
    let _events = fresh_provider
        .stream(fresh_dispatch, fresh_ctx)
        .await
        .expect("opted-in fresh reference streams")
        .try_collect::<Vec<_>>()
        .await
        .expect("stream completes");
    let fresh_captured = fresh_rx.await.expect("captured");
    fresh_server.await.expect("server completes");
    assert!(
        fresh_captured.contains("chat-completions-fresh-sentinel"),
        "opted-in Chat Completions provider must deliver fresh resolved data: {fresh_captured}"
    );
}

#[tokio::test]
async fn dns_resolver_pins_and_refuses_chat_completions_connections() {
    struct PlaintextPolicy(String);

    impl AiProviderEndpointPolicy for PlaintextPolicy {
        fn authorize_endpoint(&self, kind: AiProviderKindInput, normalized_url: &str) -> bool {
            kind == AiProviderKindInput::ChatCompletions && normalized_url == self.0
        }

        fn authorize_plaintext_endpoint(
            &self,
            kind: AiProviderKindInput,
            normalized_url: &str,
        ) -> bool {
            kind == AiProviderKindInput::ChatCompletions && normalized_url == self.0
        }
    }

    struct TestResolver {
        calls: tokio::sync::Mutex<Vec<String>>,
        target: Option<std::net::SocketAddr>,
    }

    #[async_trait]
    impl AiProviderDnsResolver for TestResolver {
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

    let (loopback_endpoint, _rx, server_task) = serve(
        "200 OK",
        sse(&[chunk(json!({"content": "ok"}), Some("stop")), usage(4, 2)]),
    )
    .await;
    let port = Url::parse(&loopback_endpoint)
        .expect("loopback url parses")
        .port()
        .expect("port");
    let hostname_endpoint = format!("http://chat-gateway.invalid:{port}/v1/chat/completions");
    let allow_resolver = Arc::new(TestResolver {
        calls: tokio::sync::Mutex::new(Vec::new()),
        target: Some(std::net::SocketAddr::from(([127, 0, 0, 1], port))),
    });
    let provider = ChatCompletionsProvider::new(
        ChatCompletionsProviderConfig::new(
            "chat-profile",
            &hostname_endpoint,
            Some(reference()),
            "local-none",
        ),
        Arc::new(PlaintextPolicy(hostname_endpoint.clone())),
        Arc::new(Secrets(reference())),
    )
    .expect("chat provider should build")
    .with_dns_resolver(Arc::clone(&allow_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");

    let model_request = request();
    let events = provider
        .stream(
            model_request.clone().into(),
            context(&model_request, &hostname_endpoint, 0),
        )
        .await
        .expect("pinned chat stream should start")
        .try_collect::<Vec<_>>()
        .await
        .expect("pinned chat stream should normalize");
    server_task.await.expect("server completes");
    assert!(events.iter().any(|event| matches!(
        event,
        ProviderEvent::TextDelta { text } if text == "ok"
    )));
    assert_eq!(
        *allow_resolver.calls.lock().await,
        vec!["chat-gateway.invalid"]
    );

    let deny_resolver = Arc::new(TestResolver {
        calls: tokio::sync::Mutex::new(Vec::new()),
        target: None,
    });
    let denied = ChatCompletionsProvider::new(
        ChatCompletionsProviderConfig::new(
            "chat-profile",
            &hostname_endpoint,
            Some(reference()),
            "local-none",
        ),
        Arc::new(PlaintextPolicy(hostname_endpoint.clone())),
        Arc::new(Secrets(reference())),
    )
    .expect("chat provider should build")
    .with_dns_resolver(Arc::clone(&deny_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");
    assert!(matches!(
        denied
            .stream(
                model_request.clone().into(),
                context(&model_request, &hostname_endpoint, 0),
            )
            .await,
        Err(ProviderError::EgressDenied)
    ));
    assert_eq!(
        *deny_resolver.calls.lock().await,
        vec!["chat-gateway.invalid"]
    );
}
