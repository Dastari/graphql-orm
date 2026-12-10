//! Unit tests for Grok ACP registration, admission, capacity, and cancellation boundaries.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use async_trait::async_trait;
use serde_json::json;

use super::process::{AiGrokAcpLaunchedProcess, AiGrokAcpProcessFactory, AiGrokAcpRunProcess};
use super::provider::{AiGrokAcpProvider, rejected};
use super::registration::AiGrokAcpRegistration;
use crate::{
    AiCapabilityDeliveryMode, AiProvider, AiProviderCapabilitySessionBinding, AiProviderRunBinding,
    AiProviderRunCloseOutcome, AiProviderRunCloseReason, AiProviderRunInterruptOutcome,
    AiProviderSessionCursor, AiProviderSessionDescriptor, ModelContinuationMode, ModelInputBlock,
    ModelReasoningEffort, ModelReasoningEffortProfile, ModelRequest, ModelToolDefinition,
    ProviderDynamicToolResponder, ProviderError, ProviderEventStream, ProviderKind,
};

pub(in crate::providers) fn registration() -> AiGrokAcpRegistration {
    AiGrokAcpRegistration::new(
        "grok-test".into(),
        "grok-4.7".into(),
        "a".repeat(64),
        "1.0.40".into(),
        "reviewed-test-only".into(),
        ModelReasoningEffortProfile::new(
            "grok-4.7",
            [ModelReasoningEffort::Low],
            ModelReasoningEffort::Low,
        )
        .unwrap(),
        ModelReasoningEffort::Low,
        "Use only authorized read capabilities.".into(),
        vec![ModelToolDefinition {
            tool_id: "capabilities.discover".into(),
            provider_name: "discover".into(),
            fingerprint: "c".repeat(64),
            description: "Discover read capabilities".into(),
            parameters: json!({"type":"object","properties":{},"additionalProperties":false}),
            strict: true,
            defer_loading: false,
        }],
        16_384,
        2_048,
        8,
    )
    .unwrap()
    .with_usage_model("grok-4.7-build".into())
    .unwrap()
    .with_retained_namespace("d".repeat(64))
    .unwrap()
}

struct UnreviewedFactory(AtomicUsize);

#[async_trait]
impl AiGrokAcpProcessFactory for UnreviewedFactory {
    async fn launch(
        &self,
        _registration: Arc<AiGrokAcpRegistration>,
    ) -> Result<AiGrokAcpLaunchedProcess, ProviderError> {
        self.0.fetch_add(1, Ordering::AcqRel);
        Err(rejected())
    }
}

#[tokio::test]
async fn unreviewed_factory_is_disabled_before_launch() {
    let factory = Arc::new(UnreviewedFactory(AtomicUsize::new(0)));
    let provider = AiGrokAcpProvider::new(
        Arc::new(registration()),
        factory.clone(),
        2,
        Duration::from_secs(5),
    )
    .unwrap();
    assert!(!provider.is_admitted());
    assert!(!provider.capabilities().custom_tools);
    let binding = AiProviderRunBinding::new(
        crate::AiSessionId::new(),
        crate::AiRunId::new(),
        uuid::Uuid::new_v4(),
        1,
        [0; 32],
    )
    .unwrap();
    assert!(matches!(
        provider.entry(binding).await,
        Err(ProviderError::Unsupported)
    ));
    assert_eq!(factory.0.load(Ordering::Acquire), 0);
}

#[test]
fn registration_fences_alias_effort_and_capability_overlay() {
    let mut registration = registration();
    registration.tools = crate::capability_broker_definitions();
    assert!(
        registration
            .provider_session_fingerprint(ModelReasoningEffort::High)
            .is_err()
    );
    let binding = AiProviderCapabilitySessionBinding::new(
        AiCapabilityDeliveryMode::FixedBroker,
        "b".repeat(64),
        Default::default(),
        "grok-acp-v1",
        registration.model(),
        registration.reasoning_effort(),
        registration.identity(),
    )
    .unwrap();
    let mut altered_broker = registration.clone();
    altered_broker.tools[0].parameters = json!({"type":"object"});
    assert!(
        altered_broker
            .with_capability_binding(binding.clone())
            .is_err()
    );
    let registered = registration
        .clone()
        .with_capability_binding(binding.clone())
        .unwrap();
    assert_eq!(registered.session_fingerprint(), binding.fingerprint());
    let changed = registered
        .with_usage_model("other-usage-model".into())
        .unwrap();
    assert_ne!(changed.identity(), registration.identity());
    assert_eq!(changed.session_fingerprint(), changed.identity());
    assert!(changed.with_capability_binding(binding).is_err());
}

