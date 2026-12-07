//! Unit tests for dynamic tools, checkpoints, adoption, tool chaining, and recovery.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;
use time::Duration;
use uuid::Uuid;

use super::dynamic_tools::ReadOnlyDynamicToolExecution;
use super::tests_support::{
    AdoptionOnlyPlanner, ChangingRuleResolver, ChatForbiddenBoundaries, CheckpointClearedProvider,
    InvalidContinuationPlanner, RejectProviderCheckpoint, TestCheckpointAdopter,
    TestCheckpointWriter, TestDynamicPlanner, TestOutputWriter, TestPlanner, TestProviderExecutor,
    TestRuleResolver, TestRunControl, TestToolExecutor, adopted_read_only_checkpoint, coordinator,
    limits, limits_with_provider_turns, principal_reference, test_manifest, test_route, test_rules,
    test_scope,
};
#[cfg(feature = "provider-codex-app-server")]
use super::tests_support::{
    CanonicalDynamicPlanner, CanonicalDynamicProviderExecutor, canonical_dynamic_plan,
};
use super::{
    AiAdoptedReadOnlyToolBatch, AiAgentReadOnlyToolExecutor, AiAgentRecoveryPhase,
    AiReadOnlyAgentCoordinator, AiReadOnlyAgentCoordinatorLimits,
    AiReadOnlyAgentRunOutcome::{Completed, Failed, RecoveryRequired},
};
use crate::{
    AiAgentLoopGuard, AiAgentLoopLimits, AiAgentLoopTurn, AiAgentRuleResolution,
    AiApplicationToolCallContext, AiEgressCapability, AiError, AiPersistedApplicationToolCall,
    AiProviderCallResult, AiProviderDynamicToolExecution, AiRuleRunUsage, AiRunLease, AiRunState,
    AiToolResultEgressRoute,
};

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
            crate::AiDestinationTrust::Local,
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
        std::time::Duration::from_secs(1),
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

#[tokio::test]
async fn adopted_tool_batch_is_consumed_before_the_next_provider_call() {
    let base_lease = AiRunLease::test_running(principal_reference());
    let mut old_guard = AiAgentLoopGuard::new(
        &base_lease,
        AiAgentLoopLimits::new(4, 8).expect("test limits should validate"),
    );
    let old_result = AiProviderCallResult::test_result(
        &base_lease,
        None,
        "adopted-response",
        vec![("adopted-call", "test.read", json!({}))],
    );
    assert!(matches!(
        old_guard
            .observe_provider_turn(&old_result)
            .expect("old provider turn should bind"),
        AiAgentLoopTurn::ToolCalls { .. }
    ));
    let persisted = AiPersistedApplicationToolCall::test_completed(
        base_lease.clone(),
        "adopted-call",
        "test.read",
        Some(json!({"record": "safe"})),
        Some(test_manifest(&base_lease, AiEgressCapability::ToolResult)),
    );
    old_guard
        .observe_tool_result(&persisted)
        .expect("old tool result should bind");
    let continuation = old_guard
        .continuation()
        .expect("old complete batch should continue");
    let checkpoint_id = Uuid::new_v4();
    let claimed = base_lease.test_with_checkpoint(checkpoint_id);
    let adopter = Arc::new(TestCheckpointAdopter {
        adopted: {
            let resolution = AiAgentRuleResolution::new(
                test_rules(test_scope()),
                time::OffsetDateTime::now_utc(),
            )
            .expect("test rules should resolve");
            let rule_usage = AiRuleRunUsage::default()
                .accept_provider_with_web_searches(old_result.usage(), 0, &resolution)
                .and_then(|usage| usage.accept_tool_calls(1, &resolution))
                .expect("adopted usage should fit test rules");
            Mutex::new(Some(AiAdoptedReadOnlyToolBatch::new(
                checkpoint_id,
                old_guard.provider_turns(),
                old_guard.total_tool_calls(),
                test_scope(),
                continuation,
                resolution.rules().fingerprint().to_owned(),
                rule_usage,
            )))
        },
        consumed: AtomicBool::new(false),
    });
    let planner = Arc::new(AdoptionOnlyPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(CheckpointClearedProvider {
        response: Mutex::new(Some(AiProviderCallResult::test_result(
            &claimed,
            Some("adopted-response".to_owned()),
            "final-response",
            Vec::new(),
        ))),
    });
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider,
        Arc::new(TestToolExecutor {
            expose_result: true,
        }),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter),
        adopter.clone(),
        Arc::new(TestRuleResolver),
        planner.clone(),
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&claimed)
        .await
        .expect("adopted continuation should complete");

    assert!(matches!(
        outcome,
        Completed {
            provider_turns: 2,
            total_tool_calls: 1,
            ..
        }
    ));
    assert!(adopter.consumed.load(Ordering::SeqCst));
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 1);
    assert_eq!(run.final_states(), vec![AiRunState::Completed]);
}

#[tokio::test]
async fn exhausted_adopted_turn_limit_preserves_the_unconsumed_checkpoint() {
    let base_lease = AiRunLease::test_running(principal_reference());
    let checkpoint_id = Uuid::new_v4();
    let claimed = base_lease.test_with_checkpoint(checkpoint_id);
    let adopter = Arc::new(TestCheckpointAdopter {
        adopted: Mutex::new(Some(adopted_read_only_checkpoint(
            &base_lease,
            checkpoint_id,
        ))),
        consumed: AtomicBool::new(false),
    });
    let planner = Arc::new(AdoptionOnlyPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(CheckpointClearedProvider {
        response: Mutex::new(Some(AiProviderCallResult::test_result(
            &claimed,
            Some("adopted-response".to_owned()),
            "must-not-run",
            Vec::new(),
        ))),
    });
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        Arc::new(TestToolExecutor {
            expose_result: true,
        }),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter),
        adopter.clone(),
        Arc::new(TestRuleResolver),
        planner.clone(),
        limits_with_provider_turns(50, 1),
    );

    let outcome = coordinator
        .execute_claimed(&claimed)
        .await
        .expect("exhausted loop should close without consuming the checkpoint");

    assert_eq!(
        outcome,
        Failed {
            provider_turns: 1,
            total_tool_calls: 1,
        }
    );
    assert!(!adopter.consumed.load(Ordering::SeqCst));
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 0);
    assert!(
        provider
            .response
            .lock()
            .expect("test response lock should not be poisoned")
            .is_some()
    );
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
}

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
