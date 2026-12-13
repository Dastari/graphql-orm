//! Retained provider sessions, interrupts, deferral, and cleanup.

use super::*;

#[tokio::test]
async fn retained_watermark_advances_only_after_terminal_completion_and_failure_quarantines() {
    for fail_commit in [false, true] {
        let lease = AiRunLease::test_running(principal_reference());
        let run = Arc::new(TestRunControl::new());
        let descriptor = retained_descriptor();
        let claim = retained_claim(&lease, descriptor.clone());
        let provider = Arc::new(RetainedTestProviderExecutor {
            result: Mutex::new(Some(AiProviderCallResult::test_result(
                &lease,
                None,
                "response-retained-final",
                Vec::new(),
            ))),
            claim,
        });
        let planner = Arc::new(TestRetainedChatPlanner {
            scope: test_scope(),
            provider_session: crate::AiProviderSessionTurnPlan::new(descriptor, "c".repeat(64))
                .expect("retained turn plan should validate"),
        });
        let session_service = Arc::new(TestProviderSessionService {
            run: run.clone(),
            commits: AtomicUsize::new(0),
            cleanups: AtomicUsize::new(0),
            fail_commit,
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
        )
        .with_provider_session_service(session_service.clone());

        let outcome = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            coordinator.execute_claimed(&lease),
        )
        .await
        .expect("heartbeat must keep polling the inline lease owner")
        .expect("retained terminal turn should preserve completed output");

        assert!(matches!(outcome, Completed { .. }));
        assert_eq!(run.final_states(), vec![AiRunState::Completed]);
        assert_eq!(session_service.commits.load(Ordering::SeqCst), 1);
        assert_eq!(
            session_service.cleanups.load(Ordering::SeqCst),
            usize::from(fail_commit)
        );
    }
}

/// Work item 4.3: a message accepted while provider-session cleanup is
/// pending must converge without an operator.
///
/// While the run still has retry allowance it becomes durably
/// retry-scheduled, which is what survives a host restart: `claim_next`
/// reclaims queued and retry-scheduled runs, so the `Deferred` outcome is a
/// report rather than the delivery mechanism.
#[tokio::test]
async fn cleanup_pending_defers_through_a_durable_retry() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let descriptor = retained_descriptor();
    let planner = Arc::new(TestRetainedChatPlanner {
        scope: test_scope(),
        provider_session: crate::AiProviderSessionTurnPlan::new(descriptor, "c".repeat(64))
            .expect("retained turn plan should validate"),
    });
    let session_service = Arc::new(TestProviderSessionService {
        run: run.clone(),
        commits: AtomicUsize::new(0),
        cleanups: AtomicUsize::new(0),
        fail_commit: false,
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        Arc::new(DeferringRetainedProviderExecutor),
        forbidden.clone(),
        Arc::new(TestOutputWriter),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner,
        limits(50),
    )
    .with_provider_session_service(session_service);

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("a pending cleanup should defer rather than fail");
    assert!(matches!(
        outcome,
        Deferred {
            reason: AiProviderSessionDeferralReason::CleanupPending,
            ..
        }
    ));
    assert_eq!(
        run.scheduled_retry_codes(),
        vec!["provider_session_cleanup_pending".to_owned()],
        "the durable retry, not the reported outcome, is what converges"
    );
    assert!(
        run.final_states().is_empty(),
        "a deferral must not close the run"
    );
}

