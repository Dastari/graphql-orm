//! Failures that say nothing about a wait, as opposed to refusals that end it.
use super::*;
use crate::hidden_rows_test_policy::HiddenRows;
use crate::persistence::{AiRunStepRecord, AiSubscriptionWaitAdoptionRecord, AiToolCallRecord};

const OVERDUE: &str = "subscription_wait_overdue";
/// The fixture's waits time out after this many seconds.
const TIMEOUT_SECONDS: i64 = 60;

/// The states and reason codes of everything a wait closes together.
#[derive(Debug, PartialEq, Eq)]
struct WaitGraph {
    waiter: String,
    run: (String, Option<String>),
    call: (String, Option<String>),
    step: (String, Option<String>),
}

impl WaitGraph {
    async fn load(fixture: &WaitFixture, waiter: &AiSubscriptionWaiterRecord) -> Self {
        let run = AiRunRecord::find_by_id(&fixture.database, &waiter.run_id)
            .await
            .expect("run lookup")
            .expect("run exists");
        let call = AiToolCallRecord::find_by_id(&fixture.database, &waiter.tool_call_id)
            .await
            .expect("call lookup")
            .expect("call exists");
        let step = AiRunStepRecord::find_by_id(&fixture.database, &waiter.tool_call_id)
            .await
            .expect("step lookup")
            .expect("step exists");
        Self {
            waiter: fixture.waiter(waiter.id).await.state,
            run: (run.state, run.error_code),
            call: (call.state, call.authorization_code),
            step: (step.state, step.error_code),
        }
    }

    fn assert_open(&self, context: &str) {
        assert!(
            matches!(self.waiter.as_str(), "waiting" | "claimed"),
            "{context}: {self:?}"
        );
        for state in [&self.run.0, &self.call.0, &self.step.0] {
            assert_eq!(state, "waiting_subscription", "{context}: {self:?}");
        }
    }

    /// Everything closed together, for `reason`.
    fn assert_closed(&self, state: &str, reason: &str, context: &str) {
        assert_eq!(self.waiter, state, "{context}: {self:?}");
        for (row, code) in [&self.run, &self.call, &self.step] {
            assert_eq!(row, state, "{context}: {self:?}");
            assert_eq!(code.as_deref(), Some(reason), "{context}: {self:?}");
        }
    }
}

async fn registered_waiter(fixture: &WaitFixture) -> AiSubscriptionWaiterRecord {
    let registered = fixture.register().await;
    fixture.waiter(registered.waiter_id().0).await
}

/// No answer from the identity service is not a refusal: the wait stays open
/// for the next claim, nothing is asked of the source meanwhile, and the wait
/// ends normally once the principal resolves again.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_an_identity_outage_keeps_a_claimed_wait_open() {
    // Seconds that pass before the identity service answers again, and whether
    // the wait timed out in that time.
    for (seconds, timed_out) in [(30, false), (TIMEOUT_SECONDS + 600, true)] {
        let fixture = wait_fixture().await;
        let waiter = registered_waiter(&fixture).await;
        if !timed_out {
            fixture.source.push(fixture.event(1, "wanted"));
        }
        fixture.principal_active.set_outage(true);
        fixture.clock.advance_seconds(seconds);
        let processed = fixture.service.process_next("outage-worker").await;
        assert!(
            matches!(processed, Err(AiError::PersistenceFailed)),
            "timed_out={timed_out}: {processed:?}"
        );
        WaitGraph::load(&fixture, &waiter)
            .await
            .assert_open("outage");
        assert!(fixture.source.opened_positions.lock().unwrap().is_empty());
        // The claim is not taken again before it lapses.
        assert!(matches!(
            fixture.service.process_next("outage-worker").await,
            Ok(crate::AiSubscriptionWaitWorkerOutcome::Idle)
        ));

        fixture.principal_active.set_outage(false);
        fixture.clock.advance_seconds(121);
        let processed = fixture.service.process_next("outage-worker").await;
        assert!(
            matches!(
                processed,
                Ok(crate::AiSubscriptionWaitWorkerOutcome::Queued { .. })
            ),
            "timed_out={timed_out}: {processed:?}"
        );
    }
}

