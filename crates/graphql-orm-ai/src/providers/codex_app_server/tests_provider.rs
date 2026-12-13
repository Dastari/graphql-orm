//! `AiProvider` adapter and turn input conversion tests.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use futures::StreamExt;
use serde_json::json;

use super::tests::{
    Counters, TextOnlyFactory, bootstrap_instructions, dynamic_registration, model_request,
    opened_session_with_effort, pool, provider_context, reasoning_registration, registration,
};
use super::{
    AI_CODEX_APP_SERVER_PROTOCOL_V2, AiCodexAppServerLaunchProfile, AiCodexAppServerModelToolMode,
    AiCodexAppServerProvider, AiCodexAppServerRegistration, AiCodexAppServerRunLimits,
    AiCodexAppServerRunPool, AiCodexAppServerTurnInput,
};
use crate::{
    AiProvider, AiProviderRunCloseOutcome, AiProviderRunCloseReason, AiProviderRunInterruptOutcome,
    ModelContinuationMode, ModelInputBlock, ModelReasoningEffort, ModelReasoningSummaryRequest,
    ProviderError, ProviderKind,
};

fn web_search_registration(version: &str) -> Arc<AiCodexAppServerRegistration> {
    let profile = AiCodexAppServerLaunchProfile::experimental_dynamic_tools_only_v1(
        AiCodexAppServerModelToolMode::Direct,
    )
    .expect("direct-tool launch profile should validate")
    .with_web_search(true);
    Arc::new(
        AiCodexAppServerRegistration::new(
            "profile-1",
            "model-1",
            "a".repeat(64),
            version,
            "sandbox-empty",
            AI_CODEX_APP_SERVER_PROTOCOL_V2,
        )
        .expect("test registration should validate")
        .with_launch_profile(profile),
    )
}

#[test]
fn provider_advertises_only_implemented_retained_local_capabilities() {
    let counters = Arc::new(Counters::new());
    let provider = AiCodexAppServerProvider::new(registration("1.0.0"), pool(counters, 1, 2));
    let capabilities = provider.capabilities();
    assert!(capabilities.streaming);
    assert!(capabilities.local);
    assert!(capabilities.provider_retained_continuation);
    assert!(!capabilities.custom_tools);
    assert!(!capabilities.stateless_continuation);
    assert!(!capabilities.web_search);
    assert!(!capabilities.code_execution);

    let web_provider = AiCodexAppServerProvider::new(
        web_search_registration("1.0.0"),
        pool(Arc::new(Counters::new()), 1, 2),
    );
    assert!(web_provider.capabilities().web_search);

    let dynamic_provider = AiCodexAppServerProvider::new(
        dynamic_registration("1.0.0"),
        pool(Arc::new(Counters::new()), 1, 2),
    );
    assert!(dynamic_provider.capabilities().custom_tools);
    assert!(
        dynamic_provider
            .capabilities()
            .provider_retained_continuation
    );

    let unverified_dynamic_provider = AiCodexAppServerProvider::new(
        dynamic_registration("1.0.0"),
        AiCodexAppServerRunPool::new(
            Arc::new(TextOnlyFactory),
            AiCodexAppServerRunLimits::default(),
        ),
    );
    assert!(!unverified_dynamic_provider.capabilities().custom_tools);
}

#[test]
fn tool_free_turn_accepts_an_entity_reference_marker() {
    let mut request = model_request();
    request.input.push(ModelInputBlock::Json {
        value: json!({
            "type": "entity_reference",
            "status": "unavailable",
            "reference": {"kind": "record", "id": "r-1"}
        }),
    });
    let input = AiCodexAppServerTurnInput::try_from_model_request(request)
        .expect("entity reference markers should be accepted as text");
    assert!(input.input()[1].contains("unavailable"));
}

#[test]
fn model_request_conversion_is_closed_and_preserves_authority_boundaries() {
    let converted = AiCodexAppServerTurnInput::try_from_model_request(model_request())
        .expect("text-only request should convert");
    assert_eq!(converted.instructions(), &["trusted"]);
    assert_eq!(converted.input(), &["hello"]);
    assert!(!format!("{converted:?}").contains("trusted"));
    assert!(!format!("{converted:?}").contains("hello"));

    let mut json = model_request();
    json.input = vec![ModelInputBlock::Json {
        value: json!({"unreviewed": true}),
    }];
    assert!(matches!(
        AiCodexAppServerTurnInput::try_from_model_request(json),
        Err(ProviderError::Unsupported)
    ));

    let mut retained = model_request();
    retained.continuation_mode = ModelContinuationMode::ProviderRetained;
    assert!(matches!(
        AiCodexAppServerTurnInput::try_from_model_request(retained.clone()),
        Err(ProviderError::Unsupported)
    ));
    retained.instructions.clear();
    AiCodexAppServerTurnInput::try_from_retained_model_request(retained, &bootstrap_instructions())
        .expect("tool-free retained initial input should use its explicit converter");

    let mut reasoning = model_request();
    reasoning.reasoning_summary =
        ModelReasoningSummaryRequest::auto(1_024).expect("test summary request should validate");
    assert!(matches!(
        AiCodexAppServerTurnInput::try_from_model_request(reasoning),
        Err(ProviderError::Unsupported)
    ));
}