fn interrupted_retained_coordinator(
    settlement: crate::AiRunInterruptSettlement,
    settlement_fails: bool,
) -> (
    AiReadOnlyAgentCoordinator,
    Arc<InterruptSessionService>,
    Arc<PendingRetainedProviderExecutor>,
) {
    let run = Arc::new(TestRunControl::new());
    let descriptor = retained_descriptor();
    let planner = Arc::new(TestRetainedChatPlanner {
        scope: test_scope(),
        provider_session: crate::AiProviderSessionTurnPlan::new(descriptor, "c".repeat(64))
            .expect("retained turn plan should validate"),
    });
    let provider = Arc::new(PendingRetainedProviderExecutor {
        settlement,
        interrupts: AtomicUsize::new(0),
        run: run.clone(),
    });
    let session_service = Arc::new(InterruptSessionService {
        settlement_fails,
        ..InterruptSessionService::default()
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
    )
    .with_provider_session_service(session_service.clone());

    (coordinator, session_service, provider)
}

async fn interrupted_retained_run(
    settlement: crate::AiRunInterruptSettlement,
    lease: &AiRunLease,
    settlement_fails: bool,
) -> (
    Arc<InterruptSessionService>,
    Arc<PendingRetainedProviderExecutor>,
) {
    let (coordinator, session_service, provider) =
        interrupted_retained_coordinator(settlement, settlement_fails);

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        coordinator.execute_claimed(lease),
    )
    .await
    .expect("cancellation must keep polling the inline lease owner")
    .expect("an interrupted run should close as cancelled");
    assert!(matches!(outcome, Cancelled { .. }));
    assert_eq!(provider.interrupts.load(Ordering::SeqCst), 1);
    (session_service, provider)
}

/// A settled interrupt asks the durable boundary to keep the binding and
/// never routes through the invalidation funnel.
#[tokio::test]
async fn settled_interrupt_retains_the_provider_session_binding() {
    let lease = AiRunLease::test_running(principal_reference());
    let (service, _) =
        interrupted_retained_run(crate::AiRunInterruptSettlement::Settled, &lease, false).await;

    assert_eq!(service.settlements.load(Ordering::SeqCst), 1);
    assert_eq!(
        service.run_cleanups.load(Ordering::SeqCst),
        0,
        "a settled interrupt must not invalidate the retained thread"
    );
}

/// An acknowledged-but-unsettled interrupt still invalidates through the
/// disclosed cleanup funnel.
#[tokio::test]
async fn unsettled_interrupt_invalidates_the_provider_session_binding() {
    let lease = AiRunLease::test_running(principal_reference());
    let (service, _) = interrupted_retained_run(
        crate::AiRunInterruptSettlement::RequestedUnsettled,
        &lease,
        false,
    )
    .await;

    assert_eq!(service.settlements.load(Ordering::SeqCst), 0);
    assert_eq!(service.run_cleanups.load(Ordering::SeqCst), 1);
}

/// Uncertain persisted output demotes an adapter-proven settlement before
/// the durable boundary is ever asked to retain the binding.
#[tokio::test]
async fn uncertain_persisted_output_demotes_a_settled_interrupt() {
    let lease =
        AiRunLease::test_running(principal_reference()).test_with_checkpoint(Uuid::new_v4());
    let (coordinator, service, _) =
        interrupted_retained_coordinator(crate::AiRunInterruptSettlement::Settled, false);
    let guard = AiAgentLoopGuard::new(&lease, limits(50).loop_limits);
    coordinator
        .settle_interrupted_provider_session(
            &lease,
            &guard,
            crate::AiRunInterruptSettlement::Settled,
        )
        .await;

    assert_eq!(service.settlements.load(Ordering::SeqCst), 0);
    assert_eq!(service.run_cleanups.load(Ordering::SeqCst), 1);
}

/// A durable boundary that refuses the settlement falls back to the same
/// disclosed invalidation.
#[tokio::test]
async fn refused_durable_settlement_falls_back_to_invalidation() {
    let lease = AiRunLease::test_running(principal_reference());
    let (service, _) =
        interrupted_retained_run(crate::AiRunInterruptSettlement::Settled, &lease, true).await;

    assert_eq!(service.settlements.load(Ordering::SeqCst), 1);
    assert_eq!(service.run_cleanups.load(Ordering::SeqCst), 1);
}

