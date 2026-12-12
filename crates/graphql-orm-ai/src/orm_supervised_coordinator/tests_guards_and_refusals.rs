//! Unit tests covering pre-transport refusals, loop/rule guards, and
//! subscription admission and policy fencing in the supervised coordinator.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use agql_auth::FixedClock;
use async_trait::async_trait;
use serde_json::json;
use uuid::Uuid;

use super::completion::{SupervisedProviderTurnFailure, classify_supervised_turn_failure};
use super::tests_support::{
    ChangingRuleResolver, RetainedSupervisedPlanner, RetainedSupervisedProviderExecutor,
    RetainedSupervisedSessionService, TestApprovalStager, TestCheckpointControl,
    TestCheckpointWriter, TestOutputWriter, TestPlanner, TestProviderExecutor, TestRuleResolver,
    TestRunControl, TestSubscriptionCheckpointControl, adopted_checkpoint,
    adopted_subscription_checkpoint, limits, limits_with_provider_turns, principal_reference,
    retained_claim, retained_descriptor, test_route, test_scope, unused_automatic, unused_resume,
};
use super::{
    AiAgentSupervisedCheckpointControl, AiSupervisedAgentCoordinator, AiSupervisedAgentRunOutcome,
};
use crate::{AiAdoptedSupervisedToolBatch, AiError, AiRunLease, AiRunState};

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

/// Subscription checkpoint control whose final durable-wait admission
/// refuses `test-call` once `refuse` is set.
struct GatedSubscriptionCheckpointControl {
    inner: TestSubscriptionCheckpointControl,
    refuse: Arc<AtomicBool>,
    refuse_on_consume: bool,
    admissions: AtomicUsize,
}

#[async_trait]
impl AiAgentSupervisedCheckpointControl for GatedSubscriptionCheckpointControl {
    async fn adopt(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
        self.inner.adopt(lease).await
    }

    async fn consume(
        &self,
        lease: &AiRunLease,
        adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        self.inner.consume(lease, adopted).await
    }

    async fn adopt_subscription(
        &self,
        lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        self.inner.adopt_subscription(lease).await
    }

    async fn consume_subscription(
        &self,
        lease: &AiRunLease,
        adopted: &crate::AiAdoptedReadOnlyToolBatch,
    ) -> Result<AiRunLease, AiError> {
        let consumed = self.inner.consume_subscription(lease, adopted).await;
        if self.refuse_on_consume {
            self.refuse.store(true, Ordering::SeqCst);
        }
        consumed
    }

    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        self.admissions.fetch_add(1, Ordering::SeqCst);
        Ok(if self.refuse.load(Ordering::SeqCst) {
            vec![crate::AiWithheldSubscriptionResult::new(
                "test-call",
                crate::AiSubscriptionResultRefusal::AuthorityRevoked,
            )]
        } else {
            Vec::new()
        })
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        self.inner
            .subscription_adoption_egress_denied_closed(lease)
            .await
    }
}

