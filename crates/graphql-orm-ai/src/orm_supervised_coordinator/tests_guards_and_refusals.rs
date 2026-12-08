//! Guard, limit, pre-transport refusal, and rule-drift tests for the supervised coordinator.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::FixedClock;
use serde_json::json;
use time::Duration;
use uuid::Uuid;

use super::coordinator::AiSupervisedAgentCoordinator;
use super::heartbeat::{SupervisedProviderTurnFailure, classify_supervised_turn_failure};
use super::plan::AiSupervisedAgentTurnPlan;
use super::tests_support::{
    ChangingRuleResolver, TestApprovalStager, TestCheckpointControl, TestCheckpointWriter,
    TestOutputWriter, TestPlanner, TestProviderExecutor, TestRuleResolver, TestRunControl,
    adopted_checkpoint, limits, limits_with_provider_turns, principal_reference, test_route,
    test_rules, test_scope, unused_automatic, unused_resume,
};
use super::types::{AiSupervisedAgentCoordinatorLimits, AiSupervisedAgentRunOutcome};
use crate::{AiAgentLoopLimits, AiError, AiProviderCallPlan, AiRunLease, AiRunState};

#[tokio::test]
async fn pre_transport_budget_denial_is_a_certain_supervised_failure() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Err(AiError::PreTransportBudgetDenied)])),
        require_checkpoint_cleared: false,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    });
    let coordinator = AiSupervisedAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
        }),
        Arc::new(TestCheckpointControl {
            adopted: Mutex::new(None),
            consumed: AtomicBool::new(false),
        }),
        Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        }),
        unused_automatic(),
        unused_resume(),
        Arc::new(TestRuleResolver),
        Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        }),
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits(),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a supervised budget denial is a clean terminal failure");

    assert_eq!(
        outcome,
        AiSupervisedAgentRunOutcome::Failed {
            provider_turns: 0,
            total_tool_calls: 0,
        }
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.remaining_responses(), 0);
    assert_eq!(
        *provider.closed.lock().unwrap(),
        vec![(
            crate::AiProviderRunBinding::from_lease(&lease).unwrap(),
            crate::AiProviderRunCloseReason::Failed
        )]
    );
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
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
async fn pre_transport_provider_rejection_is_a_certain_supervised_failure() {
    for error in [
        AiError::PreTransportProviderFailed,
        AiError::PreTransportToolSourceUnavailable,
    ] {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::from([Err(error)])),
            require_checkpoint_cleared: false,
            calls: AtomicUsize::new(0),
            closed: Mutex::new(Vec::new()),
        });
        let coordinator = AiSupervisedAgentCoordinator::new(
            run.clone(),
            provider.clone(),
            Arc::new(TestOutputWriter),
            Arc::new(TestCheckpointWriter {
                provider_checkpoints: AtomicUsize::new(0),
            }),
            Arc::new(TestCheckpointControl {
                adopted: Mutex::new(None),
                consumed: AtomicBool::new(false),
            }),
            Arc::new(TestApprovalStager {
                calls: AtomicUsize::new(0),
                saw_checkpoint: AtomicBool::new(false),
            }),
            unused_automatic(),
            unused_resume(),
            Arc::new(TestRuleResolver),
            Arc::new(TestPlanner {
                scope: test_scope(),
                route: test_route(),
                continuation_count: AtomicUsize::new(0),
            }),
            Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
            limits(),
        );

        let outcome = coordinator
            .execute_claimed(&lease)
            .await
            .expect("a proven supervised pre-transport rejection should fail cleanly");

        assert_eq!(
            outcome,
            AiSupervisedAgentRunOutcome::Failed {
                provider_turns: 0,
                total_tool_calls: 0,
            }
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
        assert_eq!(provider.remaining_responses(), 0);
        assert_eq!(
            *provider.closed.lock().unwrap(),
            vec![(
                crate::AiProviderRunBinding::from_lease(&lease).unwrap(),
                crate::AiProviderRunCloseReason::Failed
            )]
        );
        assert_eq!(run.final_states(), vec![AiRunState::Failed]);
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

#[test]
fn retained_cleanup_deferral_keeps_the_supervised_turn_out_of_recovery() {
    assert!(matches!(
        classify_supervised_turn_failure(&AiError::ProviderSessionDeferred),
        SupervisedProviderTurnFailure::PreTransportProvider
    ));
}

#[tokio::test]
async fn parallel_supervised_calls_fail_without_staging_any_approval() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(
            crate::AiProviderCallResult::test_result(
                &lease,
                None,
                "parallel-response",
                vec![
                    ("write-call-1", "test.write", json!({"value": 1})),
                    ("write-call-2", "test.write", json!({"value": 2})),
                ],
            ),
        )])),
        require_checkpoint_cleared: false,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    });
    let stager = Arc::new(TestApprovalStager {
        calls: AtomicUsize::new(0),
        saw_checkpoint: AtomicBool::new(false),
    });
    let coordinator = AiSupervisedAgentCoordinator::new(
        run.clone(),
        provider,
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
        }),
        Arc::new(TestCheckpointControl {
            adopted: Mutex::new(None),
            consumed: AtomicBool::new(false),
        }),
        stager.clone(),
        unused_automatic(),
        unused_resume(),
        Arc::new(TestRuleResolver),
        Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        }),
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits(),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("parallel mutation request should close safely");

    assert_eq!(
        outcome,
        AiSupervisedAgentRunOutcome::Failed {
            provider_turns: 1,
            total_tool_calls: 2,
        }
    );
    assert_eq!(stager.calls.load(Ordering::SeqCst), 0);
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
}

