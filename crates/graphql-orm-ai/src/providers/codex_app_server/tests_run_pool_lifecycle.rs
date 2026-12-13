//! Run pool admission, interruption and close tests.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use async_trait::async_trait;
use futures::StreamExt;
use serde_json::json;

use super::dynamic_tool_counter::DynamicToolCallCounter;
use super::run_pool::RunEntry;
use super::tests::{
    Counters, FakeDynamicResponder, FakeFactory, TextOnlyFactory, binding, binding_for_owner,
    dynamic_model_request, dynamic_registration, dynamic_tool, pool, provider_context,
    reasoning_registration, registration, turn, turn_with_effort,
};
use super::{AiCodexAppServerProvider, AiCodexAppServerRunLimits, AiCodexAppServerRunPool};
use crate::{
    AiProvider, AiProviderRunCloseOutcome, AiProviderRunCloseReason, AiProviderRunInterruptOutcome,
    ModelReasoningEffort, ProviderDynamicToolCall, ProviderDynamicToolResponder,
    ProviderDynamicToolResult, ProviderError,
};

#[tokio::test]
async fn experimental_dynamic_tools_are_explicit_and_process_bounded() {
    let counters = Arc::new(Counters::new());
    let request = dynamic_model_request();
    let context = provider_context("profile-1", &request);
    let disabled =
        AiCodexAppServerProvider::new(registration("1.0.0"), pool(counters.clone(), 1, 2));
    assert!(matches!(
        disabled
            .stream_with_dynamic_tools(
                request.clone().into(),
                context.clone(),
                Arc::new(FakeDynamicResponder),
            )
            .await,
        Err(ProviderError::Unsupported)
    ));
    assert_eq!(counters.launches.load(Ordering::SeqCst), 0);

    let unverified = AiCodexAppServerProvider::new(
        dynamic_registration("1.0.0"),
        AiCodexAppServerRunPool::new(
            Arc::new(TextOnlyFactory),
            AiCodexAppServerRunLimits::default(),
        ),
    );
    assert!(matches!(
        unverified
            .stream_with_dynamic_tools(
                request.clone().into(),
                context.clone(),
                Arc::new(FakeDynamicResponder),
            )
            .await,
        Err(ProviderError::Unsupported)
    ));

    let enabled =
        AiCodexAppServerProvider::new(dynamic_registration("1.0.0"), pool(counters.clone(), 1, 2));
    let events = enabled
        .stream_with_dynamic_tools(request.into(), context, Arc::new(FakeDynamicResponder))
        .await
        .expect("explicit dynamic turn should start")
        .collect::<Vec<_>>()
        .await;
    assert_eq!(events.len(), 7);
    assert!(events.iter().all(Result::is_ok));
    assert_eq!(counters.launches.load(Ordering::SeqCst), 1);
    assert_eq!(counters.turns.load(Ordering::SeqCst), 1);
}

/// A dynamic tool call that has not been answered is outside the measured
/// interrupt evidence, so the adapter refuses to report settlement.
struct BlockingDynamicResponder {
    entered: Arc<tokio::sync::Notify>,
}

#[async_trait]
impl ProviderDynamicToolResponder for BlockingDynamicResponder {
    async fn respond(
        &self,
        _call: ProviderDynamicToolCall,
    ) -> Result<ProviderDynamicToolResult, ProviderError> {
        self.entered.notify_one();
        std::future::pending::<()>().await;
        Err(ProviderError::Rejected)
    }
}

#[tokio::test]
async fn invalid_dynamic_call_counter_forwards_and_preserves_interrupt_fences() {
    struct RejectionResponder {
        entry: Arc<RunEntry>,
    }
    #[async_trait]
    impl ProviderDynamicToolResponder for RejectionResponder {
        async fn respond(
            &self,
            _: ProviderDynamicToolCall,
        ) -> Result<ProviderDynamicToolResult, ProviderError> {
            panic!("rejected arguments cannot enter execution")
        }
        async fn reject_invalid_arguments(
            &self,
            call: crate::ProviderInvalidDynamicToolCall,
        ) -> Result<ProviderDynamicToolResult, ProviderError> {
            assert_eq!(
                self.entry
                    .dynamic_tool_calls_in_flight
                    .load(Ordering::SeqCst),
                1
            );
            ProviderDynamicToolResult::persisted(
                call.call_id().to_owned(),
                call.tool_id().to_owned(),
                crate::AiApplicationToolFailureEnvelope::new(
                    crate::AiApplicationToolFailureCode::InvalidArguments,
                )
                .to_json(),
            )
        }
    }
    let pool = pool(Arc::new(Counters::new()), 1, 2);
    let request = dynamic_model_request();
    let binding = provider_context("profile-1", &request)
        .run_binding()
        .unwrap();
    let entry = pool
        .entry(binding, dynamic_registration("1.0.0"))
        .await
        .unwrap();
    let responder = DynamicToolCallCounter::wrap(
        &entry,
        Arc::new(RejectionResponder {
            entry: entry.clone(),
        }),
    );
    let call = crate::ProviderInvalidDynamicToolCall::from_definition(
        "turn-reject",
        "call-reject",
        &dynamic_tool(),
        json!({"Limit":false}),
    )
    .unwrap();
    let result = responder
        .reject_invalid_arguments(call.clone())
        .await
        .unwrap();
    assert_eq!(result.call_id(), call.call_id());
    assert_eq!(entry.dynamic_tool_calls_in_flight.load(Ordering::SeqCst), 0);
    assert!(
        !entry
            .dynamic_tool_call_after_interrupt
            .load(Ordering::SeqCst)
    );
    entry.interrupt_started.store(true, Ordering::SeqCst);
    responder.reject_invalid_arguments(call).await.unwrap();
    assert_eq!(entry.dynamic_tool_calls_in_flight.load(Ordering::SeqCst), 0);
    assert!(
        entry
            .dynamic_tool_call_after_interrupt
            .load(Ordering::SeqCst)
    );
}