/// An outage may begin at any of the checks that one pass makes, including the
/// last one before the outcome is stored. None of them ends the wait.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_an_outage_at_any_check_of_a_pass_keeps_the_wait_open() {
    for timed_out in [true, false] {
        for answers in 0.. {
            assert!(answers < 32, "a pass makes a limited number of checks");
            let fixture = wait_fixture().await;
            let waiter = registered_waiter(&fixture).await;
            if timed_out {
                fixture.clock.advance_seconds(TIMEOUT_SECONDS + 1);
            } else {
                fixture.source.push(fixture.event(1, "wanted"));
            }
            fixture.principal_active.set_outage_after(answers);
            let processed = fixture.service.process_next("outage-worker").await;
            let context = format!("timed_out={timed_out} answers={answers}: {processed:?}");
            if matches!(
                processed,
                Ok(crate::AiSubscriptionWaitWorkerOutcome::Queued { .. })
            ) {
                assert!(answers >= 5, "{context}");
                break;
            }
            assert!(
                matches!(processed, Err(AiError::PersistenceFailed)),
                "{context}"
            );
            WaitGraph::load(&fixture, &waiter)
                .await
                .assert_open(&context);
        }
    }
}

/// The same for the attempt that takes the outcome over: it reports an outage
/// at any of its checks as such, so its coordinator leaves the run open.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_an_outage_at_any_check_of_an_adoption_is_no_refusal() {
    for answers in 0.. {
        assert!(answers < 32, "an adoption makes a limited number of checks");
        let fixture = wait_fixture().await;
        registered_waiter(&fixture).await;
        fixture.source.push(fixture.event(1, "wanted"));
        assert!(matches!(
            fixture.service.process_next("outcome-worker").await,
            Ok(crate::AiSubscriptionWaitWorkerOutcome::Queued { .. })
        ));
        let lease = fixture
            .run_service
            .claim_next("resume-worker")
            .await
            .expect("run claim")
            .expect("the run is claimable");
        let lease = fixture.run_service.start(&lease).await.expect("run start");
        let checkpoint = lease.latest_checkpoint_id().expect("linked outcome");
        fixture.principal_active.set_outage_after(answers);
        let result = match fixture.service.adopt_wait(&lease, checkpoint).await {
            Ok(adopted) => {
                assert!(adopted.is_some());
                fixture
                    .service
                    .consume_wait_adoption(&lease, checkpoint)
                    .await
            }
            Err(error) => Err(error),
        };
        match result {
            Ok(_) => {
                assert!(answers >= 3, "answers={answers}");
                break;
            }
            Err(error) => assert!(
                matches!(error, AiError::PersistenceFailed),
                "answers={answers}: {error:?}"
            ),
        }
    }
}

/// A refusal still closes at once, also when the identity service says it with
/// an error this crate does not know.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_refused_principal_closes_a_wait_at_once() {
    let fixture = wait_fixture().await;
    let waiter = registered_waiter(&fixture).await;
    fixture.principal_active.store(false, Ordering::SeqCst);
    assert!(matches!(
        fixture.service.process_next("refusal-worker").await,
        Ok(crate::AiSubscriptionWaitWorkerOutcome::Closed { .. })
    ));
    WaitGraph::load(&fixture, &waiter).await.assert_closed(
        "failed",
        "subscription_authority_revoked",
        "refused",
    );
}