#[test]
fn retained_namespace_survives_model_alias_changes_but_fences_storage_moves() {
    let registration = registration();
    let moved = registration
        .clone()
        .with_retained_namespace("e".repeat(64))
        .unwrap();
    assert_ne!(registration.cursor_kind(), moved.cursor_kind());
    assert_ne!(registration.identity(), moved.identity());
    let alias = registration
        .clone()
        .with_usage_model("other-billing-alias".into())
        .unwrap();
    assert_eq!(registration.cursor_kind(), alias.cursor_kind());
    assert_ne!(registration.identity(), alias.identity());
    assert!(
        registration
            .with_retained_namespace("not-a-digest".into())
            .is_err()
    );
}

#[test]
fn native_approved_outcome_is_closed_json_and_never_a_second_tool_reply() {
    let reg = registration();
    let mut request = ModelRequest {
        model: reg.model.clone(),
        instructions: vec![],
        input: vec![ModelInputBlock::Json {
            value: serde_json::json!({"formatVersion":1,"kind":"FrameworkApprovedToolOutcome","toolCallId":uuid::Uuid::new_v4(),"providerCallId":"consumed-call","toolId":"records.update","state":"completed","output":{"changed":true}}),
        }],
        continuation: Some(crate::ModelContinuation::ProviderResponse {
            response_id: "settled-turn".to_owned(),
        }),
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: reg.tools.clone(),
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: reg.effort,
        output_schema: None,
        maximum_output_tokens: Some(2048),
    };
    assert!(reg.validate_request(&request).is_ok());
    request.input = vec![ModelInputBlock::ToolResult {
        call_id: "consumed-call".to_owned(),
        tool_id: "records.update".to_owned(),
        output: serde_json::json!({"changed":true}),
    }];
    assert!(reg.validate_request(&request).is_err());
    request.input = vec![ModelInputBlock::Json {
        value: serde_json::json!({"kind":"FrameworkApprovedToolOutcome","output":{"changed":true}}),
    }];
    assert!(reg.validate_request(&request).is_err());
}