#[tokio::test]
async fn unresolved_dynamic_tool_call_keeps_the_interrupt_unsettled() {
    let counters = Arc::new(Counters::new());
    let provider: Arc<dyn AiProvider> = Arc::new(AiCodexAppServerProvider::new(
        dynamic_registration("1.0.0"),
        pool(counters.clone(), 1, 2),
    ));
    let request = dynamic_model_request();
    let context = provider_context("profile-1", &request);
    let binding = context
        .run_binding()
        .expect("test context should carry the exact run binding");
    let entered = Arc::new(tokio::sync::Notify::new());
    let responder = Arc::new(BlockingDynamicResponder {
        entered: entered.clone(),
    });
    let started = tokio::spawn({
        let provider = provider.clone();
        async move {
            let _ = provider
                .stream_with_dynamic_tools(request.into(), context, responder)
                .await;
        }
    });
    entered.notified().await;

    assert_eq!(
        provider
            .interrupt_run(&binding)
            .await
            .expect("interrupt should dispatch"),
        AiProviderRunInterruptOutcome::Requested
    );

    started.abort();
    let _ = started.await;
    assert_eq!(counters.interrupts.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn resolved_dynamic_tool_call_has_no_unresolved_adapter_work() {
    let counters = Arc::new(Counters::new());
    let provider: Arc<dyn AiProvider> = Arc::new(AiCodexAppServerProvider::new(
        dynamic_registration("1.0.0"),
        pool(counters.clone(), 1, 2),
    ));
    let request = dynamic_model_request();
    let context = provider_context("profile-1", &request);
    let binding = context
        .run_binding()
        .expect("test context should carry the exact run binding");
    let active = provider
        .stream_with_dynamic_tools(request.into(), context, Arc::new(FakeDynamicResponder))
        .await
        .expect("dynamic provider turn should start");

    // The turn answered its dynamic tool call before interruption, so the
    // adapter has no unresolved tool work. The coordinator's independent
    // durable-output leg will still demote this settlement before retaining
    // a binding that persisted tool traffic.
    assert_eq!(
        provider
            .interrupt_run(&binding)
            .await
            .expect("interrupt should dispatch"),
        AiProviderRunInterruptOutcome::RequestedSettled
    );
    drop(active);
}

#[tokio::test]
async fn active_dynamic_turn_uses_exact_interrupt_and_close_lifecycle() {
    let counters = Arc::new(Counters::new());
    counters.pending.store(true, Ordering::SeqCst);
    let provider: Arc<dyn AiProvider> = Arc::new(AiCodexAppServerProvider::new(
        dynamic_registration("1.0.0"),
        pool(counters.clone(), 1, 2),
    ));
    let request = dynamic_model_request();
    let context = provider_context("profile-1", &request);
    let binding = context
        .run_binding()
        .expect("test context should carry the exact run binding");
    let active = provider
        .stream_with_dynamic_tools(request.into(), context, Arc::new(FakeDynamicResponder))
        .await
        .expect("dynamic provider turn should start");
    // No dynamic tool call was dispatched, so this interrupt is inside the
    // measured evidence and reports settlement.
    assert_eq!(
        provider
            .interrupt_run(&binding)
            .await
            .expect("dynamic interrupt should dispatch"),
        AiProviderRunInterruptOutcome::RequestedSettled
    );
    assert_eq!(
        provider
            .close_run(&binding, AiProviderRunCloseReason::Cancelled)
            .await
            .expect("dynamic close should dispatch"),
        AiProviderRunCloseOutcome::Closed
    );
    drop(active);
    assert_eq!(counters.interrupts.load(Ordering::SeqCst), 1);
    assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 1);
    assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn registration_swap_and_concurrent_turn_fail_closed() {
    let counters = Arc::new(Counters::new());
    counters.pending.store(true, Ordering::SeqCst);
    let pool = pool(counters, 2, 4);
    let binding = binding();
    let active = pool
        .start_fresh_turn(binding, registration("1.0.0"), turn())
        .await
        .expect("first turn should start");
    assert!(matches!(
        pool.start_fresh_turn(binding, registration("1.0.0"), turn())
            .await,
        Err(ProviderError::Rejected)
    ));
    drop(active);
    assert!(matches!(
        pool.start_fresh_turn(binding, registration("2.0.0"), turn())
            .await,
        Err(ProviderError::Rejected)
    ));
}

#[tokio::test]
async fn stream_failure_invalidates_process_before_retry() {
    let counters = Arc::new(Counters::new());
    counters.stream_error.store(true, Ordering::SeqCst);
    let pool = pool(counters.clone(), 2, 4);
    let binding = binding();
    let registration = reasoning_registration("1.0.0", false);
    let events = pool
        .start_fresh_turn(
            binding,
            registration.clone(),
            turn_with_effort(ModelReasoningEffort::XHigh),
        )
        .await
        .expect("turn should start")
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(events.as_slice(), [Err(ProviderError::Rejected)]));
    assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 1);

    counters.stream_error.store(false, Ordering::SeqCst);
    pool.start_fresh_turn(
        binding,
        registration,
        turn_with_effort(ModelReasoningEffort::XHigh),
    )
    .await
    .expect("retry should use a replacement process")
    .collect::<Vec<_>>()
    .await;
    assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
    assert_eq!(
        counters
            .reasoning_efforts
            .lock()
            .expect("reasoning-effort fixture should not be poisoned")
            .as_slice(),
        &[ModelReasoningEffort::XHigh, ModelReasoningEffort::XHigh]
    );
}