/// An outage that begins or ends while a worker holds an event loses neither
/// the event nor the wait.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_an_outage_after_an_event_keeps_the_wait_open() {
    for source_unavailable in [false, true] {
        let fixture = wait_fixture().await;
        let waiter = registered_waiter(&fixture).await;
        fixture.source.push(fixture.event(1, "wanted"));
        let identity = fixture.principal_active.clone();
        let failing = Arc::new(AtomicBool::new(true));
        if source_unavailable {
            *fixture.source.unavailable.lock().unwrap() = Some(failing.clone());
        } else {
            *fixture.source.on_open.lock().unwrap() =
                Some(Arc::new(move || identity.set_outage(true)));
        }
        let processed = fixture.service.process_next("event-outage-worker").await;
        assert!(
            matches!(processed, Err(AiError::PersistenceFailed)),
            "source_unavailable={source_unavailable}: {processed:?}"
        );
        WaitGraph::load(&fixture, &waiter)
            .await
            .assert_open("outage after an event");
        assert_eq!(fixture.waiter(waiter.id).await.events_examined, 0);

        *fixture.source.on_open.lock().unwrap() = None;
        fixture.principal_active.set_outage(false);
        failing.store(false, Ordering::SeqCst);
        fixture.source.push(fixture.event(1, "wanted"));
        // The claim of the failed pass lapses first. Move the wait's own timeout with it, so that only the event ends it.
        crate::seeded_rows::execute(
            &fixture.database,
            &format!(
                "UPDATE graphql_orm_ai_subscription_waiters SET expires_at = expires_at + 600 \
                 WHERE id = '{}'",
                waiter.id
            ),
        )
        .await;
        fixture.clock.advance_seconds(121);
        let processed = fixture.service.process_next("event-outage-worker").await;
        assert!(
            matches!(
                processed,
                Ok(crate::AiSubscriptionWaitWorkerOutcome::Queued { .. })
            ),
            "source_unavailable={source_unavailable}: {processed:?}"
        );
        let adoptions = AiSubscriptionWaitAdoptionRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .expect("adoptions load");
        assert_eq!(adoptions.len(), 1);
        assert_eq!(adoptions[0].outcome_kind, "matched");
    }
}

/// Checks that outlast the claim decide nothing: the worker gives the claim back
/// in time, and the next one sees the same event.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_slow_checks_after_an_event_release_the_wait() {
    let fixture = wait_fixture().await;
    let waiter = registered_waiter(&fixture).await;
    fixture.source.push(fixture.event(1, "wanted"));
    fixture.source.stalled.store(true, Ordering::SeqCst);
    let service = fixture.service_on(
        fixture.database.clone(),
        AiSubscriptionWaitLimits::new(
            Duration::seconds(2),
            Duration::seconds(30),
            16,
            3,
            1024 * 1024,
            1024 * 1024,
        )
        .expect("short claims"),
    );
    assert!(matches!(
        service.process_next("slow-worker").await,
        Ok(crate::AiSubscriptionWaitWorkerOutcome::Waiting { .. })
    ));
    let open = fixture.waiter(waiter.id).await;
    assert_eq!((open.state.as_str(), open.events_examined), ("waiting", 0));
    assert_eq!(open.claim_owner, None);

    fixture.source.stalled.store(false, Ordering::SeqCst);
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        fixture.service.process_next("slow-worker").await,
        Ok(crate::AiSubscriptionWaitWorkerOutcome::Queued { .. })
    ));
}

/// What keeps a wait from ending by itself, and whether the worker can claim it.
#[derive(Clone, Copy, Debug)]
enum Obstacle {
    Outage,
    HiddenParkedCheckpoint,
    HiddenSourceCheckpoint,
    HiddenCall,
}

