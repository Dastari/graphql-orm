//! Unit tests for turn plan validation, pre-transport refusals, chat turns, and cancellation.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use serde_json::json;

use super::plan::AiReadOnlyAgentTurnMode;
use super::tests_support::{
    ChangingRuleResolver, ChatForbiddenBoundaries, GatedTestProviderExecutor, TestChatPlanner,
    TestCheckpointWriter, TestOutputWriter, TestProviderExecutor, TestRuleResolver, TestRunControl,
    limits, principal_reference, test_route, test_rules, test_scope,
};
use super::{
    AiAgentRecoveryPhase, AiReadOnlyAgentCoordinator,
    AiReadOnlyAgentRunOutcome::{Cancelled, Completed, Failed, RecoveryRequired},
    AiReadOnlyAgentTurnPlan, AiReadOnlyAgentTurnPlanner,
};
use crate::{
    AiAgentContinuation, AiError, AiProviderCallPlan, AiProviderCallResult, AiRunLease, AiRunState,
    AiScope,
};

#[test]
fn chat_turn_factory_accepts_only_exact_initial_tool_free_plans() {
    let lease = AiRunLease::test_running(principal_reference());
    let scope = test_scope();
    let plan = AiReadOnlyAgentTurnPlan::new_chat(
        AiProviderCallPlan::test_chat_plan(&lease, scope.clone()),
        test_rules(scope.clone()),
        false,
    )
    .expect("an exact initial tool-free plan should validate");
    let (_, _, _, mode, _, _, _, _) = plan.into_parts();
    assert!(matches!(mode, AiReadOnlyAgentTurnMode::ChatOnly));

    assert!(matches!(
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_plan(&lease, scope.clone(), false),
            test_rules(scope.clone()),
            false,
        ),
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_builtin_plan(&lease, scope.clone()),
            test_rules(scope.clone()),
            false,
        ),
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_chat_continuation_plan(&lease, scope.clone()),
            test_rules(scope.clone()),
            false,
        ),
        Err(AiError::InvalidInput(_))
    ));
    assert!(matches!(
        AiReadOnlyAgentTurnPlan::new_chat(
            AiProviderCallPlan::test_chat_plan(&lease, scope),
            test_rules(AiScope::new("test", "different-scope")),
            false,
        ),
        Err(AiError::InvalidInput(_))
    ));
}

#[test]
fn retained_dynamic_tool_factory_accepts_validated_provider_builtins() {
    let lease = AiRunLease::test_running(principal_reference());
    let scope = test_scope();
    let provider_call = AiProviderCallPlan::test_dynamic_builtin_plan(&lease, scope.clone());

    let plan = AiReadOnlyAgentTurnPlan::new_experimental_dynamic_tools(
        provider_call,
        test_route(),
        test_rules(scope),
        false,
    )
    .expect("a validated hosted built-in may coexist with retained dynamic tools");
    let (_, _, _, mode, _, _, _, _) = plan.into_parts();
    assert!(matches!(
        mode,
        AiReadOnlyAgentTurnMode::ExperimentalDynamicTools(_)
    ));
}

struct BudgetDeniedChatPlanner;

#[async_trait]
impl AiReadOnlyAgentTurnPlanner for BudgetDeniedChatPlanner {
    async fn initial_plan(&self, _: &AiRunLease) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        Err(AiError::BudgetDenied)
    }

    async fn continuation_plan(
        &self,
        _: &AiRunLease,
        _: u32,
        _: AiAgentContinuation,
    ) -> Result<AiReadOnlyAgentTurnPlan, AiError> {
        Err(AiError::BudgetDenied)
    }
}

#[tokio::test]
async fn initial_planner_error_records_its_variant_and_admits_retry() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::new()),
        delay: None,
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
        Arc::new(BudgetDeniedChatPlanner),
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a planner refusal is a clean terminal failure");

    assert!(matches!(
        outcome,
        Failed {
            provider_turns: 0,
            total_tool_calls: 0,
        }
    ));
    let code = "initial_plan_failed:budget_denied";
    assert_eq!(run.final_codes(), vec![code.to_owned()]);
    assert_eq!(provider.remaining_responses(), 0);
    assert_eq!(
        crate::classify_run_retry(
            crate::AiRunRetryEvidence {
                terminal: crate::AiRunTerminalEvent::Failed,
                produced_assistant_output: false,
                provider_dispatch_possible: false,
                consequential_tool_dispatch_possible: false,
            },
            Some(code),
        ),
        crate::AiRunRetryAdmission::Allowed
    );
}