#[tokio::test]
async fn capacity_and_turn_limits_apply_without_extra_launches() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 1, 1);
    let first = binding();
    pool.start_fresh_turn(first, registration("1.0.0"), turn())
        .await
        .expect("first turn should start")
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(
        pool.start_fresh_turn(first, registration("1.0.0"), turn())
            .await,
        Err(ProviderError::RateLimited)
    ));
    let second = binding();
    assert!(matches!(
        pool.start_fresh_turn(second, registration("1.0.0"), turn())
            .await,
        Err(ProviderError::RateLimited)
    ));
    assert_eq!(counters.launches.load(Ordering::SeqCst), 1);

    pool.close_run(&first, AiProviderRunCloseReason::Completed)
        .await
        .expect("closing the admitted run should succeed");
    pool.start_fresh_turn(second, registration("2.0.0"), turn())
        .await
        .expect("rejected admission must not freeze a registration identity")
        .collect::<Vec<_>>()
        .await;
    assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn per_owner_admission_prevents_one_subject_from_exhausting_the_pool() {
    let counters = Arc::new(Counters::new());
    let limits = AiCodexAppServerRunLimits::new(
        3,
        2,
        Duration::from_secs(1),
        Duration::from_secs(1),
        Duration::from_secs(1),
        Duration::from_secs(1),
    )
    .expect("test limits should validate")
    .with_maximum_processes_per_owner(1)
    .expect("per-owner limit should validate");
    let pool = AiCodexAppServerRunPool::new(
        Arc::new(FakeFactory {
            counters: counters.clone(),
        }),
        limits,
    );
    pool.start_fresh_turn(binding_for_owner(1), registration("1.0.0"), turn())
        .await
        .expect("first owner turn should start")
        .collect::<Vec<_>>()
        .await;
    assert!(matches!(
        pool.start_fresh_turn(binding_for_owner(1), registration("1.0.0"), turn())
            .await,
        Err(ProviderError::RateLimited)
    ));
    pool.start_fresh_turn(binding_for_owner(2), registration("1.0.0"), turn())
        .await
        .expect("another owner should retain independent capacity")
        .collect::<Vec<_>>()
        .await;
    assert_eq!(counters.launches.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn interrupt_and_close_are_exact_and_idempotent() {
    let counters = Arc::new(Counters::new());
    counters.pending.store(true, Ordering::SeqCst);
    let pool = pool(counters.clone(), 1, 2);
    let binding = binding();
    let active = pool
        .start_fresh_turn(binding, registration("1.0.0"), turn())
        .await
        .expect("turn should start");
    assert_eq!(
        pool.interrupt_run(&binding)
            .await
            .expect("interrupt should succeed"),
        AiProviderRunInterruptOutcome::RequestedSettled
    );
    assert_eq!(counters.interrupts.load(Ordering::SeqCst), 1);
    assert_eq!(
        pool.close_run(&binding, AiProviderRunCloseReason::Cancelled)
            .await
            .expect("close should succeed"),
        AiProviderRunCloseOutcome::Closed
    );
    assert_eq!(
        pool.close_run(&binding, AiProviderRunCloseReason::Cancelled)
            .await
            .expect("duplicate close should be inert"),
        AiProviderRunCloseOutcome::NotActive
    );
    assert_eq!(counters.shutdowns.load(Ordering::SeqCst), 1);
    drop(active);
    assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn final_pool_drop_synchronously_invokes_process_tree_kill() {
    let counters = Arc::new(Counters::new());
    let pool = pool(counters.clone(), 1, 2);
    let binding = binding();
    pool.start_fresh_turn(binding, registration("1.0.0"), turn())
        .await
        .expect("turn should start")
        .collect::<Vec<_>>()
        .await;
    assert_eq!(counters.kills.load(Ordering::SeqCst), 0);
    drop(pool);
    assert_eq!(counters.kills.load(Ordering::SeqCst), 1);
}