/// A wait that cannot reach its own timeout ends a fixed time after it,
/// everything together and with one code that does not say why.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_wait_that_cannot_time_out_closes_a_fixed_time_later() {
    for obstacle in [
        Obstacle::Outage,
        Obstacle::HiddenParkedCheckpoint,
        Obstacle::HiddenSourceCheckpoint,
        Obstacle::HiddenCall,
    ] {
        let context = format!("{obstacle:?}");
        let fixture = wait_fixture().await;
        let waiter = registered_waiter(&fixture).await;
        let rows = HiddenRows::default();
        match obstacle {
            Obstacle::Outage => fixture.principal_active.set_outage(true),
            Obstacle::HiddenParkedCheckpoint => {
                rows.hide("AiRunCheckpointRecord", waiter.parked_checkpoint_id);
            }
            Obstacle::HiddenSourceCheckpoint => {
                rows.hide("AiRunCheckpointRecord", waiter.source_checkpoint_id);
            }
            Obstacle::HiddenCall => rows.hide("AiToolCallRecord", waiter.tool_call_id),
        }
        let service = fixture.service_on(
            rows.guard(&fixture.database),
            AiSubscriptionWaitLimits::default(),
        );
        // One second before the bound it is still open, however often a worker
        // looked at it.
        fixture.clock.advance_seconds(TIMEOUT_SECONDS);
        for _ in 0..3 {
            let processed = service.process_next("overdue-worker").await;
            assert!(
                matches!(processed, Err(AiError::PersistenceFailed)),
                "{context}: {processed:?}"
            );
            fixture.clock.advance_seconds(121);
        }
        fixture.clock.advance_seconds(3_600 - 3 * 121 - 1);
        let processed = service.process_next("overdue-worker").await;
        assert!(
            matches!(processed, Err(AiError::PersistenceFailed)),
            "{context}: {processed:?}"
        );
        WaitGraph::load(&fixture, &waiter)
            .await
            .assert_open(&context);

        fixture.clock.advance_seconds(121);
        let processed = service.process_next("overdue-worker").await;
        assert!(processed.is_ok(), "{context}: {processed:?}");
        let graph = WaitGraph::load(&fixture, &waiter).await;
        if matches!(obstacle, Obstacle::HiddenCall) {
            // The worker cannot close a row it cannot see. Its run is closed,
            // and retention closes the rest once the row is visible.
            assert_eq!(graph.waiter, "recovery_required");
            assert_eq!(
                graph.run,
                ("recovery_required".to_owned(), Some(OVERDUE.to_owned()))
            );
        } else {
            graph.assert_closed("recovery_required", OVERDUE, &context);
        }
        assert!(
            fixture.source.opened_positions.lock().unwrap().is_empty(),
            "{context}"
        );
        // Visible once, in the same words whatever the obstacle was.
        let audits =
            load_waiter_audit_events(&fixture.database, "ai.subscription_wait.overdue_closed")
                .await;
        assert_eq!(audits.len(), 1, "{context}");
        assert_eq!(audits[0].resource_reference, waiter.id.to_string());
        assert_eq!(audits[0].reason_code, OVERDUE);
        assert!(matches!(
            service.process_next("overdue-worker").await,
            Ok(crate::AiSubscriptionWaitWorkerOutcome::Idle)
        ));
    }
}

/// A run or session that cannot be read cannot be closed either. Its wait is
/// not closed without it, and does not keep other waits from being claimed.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_an_overdue_wait_does_not_close_without_its_run() {
    for entity in ["AiRunRecord", "AiSessionRecord"] {
        let fixture = wait_fixture().await;
        let waiter = registered_waiter(&fixture).await;
        let rows = HiddenRows::default();
        rows.hide(
            entity,
            if entity == "AiRunRecord" {
                waiter.run_id
            } else {
                waiter.session_id
            },
        );
        let healthy = registered_waiter(&fixture).await;
        crate::seeded_rows::execute(
            &fixture.database,
            &format!(
                "UPDATE graphql_orm_ai_subscription_waiters SET expires_at = expires_at - 86400 \
                 WHERE id = '{}'",
                waiter.id
            ),
        )
        .await;
        let service = fixture.service_on(
            rows.guard(&fixture.database),
            AiSubscriptionWaitLimits::default(),
        );
        let claim = service
            .claim_next("stranded-worker")
            .await
            .expect("the healthy waiter is reachable")
            .expect("the healthy waiter is claimed");
        assert_eq!(claim.waiter_id().0, healthy.id, "{entity}");
        assert!(matches!(
            service.claim_next("stranded-worker").await,
            Err(AiError::PersistenceFailed)
        ));
        WaitGraph::load(&fixture, &waiter).await.assert_open(entity);
    }
}

