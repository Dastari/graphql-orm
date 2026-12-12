//! Rotation of failing candidates and the rate limit on repeat warnings.
use super::*;

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_single_scan_window_rotates_unquarantinable_waiter_before_claiming_next() {
    use crate::{
        AiAccessDecision, AiAccessPolicy, AiScope, AiSessionAction, AiSessionId,
        AiSessionTriageService, OrmAiSessionTriageService, SettleAiSessionInput,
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
            AiAccessDecision::allow("sub-wait-single-scan-test", "v1")
        }

        async fn can_access_session(
            &self,
            _: &AuthPrincipal,
            _: AiSessionId,
            _: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("sub-wait-single-scan-test", "v1")
        }
    }

    let limits = AiSubscriptionWaitLimits::new(
        Duration::minutes(2),
        Duration::minutes(5),
        1,
        4,
        512 * 1024,
        512 * 1024,
    )
    .expect("single-scan limits");
    let fixture = wait_fixture_with_limits(limits).await;
    let _ = fixture.register().await;
    let _ = fixture.register().await;

    let ordered = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiSubscriptionWaiterRecord>()
                    .default_order()
                    .internal_limit(4)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("registered waiters should load");
    let bad = ordered[0].clone();
    let good = ordered[1].clone();

    let triage = OrmAiSessionTriageService::new(
        fixture.database.clone(),
        Arc::new(AllowTriage),
        fixture.clock.clone(),
    );
    triage
        .settle_session(
            &fixture.principal,
            SettleAiSessionInput {
                session_id: bad.session_id,
            },
        )
        .await
        .expect("triage settle succeeds");
    break_waiter_run_graph(&fixture.database, bad.run_id).await;
    set_owner_inbox_stream_head(&fixture.database, &fixture.principal, -1).await;

    // First single-row pass hits only the bad waiter, fails, records and rotates it.
    assert!(matches!(
        fixture.service.claim_next("single-scan-worker-1").await,
        Err(AiError::PersistenceFailed)
    ));
    // Second single-row pass immediately claims the healthy waiter without
    // waiting for the clock to advance.
    let claim = fixture
        .service
        .claim_next("single-scan-worker-2")
        .await
        .expect("second pass should claim healthy waiter")
        .expect("healthy waiter should be claimed");
    assert_eq!(claim.waiter_id().0, good.id);
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn sqlite_rotated_healthy_waiter_is_not_starved_and_processes_timeout() {
    struct RefuseWaitAdoptionReads {
        refuse: Arc<AtomicBool>,
    }

    impl graphql_orm::graphql::orm::EntityPolicy<AiOrmBackend> for RefuseWaitAdoptionReads {
        fn can_access_entity<'a>(
            &'a self,
            _context: Option<&'a async_graphql::Context<'_>>,
            _database: &'a Database<AiOrmBackend>,
            entity_name: &'static str,
            _policy_key: Option<&'static str>,
            kind: graphql_orm::graphql::orm::EntityAccessKind,
            surface: graphql_orm::graphql::orm::EntityAccessSurface,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            let refused = entity_name == "AiSubscriptionWaitAdoptionRecord"
                && kind == graphql_orm::graphql::orm::EntityAccessKind::Read
                && self.refuse.load(Ordering::SeqCst);
            let allowed =
                surface == graphql_orm::graphql::orm::EntityAccessSurface::Repository && !refused;
            Box::pin(async move { Ok(allowed) })
        }
    }

    const SCAN_WINDOW: usize = 4;
    let limits = AiSubscriptionWaitLimits::new(
        Duration::minutes(2),
        Duration::minutes(5),
        SCAN_WINDOW,
        4,
        512 * 1024,
        512 * 1024,
    )
    .expect("bounded scan limits");
    let fixture = wait_fixture_with_limits(limits).await;

    // Register one waiter at TEST_NOW (timeout = TEST_NOW + 60) and trigger
    // a genuine non-quarantine operational failure so it rotates with
    // `ai.subscription_wait.claim_candidate_failed`.
    let rotated_retry_wait = fixture.register().await;
    let refuse = Arc::new(AtomicBool::new(true));
    let mut guarded_db = fixture.database.clone();
    guarded_db.set_entity_policy(RefuseWaitAdoptionReads {
        refuse: refuse.clone(),
    });
    let guarded_runs = OrmAiRunService::new(
        guarded_db,
        fixture.clock.clone(),
        crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::minutes(5), 16, 3, 8)
            .expect("run limits"),
    );
    let guarded_service = OrmAiSubscriptionWaitService::new(
        guarded_runs,
        fixture.runtime.clone(),
        fixture.sources.clone(),
        Arc::new(TestRules(fixture.rules.clone())),
        Arc::new(TestEgressAudit),
        fixture.clock.clone(),
        limits,
    )
    .with_provider_session_service(fixture.provider_sessions.clone());

    // First failing pass rotates the waiter and writes one durable
    // `claim_candidate_failed` audit event.
    assert!(matches!(
        guarded_service.claim_next("transient-fail-worker-1").await,
        Err(AiError::Forbidden)
    ));
    let claim_failures = load_waiter_audit_events(
        &fixture.database,
        "ai.subscription_wait.claim_candidate_failed",
    )
    .await;
    assert_eq!(claim_failures.len(), 1);
    assert_eq!(
        claim_failures[0].resource_reference,
        rotated_retry_wait.waiter_id().0.to_string()
    );
    assert_eq!(claim_failures[0].outcome, "failed");
    assert_eq!(
        claim_failures[0].reason_code,
        "subscription_wait_claim_failed"
    );
    assert_eq!(claim_failures[0].resource_kind, "ai_subscription_waiter");
    assert!(
        load_waiter_audit_events(
            &fixture.database,
            "ai.subscription_wait.claim_quarantine_failed"
        )
        .await
        .is_empty(),
        "operational read refusal must not quarantine or log as quarantine failure"
    );

    // A second failing pass while the refusal persists must not grow the
    // durable audit log, even as rotation versions advance.
    assert!(matches!(
        guarded_service.claim_next("transient-fail-worker-2").await,
        Err(AiError::Forbidden)
    ));
    assert_eq!(
        load_waiter_audit_events(
            &fixture.database,
            "ai.subscription_wait.claim_candidate_failed"
        )
        .await
        .len(),
        1,
        "repeat claim_candidate_failed passes must not append unbounded audit rows"
    );
    let rotated_record = AiSubscriptionWaiterRecord::find_by_id(
        &fixture.database,
        &rotated_retry_wait.waiter_id().0,
    )
    .await
    .expect("rotated waiter lookup")
    .expect("rotated waiter exists");
    assert_eq!(rotated_record.state, "waiting");
    assert_eq!(rotated_record.claim_expires_at, Some(TEST_NOW));
    assert_eq!(rotated_record.row_version, 2);

    // Transient refusal recovers. Advance the clock slightly and add more
    // than one full scan window (`SCAN_WINDOW + 2 = 6`) of healthy waiters
    // with later timeouts (`TEST_NOW + 70`).
    refuse.store(false, Ordering::SeqCst);
    fixture.clock.advance_seconds(10);
    for _ in 0..(SCAN_WINDOW + 2) {
        let _ = fixture.register().await;
    }

    // Keep cycling healthy waiters via `process_next` (stream ends with no
    // event, so each healthy waiter releases back to `waiting` with
    // `claim_expires_at = None`). Even with >1 scan window of healthy
    // waiters, the rotated waiter is retried within bounded passes.
    let mut retried = false;
    for pass in 0..(SCAN_WINDOW * 4) {
        let outcome = fixture
            .service
            .process_next(format!("fair-worker-{pass}"))
            .await
            .expect("healthy pass should succeed");
        if outcome
            == (AiSubscriptionWaitWorkerOutcome::Waiting {
                waiter_id: rotated_retry_wait.waiter_id(),
            })
        {
            retried = true;
            break;
        }
    }
    assert!(
        retried,
        "rotated waiter must be retried within bounded passes behind >1 scan window of healthy waiters"
    );

    // Now verify a rotated waiter whose `expires_at` elapses cannot have
    // its timeout starved behind >1 scan window of non-expired healthy
    // waiters. Rotate `rotated_retry_wait` directly via CAS with a
    // pre-expiry rotation stamp and high row_version (simulating repeated
    // transient failures before expiry), then advance past `TEST_NOW + 60`
    // while the 6 healthy waiters still expire at `TEST_NOW + 70`.
    let before_timeout = AiSubscriptionWaiterRecord::find_by_id(
        &fixture.database,
        &rotated_retry_wait.waiter_id().0,
    )
    .await
    .expect("waiter lookup")
    .expect("waiter exists");
    fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                let updated = tx
                    .compare_and_swap::<AiSubscriptionWaiterRecord>(
                        &before_timeout.id,
                        before_timeout.row_version,
                        waiter_exact_state("waiting"),
                        UpdateAiSubscriptionWaiterRecordInput {
                            state: Some("waiting".to_owned()),
                            claim_owner: Some(None),
                            claim_expires_at: Some(Some(TEST_NOW + 10)),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if !matches!(updated, ConditionalUpdateOutcome::Updated(_)) {
                    return Err(OrmPublicError::new(OrmErrorCode::Conflict));
                }
                Ok(())
            })
        })
        .await
        .expect("pre-timeout rotated state should commit");
    let confirmed_rotated = AiSubscriptionWaiterRecord::find_by_id(
        &fixture.database,
        &rotated_retry_wait.waiter_id().0,
    )
    .await
    .expect("waiter lookup")
    .expect("waiter exists");
    assert_eq!(confirmed_rotated.state, "waiting");
    assert_eq!(confirmed_rotated.claim_expires_at, Some(TEST_NOW + 10));

    // Advance clock to TEST_NOW + 61 (past rotated_retry_wait's expiry of
    // TEST_NOW + 60, while the 6 healthy waiters remain active until TEST_NOW + 70).
    fixture.clock.advance_seconds(51);
    let outcome = fixture
        .service
        .process_next("timeout-worker-1")
        .await
        .expect("overdue rotated waiter timeout pass should succeed");
    assert_eq!(
        outcome,
        AiSubscriptionWaitWorkerOutcome::Queued {
            waiter_id: rotated_retry_wait.waiter_id(),
            run_id: rotated_retry_wait.run_id(),
        },
        "timed-out rotated waiter must be claimed and queued for timeout without starvation"
    );
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn claim_next_rotates_more_than_eight_failing_waiters_in_one_pass() {
    use crate::{
        AiAccessDecision, AiAccessPolicy, AiSessionId, AiSessionSettledOverride,
        AiSessionTriageService, OrmAiSessionTriageService, SettleAiSessionInput,
    };

    struct AllowTriage;

    #[async_trait]
    impl AiAccessPolicy for AllowTriage {
        async fn can_access_scope(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            _action: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("sub-wait-bulk-rotation-test", "v1")
        }

        async fn can_access_session(
            &self,
            _principal: &AuthPrincipal,
            _session_id: AiSessionId,
            _action: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("sub-wait-bulk-rotation-test", "v1")
        }
    }

    const FAILING_COUNT: usize = 12;
    const SCAN_WINDOW: usize = 16;
    let limits = AiSubscriptionWaitLimits::new(
        Duration::minutes(2),
        Duration::minutes(5),
        SCAN_WINDOW,
        4,
        512 * 1024,
        512 * 1024,
    )
    .expect("bounded scan limits");
    let fixture = wait_fixture_with_limits(limits).await;

    let mut registered = Vec::with_capacity(FAILING_COUNT + 1);
    for _ in 0..=FAILING_COUNT {
        registered.push(fixture.register().await);
    }

    let mut ordered = Vec::with_capacity(registered.len());
    for wait in &registered {
        let row = AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &wait.waiter_id().0)
            .await
            .expect("waiter lookup")
            .expect("waiter exists");
        ordered.push(row);
    }
    ordered.sort_by_key(|row| (row.updated_at, row.id));

    let triage = OrmAiSessionTriageService::new(
        fixture.database.clone(),
        Arc::new(AllowTriage),
        fixture.clock.clone(),
    );
    for broken in &ordered[..FAILING_COUNT] {
        let pending = triage
            .settle_session(
                &fixture.principal,
                SettleAiSessionInput {
                    session_id: broken.session_id,
                },
            )
            .await
            .expect("waiting_subscription session should record PendingTurnEnd");
        assert_eq!(
            pending.settled_override,
            Some(AiSessionSettledOverride::PendingTurnEnd)
        );
        break_waiter_run_graph(&fixture.database, broken.run_id).await;
    }
    set_owner_inbox_stream_head(&fixture.database, &fixture.principal, -1).await;

    let healthy = &ordered[FAILING_COUNT];
    let claim = fixture
        .service
        .claim_next("bulk-rotation-worker")
        .await
        .expect("single pass must skip >8 failing waiters and reach healthy waiter")
        .expect("healthy waiter should be claimed in the same pass");
    assert_eq!(claim.waiter_id().0, healthy.id);

    // Every one of the 12 failing waiters must have been rotated on this single
    // pass (no artificial 8-per-pass cap leaving waiters 9..12 unrotated).
    for (idx, broken) in ordered[..FAILING_COUNT].iter().enumerate() {
        let reloaded = AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &broken.id)
            .await
            .expect("broken waiter lookup")
            .expect("broken waiter exists");
        assert_eq!(reloaded.state, "waiting");
        assert_eq!(
            reloaded.claim_expires_at,
            Some(TEST_NOW),
            "failing waiter #{idx} beyond the old 8-per-pass cap must be rotated in pass 1"
        );
    }
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn claim_next_repeat_failure_warning_is_true_rate_limit() {
    use std::sync::atomic::{AtomicBool, Ordering};

    const CLAIM_ACTION: &str = "ai.subscription_wait.claim_candidate_failed";
    const QUARANTINE_ACTION: &str = "ai.subscription_wait.claim_quarantine_failed";

    struct RefuseWaitAdoptionReads {
        refuse: Arc<AtomicBool>,
    }

    impl graphql_orm::graphql::orm::EntityPolicy<AiOrmBackend> for RefuseWaitAdoptionReads {
        fn can_access_entity<'a>(
            &'a self,
            _context: Option<&'a async_graphql::Context<'_>>,
            _database: &'a Database<AiOrmBackend>,
            entity_name: &'static str,
            _policy_key: Option<&'static str>,
            kind: graphql_orm::graphql::orm::EntityAccessKind,
            surface: graphql_orm::graphql::orm::EntityAccessSurface,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            let refused = entity_name == "AiSubscriptionWaitAdoptionRecord"
                && kind == graphql_orm::graphql::orm::EntityAccessKind::Read
                && self.refuse.load(Ordering::SeqCst);
            let allowed =
                surface == graphql_orm::graphql::orm::EntityAccessSurface::Repository && !refused;
            Box::pin(async move { Ok(allowed) })
        }
    }

    let limits = AiSubscriptionWaitLimits::new(
        Duration::minutes(2),
        Duration::minutes(5),
        8,
        4,
        512 * 1024,
        512 * 1024,
    )
    .expect("limits");
    let fixture = wait_fixture_with_limits(limits).await;
    let wait = fixture.register().await;
    let waiter_id = wait.waiter_id().0;

    let refuse = Arc::new(AtomicBool::new(true));
    let mut guarded_db = fixture.database.clone();
    guarded_db.set_entity_policy(RefuseWaitAdoptionReads {
        refuse: refuse.clone(),
    });
    let make_guarded_service = || {
        let guarded_runs = OrmAiRunService::new(
            guarded_db.clone(),
            fixture.clock.clone(),
            crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::minutes(5), 16, 3, 8)
                .expect("run limits"),
        );
        OrmAiSubscriptionWaitService::new(
            guarded_runs,
            fixture.runtime.clone(),
            fixture.sources.clone(),
            Arc::new(TestRules(fixture.rules.clone())),
            Arc::new(TestEgressAudit),
            fixture.clock.clone(),
            limits,
        )
        .with_provider_session_service(fixture.provider_sessions.clone())
    };

    // 1. Direct deterministic unit test of the rate-limit decision logic
    //    (avoiding global tracing-core callsite interest races across parallel tests).
    let unit_service = make_guarded_service();
    let synthetic_waiter = Uuid::new_v4();
    unit_service.record_failure_warning(synthetic_waiter, 1_000, CLAIM_ACTION);
    for offset in [10, 20, 30, 40, 50] {
        assert!(
            !unit_service.should_warn_repeat_failure(
                synthetic_waiter,
                1_000 + offset,
                Some(1_000 + offset - 10),
                CLAIM_ACTION,
            ),
            "t=+{offset}s must remain suppressed within the 60s window"
        );
    }
    assert!(
        unit_service
            .should_warn_repeat_failure(synthetic_waiter, 1_060, Some(1_050), CLAIM_ACTION,),
        "true 60s rate limit must warn again at t=+60s despite 10s retry cadence"
    );
    assert!(
        !unit_service.should_warn_repeat_failure(
            synthetic_waiter,
            1_070,
            Some(1_060),
            CLAIM_ACTION,
        ),
        "t=+70s must remain suppressed after the t=+60s warning"
    );
    assert!(
        unit_service
            .should_warn_repeat_failure(synthetic_waiter, 1_120, Some(1_070), CLAIM_ACTION,),
        "true 60s rate limit must warn again at t=+120s"
    );

    // Restart seeding from a persisted rotation stamp: within 60s stays quiet
    // and anchors at the persisted stamp so the next warning fires at +60s.
    let restarted_waiter = Uuid::new_v4();
    assert!(
        !unit_service.should_warn_repeat_failure(
            restarted_waiter,
            2_010,
            Some(2_000),
            CLAIM_ACTION,
        ),
        "restart 10s after persisted rotation stamp must not burst a warning"
    );
    assert!(
        !unit_service.should_warn_repeat_failure(
            restarted_waiter,
            2_050,
            Some(2_010),
            CLAIM_ACTION,
        ),
        "restart anchor must stay at persisted stamp 2_000 through t=2_050"
    );
    assert!(
        unit_service
            .should_warn_repeat_failure(restarted_waiter, 2_060, Some(2_050), CLAIM_ACTION,),
        "restart anchor 2_000 must allow warning at t=2_060"
    );

    // Restart when persisted rotation stamp is already >= 60s old warns immediately.
    let stale_restart_waiter = Uuid::new_v4();
    assert!(unit_service.should_warn_repeat_failure(
        stale_restart_waiter,
        3_060,
        Some(3_000),
        CLAIM_ACTION,
    ));
    assert!(!unit_service.should_warn_repeat_failure(
        stale_restart_waiter,
        3_070,
        Some(3_060),
        CLAIM_ACTION,
    ));

    // Failure-kind change tracking: audits each distinct kind at most once per episode
    // (preventing unbounded audit growth under A/B/A/B oscillation).
    assert!(!unit_service.failure_kind_changed(synthetic_waiter, CLAIM_ACTION));
    assert!(unit_service.failure_kind_changed(synthetic_waiter, QUARANTINE_ACTION));
    unit_service.record_failure_warning(synthetic_waiter, 1_125, QUARANTINE_ACTION);
    assert!(!unit_service.failure_kind_changed(synthetic_waiter, QUARANTINE_ACTION));
    assert!(
        !unit_service.failure_kind_changed(synthetic_waiter, CLAIM_ACTION),
        "oscillating back to an already-audited failure kind in the same episode must not re-audit"
    );
    unit_service.clear_failure_episode(synthetic_waiter);
    assert!(!unit_service.failure_kind_changed(synthetic_waiter, QUARANTINE_ACTION));

    // 2. End-to-end claim_next state-machine check across t=0..180s (including restart).
    let guarded_service = make_guarded_service();
    let last_warned_at = |svc: &OrmAiSubscriptionWaitService| {
        svc.failure_episode_state
            .lock()
            .expect("failure episode mutex")
            .get(&waiter_id)
            .map(|state| state.last_warned_at)
    };

    // t=0: first failure transition records initial warning anchor at TEST_NOW.
    assert!(matches!(
        guarded_service.claim_next("rate-limit-worker").await,
        Err(AiError::Forbidden)
    ));
    assert_eq!(last_warned_at(&guarded_service), Some(TEST_NOW));

    // t=10, 20, 30, 40, 50: rotation stamp advances on disk, warning anchor stays at TEST_NOW.
    for step in 1..=5_i64 {
        fixture.clock.advance_seconds(10);
        assert!(matches!(
            guarded_service.claim_next("rate-limit-worker").await,
            Err(AiError::Forbidden)
        ));
        assert_eq!(
            last_warned_at(&guarded_service),
            Some(TEST_NOW),
            "step {step} (t={}s) must keep warning anchor at TEST_NOW",
            step * 10
        );
        let persisted = AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &waiter_id)
            .await
            .expect("waiter lookup")
            .expect("waiter exists");
        assert_eq!(persisted.claim_expires_at, Some(TEST_NOW + step * 10));
    }

    // t=60: 60s elapsed since TEST_NOW -> warning anchor advances to TEST_NOW + 60.
    fixture.clock.advance_seconds(10);
    assert!(matches!(
        guarded_service.claim_next("rate-limit-worker").await,
        Err(AiError::Forbidden)
    ));
    assert_eq!(last_warned_at(&guarded_service), Some(TEST_NOW + 60));

    // t=70: suppressed again -> anchor stays at TEST_NOW + 60.
    fixture.clock.advance_seconds(10);
    assert!(matches!(
        guarded_service.claim_next("rate-limit-worker").await,
        Err(AiError::Forbidden)
    ));
    assert_eq!(last_warned_at(&guarded_service), Some(TEST_NOW + 60));

    // t=120: 60s elapsed since t=60 -> warning anchor advances to TEST_NOW + 120.
    fixture.clock.advance_seconds(50);
    assert!(matches!(
        guarded_service.claim_next("rate-limit-worker").await,
        Err(AiError::Forbidden)
    ));
    assert_eq!(last_warned_at(&guarded_service), Some(TEST_NOW + 120));

    // Simulated restart at t=130 (10s after persisted rotation stamp TEST_NOW + 120):
    // fresh service seeds from the persisted stamp rather than warning immediately,
    // then warns at t=180.
    let restarted_service = make_guarded_service();
    fixture.clock.advance_seconds(10);
    assert!(matches!(
        restarted_service.claim_next("rate-limit-worker").await,
        Err(AiError::Forbidden)
    ));
    assert_eq!(last_warned_at(&restarted_service), Some(TEST_NOW + 120));

    fixture.clock.advance_seconds(40);
    assert!(matches!(
        restarted_service.claim_next("rate-limit-worker").await,
        Err(AiError::Forbidden)
    ));
    assert_eq!(last_warned_at(&restarted_service), Some(TEST_NOW + 120));

    fixture.clock.advance_seconds(10);
    assert!(matches!(
        restarted_service.claim_next("rate-limit-worker").await,
        Err(AiError::Forbidden)
    ));
    assert_eq!(last_warned_at(&restarted_service), Some(TEST_NOW + 180));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn claim_next_audits_failure_kind_change_mid_episode() {
    use crate::{
        AiAccessDecision, AiAccessPolicy, AiSessionId, AiSessionSettledOverride,
        AiSessionTriageService, OrmAiSessionTriageService, SettleAiSessionInput,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    struct AllowTriage;

    #[async_trait]
    impl AiAccessPolicy for AllowTriage {
        async fn can_access_scope(
            &self,
            _principal: &AuthPrincipal,
            _scope: &AiScope,
            _action: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("sub-wait-kind-change-test", "v1")
        }

        async fn can_access_session(
            &self,
            _principal: &AuthPrincipal,
            _session_id: AiSessionId,
            _action: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("sub-wait-kind-change-test", "v1")
        }
    }

    struct RefuseWaitAdoptionReads {
        refuse: Arc<AtomicBool>,
    }

    impl graphql_orm::graphql::orm::EntityPolicy<AiOrmBackend> for RefuseWaitAdoptionReads {
        fn can_access_entity<'a>(
            &'a self,
            _context: Option<&'a async_graphql::Context<'_>>,
            _database: &'a Database<AiOrmBackend>,
            entity_name: &'static str,
            _policy_key: Option<&'static str>,
            kind: graphql_orm::graphql::orm::EntityAccessKind,
            surface: graphql_orm::graphql::orm::EntityAccessSurface,
        ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
            let refused = entity_name == "AiSubscriptionWaitAdoptionRecord"
                && kind == graphql_orm::graphql::orm::EntityAccessKind::Read
                && self.refuse.load(Ordering::SeqCst);
            let allowed =
                surface == graphql_orm::graphql::orm::EntityAccessSurface::Repository && !refused;
            Box::pin(async move { Ok(allowed) })
        }
    }

    let limits = AiSubscriptionWaitLimits::new(
        Duration::minutes(2),
        Duration::minutes(5),
        8,
        4,
        512 * 1024,
        512 * 1024,
    )
    .expect("limits");
    let fixture = wait_fixture_with_limits(limits).await;
    let wait = fixture.register().await;
    let waiter_row = AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &wait.waiter_id().0)
        .await
        .expect("waiter lookup")
        .expect("waiter exists");

    // Prepare PendingTurnEnd triage so breaking the run graph + inbox stream
    // later triggers a quarantine failure on this same waiter.
    let triage = OrmAiSessionTriageService::new(
        fixture.database.clone(),
        Arc::new(AllowTriage),
        fixture.clock.clone(),
    );
    let pending = triage
        .settle_session(
            &fixture.principal,
            SettleAiSessionInput {
                session_id: waiter_row.session_id,
            },
        )
        .await
        .expect("PendingTurnEnd triage should record");
    assert_eq!(
        pending.settled_override,
        Some(AiSessionSettledOverride::PendingTurnEnd)
    );

    let refuse = Arc::new(AtomicBool::new(true));
    let mut guarded_db = fixture.database.clone();
    guarded_db.set_entity_policy(RefuseWaitAdoptionReads {
        refuse: refuse.clone(),
    });
    let guarded_runs = OrmAiRunService::new(
        guarded_db,
        fixture.clock.clone(),
        crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::minutes(5), 16, 3, 8)
            .expect("run limits"),
    );
    let guarded_service = OrmAiSubscriptionWaitService::new(
        guarded_runs,
        fixture.runtime.clone(),
        fixture.sources.clone(),
        Arc::new(TestRules(fixture.rules.clone())),
        Arc::new(TestEgressAudit),
        fixture.clock.clone(),
        limits,
    )
    .with_provider_session_service(fixture.provider_sessions.clone());

    // Pass 1 & 2: claim_candidate_failed writes exactly 1 audit row.
    assert!(matches!(
        guarded_service.claim_next("kind-change-worker").await,
        Err(AiError::Forbidden)
    ));
    assert!(matches!(
        guarded_service.claim_next("kind-change-worker").await,
        Err(AiError::Forbidden)
    ));
    assert_eq!(
        load_waiter_audit_events(
            &fixture.database,
            "ai.subscription_wait.claim_candidate_failed"
        )
        .await
        .len(),
        1
    );
    assert!(
        load_waiter_audit_events(
            &fixture.database,
            "ai.subscription_wait.claim_quarantine_failed"
        )
        .await
        .is_empty()
    );

    // Mid-episode (waiter stays rotated with `claim_expires_at: Some(...)`):
    // lift the adoption-read refusal and break the waiter's run graph + inbox
    // stream so the next pass fails with `claim_quarantine_failed` instead.
    refuse.store(false, Ordering::SeqCst);
    break_waiter_run_graph(&fixture.database, waiter_row.run_id).await;
    set_owner_inbox_stream_head(&fixture.database, &fixture.principal, -1).await;

    // Pass 3: failure kind changed -> must emit a new durable quarantine-failure audit row.
    assert!(
        guarded_service
            .claim_next("kind-change-worker")
            .await
            .is_err()
    );
    let quarantine_audits = load_waiter_audit_events(
        &fixture.database,
        "ai.subscription_wait.claim_quarantine_failed",
    )
    .await;
    assert_eq!(
        quarantine_audits.len(),
        1,
        "mid-episode transition from claim_candidate_failed to claim_quarantine_failed must be audited"
    );
    assert_eq!(
        quarantine_audits[0].resource_reference,
        wait.waiter_id().0.to_string()
    );
    assert_eq!(
        quarantine_audits[0].reason_code,
        "subscription_wait_quarantine_failed"
    );

    // Pass 4: repeat quarantine failure in the same episode must NOT duplicate the audit row.
    assert!(
        guarded_service
            .claim_next("kind-change-worker")
            .await
            .is_err()
    );
    assert_eq!(
        load_waiter_audit_events(
            &fixture.database,
            "ai.subscription_wait.claim_quarantine_failed"
        )
        .await
        .len(),
        1
    );
    assert_eq!(
        load_waiter_audit_events(
            &fixture.database,
            "ai.subscription_wait.claim_candidate_failed"
        )
        .await
        .len(),
        1
    );
}
