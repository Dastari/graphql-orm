//! Claim-time quarantine and the claim race between workers.
use super::*;

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn quarantining_invalid_subscription_wait_unsettles_pending_turn_end_triage() {
    use crate::{
        AiAccessDecision, AiAccessPolicy, AiScope, AiSessionAction, AiSessionId,
        AiSessionSettledOverride, AiSessionTriageService, OrmAiSessionTriageService,
        SettleAiSessionInput,
    };

    struct AllowTriage;

    #[async_trait]
    impl AiAccessPolicy for AllowTriage {
        async fn can_access_scope(
            &self,
            _: &AuthPrincipal,
            _: &AiScope,
            _: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("sub-wait-quarantine-triage-test", "v1")
        }

        async fn can_access_session(
            &self,
            _: &AuthPrincipal,
            _: AiSessionId,
            _: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("sub-wait-quarantine-triage-test", "v1")
        }
    }

    let fixture = wait_fixture().await;
    let parked = fixture
        .register_mode(false)
        .await
        .expect("subscription wait should park");
    let run = AiRunRecord::find_by_id(&fixture.database, &parked.run_id().0)
        .await
        .expect("run lookup")
        .expect("parked run should exist");
    let session_id = run.session_id;
    let triage = OrmAiSessionTriageService::new(
        fixture.database.clone(),
        Arc::new(AllowTriage),
        fixture.clock.clone(),
    );
    let pending = triage
        .settle_session(&fixture.principal, SettleAiSessionInput { session_id })
        .await
        .expect("waiting_subscription session should record PendingTurnEnd");
    assert_eq!(
        pending.settled_override,
        Some(AiSessionSettledOverride::PendingTurnEnd)
    );

    // Break the parked waiter graph so claim_next quarantines both the waiter
    // and the WaitingSubscription run into RecoveryRequired.
    fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.compare_and_swap::<AiRunRecord>(
                    &run.id,
                    run.row_version,
                    AiRunRecordWhereInput::default(),
                    UpdateAiRunRecordInput {
                        latest_checkpoint_id: Some(None),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("test corruption should commit");

    let claimed = fixture
        .service
        .claim_next("quarantine-wait-triage-worker")
        .await
        .expect("claim_next should quarantine invalid waiter graph cleanly");
    assert!(claimed.is_none());

    let quarantined = AiRunRecord::find_by_id(&fixture.database, &parked.run_id().0)
        .await
        .expect("run lookup")
        .expect("run should exist");
    assert_eq!(quarantined.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        quarantined.error_code.as_deref(),
        Some("subscription_wait_graph_invalid")
    );

    let after = triage
        .session_triage(&fixture.principal, AiSessionId(session_id))
        .await
        .expect("triage read should succeed")
        .expect("session should be visible");
    assert!(!after.settled);
    assert_eq!(after.settled_at, None);
    assert_eq!(
        after.settled_override,
        Some(AiSessionSettledOverride::Unsettled)
    );
    assert!(after.unsettled_at.is_some());

    let events = AiInboxEventRecord::query(fixture.database.pool())
        .filter(AiInboxEventRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(20)
        .fetch_all()
        .await
        .expect("inbox events should load");
    assert!(events.iter().any(|event| {
        event.event_type == crate::orm_session_triage::SESSION_TRIAGE_CHANGED_EVENT
            && event.protected_payload.as_ref().is_some_and(|payload| {
                payload["value"]["action"] == "unsettled"
                    && payload["value"]["reason"] == "run_recovery_required"
            })
    }));
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_unquarantinable_subscription_wait_does_not_block_other_claims() {
    use crate::{
        AiAccessDecision, AiAccessPolicy, AiScope, AiSessionAction, AiSessionId,
        AiSessionSettledOverride, AiSessionTriageService, OrmAiSessionTriageService,
        SettleAiSessionInput,
    };

    struct AllowTriage;

    #[async_trait]
    impl AiAccessPolicy for AllowTriage {
        async fn can_access_scope(
            &self,
            _: &AuthPrincipal,
            _: &AiScope,
            _: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("sub-wait-quarantine-isolation-test", "v1")
        }

        async fn can_access_session(
            &self,
            _: &AuthPrincipal,
            _: AiSessionId,
            _: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("sub-wait-quarantine-isolation-test", "v1")
        }
    }

    let fixture = wait_fixture().await;
    for _ in 0..4 {
        let _ = fixture.register().await;
    }

    // Load waiters and sort in the exact claim-candidate order so the first
    // two are guaranteed to be visited before the healthy waiters on every
    // backend (SQL Server orders UNIQUEIDENTIFIER bytes differently from
    // RFC-4122 Uuid::cmp).
    let mut ordered = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiSubscriptionWaiterRecord>()
                    .default_order()
                    .internal_limit(10)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("registered waiters should load");
    ordered.sort_by_key(|waiter| (waiter.updated_at, waiter.id));
    assert_eq!(ordered.len(), 4);
    let quarantinable = ordered[0].clone();
    let unquarantinable = ordered[1].clone();
    let healthy_first = ordered[2].clone();
    let healthy_second = ordered[3].clone();

    // Record PendingTurnEnd triage only on the second waiter's owning
    // session so its quarantine runs the triage inbox hook, while the first
    // waiter's quarantine succeeds independently.
    let triage = OrmAiSessionTriageService::new(
        fixture.database.clone(),
        Arc::new(AllowTriage),
        fixture.clock.clone(),
    );
    let pending = triage
        .settle_session(
            &fixture.principal,
            SettleAiSessionInput {
                session_id: unquarantinable.session_id,
            },
        )
        .await
        .expect("waiting_subscription session should record PendingTurnEnd");
    assert_eq!(
        pending.settled_override,
        Some(AiSessionSettledOverride::PendingTurnEnd)
    );

    break_waiter_run_graph(&fixture.database, quarantinable.run_id).await;
    break_waiter_run_graph(&fixture.database, unquarantinable.run_id).await;
    // Corrupt the owner's inbox stream so on_run_terminal(..., RecoveryRequired, ..)
    // fails while quarantining `unquarantinable`.
    set_owner_inbox_stream_head(&fixture.database, &fixture.principal, -1).await;

    // Pass 1: quarantinable commits, unquarantinable rolls back and rotates,
    // and the first healthy waiter is still claimed.
    let claim_one = fixture
        .service
        .claim_next("isolation-worker-1")
        .await
        .expect("unquarantinable waiter must not block claiming other waiters")
        .expect("first healthy waiter should be claimed");
    assert_eq!(claim_one.waiter_id().0, healthy_first.id);
    assert_eq!(claim_one.run_id().0, healthy_first.run_id);

    // First invalid waiter stayed quarantined (not rolled back by the second).
    let quarantined_waiter =
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &quarantinable.id)
            .await
            .expect("waiter lookup")
            .expect("quarantinable waiter exists");
    assert_eq!(quarantined_waiter.state, "recovery_required");
    let quarantined_run = AiRunRecord::find_by_id(&fixture.database, &quarantinable.run_id)
        .await
        .expect("run lookup")
        .expect("quarantinable run exists");
    assert_eq!(quarantined_run.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        quarantined_run.error_code.as_deref(),
        Some("subscription_wait_graph_invalid")
    );

    // Unquarantinable waiter rolled back atomically and rotated behind fresh rows.
    let bad_waiter = AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &unquarantinable.id)
        .await
        .expect("bad waiter lookup")
        .expect("bad waiter exists");
    assert_eq!(bad_waiter.state, "waiting");
    assert_eq!(bad_waiter.claim_owner, None);
    let first_rotation_stamp = bad_waiter
        .claim_expires_at
        .expect("failed waiter should be rotated with a progress stamp");
    assert_eq!(first_rotation_stamp, TEST_NOW);
    let first_rotation_version = bad_waiter.row_version;
    let bad_run = AiRunRecord::find_by_id(&fixture.database, &unquarantinable.run_id)
        .await
        .expect("bad run lookup")
        .expect("bad run exists");
    assert_eq!(bad_run.state, AiRunState::WaitingSubscription.as_str());
    assert_eq!(
        bad_run.error_code.as_deref(),
        Some("subscription_wait_registered")
    );
    let still_pending = triage
        .session_triage(&fixture.principal, AiSessionId(unquarantinable.session_id))
        .await
        .expect("triage read")
        .expect("session visible");
    assert_eq!(
        still_pending.settled_override,
        Some(AiSessionSettledOverride::PendingTurnEnd)
    );

    // Failure is recorded durably without leaking sensitive principal/session data.
    let failures = load_waiter_audit_events(
        &fixture.database,
        "ai.subscription_wait.claim_quarantine_failed",
    )
    .await;
    assert_eq!(failures.len(), 1);
    let failure = &failures[0];
    assert_eq!(failure.actor_principal_kind, "ai_worker");
    assert_eq!(failure.actor_subject, "isolation-worker-1");
    assert_eq!(failure.resource_kind, "ai_subscription_waiter");
    assert_eq!(failure.resource_reference, unquarantinable.id.to_string());
    assert_eq!(failure.outcome, "failed");
    assert_eq!(failure.reason_code, "subscription_wait_quarantine_failed");
    assert_eq!(failure.correlation_id, unquarantinable.run_id.to_string());
    assert_eq!(
        failure.causation_id.as_deref(),
        Some(unquarantinable.id.to_string()).as_deref()
    );
    let serialized_failure = serde_json::to_string(failure).expect("audit serializes");
    assert!(!serialized_failure.contains(fixture.principal.subject()));
    assert!(!serialized_failure.contains("Subscription wait test"));

    // Pass 2: even with a 1-row scan window and no clock advance, the
    // rotated bad waiter does not block claiming the second healthy waiter.
    let single_scan = fixture.service_with_limits(
        AiSubscriptionWaitLimits::new(
            Duration::minutes(2),
            Duration::minutes(5),
            1,
            4,
            512 * 1024,
            512 * 1024,
        )
        .expect("single-scan limits"),
    );
    let claim_two = single_scan
        .claim_next("isolation-worker-2")
        .await
        .expect("rotated bad waiter must not block subsequent single-scan claim")
        .expect("second healthy waiter should be claimed");
    assert_eq!(claim_two.waiter_id().0, healthy_second.id);
    assert_ne!(claim_two.waiter_id(), claim_one.waiter_id());
    assert_eq!(
        load_waiter_audit_events(
            &fixture.database,
            "ai.subscription_wait.claim_quarantine_failed"
        )
        .await
        .len(),
        1,
        "fresh healthy waiter should be claimed ahead of the rotated bad waiter"
    );

    // Pass 3: with only the unquarantinable waiter remaining, claim_next
    // surfaces the persistence failure and advances rotation without
    // appending another durable audit row for the same failure episode.
    assert!(matches!(
        fixture.service.claim_next("isolation-worker-3").await,
        Err(AiError::PersistenceFailed)
    ));
    let failures_after_retry = load_waiter_audit_events(
        &fixture.database,
        "ai.subscription_wait.claim_quarantine_failed",
    )
    .await;
    assert_eq!(
        failures_after_retry.len(),
        1,
        "repeat failures in the same episode must not append unbounded durable audit rows"
    );
    let rotated_again =
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &unquarantinable.id)
            .await
            .expect("bad waiter lookup")
            .expect("bad waiter exists");
    assert!(
        rotated_again.row_version > first_rotation_version,
        "repeated failure in the same second should still advance rotation version"
    );
    assert_eq!(
        rotated_again.claim_expires_at,
        Some(first_rotation_stamp),
        "rotation stamp must stay pinned to current time instead of drifting ahead"
    );

    // Pass 4: repairing the inbox stream lets a subsequent claim pass
    // quarantine the previously blocked waiter atomically.
    set_owner_inbox_stream_head(&fixture.database, &fixture.principal, 1).await;
    assert_eq!(
        fixture
            .service
            .claim_next("isolation-worker-4")
            .await
            .expect("repaired waiter should quarantine cleanly"),
        None
    );
    let repaired_waiter =
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &unquarantinable.id)
            .await
            .expect("repaired waiter lookup")
            .expect("repaired waiter exists");
    assert_eq!(repaired_waiter.state, "recovery_required");
    assert_eq!(repaired_waiter.claim_owner, None);
    assert_eq!(repaired_waiter.claim_expires_at, None);
    let repaired_run = AiRunRecord::find_by_id(&fixture.database, &unquarantinable.run_id)
        .await
        .expect("repaired run lookup")
        .expect("repaired run exists");
    assert_eq!(repaired_run.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        repaired_run.error_code.as_deref(),
        Some("subscription_wait_graph_invalid")
    );
    let after_repair = triage
        .session_triage(&fixture.principal, AiSessionId(unquarantinable.session_id))
        .await
        .expect("triage read")
        .expect("session visible");
    assert!(!after_repair.settled);
    assert_eq!(
        after_repair.settled_override,
        Some(AiSessionSettledOverride::Unsettled)
    );
    let quarantined_audits =
        load_waiter_audit_events(&fixture.database, "ai.subscription_wait.claim_quarantined").await;
    assert!(
        quarantined_audits
            .iter()
            .any(|event| event.resource_reference == unquarantinable.id.to_string()),
        "quarantined waiter should have a durable quarantine audit event"
    );
    assert_eq!(
        fixture
            .service
            .claim_next("isolation-worker-5")
            .await
            .expect("idle claim after quarantine"),
        None
    );
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_concurrent_wait_claim_race_awards_one_winner_without_rotating() {
    let fixture = wait_fixture().await;
    let registered = fixture.register().await;

    for round in 0..3 {
        let left_worker = format!("parity-race-left-{round}");
        let right_worker = format!("parity-race-right-{round}");
        let (left, right) = tokio::join!(
            fixture.service.claim_next(left_worker),
            fixture.service.claim_next(right_worker),
        );
        let claims = [
            left.expect("left racer should succeed without spurious failure"),
            right.expect("right racer should succeed without spurious failure"),
        ];
        assert_eq!(
            claims.iter().filter(|claim| claim.is_some()).count(),
            1,
            "round {round}: exactly one racing worker must win the claim"
        );
        let winner = claims
            .into_iter()
            .flatten()
            .next()
            .expect("one winning claim");
        assert_eq!(winner.waiter_id(), registered.waiter_id());
        assert_eq!(winner.run_id(), registered.run_id());

        // Losing a race must never record a failure audit event or rotate a
        // healthy waiter.
        assert!(
            load_waiter_audit_events(
                &fixture.database,
                "ai.subscription_wait.claim_candidate_failed"
            )
            .await
            .is_empty(),
            "round {round}: losing a claim race must not emit claim_candidate_failed"
        );
        assert!(
            load_waiter_audit_events(
                &fixture.database,
                "ai.subscription_wait.claim_quarantine_failed"
            )
            .await
            .is_empty(),
            "round {round}: losing a claim race must not emit claim_quarantine_failed"
        );

        fixture
            .service
            .release_claim(&winner)
            .await
            .expect("winning worker should release cleanly");
        let released =
            AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &registered.waiter_id().0)
                .await
                .expect("released waiter lookup")
                .expect("waiter should exist");
        assert_eq!(released.state, "waiting");
        assert_eq!(released.claim_owner, None);
        assert_eq!(released.claim_expires_at, None);
    }
}