/// The outcome of a wait survives an attempt that could not adopt or consume
/// it. Another attempt takes it over, and the run's retry limit ends that.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_lapsed_attempt_leaves_its_wait_outcome_to_the_next_one() {
    for exhausted in [false, true] {
        let fixture = wait_fixture().await;
        let waiter = registered_waiter(&fixture).await;
        fixture.source.push(fixture.event(1, "wanted"));
        assert!(matches!(
            fixture.service.process_next("outcome-worker").await,
            Ok(crate::AiSubscriptionWaitWorkerOutcome::Queued { .. })
        ));
        let attempt = async || {
            let lease = fixture
                .run_service
                .claim_next("resume-worker")
                .await
                .expect("run claim")
                .expect("the run is claimable");
            let lease = fixture.run_service.start(&lease).await.expect("run start");
            let checkpoint = lease.latest_checkpoint_id().expect("linked outcome");
            (lease, checkpoint)
        };
        let lapse = async || {
            // Nobody else can work on the run before the lease is over.
            assert!(
                fixture
                    .run_service
                    .claim_next("resume-worker")
                    .await
                    .expect("run claim")
                    .is_none()
            );
            fixture.clock.advance(Duration::minutes(11));
            fixture
                .run_service
                .recover_expired_leases()
                .await
                .expect("lease recovery")
        };

        // The first attempt adopts but cannot consume.
        let (first, checkpoint) = attempt().await;
        assert!(
            fixture
                .service
                .adopt_wait(&first, checkpoint)
                .await
                .expect("adoption")
                .is_some()
        );
        fixture.principal_active.set_outage(true);
        let consumed = fixture
            .service
            .consume_wait_adoption(&first, checkpoint)
            .await;
        assert!(
            matches!(consumed, Err(AiError::PersistenceFailed)),
            "{consumed:?}"
        );
        let report = lapse().await;
        assert_eq!(report.checkpoint_requeued, 1, "{report:?}");

        // The second cannot adopt.
        let (second, checkpoint) = attempt().await;
        let adopted = fixture.service.adopt_wait(&second, checkpoint).await;
        assert!(matches!(adopted, Err(AiError::PersistenceFailed)));
        assert_eq!(lapse().await.checkpoint_requeued, 1);

        if exhausted {
            let (third, checkpoint) = attempt().await;
            assert!(
                fixture
                    .service
                    .adopt_wait(&third, checkpoint)
                    .await
                    .is_err()
            );
            assert_eq!(lapse().await.checkpoint_requeued, 1);
            let (fourth, checkpoint) = attempt().await;
            assert!(
                fixture
                    .service
                    .adopt_wait(&fourth, checkpoint)
                    .await
                    .is_err()
            );
            let report = lapse().await;
            assert_eq!(report.recovery_required, 1, "{report:?}");
            let run = AiRunRecord::find_by_id(&fixture.database, &waiter.run_id)
                .await
                .expect("run lookup")
                .expect("run exists");
            assert_eq!(run.state, "recovery_required");
            assert_eq!(
                run.error_code.as_deref(),
                Some("checkpoint_adoption_retry_exhausted")
            );
            continue;
        }

        fixture.principal_active.set_outage(false);
        let (third, checkpoint) = attempt().await;
        // The attempts before it lost the outcome for good.
        assert!(matches!(
            fixture.service.adopt_wait(&first, checkpoint).await,
            Err(AiError::Conflict | AiError::NotFound)
        ));
        assert!(
            fixture
                .service
                .adopt_wait(&third, checkpoint)
                .await
                .expect("adoption after the outage")
                .is_some()
        );
        // One attempt takes it once.
        assert!(matches!(
            fixture.service.adopt_wait(&third, checkpoint).await,
            Err(AiError::Conflict)
        ));
        assert!(
            fixture
                .service
                .consume_wait_adoption(&first, checkpoint)
                .await
                .is_err()
        );
        let consumed = fixture
            .service
            .consume_wait_adoption(&third, checkpoint)
            .await
            .expect("consumption after the outage");
        assert!(consumed.latest_checkpoint_id().is_none());
        let adoption = AiSubscriptionWaitAdoptionRecord::find_by_id(&fixture.database, &checkpoint)
            .await
            .expect("adoption lookup")
            .expect("adoption exists");
        assert_eq!(adoption.state, "consumed");
        assert_eq!(adoption.claimed_attempt_id, Some(third.attempt_id()));
    }
}

