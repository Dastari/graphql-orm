//! Lifecycle tests for supervised approval staging, automatic mutations, and checkpoint continuations.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::FixedClock;
use serde_json::json;
use uuid::Uuid;

use super::coordinator::AiSupervisedAgentCoordinator;
use super::plan::AiSupervisedAgentTurnPlanner;
use super::tests_support::{
    RetainedSupervisedPlanner, RetainedSupervisedProviderExecutor,
    RetainedSupervisedSessionService, TestApprovalStager, TestAutomaticCheckpointControl,
    TestAutomaticCheckpointWriter, TestAutomaticPlanner, TestCheckpointControl,
    TestCheckpointWriter, TestOutputWriter, TestPlanner, TestProviderExecutor, TestResumeExecutor,
    TestRuleResolver, TestRunControl, TestSubscriptionCheckpointControl,
    TestSuccessfulAutomaticExecutor, adopted_checkpoint, adopted_subscription_checkpoint, limits,
    principal_reference, retained_claim, retained_descriptor, test_route, test_rules, test_scope,
    unused_automatic, unused_resume,
};
use super::types::AiSupervisedAgentRunOutcome;
use crate::{
    AiAgentRecoveryPhase, AiAgentRuleResolution, AiRuleRunUsage, AiRunLease, AiRunState,
    AiSupervisedResumeOutcome,
};

#[tokio::test]
async fn approved_retained_continuation_reclaims_then_commits_terminal_turn() {
    let base = AiRunLease::test_running(principal_reference());
    let checkpoint_id = Uuid::new_v4();
    let claimed = base.test_with_checkpoint(checkpoint_id);
    let control = Arc::new(TestCheckpointControl {
        adopted: Mutex::new(Some(adopted_checkpoint(&base, checkpoint_id))),
        consumed: AtomicBool::new(false),
    });
    let descriptor = retained_descriptor();
    let claim = retained_claim(&claimed, descriptor.clone());
    let reclaimed = Arc::new(AtomicBool::new(false));
    let provider = Arc::new(RetainedSupervisedProviderExecutor {
        result: Mutex::new(Some(crate::AiProviderCallResult::test_result(
            &claimed,
            Some("test-previous-response".to_owned()),
            "supervised-retained-final",
            Vec::new(),
        ))),
        claim: claim.clone(),
        reclaimed: reclaimed.clone(),
        calls: AtomicUsize::new(0),
    });
    let run = Arc::new(TestRunControl::new());
    let sessions = Arc::new(RetainedSupervisedSessionService {
        claim: Mutex::new(Some(claim)),
        run: run.clone(),
        reclaimed,
        commits: AtomicUsize::new(0),
        cleanups: AtomicUsize::new(0),
    });
    let planner = Arc::new(RetainedSupervisedPlanner {
        scope: test_scope(),
        route: test_route(),
        provider_session: crate::AiProviderSessionTurnPlan::new(descriptor, "c".repeat(64))
            .expect("retained plan should validate"),
        continuation_count: AtomicUsize::new(0),
    });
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
        planner.clone(),
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits(),
    )
    .with_provider_session_service(sessions.clone());

    let outcome = coordinator
        .execute_claimed(&claimed)
        .await
        .expect("retained supervised continuation should complete");

    assert!(
        matches!(
            outcome,
            AiSupervisedAgentRunOutcome::Completed {
                provider_turns: 2,
                total_tool_calls: 1,
                ..
            }
        ),
        "unexpected outcome: {outcome:?}; provider calls {}; reclaimed {}; final states {:?}",
        provider.calls.load(Ordering::SeqCst),
        sessions.reclaimed.load(Ordering::SeqCst),
        run.final_states(),
    );
    assert!(control.consumed.load(Ordering::SeqCst));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 1);
    assert_eq!(sessions.commits.load(Ordering::SeqCst), 1);
    assert_eq!(sessions.cleanups.load(Ordering::SeqCst), 0);
    assert_eq!(run.final_states(), vec![AiRunState::Completed]);
}