#[tokio::test]
async fn final_allowed_provider_turn_cannot_stage_an_unfinishable_mutation() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(
            crate::AiProviderCallResult::test_result(
                &lease,
                None,
                "last-allowed-response",
                vec![("write-call", "test.write", json!({"value": 7}))],
            ),
        )])),
        require_checkpoint_cleared: false,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    });
    let stager = Arc::new(TestApprovalStager {
        calls: AtomicUsize::new(0),
        saw_checkpoint: AtomicBool::new(false),
    });
    let coordinator = AiSupervisedAgentCoordinator::new(
        run.clone(),
        provider,
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
        }),
        Arc::new(TestCheckpointControl {
            adopted: Mutex::new(None),
            consumed: AtomicBool::new(false),
        }),
        stager.clone(),
        unused_automatic(),
        unused_resume(),
        Arc::new(TestRuleResolver),
        Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        }),
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits_with_provider_turns(1),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("unfinishable mutation should close without human staging");

    assert_eq!(
        outcome,
        AiSupervisedAgentRunOutcome::Failed {
            provider_turns: 1,
            total_tool_calls: 1,
        }
    );
    assert_eq!(stager.calls.load(Ordering::SeqCst), 0);
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
}

#[tokio::test]
async fn rule_change_after_checkpoint_consumption_blocks_provider_transport() {
    let base = AiRunLease::test_running(principal_reference());
    let checkpoint_id = Uuid::new_v4();
    let claimed = base.test_with_checkpoint(checkpoint_id);
    let control = Arc::new(TestCheckpointControl {
        adopted: Mutex::new(Some(adopted_checkpoint(&base, checkpoint_id))),
        consumed: AtomicBool::new(false),
    });
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(
            crate::AiProviderCallResult::test_result(
                &claimed,
                Some("test-previous-response".to_owned()),
                "must-not-run",
                Vec::new(),
            ),
        )])),
        require_checkpoint_cleared: true,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    });
    let run = Arc::new(TestRunControl::new());
    let coordinator = AiSupervisedAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
        }),
        control.clone(),
        Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        }),
        unused_automatic(),
        unused_resume(),
        Arc::new(ChangingRuleResolver(AtomicUsize::new(0))),
        Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        }),
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits(),
    );

    let outcome = coordinator
        .execute_claimed(&claimed)
        .await
        .expect("changed rule should close without provider transport");

    assert_eq!(
        outcome,
        AiSupervisedAgentRunOutcome::Failed {
            provider_turns: 1,
            total_tool_calls: 1,
        }
    );
    assert!(control.consumed.load(Ordering::SeqCst));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.remaining_responses(), 1);
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
}

#[tokio::test]
async fn exhausted_turn_limit_preserves_the_unconsumed_checkpoint() {
    let base = AiRunLease::test_running(principal_reference());
    let checkpoint_id = Uuid::new_v4();
    let claimed = base.test_with_checkpoint(checkpoint_id);
    let control = Arc::new(TestCheckpointControl {
        adopted: Mutex::new(Some(adopted_checkpoint(&base, checkpoint_id))),
        consumed: AtomicBool::new(false),
    });
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(
            crate::AiProviderCallResult::test_result(
                &claimed,
                Some("test-previous-response".to_owned()),
                "must-not-run",
                Vec::new(),
            ),
        )])),
        require_checkpoint_cleared: true,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    });
    let run = Arc::new(TestRunControl::new());
    let coordinator = AiSupervisedAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
        }),
        control.clone(),
        Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        }),
        unused_automatic(),
        unused_resume(),
        Arc::new(TestRuleResolver),
        Arc::new(TestPlanner {
            scope: test_scope(),
            route: test_route(),
            continuation_count: AtomicUsize::new(0),
        }),
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits_with_provider_turns(1),
    );

    let outcome = coordinator
        .execute_claimed(&claimed)
        .await
        .expect("exhausted loop should close without consuming the checkpoint");

    assert_eq!(
        outcome,
        AiSupervisedAgentRunOutcome::Failed {
            provider_turns: 1,
            total_tool_calls: 1,
        }
    );
    assert!(!control.consumed.load(Ordering::SeqCst));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.remaining_responses(), 1);
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
}

#[test]
fn supervised_turn_rejects_a_read_only_provider_plan() {
    let lease = AiRunLease::test_running(principal_reference());
    let result = AiSupervisedAgentTurnPlan::new(
        AiProviderCallPlan::test_plan(&lease, test_scope(), false),
        test_route(),
        test_rules(test_scope()),
        false,
    );

    assert!(matches!(result, Err(AiError::InvalidInput(_))));
}

#[test]
fn limits_reject_unbounded_approval_waits() {
    let result = AiSupervisedAgentCoordinatorLimits::new(
        AiAgentLoopLimits::new(4, 8).expect("test loop limits should validate"),
        Duration::seconds(1),
        Duration::days(2),
        false,
    );

    assert!(matches!(result, Err(AiError::InvalidConfiguration(_))));
}