/// An attempt whose next checkpoint cannot be read reports that, and reports a
/// deleted one as a refusal only where nothing can be hiding it.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_hidden_outcome_row_is_not_a_refusal() {
    let fixture = wait_fixture().await;
    let waiter = registered_waiter(&fixture).await;
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        fixture.service.process_next("outcome-worker").await,
        Ok(crate::AiSubscriptionWaitWorkerOutcome::Queued { .. })
    ));
    let lease = fixture
        .run_service
        .claim_next("resume-worker")
        .await
        .expect("run claim")
        .expect("the run is claimable");
    let lease = fixture.run_service.start(&lease).await.expect("run start");
    let checkpoint = lease.latest_checkpoint_id().expect("linked outcome");
    for (entity, id) in [
        ("AiRunCheckpointRecord", checkpoint),
        ("AiToolCallRecord", waiter.tool_call_id),
        ("AiSessionRecord", waiter.session_id),
    ] {
        let rows = HiddenRows::default();
        rows.hide(entity, id);
        let service = fixture.service_on(
            rows.guard(&fixture.database),
            AiSubscriptionWaitLimits::default(),
        );
        assert!(
            matches!(
                service.adopt_wait(&lease, checkpoint).await,
                Err(AiError::PersistenceFailed)
            ),
            "{entity}"
        );
    }
    let absent = fixture.service.adopt_wait(&lease, Uuid::new_v4()).await;
    assert!(
        matches!(
            absent,
            Err(AiError::NotFound) if !cfg!(feature = "_mssql")
        ) || matches!(absent, Err(AiError::PersistenceFailed) if cfg!(feature = "_mssql")),
        "a deleted checkpoint"
    );
}

/// Content that no later attempt can read differently ends the wait at once.
/// A key, a policy or a mode that this worker does not have does not.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_damaged_wait_content_closes_the_wait_at_once() {
    use crate::ContentProtectionError::{
        KeyUnavailable, PolicyNotReady, Unsupported, ValidationFailed,
    };

    const DAMAGED: Option<(&str, &str)> =
        Some(("recovery_required", "subscription_wait_graph_invalid"));
    for (fault, closes) in [
        (ProtectionFault::Open(ValidationFailed), DAMAGED),
        (
            ProtectionFault::OtherScope,
            Some(("failed", "subscription_authority_revoked")),
        ),
        (ProtectionFault::NotReady, None),
        (ProtectionFault::Open(KeyUnavailable), None),
        (ProtectionFault::Open(PolicyNotReady), None),
        (ProtectionFault::Open(Unsupported), None),
    ] {
        let fixture = wait_fixture().await;
        let waiter = registered_waiter(&fixture).await;
        fixture.source.push(fixture.event(1, "wanted"));
        fixture.principal_active.set_protection(Some(fault));
        let processed = fixture.service.process_next("damage-worker").await;
        let graph = WaitGraph::load(&fixture, &waiter).await;
        let context = format!("{fault:?}: {processed:?}");
        assert!(fixture.source.opened_positions.lock().unwrap().is_empty());
        if let Some((state, reason)) = closes {
            assert!(processed.is_ok(), "{context}");
            graph.assert_closed(state, reason, &context);
            continue;
        }
        assert!(
            matches!(
                processed,
                Err(AiError::PersistenceFailed | AiError::RuntimeNotReady)
            ),
            "{context}"
        );
        graph.assert_open(&context);
        fixture.principal_active.set_protection(None);
        fixture.clock.advance_seconds(121);
        assert!(matches!(
            fixture.service.process_next("damage-worker").await,
            Ok(crate::AiSubscriptionWaitWorkerOutcome::Queued { .. })
        ));
    }

    for column in [
        "protected_request",
        "protected_cursor",
        "principal_reference",
    ] {
        let fixture = wait_fixture().await;
        let waiter = registered_waiter(&fixture).await;
        set_text(
            &fixture,
            "graphql_orm_ai_subscription_waiters",
            column,
            waiter.id,
            r#"{"notAValidEnvelope":true}"#,
        )
        .await;
        let processed = fixture.service.process_next("damage-worker").await;
        assert!(
            matches!(
                processed,
                Ok(crate::AiSubscriptionWaitWorkerOutcome::RecoveryRequired { .. })
            ),
            "{column}: {processed:?}"
        );
        WaitGraph::load(&fixture, &waiter).await.assert_closed(
            "recovery_required",
            "subscription_wait_graph_invalid",
            column,
        );
    }
}

async fn set_text(fixture: &WaitFixture, table: &str, column: &str, id: Uuid, value: &str) {
    crate::seeded_rows::execute(
        &fixture.database,
        &format!("UPDATE {table} SET {column} = '{value}' WHERE id = '{id}'"),
    )
    .await;
}