#[tokio::test]
async fn automatic_mutation_checkpoints_once_and_continues_to_final_output() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([
            Ok(crate::AiProviderCallResult::test_result(
                &lease,
                None,
                "automatic-response",
                vec![("automatic-call", "test.write", json!({"value": 7}))],
            )),
            Ok(crate::AiProviderCallResult::test_result(
                &lease,
                Some("automatic-response".to_owned()),
                "automatic-completed-response",
                Vec::new(),
            )),
        ])),
        require_checkpoint_cleared: true,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    });
    let checkpoints = Arc::new(TestAutomaticCheckpointWriter {
        provider_checkpoints: AtomicUsize::new(0),
        automatic_checkpoints: AtomicUsize::new(0),
    });
    let automatic = Arc::new(TestSuccessfulAutomaticExecutor {
        calls: AtomicUsize::new(0),
    });
    let planner = Arc::new(TestAutomaticPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });
    let planned = planner
        .initial_plan(&lease)
        .await
        .expect("automatic initial plan should validate");
    let resolution =
        AiAgentRuleResolution::new(test_rules(test_scope()), time::OffsetDateTime::now_utc())
            .expect("automatic test rules should resolve");
    planned
        .provider_call
        .project_supervised_rule_usage(&resolution, AiRuleRunUsage::default(), false)
        .expect("automatic initial plan should satisfy rules");
    let coordinator = AiSupervisedAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        Arc::new(TestOutputWriter),
        checkpoints.clone(),
        Arc::new(TestAutomaticCheckpointControl {
            consumed: AtomicBool::new(false),
        }),
        Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        }),
        automatic.clone(),
        unused_resume(),
        Arc::new(TestRuleResolver),
        planner.clone(),
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits(),
    );

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("automatic mutation should continue to final output");

    assert!(matches!(
        outcome,
        AiSupervisedAgentRunOutcome::Completed {
            provider_turns: 2,
            total_tool_calls: 1,
            ..
        }
    ));
    assert_eq!(automatic.calls.load(Ordering::SeqCst), 1);
    assert_eq!(provider.calls.load(Ordering::SeqCst), 2);
    assert_eq!(checkpoints.provider_checkpoints.load(Ordering::SeqCst), 2);
    assert_eq!(checkpoints.automatic_checkpoints.load(Ordering::SeqCst), 1);
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        *provider.closed.lock().unwrap(),
        vec![(
            crate::AiProviderRunBinding::from_lease(&lease).unwrap(),
            crate::AiProviderRunCloseReason::Completed
        )]
    );
    assert_eq!(run.final_states(), vec![AiRunState::Completed]);
}

#[tokio::test]
async fn provider_turn_is_checkpointed_before_one_approval_is_staged() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(
            crate::AiProviderCallResult::test_result(
                &lease,
                None,
                "supervised-response",
                vec![("write-call", "test.write", json!({"value": 7}))],
            ),
        )])),
        require_checkpoint_cleared: false,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    });
    let checkpoints = Arc::new(TestCheckpointWriter {
        provider_checkpoints: AtomicUsize::new(0),
    });
    let stager = Arc::new(TestApprovalStager {
        calls: AtomicUsize::new(0),
        saw_checkpoint: AtomicBool::new(false),
    });
    let coordinator = AiSupervisedAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        Arc::new(TestOutputWriter),
        checkpoints.clone(),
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
        .expect("supervised turn should wait for approval");

    assert!(matches!(
        outcome,
        AiSupervisedAgentRunOutcome::WaitingApproval {
            provider_turns: 1,
            total_tool_calls: 1,
            ..
        }
    ));
    assert_eq!(checkpoints.provider_checkpoints.load(Ordering::SeqCst), 1);
    assert_eq!(stager.calls.load(Ordering::SeqCst), 1);
    assert!(stager.saw_checkpoint.load(Ordering::SeqCst));
    assert!(run.final_states().is_empty());
    assert_eq!(
        *provider.closed.lock().unwrap(),
        vec![(
            crate::AiProviderRunBinding::from_lease(&lease).unwrap(),
            crate::AiProviderRunCloseReason::Parked
        )]
    );
}

#[tokio::test]
async fn adopted_mutation_result_is_consumed_before_the_next_provider_turn() {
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
                "supervised-final-response",
                Vec::new(),
            ),
        )])),
        require_checkpoint_cleared: true,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    });
    let run = Arc::new(TestRunControl::new());
    let planner = Arc::new(TestPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });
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
        planner.clone(),
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits(),
    );

    let outcome = coordinator
        .execute_claimed(&claimed)
        .await
        .expect("adopted supervised result should continue once");

    assert!(matches!(
        outcome,
        AiSupervisedAgentRunOutcome::Completed {
            provider_turns: 2,
            total_tool_calls: 1,
            ..
        }
    ));
    assert!(control.consumed.load(Ordering::SeqCst));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        *provider.closed.lock().unwrap(),
        vec![(
            crate::AiProviderRunBinding::from_lease(&claimed).unwrap(),
            crate::AiProviderRunCloseReason::Completed
        )]
    );
    assert_eq!(run.final_states(), vec![AiRunState::Completed]);
}

