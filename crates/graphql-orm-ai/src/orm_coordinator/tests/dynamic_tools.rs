//! Experimental in-flight dynamic application tools.

use super::*;

#[cfg(feature = "provider-codex-app-server")]
#[tokio::test]
async fn experimental_dynamic_turn_uses_ordinary_tool_boundary_and_no_continuation() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let (plan, definition) = canonical_dynamic_plan(&lease);
    let provider = Arc::new(CanonicalDynamicProviderExecutor { definition });
    let planner = Arc::new(CanonicalDynamicPlanner {
        scope: test_scope(),
        route: AiToolResultEgressRoute::new(
            "canonical-codex-profile",
            "sandboxed-local-harness",
            AiDestinationTrust::Local,
            "answer-with-registered-tool",
            "provider-session",
            "canonical-egress-v1",
        )
        .expect("canonical dynamic route should validate"),
        plan,
    });
    let forbidden_checkpoints = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider,
        Arc::new(TestToolExecutor {
            expose_result: true,
        }),
        Arc::new(TestOutputWriter),
        forbidden_checkpoints.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner.clone(),
        limits(50),
    );

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        coordinator.execute_claimed(&lease),
    )
    .await
    .expect("dynamic heartbeat must keep polling the inline lease owner")
    .expect("experimental dynamic turn should complete");

    assert!(matches!(
        outcome,
        Completed {
            provider_turns: 1,
            total_tool_calls: 1,
            ..
        }
    ));
    assert_eq!(
        forbidden_checkpoints
            .provider_checkpoints
            .load(Ordering::SeqCst),
        0
    );
    assert_eq!(
        forbidden_checkpoints
            .tool_batch_checkpoints
            .load(Ordering::SeqCst),
        0
    );
    assert_eq!(run.final_states(), vec![AiRunState::Completed]);
}

#[tokio::test]
async fn unexecuted_failures_count_toward_run_limits_and_respect_cancellation() {
    struct Rejections(Mutex<Vec<crate::AiApplicationToolFailureCode>>);
    #[async_trait]
    impl AiAgentReadOnlyToolExecutor for Rejections {
        async fn execute_tool(
            &self,
            _: &AiRunLease,
            _: &AiProviderCallResult,
            _: AiApplicationToolCallContext,
            _: AiToolResultEgressRoute,
        ) -> Result<AiPersistedApplicationToolCall, AiError> {
            panic!("a rejected request must never execute")
        }
        async fn persist_safe_failure(
            &self,
            lease: &AiRunLease,
            result: &AiProviderCallResult,
            _: AiApplicationToolCallContext,
            _: AiToolResultEgressRoute,
            code: crate::AiApplicationToolFailureCode,
        ) -> Result<AiPersistedApplicationToolCall, AiError> {
            self.0.lock().unwrap().push(code);
            let call = &result.tool_calls()[0];
            Ok(AiPersistedApplicationToolCall::test_completed(
                lease.clone(),
                call.call_id(),
                call.tool_id().as_str(),
                Some(crate::AiApplicationToolFailureEnvelope::new(code).to_json()),
                Some(test_manifest(lease, AiEgressCapability::ToolResult)),
            ))
        }
    }
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let rejections = Arc::new(Rejections(Mutex::new(Vec::new())));
    let execution = ReadOnlyDynamicToolExecution::new(
        run.clone(),
        rejections.clone(),
        Arc::new(TestRuleResolver),
        test_scope(),
        "reject-test".into(),
        test_route(),
        test_rules(test_scope()).fingerprint().to_owned(),
        0,
        2,
        AiRuleRunUsage::default(),
        None,
    );
    let result = AiProviderCallResult::test_result(
        &lease,
        None,
        "response-invalid",
        vec![("invalid-call", "test.read", json!({}))],
    );
    for _ in 0..2 {
        execution
            .persist_unexecuted_dynamic_failure(
                &lease,
                &result,
                0,
                crate::AiApplicationToolFailureCode::InvalidArguments,
            )
            .await
            .unwrap();
    }
    assert_eq!(
        *rejections.0.lock().unwrap(),
        vec![
            crate::AiApplicationToolFailureCode::InvalidArguments,
            crate::AiApplicationToolFailureCode::ToolCallLimitReached
        ]
    );
    assert_eq!(execution.state.lock().await.accepted_calls, 2);
    assert!(matches!(
        execution
            .persist_unexecuted_dynamic_failure(
                &lease,
                &result,
                0,
                crate::AiApplicationToolFailureCode::InvalidArguments
            )
            .await,
        Err(AiError::BudgetDenied)
    ));
    run.cancelled.store(true, Ordering::SeqCst);
    assert!(matches!(
        execution
            .persist_unexecuted_dynamic_failure(
                &lease,
                &result,
                0,
                crate::AiApplicationToolFailureCode::InvalidArguments
            )
            .await,
        Err(AiError::Conflict)
    ));
    assert_eq!(rejections.0.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn post_transport_dynamic_tool_limit_remains_provider_uncertainty() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(AiProviderCallResult::test_result(
            &lease,
            None,
            "response-dynamic-tool-limit",
            vec![
                ("dynamic-call-1", "test.read", json!({})),
                ("dynamic-call-2", "test.read", json!({})),
            ],
        ))])),
        delay: None,
    });
    let planner = Arc::new(TestDynamicPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });
    let coordinator_limits = AiReadOnlyAgentCoordinatorLimits::new(
        AiAgentLoopLimits::new(4, 1).expect("test loop limits should validate"),
        Duration::milliseconds(50),
    )
    .expect("test coordinator limits should validate");
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider,
        Arc::new(TestToolExecutor {
            expose_result: true,
        }),
        Arc::new(TestOutputWriter),
        Arc::new(ChatForbiddenBoundaries::default()),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner,
        coordinator_limits,
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a limit reached after dispatch must retain uncertainty");

    assert!(matches!(
        outcome,
        RecoveryRequired {
            phase: AiAgentRecoveryPhase::ProviderTurn,
            provider_turns: 0,
            total_tool_calls: 0,
        }
    ));
    assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
    assert_eq!(
        run.final_codes(),
        vec!["provider_turn_uncertain".to_owned()]
    );
    assert!(
        !run.final_codes()
            .iter()
            .any(|code| code == "provider_budget_denied")
    );
}

#[tokio::test]
async fn experimental_dynamic_turn_denies_rule_change_before_tool_execution() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(AiProviderCallResult::test_result(
            &lease,
            None,
            "response-dynamic-stale-rule",
            vec![("dynamic-call-stale", "test.read", json!({}))],
        ))])),
        delay: None,
    });
    let planner = Arc::new(TestDynamicPlanner {
        scope: test_scope(),
        route: test_route(),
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
        planner,
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("stale dynamic-tool rules should close for recovery");

    assert!(matches!(
        outcome,
        RecoveryRequired {
            phase: AiAgentRecoveryPhase::ProviderTurn,
            provider_turns: 0,
            total_tool_calls: 0,
        }
    ));
    assert_eq!(forbidden.tool_calls.load(Ordering::SeqCst), 0);
    assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
}