/// The same for an outcome that an attempt adopts.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_damaged_outcome_is_a_refusal() {
    use crate::ContentProtectionError::{KeyUnavailable, ValidationFailed};

    let fixture = wait_fixture().await;
    registered_waiter(&fixture).await;
    let (lease, checkpoint) = linked_outcome(&fixture).await;
    for (fault, refused) in [
        (ProtectionFault::Open(ValidationFailed), true),
        (ProtectionFault::OtherScope, true),
        (ProtectionFault::Open(KeyUnavailable), false),
        (ProtectionFault::NotReady, false),
    ] {
        fixture.principal_active.set_protection(Some(fault));
        let adopted = fixture.service.adopt_wait(&lease, checkpoint).await;
        let Err(error) = adopted else {
            panic!("{fault:?}")
        };
        assert_eq!(
            !crate::run_state::is_operational_failure(&error),
            refused,
            "{fault:?}: {error:?}"
        );
    }
    fixture.principal_active.set_protection(None);
    set_text(
        &fixture,
        "graphql_orm_ai_subscription_wait_adoptions",
        "protected_outcome",
        checkpoint,
        r#"{"notAValidEnvelope":true}"#,
    )
    .await;
    assert!(matches!(
        fixture.service.adopt_wait(&lease, checkpoint).await,
        Err(AiError::Conflict)
    ));
}

/// Queues the outcome of the fixture's one wait, and claims and starts the run.
async fn linked_outcome(fixture: &WaitFixture) -> (crate::AiRunLease, Uuid) {
    fixture.source.push(fixture.event(1, "wanted"));
    assert!(matches!(
        fixture.service.process_next("outcome-worker").await,
        Ok(crate::AiSubscriptionWaitWorkerOutcome::Queued { .. })
    ));
    let lease = fixture
        .run_service
        .claim_next("resume-worker")
        .await
        .expect("run claim")
        .expect("the run is claimable");
    let lease = fixture.run_service.start(&lease).await.expect("run start");
    let checkpoint = lease.latest_checkpoint_id().expect("linked outcome");
    (lease, checkpoint)
}