#[test]
fn request_cannot_widen_native_surface_or_output_estimate_admission() {
    let reg = registration();
    let mut request = ModelRequest {
        model: reg.model.clone(),
        instructions: vec![],
        input: vec![ModelInputBlock::Text {
            text: "fixture".into(),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: reg.tools.clone(),
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: reg.effort,
        output_schema: None,
        maximum_output_tokens: Some(2048),
    };
    assert!(reg.validate_request(&request).is_ok());
    request.maximum_output_tokens = Some(2049);
    assert!(reg.validate_request(&request).is_err());
    request.maximum_output_tokens = Some(2048);
    request.instructions.push("untrusted override".into());
    assert!(reg.validate_request(&request).is_err());
    request.instructions.clear();
    request.tools[0].fingerprint = "substitute".into();
    assert!(reg.validate_request(&request).is_err());
}

struct BlockingProcess {
    started: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl AiGrokAcpRunProcess for BlockingProcess {
    async fn create_empty_session(&self) -> Result<AiProviderSessionCursor, ProviderError> {
        self.started.notify_one();
        std::future::pending().await
    }
    async fn resume_session(&self, _: &AiProviderSessionCursor) -> Result<(), ProviderError> {
        self.started.notify_one();
        std::future::pending().await
    }
    async fn prompt(
        &self,
        _: Vec<String>,
        _: Arc<dyn ProviderDynamicToolResponder>,
    ) -> Result<ProviderEventStream, ProviderError> {
        Err(rejected())
    }
    async fn cancel(&self) -> Result<(), ProviderError> {
        Ok(())
    }
    async fn delete_session(&self, _: &AiProviderSessionCursor) -> Result<(), ProviderError> {
        Ok(())
    }
}

struct TestFactory {
    killed: Arc<AtomicUsize>,
    launch_started: Arc<tokio::sync::Notify>,
    process_started: Arc<tokio::sync::Notify>,
    block_launch: bool,
}

#[async_trait]
impl AiGrokAcpProcessFactory for TestFactory {
    fn admits(&self, _: &AiGrokAcpRegistration) -> bool {
        true
    }
    async fn launch(
        &self,
        _: Arc<AiGrokAcpRegistration>,
    ) -> Result<AiGrokAcpLaunchedProcess, ProviderError> {
        let killed = self.killed.clone();
        let process = AiGrokAcpLaunchedProcess::new(
            Arc::new(BlockingProcess {
                started: self.process_started.clone(),
            }),
            move || {
                killed.fetch_add(1, Ordering::AcqRel);
            },
        );
        self.launch_started.notify_one();
        if self.block_launch {
            std::future::pending::<()>().await;
        }
        Ok(process)
    }
}

fn binding() -> AiProviderRunBinding {
    AiProviderRunBinding::new(
        crate::AiSessionId::new(),
        crate::AiRunId::new(),
        uuid::Uuid::new_v4(),
        1,
        [0; 32],
    )
    .unwrap()
}

fn test_factory(block_launch: bool) -> Arc<TestFactory> {
    Arc::new(TestFactory {
        killed: Arc::new(AtomicUsize::new(0)),
        launch_started: Arc::new(tokio::sync::Notify::new()),
        process_started: Arc::new(tokio::sync::Notify::new()),
        block_launch,
    })
}

#[tokio::test]
async fn settled_run_close_releases_same_owner_capacity_without_weakening_active_cap() {
    let factory = test_factory(false);
    let provider = AiGrokAcpProvider::new(
        Arc::new(registration()),
        factory.clone(),
        2,
        Duration::from_secs(5),
    )
    .unwrap();
    let reasons = [
        AiProviderRunCloseReason::Completed,
        AiProviderRunCloseReason::Parked,
        AiProviderRunCloseReason::Failed,
        AiProviderRunCloseReason::Cancelled,
        AiProviderRunCloseReason::RecoveryRequired,
        AiProviderRunCloseReason::LeaseLost,
    ];
    for (index, reason) in reasons.into_iter().enumerate() {
        let current = binding();
        let next = binding();
        assert_ne!(current.session_id(), next.session_id());
        assert_eq!(current.owner_fingerprint(), next.owner_fingerprint());
        let entry = provider.entry(current).await.unwrap();
        entry.active.store(true, Ordering::Release);
        assert!(matches!(
            provider.entry(next).await,
            Err(ProviderError::RateLimited)
        ));
        entry.active.store(false, Ordering::Release);
        // Completing a turn alone must not bypass lifecycle authority.
        assert!(matches!(
            provider.entry(next).await,
            Err(ProviderError::RateLimited)
        ));
        drop(entry);
        assert_eq!(
            provider.close_run(&current, reason).await.unwrap(),
            AiProviderRunCloseOutcome::Closed
        );
        assert!(provider.entries.lock().await.is_empty());
        assert_eq!(provider.slots.available_permits(), 2);
        assert_eq!(factory.killed.load(Ordering::Acquire), index * 2 + 1);
        drop(provider.entry(next).await.unwrap());
        assert_eq!(
            provider
                .close_run(&next, AiProviderRunCloseReason::Completed)
                .await
                .unwrap(),
            AiProviderRunCloseOutcome::Closed
        );
        assert_eq!(factory.killed.load(Ordering::Acquire), index * 2 + 2);
    }
}

#[tokio::test]
async fn interrupt_during_launch_drops_factory_and_never_installs_process() {
    let factory = test_factory(true);
    let provider = Arc::new(
        AiGrokAcpProvider::new(
            Arc::new(registration()),
            factory.clone(),
            1,
            Duration::from_secs(5),
        )
        .unwrap(),
    );
    let binding = binding();
    let task = tokio::spawn({
        let provider = provider.clone();
        async move { provider.entry(binding).await.map(|_| ()) }
    });
    factory.launch_started.notified().await;
    assert_eq!(
        provider.interrupt_run(&binding).await.unwrap(),
        AiProviderRunInterruptOutcome::Requested
    );
    assert!(matches!(task.await.unwrap(), Err(ProviderError::Cancelled)));
    assert_eq!(factory.killed.load(Ordering::Acquire), 1);
    assert!(provider.entries.lock().await.is_empty());
    assert!(provider.pending.lock().unwrap().is_empty());
}

#[tokio::test]
async fn dropped_empty_session_creation_kills_process_and_releases_active_guard() {
    let factory = test_factory(false);
    let reg = registration();
    let descriptor = AiProviderSessionDescriptor::new(
        ProviderKind::LocalHarness,
        reg.provider_profile_id(),
        reg.model(),
        reg.session_fingerprint(),
        reg.protocol_version(),
        "e".repeat(64),
    )
    .unwrap();
    let request = ModelRequest {
        model: reg.model.clone(),
        instructions: vec![],
        input: vec![ModelInputBlock::Text {
            text: "fixture".into(),
        }],
        continuation: None,
        continuation_mode: ModelContinuationMode::ProviderRetained,
        tools: reg.tools.clone(),
        builtin_tools: vec![],
        maximum_builtin_tool_calls: None,
        reasoning_summary: crate::ModelReasoningSummaryRequest::Disabled,
        reasoning_effort: reg.effort,
        output_schema: None,
        maximum_output_tokens: Some(2048),
    };
    let provider = Arc::new(
        AiGrokAcpProvider::new(Arc::new(reg), factory.clone(), 1, Duration::from_secs(5)).unwrap(),
    );
    let binding = binding();
    let task = tokio::spawn({
        let provider = provider.clone();
        async move {
            provider
                .create_empty_session(&binding, &descriptor, &request)
                .await
        }
    });
    factory.process_started.notified().await;
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert_eq!(factory.killed.load(Ordering::Acquire), 1);
    let entries = provider.entries.lock().await;
    assert!(!entries[&binding].active.load(Ordering::Acquire));
}
