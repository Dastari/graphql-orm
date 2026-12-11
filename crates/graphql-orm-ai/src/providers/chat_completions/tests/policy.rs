use std::sync::Arc;

use async_trait::async_trait;

use super::super::{ChatCompletionsProvider, ChatCompletionsProviderConfig};
use super::support::{Policy, Secrets, chat_provider, context, reference, request, serve};
use crate::{
    AiOpenAiCompatibleProfileView, AiProvider, AiProviderEndpointPolicy, AiProviderKindInput,
    AiProviderProfileView, AiSecretStore, ProviderError, SecretRef,
};

/// Endpoint policy whose decision the test can change after construction.
struct RevocablePolicy {
    endpoint: String,
    allowed: std::sync::atomic::AtomicBool,
}

impl AiProviderEndpointPolicy for RevocablePolicy {
    fn authorize_endpoint(&self, kind: AiProviderKindInput, normalized_url: &str) -> bool {
        kind == AiProviderKindInput::ChatCompletions
            && normalized_url == self.endpoint
            && self.allowed.load(std::sync::atomic::Ordering::SeqCst)
    }
}

#[test]
fn plaintext_endpoints_are_limited_to_loopback_hosts() {
    for endpoint in [
        "http://provider.example/v1/chat/completions",
        "http://203.0.113.7:8080/v1/chat/completions",
        "http://[2001:db8::7]/v1/chat/completions",
    ] {
        let config =
            ChatCompletionsProviderConfig::new("chat-profile", endpoint, None, "local-none");
        assert!(
            matches!(
                ChatCompletionsProvider::new(
                    config,
                    Arc::new(Policy(endpoint.to_owned(), true)),
                    Arc::new(Secrets(reference()))
                ),
                Err(ProviderError::InvalidConfiguration(_))
            ),
            "{endpoint}"
        );
    }
    for endpoint in [
        "http://127.0.0.1:8080/v1/chat/completions",
        "http://[::1]:8080/v1/chat/completions",
        "http://localhost:8080/v1/chat/completions",
        "https://provider.example/v1/chat/completions",
    ] {
        let config =
            ChatCompletionsProviderConfig::new("chat-profile", endpoint, None, "local-none");
        assert!(
            ChatCompletionsProvider::new(
                config,
                Arc::new(Policy(endpoint.to_owned(), true)),
                Arc::new(Secrets(reference()))
            )
            .is_ok(),
            "{endpoint}"
        );
    }
}

#[tokio::test]
async fn endpoint_policy_is_rechecked_before_each_request() {
    let (endpoint, request_rx, server) = serve("200 OK", String::new()).await;
    let policy = Arc::new(RevocablePolicy {
        endpoint: endpoint.clone(),
        allowed: std::sync::atomic::AtomicBool::new(true),
    });
    let provider = ChatCompletionsProvider::new(
        ChatCompletionsProviderConfig::new("chat-profile", &endpoint, None, "local-none"),
        policy.clone(),
        Arc::new(Secrets(reference())),
    )
    .expect("an authorized loopback endpoint should construct");
    policy
        .allowed
        .store(false, std::sync::atomic::Ordering::SeqCst);
    let model_request = request();
    let result = provider
        .stream(
            model_request.clone().into(),
            context(&model_request, &endpoint, 0),
        )
        .await;
    assert!(
        matches!(result, Err(ProviderError::EgressDenied)),
        "{:?}",
        result.err()
    );
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(200), request_rx)
            .await
            .is_err(),
        "no request may reach a revoked endpoint"
    );
    server.abort();
}

