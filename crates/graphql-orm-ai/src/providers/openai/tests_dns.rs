//! Host-owned DNS resolver refusal tests.

use std::sync::Arc;

use async_trait::async_trait;

use super::config::OpenAiProviderConfig;
use super::deletion::{OpenAiFileDeletionService, OpenAiStoredResponseDeletionService};
use super::provider::OpenAiProvider;
use super::tests_support::{TestSecrets, context};
use crate::{
    AiError, AiProvider, AiProviderDnsResolver, AiProviderFileDeletionRequest,
    AiProviderFileDeletionService, ModelInputBlock, ModelReasoningSummaryRequest, ModelRequest,
    ProviderError, ProviderKind, SecretRef,
};

#[tokio::test]
async fn dns_resolver_hook_is_invoked_and_refuses_openai_provider_and_deletion_services() {
    struct DenyResolver(tokio::sync::Mutex<Vec<String>>);

    #[async_trait]
    impl AiProviderDnsResolver for DenyResolver {
        async fn resolve_host(
            &self,
            host: &str,
        ) -> Result<Vec<std::net::SocketAddr>, ProviderError> {
            self.0.lock().await.push(host.to_owned());
            Err(ProviderError::EgressDenied)
        }
    }

    let reference = SecretRef::parse("openai/dns-test").expect("reference should parse");
    let provider_resolver = Arc::new(DenyResolver(tokio::sync::Mutex::new(Vec::new())));
    let provider = OpenAiProvider::new(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
    )
    .expect("OpenAI provider should build")
    .with_dns_resolver(Arc::clone(&provider_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");
    let req = ModelRequest {
        model: "test-model".to_owned(),
        instructions: vec!["Respond briefly.".to_owned()],
        input: vec![ModelInputBlock::Text {
            text: "synthetic hello".to_owned(),
        }],
        continuation: None,
        continuation_mode: crate::ModelContinuationMode::ProviderRetained,
        tools: vec![],
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: crate::ModelReasoningEffort::Unspecified,
        output_schema: None,
        maximum_output_tokens: Some(32),
    };
    let estimated_bytes = req.conservative_egress_bytes();
    let result = provider
        .stream(req.into(), context("test-model", estimated_bytes))
        .await;
    assert!(matches!(result, Err(ProviderError::EgressDenied)));
    assert_eq!(*provider_resolver.0.lock().await, vec!["api.openai.com"]);

    let file_resolver = Arc::new(DenyResolver(tokio::sync::Mutex::new(Vec::new())));
    let file_service = OpenAiFileDeletionService::new(
        "openai-profile",
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference.clone(), "not-a-real-key".to_owned())),
    )
    .expect("file deletion service should build")
    .with_dns_resolver(Arc::clone(&file_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");
    let file_request = AiProviderFileDeletionRequest::new(
        uuid::Uuid::new_v4(),
        uuid::Uuid::new_v4(),
        "provider_file".to_owned(),
        ProviderKind::OpenAi,
        "openai-profile".to_owned(),
        "file-abc123".to_owned(),
    );
    assert!(matches!(
        file_service.delete_and_confirm_absent(&file_request).await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(*file_resolver.0.lock().await, vec!["api.openai.com"]);

    let response_resolver = Arc::new(DenyResolver(tokio::sync::Mutex::new(Vec::new())));
    let response_service = OpenAiStoredResponseDeletionService::new(
        OpenAiProviderConfig::new(reference.clone()),
        Arc::new(TestSecrets(reference, "not-a-real-key".to_owned())),
    )
    .expect("stored-response deletion service should build")
    .with_dns_resolver(Arc::clone(&response_resolver) as Arc<dyn AiProviderDnsResolver>)
    .expect("dns resolver should attach");
    assert!(matches!(
        response_service
            .delete_and_confirm_absent("resp_abc123")
            .await,
        Err(AiError::ProviderFailed)
    ));
    assert_eq!(*response_resolver.0.lock().await, vec!["api.openai.com"]);
}
