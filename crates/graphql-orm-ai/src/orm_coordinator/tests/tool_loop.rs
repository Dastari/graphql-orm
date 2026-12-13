//! Tool-result continuation, recovery, and heartbeat-fence outcomes.

use super::*;

#[tokio::test]
async fn provider_result_without_a_durable_checkpoint_requires_recovery() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(AiProviderCallResult::test_result(
            &lease,
            None,
            "response-without-checkpoint",
            Vec::new(),
        ))])),
        delay: None,
    });
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider,
        Arc::new(TestToolExecutor {
            expose_result: true,
        }),
        Arc::new(TestOutputWriter),
        Arc::new(RejectProviderCheckpoint),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        }),
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("missing checkpoint should close for recovery");

    assert!(matches!(
        outcome,
        RecoveryRequired {
            phase: AiAgentRecoveryPhase::ProviderTurn,
            provider_turns: 1,
            total_tool_calls: 0,
        }
    ));
    assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
}

#[tokio::test]
async fn exact_tool_result_is_chained_into_the_next_turn() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([
            Ok(AiProviderCallResult::test_result(
                &lease,
                None,
                "response-tool",
                vec![("call-1", "test.read", json!({}))],
            )),
            Ok(AiProviderCallResult::test_result(
                &lease,
                Some("response-tool".to_owned()),
                "response-final",
                Vec::new(),
            )),
        ])),
        delay: None,
    });
    let planner = Arc::new(TestPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });

    let outcome = coordinator(run.clone(), provider, planner.clone(), true, limits(50))
        .execute_claimed(&lease)
        .await
        .expect("coordinator should complete tool loop");

    assert!(matches!(
        outcome,
        Completed {
            provider_turns: 2,
            total_tool_calls: 1,
            ..
        }
    ));
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 1);
    assert_eq!(run.final_states(), vec![AiRunState::Completed]);
}

#[tokio::test]
async fn provider_failure_is_closed_as_recovery_required() {
    for (error, expected_code) in [
        (AiError::ProviderFailed, "provider_turn_uncertain"),
        (AiError::PersistenceFailed, "provider_turn_uncertain"),
        (
            AiError::InvalidInput("unknown origin".into()),
            "provider_turn_uncertain",
        ),
        (
            AiError::ProviderExecutionLimit,
            "provider_turn_limit_reached_uncertain",
        ),
        (
            AiError::ProviderUsageIncomplete,
            "provider_usage_incomplete",
        ),
        (AiError::ProviderUsageInvalid, "provider_usage_invalid"),
    ] {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Err(error)])),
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
            .expect("provider ambiguity should be durably classified");

        assert_eq!(
            outcome,
            RecoveryRequired {
                phase: AiAgentRecoveryPhase::ProviderTurn,
                provider_turns: 0,
                total_tool_calls: 0,
            }
        );
        assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
        assert_eq!(*run.finish_codes.lock().unwrap(), vec![expected_code]);
        assert!(run.scheduled_retries.lock().unwrap().is_empty());
    }
}

#[tokio::test]
async fn rule_change_after_provider_egress_requires_recovery() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(AiProviderCallResult::test_result(
            &lease,
            None,
            "response-rule-changed",
            Vec::new(),
        ))])),
        delay: None,
    });
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        Arc::new(TestToolExecutor {
            expose_result: true,
        }),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestCheckpointWriter),
        Arc::new(ChangingRuleResolver(AtomicUsize::new(0))),
        Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        }),
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a changed post-egress rule must close durably");

    assert_eq!(
        outcome,
        RecoveryRequired {
            phase: AiAgentRecoveryPhase::ProviderTurn,
            provider_turns: 1,
            total_tool_calls: 0,
        }
    );
    assert_eq!(provider.remaining_responses(), 0);
    assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
}

#[tokio::test]
async fn unavailable_tool_egress_fails_without_a_second_provider_call() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(AiProviderCallResult::test_result(
            &lease,
            None,
            "response-tool",
            vec![("call-1", "test.read", json!({}))],
        ))])),
        delay: None,
    });
    let planner = Arc::new(TestPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });

    let outcome = coordinator(run.clone(), provider, planner, false, limits(50))
        .execute_claimed(&lease)
        .await
        .expect("denied result should become a durable safe failure");

    assert!(matches!(
        outcome,
        Failed {
            provider_turns: 1,
            total_tool_calls: 1,
        }
    ));
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
}

#[tokio::test]
async fn continuation_planner_cannot_drop_the_opaque_continuation() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([
            Ok(AiProviderCallResult::test_result(
                &lease,
                None,
                "response-tool",
                vec![("call-1", "test.read", json!({}))],
            )),
            Ok(AiProviderCallResult::test_result(
                &lease,
                None,
                "must-not-run",
                Vec::new(),
            )),
        ])),
        delay: None,
    });
    let invalid_planner = Arc::new(InvalidContinuationPlanner {
        scope: test_scope(),
        route: test_route(),
    });
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        Arc::new(TestToolExecutor {
            expose_result: true,
        }),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        invalid_planner,
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("invalid continuation phase should be a safe failure");

    assert!(matches!(
        outcome,
        Failed {
            provider_turns: 1,
            total_tool_calls: 1,
        }
    ));
    assert_eq!(provider.remaining_responses(), 1);
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
}

#[tokio::test]
async fn lost_heartbeat_fence_stops_without_terminal_write() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    run.fail_heartbeat.store(true, Ordering::SeqCst);
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(AiProviderCallResult::test_result(
            &lease,
            None,
            "late-response",
            Vec::new(),
        ))])),
        delay: Some(std::time::Duration::from_millis(50)),
    });
    let planner = Arc::new(TestPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });

    let error = coordinator(run.clone(), provider, planner, true, limits(1))
        .execute_claimed(&lease)
        .await
        .expect_err("lost fence must stop the attempt");

    assert!(matches!(error, AiError::Conflict));
    assert!(run.heartbeat_count.load(Ordering::SeqCst) >= 1);
    assert!(run.final_states().is_empty());
}