#[tokio::test]
async fn endpoint_policy_egress_binding_and_profile_contract_fail_closed() {
    let endpoint = "http://127.0.0.1:1/v1/chat/completions";
    let mut config =
        ChatCompletionsProviderConfig::new("chat-profile", endpoint, None, "local-none");
    assert!(matches!(
        ChatCompletionsProvider::new(
            config.clone(),
            Arc::new(Policy(endpoint.to_owned(), false)),
            Arc::new(Secrets(reference()))
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));
    config.capabilities.parallel_tool_calls = true;
    assert!(matches!(
        ChatCompletionsProvider::new(
            config,
            Arc::new(Policy(endpoint.to_owned(), true)),
            Arc::new(Secrets(reference()))
        ),
        Err(ProviderError::InvalidConfiguration(_))
    ));

    // A manifest bound to another destination is refused before transport.
    let provider = chat_provider(endpoint, None, false, false);
    let model_request = request();
    assert!(matches!(
        provider
            .stream(
                model_request.clone().into(),
                context(
                    &model_request,
                    "http://swapped.invalid/v1/chat/completions",
                    0
                )
            )
            .await,
        Err(ProviderError::EgressDenied)
    ));
    let debug = format!("{provider:?}");
    assert!(!debug.contains("127.0.0.1"));

    let profile = AiProviderProfileView {
        id: uuid::Uuid::new_v4(),
        scope_kind: "project".to_owned(),
        scope_id: "chat-test".to_owned(),
        tenant_id: None,
        provider_kind: AiProviderKindInput::ChatCompletions.as_str().to_owned(),
        display_name: "Local".to_owned(),
        base_url: Some(endpoint.to_owned()),
        openai_compatible: Some(AiOpenAiCompatibleProfileView {
            retention: "local-none".to_owned(),
            custom_tools: true,
            parallel_tool_calls: false,
            structured_output: false,
            provider_retained_continuation: false,
        }),
        credential_configured: false,
        enabled: true,
        row_version: 1,
        updated_at: 1,
    };
    let config = ChatCompletionsProviderConfig::from_profile(&profile, None)
        .expect("credential-free profile should construct");
    assert!(config.capabilities.custom_tools && config.credential.is_none());
    assert!(ChatCompletionsProviderConfig::from_profile(&profile, Some(reference())).is_err());
    let mut retained = profile;
    retained
        .openai_compatible
        .as_mut()
        .expect("contract")
        .provider_retained_continuation = true;
    assert!(ChatCompletionsProviderConfig::from_profile(&retained, None).is_err());
}

#[tokio::test]
async fn empty_and_whitespace_secrets_are_refused() {
    struct FixedSecrets(SecretRef, String);
    #[async_trait]
    impl AiSecretStore for FixedSecrets {
        async fn resolve(
            &self,
            reference: &SecretRef,
        ) -> Result<secrecy::SecretString, crate::SecretError> {
            if reference == &self.0 {
                Ok(secrecy::SecretString::from(self.1.clone()))
            } else {
                Err(crate::SecretError::Unavailable)
            }
        }
        async fn put(
            &self,
            _reference: Option<&SecretRef>,
            _value: secrecy::SecretString,
        ) -> Result<SecretRef, crate::SecretError> {
            Err(crate::SecretError::ReadOnly)
        }
        async fn delete(&self, _reference: &SecretRef) -> Result<(), crate::SecretError> {
            Err(crate::SecretError::ReadOnly)
        }
    }

    let model_request = request();
    for bad_secret in ["", "   ", "\t "] {
        let (endpoint, _rx, server_task) = serve("200 OK", String::new()).await;
        let config = ChatCompletionsProviderConfig::new(
            "chat-profile",
            &endpoint,
            Some(reference()),
            "local-none",
        );
        let provider = ChatCompletionsProvider::new(
            config,
            Arc::new(Policy(endpoint.clone(), true)),
            Arc::new(FixedSecrets(reference(), bad_secret.to_owned())),
        )
        .expect("chat provider should build");
        let result = provider
            .stream(
                model_request.clone().into(),
                context(&model_request, &endpoint, 0),
            )
            .await;
        server_task.abort();
        assert!(
            matches!(result, Err(ProviderError::InvalidConfiguration(_))),
            "empty or whitespace secret {bad_secret:?} must be refused"
        );
    }
}
