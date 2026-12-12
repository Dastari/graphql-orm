//! Chat-only turns, cancellation, and post-transport revalidation.

use super::*;

#[tokio::test]
async fn chat_turn_persists_final_output_without_tool_boundaries() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(AiProviderCallResult::test_result(
            &lease,
            None,
            "response-chat-final",
            Vec::new(),
        ))])),
        delay: None,
    });
    let planner = Arc::new(TestChatPlanner {
        scope: test_scope(),
        continuation_count: AtomicUsize::new(0),
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider,
        forbidden.clone(),
        Arc::new(TestOutputWriter),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner.clone(),
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("chat-only coordinator turn should complete");

    assert!(matches!(
        outcome,
        Completed {
            provider_turns: 1,
            total_tool_calls: 0,
            ..
        }
    ));
    assert_eq!(forbidden.tool_calls.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.provider_checkpoints.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.tool_batch_checkpoints.load(Ordering::SeqCst), 0);
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 0);
    assert_eq!(run.final_states(), vec![AiRunState::Completed]);
}

#[tokio::test]
async fn owner_cancellation_drops_active_provider_and_writes_no_later_output() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    // Hold the release sender open so only cancellation can end the turn.
    let (release_provider, release) = tokio::sync::oneshot::channel();
    let provider = Arc::new(GatedTestProviderExecutor {
        provider: TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Ok(AiProviderCallResult::test_result(
                &lease,
                None,
                "response-cancelled-before-return",
                Vec::new(),
            ))])),
            delay: None,
        },
        entered: tokio::sync::Notify::new(),
        release: Mutex::new(Some(release)),
    });
    let planner = Arc::new(TestChatPlanner {
        scope: test_scope(),
        continuation_count: AtomicUsize::new(0),
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        forbidden.clone(),
        Arc::new(TestOutputWriter),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner.clone(),
        limits(10),
    );
    let cancel_run = async {
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            provider.entered.notified(),
        )
        .await
        .expect("provider turn should start before cancellation");
        run.cancelled.store(true, Ordering::SeqCst);
    };
    let (outcome, ()) = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(coordinator.execute_claimed(&lease), cancel_run)
    })
    .await
    .expect("coordinator should finish after cancellation");
    let outcome = outcome.expect("durable cancellation should become the canonical outcome");

    assert!(matches!(
        outcome,
        Cancelled {
            provider_turns: 0,
            total_tool_calls: 0
        }
    ));
    assert!(
        release_provider.is_closed(),
        "active provider future should be dropped"
    );
    assert_eq!(provider.provider.remaining_responses(), 1);
    assert_eq!(forbidden.tool_calls.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.provider_checkpoints.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.tool_batch_checkpoints.load(Ordering::SeqCst), 0);
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 0);
    assert!(run.final_states().is_empty());
}

#[tokio::test]
async fn chat_turn_rejects_unoffered_tool_call_without_tool_execution() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(AiProviderCallResult::test_result(
            &lease,
            None,
            "response-chat-tool",
            vec![("unoffered-call", "test.read", json!({}))],
        ))])),
        delay: None,
    });
    let planner = Arc::new(TestChatPlanner {
        scope: test_scope(),
        continuation_count: AtomicUsize::new(0),
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider,
        forbidden.clone(),
        Arc::new(TestOutputWriter),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner.clone(),
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("unoffered chat tool call should close for recovery");

    assert!(matches!(
        outcome,
        RecoveryRequired {
            phase: AiAgentRecoveryPhase::ProviderTurn,
            provider_turns: 1,
            ..
        }
    ));
    assert_eq!(forbidden.tool_calls.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.provider_checkpoints.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.tool_batch_checkpoints.load(Ordering::SeqCst), 0);
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 0);
    assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
}

#[tokio::test]
async fn chat_turn_rechecks_current_rules_after_provider_transport() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(AiProviderCallResult::test_result(
            &lease,
            None,
            "response-chat-stale-rule",
            Vec::new(),
        ))])),
        delay: None,
    });
    let planner = Arc::new(TestChatPlanner {
        scope: test_scope(),
        continuation_count: AtomicUsize::new(0),
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider,
        forbidden.clone(),
        Arc::new(TestOutputWriter),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(ChangingRuleResolver(AtomicUsize::new(0))),
        planner.clone(),
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("changed chat rules should close for recovery");

    assert!(matches!(
        outcome,
        RecoveryRequired {
            phase: AiAgentRecoveryPhase::ProviderTurn,
            provider_turns: 1,
            total_tool_calls: 0,
        }
    ));
    assert_eq!(forbidden.tool_calls.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.provider_checkpoints.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.tool_batch_checkpoints.load(Ordering::SeqCst), 0);
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 0);
    assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
}

#[tokio::test]
async fn final_provider_turn_persists_output_before_completion() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(AiProviderCallResult::test_result(
            &lease,
            None,
            "response-final",
            Vec::new(),
        ))])),
        delay: None,
    });
    let planner = Arc::new(TestPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });

    let outcome = coordinator(run.clone(), provider, planner, true, limits(50))
        .execute_claimed(&lease)
        .await
        .expect("coordinator should complete");

    assert!(matches!(
        outcome,
        Completed {
            provider_turns: 1,
            total_tool_calls: 0,
            ..
        }
    ));
    assert_eq!(run.final_states(), vec![AiRunState::Completed]);
}