#[tokio::test]
async fn pre_transport_budget_denial_fails_cleanly_instead_of_requiring_recovery() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Err(AiError::PreTransportBudgetDenied)])),
        delay: None,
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
        planner,
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a budget denial is a clean terminal failure");

    assert!(matches!(
        outcome,
        Failed {
            provider_turns: 0,
            total_tool_calls: 0,
        }
    ));
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
    assert_eq!(run.final_codes(), vec!["provider_budget_denied".to_owned()]);
    assert!(run.scheduled_retry_codes().is_empty());
    assert_eq!(provider.remaining_responses(), 0);
    assert_eq!(forbidden.tool_calls.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.provider_checkpoints.load(Ordering::SeqCst), 0);
    // A certain pre-transport refusal is safe to author again once
    // capacity exists, so the terminal-event failure record admits retry.
    assert_eq!(
        crate::classify_run_retry(
            crate::AiRunRetryEvidence {
                terminal: crate::AiRunTerminalEvent::Failed,
                produced_assistant_output: false,
                provider_dispatch_possible: false,
                consequential_tool_dispatch_possible: false,
            },
            Some("provider_budget_denied"),
        ),
        crate::AiRunRetryAdmission::Allowed
    );
}

#[tokio::test]
async fn pre_transport_provider_rejection_fails_cleanly_and_is_retryable() {
    for error in [
        AiError::PreTransportProviderFailed,
        AiError::PreTransportToolSourceUnavailable,
    ] {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Err(error)])),
            delay: None,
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
            planner,
            limits(50),
        );

        let outcome = coordinator
            .execute_claimed(&lease)
            .await
            .expect("a proven pre-transport rejection is a clean terminal failure");

        assert_eq!(
            outcome,
            Failed {
                provider_turns: 0,
                total_tool_calls: 0,
            }
        );
        assert_eq!(run.final_states(), vec![AiRunState::Failed]);
        assert_eq!(
            run.final_codes(),
            vec!["provider_pre_transport_failed".to_owned()]
        );
        assert!(run.scheduled_retry_codes().is_empty());
        assert_eq!(provider.remaining_responses(), 0);
        assert_eq!(forbidden.tool_calls.load(Ordering::SeqCst), 0);
        assert_eq!(forbidden.provider_checkpoints.load(Ordering::SeqCst), 0);
        assert_eq!(
            crate::classify_run_retry(
                crate::AiRunRetryEvidence {
                    terminal: crate::AiRunTerminalEvent::Failed,
                    produced_assistant_output: false,
                    provider_dispatch_possible: false,
                    consequential_tool_dispatch_possible: false,
                },
                Some("provider_pre_transport_failed"),
            ),
            crate::AiRunRetryAdmission::Allowed
        );
    }
}

#[tokio::test]
async fn metered_stateless_native_item_refusal_is_failed_and_retryable() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Err(AiError::StatelessNativeItemRejected)])),
        delay: None,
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
        planner,
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a proof-bearing native-item refusal should fail cleanly");

    assert_eq!(
        outcome,
        Failed {
            provider_turns: 0,
            total_tool_calls: 0,
        }
    );
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
    assert_eq!(
        run.final_codes(),
        vec!["provider_native_item_rejected".to_owned()]
    );
    assert_eq!(provider.remaining_responses(), 0);
    assert_eq!(forbidden.tool_calls.load(Ordering::SeqCst), 0);
    assert_eq!(forbidden.provider_checkpoints.load(Ordering::SeqCst), 0);
    assert_eq!(
        crate::classify_run_retry(
            crate::AiRunRetryEvidence {
                terminal: crate::AiRunTerminalEvent::Failed,
                produced_assistant_output: false,
                provider_dispatch_possible: false,
                consequential_tool_dispatch_possible: false,
            },
            Some("provider_native_item_rejected"),
        ),
        crate::AiRunRetryAdmission::Allowed
    );
}

#[tokio::test]
async fn generic_budget_denial_cannot_claim_pre_transport_certainty() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Err(AiError::BudgetDenied)])),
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
        planner,
        limits(50),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a generic denial must preserve possible transport uncertainty");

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
}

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