/// Work item 4.3: once the bounded retry allowance is exhausted while
/// cleanup is still pending, the run must close as a visible failure rather
/// than being left to expire into `RecoveryRequired`, which is both
/// misclassified and stuck until an operator looks at it.
#[tokio::test]
async fn exhausted_cleanup_retries_converge_to_a_clean_visible_failure() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    run.retry_ceiling_reached.store(true, Ordering::SeqCst);
    let descriptor = retained_descriptor();
    let planner = Arc::new(TestRetainedChatPlanner {
        scope: test_scope(),
        provider_session: crate::AiProviderSessionTurnPlan::new(descriptor, "c".repeat(64))
            .expect("retained turn plan should validate"),
    });
    let session_service = Arc::new(TestProviderSessionService {
        run: run.clone(),
        commits: AtomicUsize::new(0),
        cleanups: AtomicUsize::new(0),
        fail_commit: false,
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        Arc::new(DeferringRetainedProviderExecutor),
        forbidden.clone(),
        Arc::new(TestOutputWriter),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner,
        limits(50),
    )
    .with_provider_session_service(session_service);

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("an exhausted retry allowance should still close the run");
    assert!(matches!(outcome, Failed { .. }));
    assert_eq!(run.final_states(), vec![AiRunState::Failed]);
    assert_eq!(
        run.final_codes(),
        vec!["provider_session_cleanup_unavailable".to_owned()]
    );
    assert!(
        run.scheduled_retry_codes().is_empty(),
        "no retry may be recorded once the allowance is exhausted"
    );
    // Nothing executed on this attempt, so the failure is provably clean
    // and the owner may author a new run for the same message.
    assert_eq!(
        crate::classify_run_retry(
            crate::AiRunRetryEvidence {
                terminal: crate::AiRunTerminalEvent::Failed,
                produced_assistant_output: false,
                provider_dispatch_possible: false,
                consequential_tool_dispatch_possible: false,
            },
            Some("provider_session_cleanup_unavailable"),
        ),
        crate::AiRunRetryAdmission::Allowed
    );
}

#[tokio::test]
async fn retained_turn_cancelled_after_output_never_advances_and_requires_cleanup() {
    let lease = AiRunLease::test_running(principal_reference());
    let run = Arc::new(TestRunControl::new());
    let descriptor = retained_descriptor();
    let provider = Arc::new(RetainedTestProviderExecutor {
        result: Mutex::new(Some(AiProviderCallResult::test_result(
            &lease,
            None,
            "response-retained-cancelled",
            Vec::new(),
        ))),
        claim: retained_claim(&lease, descriptor.clone()),
    });
    let planner = Arc::new(TestRetainedChatPlanner {
        scope: test_scope(),
        provider_session: crate::AiProviderSessionTurnPlan::new(descriptor, "c".repeat(64))
            .expect("retained turn plan should validate"),
    });
    let session_service = Arc::new(TestProviderSessionService {
        run: run.clone(),
        commits: AtomicUsize::new(0),
        cleanups: AtomicUsize::new(0),
        fail_commit: false,
    });
    let forbidden = Arc::new(ChatForbiddenBoundaries::default());
    let coordinator = AiReadOnlyAgentCoordinator::new(
        run.clone(),
        provider,
        forbidden.clone(),
        Arc::new(CancellingOutputWriter { run: run.clone() }),
        forbidden.clone(),
        Arc::new(TestCheckpointWriter),
        Arc::new(TestRuleResolver),
        planner,
        limits(50),
    )
    .with_provider_session_service(session_service.clone());

    let outcome = coordinator
        .execute_claimed(&lease)
        .await
        .expect("cancellation should retain its canonical outcome");

    assert!(matches!(outcome, Cancelled { .. }));
    assert!(run.final_states().is_empty());
    assert_eq!(session_service.commits.load(Ordering::SeqCst), 0);
    assert_eq!(session_service.cleanups.load(Ordering::SeqCst), 1);
}