#[tokio::test]
async fn resumed_subscription_cannot_bypass_approval_required_mutation_policy() {
    let base = AiRunLease::test_running(principal_reference());
    let checkpoint_id = Uuid::new_v4();
    let claimed = base.test_with_checkpoint(checkpoint_id);
    let control = Arc::new(TestSubscriptionCheckpointControl {
        adopted: Mutex::new(Some(adopted_subscription_checkpoint(&base, checkpoint_id))),
        consumed: AtomicBool::new(false),
    });
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(
            crate::AiProviderCallResult::test_result(
                &claimed,
                Some("test-previous-response".to_owned()),
                "subscription-resume-response",
                vec![("write-after-event", "test.write", json!({"value": 7}))],
            ),
        )])),
        require_checkpoint_cleared: true,
        calls: AtomicUsize::new(0),
        closed: Mutex::new(Vec::new()),
    });
    let run = Arc::new(TestRunControl::new());
    let planner = Arc::new(TestPlanner {
        scope: test_scope(),
        route: test_route(),
        continuation_count: AtomicUsize::new(0),
    });
    let stager = Arc::new(TestApprovalStager {
        calls: AtomicUsize::new(0),
        saw_checkpoint: AtomicBool::new(false),
    });
    let coordinator = AiSupervisedAgentCoordinator::new(
        run.clone(),
        provider.clone(),
        Arc::new(TestOutputWriter),
        Arc::new(TestCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
        }),
        control.clone(),
        stager.clone(),
        unused_automatic(),
        unused_resume(),
        Arc::new(TestRuleResolver),
        planner.clone(),
        Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
        limits(),
    );

    let outcome = coordinator
        .execute_claimed(&claimed)
        .await
        .expect("resumed subscription should retain mutation classification");

    assert!(matches!(
        outcome,
        AiSupervisedAgentRunOutcome::WaitingApproval {
            provider_turns: 2,
            total_tool_calls: 2,
            ..
        }
    ));
    assert!(control.consumed.load(Ordering::SeqCst));
    assert_eq!(provider.calls.load(Ordering::SeqCst), 1);
    assert_eq!(stager.calls.load(Ordering::SeqCst), 1);
    assert!(stager.saw_checkpoint.load(Ordering::SeqCst));
    assert_eq!(planner.continuation_count.load(Ordering::SeqCst), 1);
    assert!(run.final_states().is_empty());
}

#[tokio::test]
async fn ambiguous_approved_mutation_never_reenters_the_provider() {
    let lease = AiRunLease::test_running(principal_reference());
    let claim =
        crate::AiApprovedRunClaim::test_claim(lease.test_with_state(AiRunState::WaitingTool));
    let provider = Arc::new(TestProviderExecutor {
        responses: Mutex::new(VecDeque::from([Ok(
            crate::AiProviderCallResult::test_result(&lease, None, "must-not-run", Vec::new()),
        )])),
        require_checkpoint_cleared: false,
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
        Arc::new(TestCheckpointControl {
            adopted: Mutex::new(None),
            consumed: AtomicBool::new(false),
        }),
        Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        }),
        unused_automatic(),
        Arc::new(TestResumeExecutor {
            outcome: Mutex::new(Some(AiSupervisedResumeOutcome::RecoveryRequired {
                tool_call_id: claim.tool_call_id(),
                provider_turns: 3,
                total_tool_calls: 2,
            })),
        }),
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
        .execute_approved_claim(&claim)
        .await
        .expect("ambiguous mutation should already be durably closed");

    assert_eq!(
        outcome,
        AiSupervisedAgentRunOutcome::RecoveryRequired {
            phase: AiAgentRecoveryPhase::ApplicationTool,
            provider_turns: 3,
            total_tool_calls: 2,
        }
    );
    assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    assert_eq!(provider.remaining_responses(), 1);
    assert!(run.final_states().is_empty());
    assert_eq!(
        *provider.closed.lock().unwrap(),
        vec![(
            crate::AiProviderRunBinding::from_lease(claim.lease()).unwrap(),
            crate::AiProviderRunCloseReason::RecoveryRequired
        )]
    );
}