#[tokio::test]
async fn provider_rejects_profile_swap_before_process_launch() {
    let counters = Arc::new(Counters::new());
    let provider =
        AiCodexAppServerProvider::new(registration("1.0.0"), pool(counters.clone(), 1, 2));
    let request = model_request();
    let context = provider_context("another-profile", &request);
    assert!(matches!(
        provider.stream(request.into(), context).await,
        Err(ProviderError::EgressDenied)
    ));
    assert_eq!(counters.launches.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn provider_rejects_retained_effort_swap_before_execution() {
    let counters = Arc::new(Counters::new());
    let registration = reasoning_registration("1.0.0", false);
    let provider =
        AiCodexAppServerProvider::new(registration.clone(), pool(counters.clone(), 1, 4));
    let mut request = model_request();
    request.continuation_mode = ModelContinuationMode::ProviderRetained;
    request.instructions.clear();
    request.reasoning_effort = ModelReasoningEffort::High;
    let base_context = provider_context(registration.provider_profile_id(), &request);
    let binding = base_context
        .run_binding()
        .expect("provider context should carry its exact binding");
    let descriptor = |effort| {
        crate::AiProviderSessionDescriptor::new(
            ProviderKind::LocalHarness,
            registration.provider_profile_id(),
            registration.logical_model(),
            registration
                .provider_session_fingerprint(effort)
                .expect("reviewed effort should fingerprint"),
            registration.protocol_version(),
            "d".repeat(64),
        )
        .expect("provider-session descriptor should validate")
    };

    assert!(matches!(
        provider
            .create_empty_session(&binding, &descriptor(ModelReasoningEffort::Low), &request,)
            .await,
        Err(ProviderError::Rejected)
    ));
    assert_eq!(counters.launches.load(Ordering::SeqCst), 0);

    let cursor = provider
        .create_empty_session(&binding, &descriptor(ModelReasoningEffort::High), &request)
        .await
        .expect("exact effort should create an empty retained thread");
    let wrong = opened_session_with_effort(
        binding,
        &registration,
        cursor.clone(),
        ModelReasoningEffort::Low,
    )
    .activate_newly_bound_empty(binding, &cursor)
    .expect("synthetic wrong-effort claim should activate structurally");
    assert!(matches!(
        provider
            .stream(
                request.clone().into(),
                base_context
                    .clone()
                    .with_provider_session(wrong)
                    .expect("session should match the context binding"),
            )
            .await,
        Err(ProviderError::Rejected)
    ));
    assert_eq!(counters.turns.load(Ordering::SeqCst), 0);

    let exact = opened_session_with_effort(
        binding,
        &registration,
        cursor.clone(),
        ModelReasoningEffort::High,
    )
    .activate_newly_bound_empty(binding, &cursor)
    .expect("exact effort claim should activate");
    let first = provider
        .stream(
            request.clone().into(),
            base_context
                .clone()
                .with_provider_session(exact)
                .expect("session should match the context binding"),
        )
        .await
        .expect("exact newly-bound effort should start")
        .collect::<Vec<_>>()
        .await;
    assert!(first.iter().all(Result::is_ok));

    let resumed =
        opened_session_with_effort(binding, &registration, cursor, ModelReasoningEffort::High);
    let continuation = provider
        .stream(
            request.into(),
            base_context
                .with_provider_session(resumed)
                .expect("resumed session should match the context binding"),
        )
        .await
        .expect("exact retained effort should resume")
        .collect::<Vec<_>>()
        .await;
    assert!(continuation.iter().all(Result::is_ok));
    assert_eq!(
        counters
            .reasoning_efforts
            .lock()
            .expect("reasoning-effort fixture should not be poisoned")
            .as_slice(),
        &[
            ModelReasoningEffort::High,
            ModelReasoningEffort::High,
            ModelReasoningEffort::High,
        ]
    );
}

#[tokio::test]
async fn provider_trait_dispatches_exact_interrupt_and_terminal_close() {
    let counters = Arc::new(Counters::new());
    counters.pending.store(true, Ordering::SeqCst);
    let provider: Arc<dyn AiProvider> = Arc::new(AiCodexAppServerProvider::new(
        registration("1.0.0"),
        pool(counters.clone(), 1, 2),
    ));
    let request = model_request();
    let context = provider_context("profile-1", &request);
    let binding = context
        .run_binding()
        .expect("test context should carry the exact run binding");
    let active = provider
        .stream(request.into(), context)
        .await
        .expect("provider turn should start");
    assert_eq!(
        provider
            .interrupt_run(&binding)
            .await
            .expect("interrupt should dispatch"),
        AiProviderRunInterruptOutcome::RequestedSettled
    );
    assert_eq!(
        provider
            .close_run(&binding, AiProviderRunCloseReason::Cancelled)
            .await
            .expect("close should dispatch"),
        AiProviderRunCloseOutcome::Closed
    );
    drop(active);
    assert_eq!(counters.interrupts.load(Ordering::SeqCst), 1);
    assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
}