/// The final durable-wait admission runs after consumption, the
/// post-consumption rule resolution and the provider-session reclaim,
/// immediately before provider dispatch. A change committed during
/// consumption, or during the reclaim of a retained session (which is
/// then cleaned up), refuses the resumed delivery and nothing reaches the
/// provider.
#[tokio::test]
async fn a_change_after_consumption_or_reclaim_refuses_the_resumed_subscription() {
    for retained in [false, true] {
        let base = AiRunLease::test_running(principal_reference());
        let checkpoint_id = Uuid::new_v4();
        let claimed = base.test_with_checkpoint(checkpoint_id);
        let run = Arc::new(TestRunControl::new());
        let reclaimed = Arc::new(AtomicBool::new(false));
        let refuse = if retained {
            reclaimed.clone()
        } else {
            Arc::new(AtomicBool::new(false))
        };
        let control = Arc::new(GatedSubscriptionCheckpointControl {
            inner: TestSubscriptionCheckpointControl {
                adopted: Mutex::new(Some(adopted_subscription_checkpoint(&base, checkpoint_id))),
                consumed: AtomicBool::new(false),
            },
            refuse,
            refuse_on_consume: !retained,
            admissions: AtomicUsize::new(0),
        });
        let stager = Arc::new(TestApprovalStager {
            calls: AtomicUsize::new(0),
            saw_checkpoint: AtomicBool::new(false),
        });
        let checkpoints = Arc::new(TestCheckpointWriter {
            provider_checkpoints: AtomicUsize::new(0),
        });
        let (coordinator, provider_calls, sessions) = if retained {
            let descriptor = retained_descriptor();
            let claim = retained_claim(&claimed, descriptor.clone());
            let provider = Arc::new(RetainedSupervisedProviderExecutor {
                result: Mutex::new(None),
                claim: claim.clone(),
                reclaimed: reclaimed.clone(),
                calls: AtomicUsize::new(0),
            });
            let sessions = Arc::new(RetainedSupervisedSessionService {
                claim: Mutex::new(Some(claim)),
                run: run.clone(),
                reclaimed: reclaimed.clone(),
                commits: AtomicUsize::new(0),
                cleanups: AtomicUsize::new(0),
            });
            let coordinator = AiSupervisedAgentCoordinator::new(
                run.clone(),
                provider.clone(),
                Arc::new(TestOutputWriter),
                checkpoints,
                control.clone(),
                stager,
                unused_automatic(),
                unused_resume(),
                Arc::new(TestRuleResolver),
                Arc::new(RetainedSupervisedPlanner {
                    scope: test_scope(),
                    route: test_route(),
                    provider_session: crate::AiProviderSessionTurnPlan::new(
                        descriptor,
                        "c".repeat(64),
                    )
                    .expect("retained plan should validate"),
                    continuation_count: AtomicUsize::new(0),
                }),
                Arc::new(FixedClock::new(time::OffsetDateTime::now_utc())),
                limits(),
            )
            .with_provider_session_service(sessions.clone());
            let calls: Box<dyn Fn() -> usize> =
                Box::new(move || provider.calls.load(Ordering::SeqCst));
            (coordinator, calls, Some(sessions))
        } else {
            let provider = Arc::new(TestProviderExecutor {
                responses: Mutex::new(VecDeque::new()),
                require_checkpoint_cleared: true,
                calls: AtomicUsize::new(0),
                closed: Mutex::new(Vec::new()),
            });
            let coordinator = AiSupervisedAgentCoordinator::new(
                run.clone(),
                provider.clone(),
                Arc::new(TestOutputWriter),
                checkpoints,
                control.clone(),
                stager,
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
            let calls: Box<dyn Fn() -> usize> =
                Box::new(move || provider.calls.load(Ordering::SeqCst));
            (coordinator, calls, None)
        };
        let outcome = coordinator
            .execute_claimed(&claimed)
            .await
            .expect("a refused delivery closes the run");
        assert!(
            matches!(outcome, AiSupervisedAgentRunOutcome::Failed { .. }),
            "retained {retained}: {outcome:?}"
        );
        assert!(control.inner.consumed.load(Ordering::SeqCst));
        assert_eq!(control.admissions.load(Ordering::SeqCst), 1);
        assert_eq!(run.final_states(), vec![AiRunState::Failed]);
        assert_eq!(
            run.final_codes(),
            vec![(
                "subscription_authority_revoked".to_owned(),
                Some("subscription_authority_revoked".to_owned())
            )]
        );
        assert_eq!(provider_calls(), 0, "nothing reached the provider");
        if let Some(sessions) = sessions {
            assert!(sessions.reclaimed.load(Ordering::SeqCst));
            assert_eq!(sessions.cleanups.load(Ordering::SeqCst), 1);
        }
    }
}

/// Checkpoint control whose subscription adoption fails with one fixed
/// error, as a wait service does for a removed or replaced capability.
struct RefusingSubscriptionCheckpointControl {
    stale: bool,
}

#[async_trait]
impl AiAgentSupervisedCheckpointControl for RefusingSubscriptionCheckpointControl {
    async fn admit_subscription_results(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Vec<crate::AiWithheldSubscriptionResult>, AiError> {
        Ok(Vec::new())
    }

    async fn subscription_adoption_egress_denied_closed(
        &self,
        _lease: &AiRunLease,
    ) -> Result<bool, AiError> {
        Ok(false)
    }

    async fn adopt(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<AiAdoptedSupervisedToolBatch>, AiError> {
        Ok(None)
    }

    async fn consume(
        &self,
        _lease: &AiRunLease,
        _adopted: &AiAdoptedSupervisedToolBatch,
    ) -> Result<AiRunLease, AiError> {
        Err(AiError::Conflict)
    }

    async fn adopt_subscription(
        &self,
        _lease: &AiRunLease,
    ) -> Result<Option<crate::AiAdoptedReadOnlyToolBatch>, AiError> {
        Err(if self.stale {
            AiError::InvalidInput(crate::AI_CAPABILITY_STALE.to_owned())
        } else {
            AiError::Conflict
        })
    }
}

/// A resumed subscription whose capability became stale records
/// `capability_stale` as its durable recovery code; every other adoption
/// failure keeps the generic code.
#[tokio::test]
async fn a_stale_subscription_at_adoption_records_capability_stale() {
    for (stale, expected) in [
        (true, "capability_stale"),
        (false, "classified_mutation_checkpoint_adoption_failed"),
    ] {
        let base = AiRunLease::test_running(principal_reference());
        let claimed = base.test_with_checkpoint(Uuid::new_v4());
        let provider = Arc::new(TestProviderExecutor {
            responses: Mutex::new(VecDeque::new()),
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
            Arc::new(RefusingSubscriptionCheckpointControl { stale }),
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
            .execute_claimed(&claimed)
            .await
            .expect("a refused adoption closes the run");
        assert!(
            matches!(
                outcome,
                AiSupervisedAgentRunOutcome::RecoveryRequired { .. }
            ),
            "{outcome:?}"
        );
        assert_eq!(run.final_states(), vec![AiRunState::RecoveryRequired]);
        assert_eq!(
            run.final_codes(),
            vec![(expected.to_owned(), Some(expected.to_owned()))]
        );
        assert_eq!(provider.calls.load(Ordering::SeqCst), 0);
    }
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