/// Lease recovery needs the rows that a checkpoint links to. A run whose rows
/// stay hidden is not skipped for ever: what recovery cannot decide counts as a
/// retry, at most once in 15 minutes, and the run closes after the last one. It
/// says the same for a hidden row and for one that SQL Server lost.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_run_with_unreadable_rows_closes_after_its_retries() {
    const PACE: i64 = 15 * 60;
    let run = async |fixture: &WaitFixture, id: Uuid| {
        AiRunRecord::find_by_id(&fixture.database, &id)
            .await
            .expect("run lookup")
            .expect("run exists")
    };
    for entity in [
        "AiRunCheckpointRecord",
        "AiBudgetReservationRecord",
        "AiSubscriptionWaitAdoptionRecord",
        "AiSubscriptionWaiterRecord",
        "AiToolCallRecord",
        "AiRunStepRecord",
        "deleted step",
    ] {
        for shown_again in [false, true] {
            let fixture = wait_fixture().await;
            let waiter = registered_waiter(&fixture).await;
            let call = AiToolCallRecord::find_by_id(&fixture.database, &waiter.tool_call_id)
                .await
                .expect("call lookup")
                .expect("call exists");
            let (lease, checkpoint) = linked_outcome(&fixture).await;
            let rows = HiddenRows::default();
            let deleted = entity == "deleted step";
            if deleted {
                if shown_again {
                    continue;
                }
                crate::seeded_rows::execute(
                    &fixture.database,
                    &format!(
                        "DELETE FROM graphql_orm_ai_run_steps WHERE id = '{}'",
                        waiter.tool_call_id
                    ),
                )
                .await;
            } else {
                rows.hide(
                    entity,
                    match entity {
                        "AiSubscriptionWaiterRecord" => waiter.id,
                        "AiToolCallRecord" | "AiRunStepRecord" => waiter.tool_call_id,
                        "AiBudgetReservationRecord" => {
                            call.budget_reservation_id.expect("the call's budget")
                        }
                        _ => checkpoint,
                    },
                );
            }
            let database = if deleted {
                fixture.database.clone()
            } else {
                rows.guard(&fixture.database)
            };
            let recovery = OrmAiRunService::new(
                database,
                fixture.clock.clone(),
                crate::AiRunServiceLimits::new(
                    Duration::minutes(5),
                    Duration::minutes(5),
                    16,
                    2,
                    8,
                )
                .expect("run limits"),
            );
            let before = run(&fixture, waiter.run_id).await;
            fixture.clock.advance_seconds(11 * 60);
            if deleted && !cfg!(feature = "_mssql") {
                // Nothing can hide a row here, so the graph is damaged.
                let report = recovery.recover_expired_leases().await.expect("recovery");
                assert_eq!(report.quarantined, 1, "{report:?}");
                continue;
            }
            for retries in 1..=2 {
                // Only the first pass in a while counts.
                for _ in 0..3 {
                    let report = recovery.recover_expired_leases().await.expect("recovery");
                    assert_eq!(report.skipped, 1, "{entity} {retries}: {report:?}");
                    assert_eq!(report.recovery_required, 0, "{entity}: {report:?}");
                    let open = run(&fixture, waiter.run_id).await;
                    assert_eq!(open.retry_count, retries, "{entity}");
                    assert_eq!(open.state, "running", "{entity}");
                    assert_eq!(open.lease_generation, before.lease_generation);
                    assert_eq!(open.lease_expires_at, before.lease_expires_at);
                    assert_eq!(open.effect_free_generation, before.effect_free_generation);
                    fixture.clock.advance_seconds(1);
                }
                // The attempt that lost its lease cannot use the run again.
                assert!(fixture.run_service.heartbeat(&lease).await.is_err());
                fixture.clock.advance_seconds(PACE);
                if shown_again {
                    break;
                }
            }
            if shown_again {
                rows.show_all();
                let report = recovery.recover_expired_leases().await.expect("recovery");
                assert_eq!(report.checkpoint_requeued, 1, "{entity}: {report:?}");
                let lease = fixture
                    .run_service
                    .claim_next("late-worker")
                    .await
                    .expect("run claim")
                    .expect("the run is claimable");
                let lease = fixture.run_service.start(&lease).await.expect("run start");
                assert!(
                    fixture
                        .service
                        .adopt_wait(&lease, checkpoint)
                        .await
                        .expect("adoption")
                        .is_some()
                );
                continue;
            }
            let report = recovery.recover_expired_leases().await.expect("recovery");
            assert_eq!(report.recovery_required, 1, "{entity}: {report:?}");
            assert_eq!(report.skipped, 0, "{entity}: {report:?}");
            let closed = run(&fixture, waiter.run_id).await;
            assert_eq!(closed.state, "recovery_required", "{entity}");
            assert_eq!(
                closed.error_code.as_deref(),
                Some("checkpoint_adoption_retry_exhausted"),
                "{entity}"
            );
            assert!(closed.attempt_id.is_none() && closed.next_attempt_at.is_none());
            let report = recovery.recover_expired_leases().await.expect("recovery");
            assert_eq!(report, crate::AiRunRecoveryReport::default(), "{entity}");
        }
    }
}

/// The owner is told about a closed run through its session. While the session
/// is hidden the run stays open, however many retries it used.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_run_does_not_close_without_its_session() {
    let fixture = wait_fixture().await;
    let waiter = registered_waiter(&fixture).await;
    linked_outcome(&fixture).await;
    let rows = HiddenRows::default();
    rows.hide("AiSessionRecord", waiter.session_id);
    let recovery = OrmAiRunService::new(
        rows.guard(&fixture.database),
        fixture.clock.clone(),
        crate::AiRunServiceLimits::new(Duration::minutes(5), Duration::minutes(5), 16, 0, 8)
            .expect("run limits"),
    );
    for _ in 0..3 {
        fixture.clock.advance_seconds(16 * 60);
        let report = recovery.recover_expired_leases().await.expect("recovery");
        assert_eq!(report.skipped, 1, "{report:?}");
    }
    rows.show_all();
    fixture.clock.advance_seconds(16 * 60);
    let report = recovery.recover_expired_leases().await.expect("recovery");
    assert_eq!(report.recovery_required, 1, "{report:?}");
}
