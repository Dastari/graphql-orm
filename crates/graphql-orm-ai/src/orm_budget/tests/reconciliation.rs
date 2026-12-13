//! Unit tests for budget reconciliation, cancellation settlement, and lease recovery.

use std::sync::Arc;

use agql_auth::FixedClock;
use time::Duration;
use uuid::Uuid;

use super::super::validation::validate_reconciliation_actual;
use super::support::{
    SUBJECT, cancel_running_run, fixture, only_counter, request, seed_running_run, usage_entries,
};
use crate::persistence::AiBudgetReservationRecord;
use crate::{
    AiBudgetAmounts, AiBudgetReconciliation, AiBudgetReconciliationOutcome, AiBudgetService,
    AiError,
};

#[tokio::test]
async fn a_cancelled_attempt_still_reconciles_its_own_reservation() {
    let fixture = fixture(100).await;
    let run = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    let reservation = fixture
        .service
        .reserve(
            &fixture.principal,
            request(run.0, run.1, run.2, 60, "cancelled-late", fixture.now),
        )
        .await
        .expect("reservation should succeed");
    cancel_running_run(&fixture.database, run.1).await;
    let reconciliation = AiBudgetReconciliation {
        reservation_id: reservation.id(),
        attempt_id: run.2,
        lease_generation: 1,
        actual: Some(AiBudgetAmounts {
            input_tokens: 40,
            output_tokens: 5,
            tool_units: 0,
            image_units: 0,
            cost_microunits: 80,
            runs: 1,
        }),
        cached_input_tokens: Some(0),
        outcome: AiBudgetReconciliationOutcome::Commit,
    };
    // A different attempt of the same cancelled run stays fenced.
    let mut stranger = reconciliation.clone();
    stranger.attempt_id = Uuid::new_v4();
    assert!(matches!(
        fixture
            .service
            .reconcile(&fixture.principal, stranger)
            .await,
        Err(AiError::Conflict)
    ));
    fixture
        .service
        .reconcile(&fixture.principal, reconciliation)
        .await
        .expect("the cancelled attempt must settle its actual usage");
    let counter = only_counter(&fixture.database).await;
    assert_eq!(counter.reserved_input_tokens, 0);
    assert_eq!(counter.committed_input_tokens, 40);
}

#[tokio::test]
async fn a_cancelled_attempt_cannot_reconcile_while_the_runtime_is_closed() {
    for advance in [false, true] {
        let fixture = fixture(100).await;
        let run = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
        let reservation = fixture
            .service
            .reserve(
                &fixture.principal,
                request(run.0, run.1, run.2, 60, "cancelled-restore", fixture.now),
            )
            .await
            .expect("reservation should succeed");
        cancel_running_run(&fixture.database, run.1).await;
        // A restore closes the runtime, or a successor epoch replaces the
        // one the attempt was leased under.
        if advance {
            crate::orm_runtime_recovery::advance_test_epoch(&fixture.database).await;
        } else {
            crate::orm_runtime_recovery::close_test_epoch(&fixture.database).await;
        }
        let result = fixture
            .service
            .reconcile(
                &fixture.principal,
                AiBudgetReconciliation {
                    reservation_id: reservation.id(),
                    attempt_id: run.2,
                    lease_generation: 1,
                    actual: Some(AiBudgetAmounts {
                        input_tokens: 40,
                        output_tokens: 5,
                        tool_units: 0,
                        image_units: 0,
                        cost_microunits: 80,
                        runs: 1,
                    }),
                    cached_input_tokens: Some(0),
                    outcome: AiBudgetReconciliationOutcome::Commit,
                },
            )
            .await;
        if advance {
            assert!(matches!(result, Err(AiError::Conflict)), "{result:?}");
        } else {
            assert!(
                matches!(result, Err(AiError::RuntimeNotReady)),
                "{result:?}"
            );
        }
        let counter = only_counter(&fixture.database).await;
        assert_eq!(counter.reserved_input_tokens, 60);
        assert_eq!(counter.committed_input_tokens, 0);
        assert!(usage_entries(&fixture.database).await.is_empty());
    }
}

#[tokio::test]
async fn reservations_still_owned_cannot_hide_a_stranded_one_from_settlement() {
    let fixture = fixture(1_000).await;
    // The stranded reservation is the oldest; newer reservations sort
    // first and are still owned by live attempts.
    let stranded = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    let stranded_reservation = fixture
        .service
        .reserve(
            &fixture.principal,
            request(
                stranded.0,
                stranded.1,
                stranded.2,
                60,
                "stranded",
                fixture.now,
            ),
        )
        .await
        .expect("reservation should succeed");
    cancel_running_run(&fixture.database, stranded.1).await;
    let stranded_created_at =
        AiBudgetReservationRecord::find_by_id(&fixture.database, &stranded_reservation.id().0)
            .await
            .unwrap()
            .unwrap()
            .created_at;
    // Wait until the wall clock's whole-second timestamp advances past the
    // stranded reservation so subsequent reservations sort strictly newer.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if time::OffsetDateTime::now_utc().unix_timestamp() > stranded_created_at {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("wall-clock second should advance past stranded reservation");
    for index in 0..2 {
        let live = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
        fixture
            .service
            .reserve(
                &fixture.principal,
                request(
                    live.0,
                    live.1,
                    live.2,
                    60,
                    &format!("owned-{index}"),
                    fixture.now,
                ),
            )
            .await
            .expect("reservation should succeed");
    }
    // One candidate per pass, after every reservation expired but while
    // the owning leases are still live.
    // Each pass uses a fresh service, as after a restart: progress must
    // not depend on process memory.
    let runs = || {
        crate::OrmAiRunService::new(
            fixture.database.clone(),
            Arc::new(FixedClock::new(fixture.now + Duration::seconds(180))),
            crate::AiRunServiceLimits::new(Duration::seconds(60), Duration::hours(1), 1, 2, 8)
                .expect("run limits should validate"),
        )
    };
    let mut settled = 0;
    for _ in 0..3 {
        settled += runs()
            .recover_expired_leases()
            .await
            .expect("recovery should succeed")
            .budget_reservations_settled;
    }
    assert_eq!(settled, 1);
    let record =
        AiBudgetReservationRecord::find_by_id(&fixture.database, &stranded_reservation.id().0)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(record.state, "committed");
    let counter = only_counter(&fixture.database).await;
    assert_eq!(counter.reserved_input_tokens, 120);
    assert_eq!(counter.committed_input_tokens, 60);
}

#[tokio::test]
async fn lease_recovery_settles_expired_reservations_of_closed_attempts() {
    for uncertain in [false, true] {
        let fixture = fixture(100).await;
        let run = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
        let reservation = fixture
            .service
            .reserve(
                &fixture.principal,
                request(run.0, run.1, run.2, 60, "closed-attempt", fixture.now),
            )
            .await
            .expect("reservation should succeed");
        if uncertain {
            fixture
                .service
                .reconcile(
                    &fixture.principal,
                    AiBudgetReconciliation {
                        reservation_id: reservation.id(),
                        attempt_id: run.2,
                        lease_generation: 1,
                        actual: None,
                        cached_input_tokens: None,
                        outcome: AiBudgetReconciliationOutcome::MarkUncertain,
                    },
                )
                .await
                .expect("dispatch should mark the reservation uncertain");
        }
        // The worker is cancelled and never reports its usage.
        cancel_running_run(&fixture.database, run.1).await;
        let runs = |seconds: i64| {
            crate::OrmAiRunService::new(
                fixture.database.clone(),
                Arc::new(FixedClock::new(fixture.now + Duration::seconds(seconds))),
                crate::AiRunServiceLimits::new(Duration::seconds(60), Duration::hours(1), 16, 2, 8)
                    .expect("run limits should validate"),
            )
        };
        // While the reservation is unexpired the stopped worker may still
        // settle it, so recovery leaves it alone.
        runs(60)
            .recover_expired_leases()
            .await
            .expect("recovery should succeed");
        assert_eq!(
            only_counter(&fixture.database).await.reserved_input_tokens,
            60
        );

        runs(180)
            .recover_expired_leases()
            .await
            .expect("recovery should settle the stranded reservation");
        let counter = only_counter(&fixture.database).await;
        assert_eq!(counter.reserved_input_tokens, 0, "uncertain={uncertain}");
        assert_eq!(counter.committed_input_tokens, 60, "uncertain={uncertain}");
        let record = AiBudgetReservationRecord::find_by_id(&fixture.database, &reservation.id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(record.state, "committed");
    }
}

#[tokio::test]
async fn reservation_and_commit_reconciliation_are_idempotent_and_release_unused_capacity() {
    let fixture = fixture(100).await;
    let run = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    let reservation_request = request(run.0, run.1, run.2, 60, "idempotent", fixture.now);
    let reservation = fixture
        .service
        .reserve(&fixture.principal, reservation_request.clone())
        .await
        .expect("first reservation should succeed");
    let replay = fixture
        .service
        .reserve(&fixture.principal, reservation_request.clone())
        .await
        .expect("exact reservation replay should be idempotent");
    assert_eq!(reservation.id(), replay.id());

    let mut changed = reservation_request;
    changed.model = "different-model".to_owned();
    assert!(matches!(
        fixture.service.reserve(&fixture.principal, changed).await,
        Err(AiError::Conflict)
    ));

    let reconciliation = AiBudgetReconciliation {
        reservation_id: reservation.id(),
        attempt_id: run.2,
        lease_generation: 1,
        actual: Some(AiBudgetAmounts {
            input_tokens: 40,
            output_tokens: 5,
            tool_units: 0,
            image_units: 0,
            cost_microunits: 80,
            runs: 1,
        }),
        cached_input_tokens: Some(4),
        outcome: AiBudgetReconciliationOutcome::Commit,
    };
    let committed = fixture
        .service
        .reconcile(&fixture.principal, reconciliation.clone())
        .await
        .expect("authoritative usage should commit");
    let replay = fixture
        .service
        .reconcile(&fixture.principal, reconciliation)
        .await
        .expect("same reconciliation should be idempotent");
    assert_eq!(committed, replay);
    assert_eq!(committed.committed.input_tokens, 40);
    assert_eq!(committed.released.input_tokens, 20);
    assert_eq!(committed.released.output_tokens, 5);

    let usage = usage_entries(&fixture.database).await;
    assert_eq!(usage.len(), 1, "an exact replay must not duplicate usage");
    assert_eq!(usage[0].budget_reservation_id, reservation.id().0);
    assert_eq!(usage[0].principal_kind, "user");
    assert_eq!(usage[0].principal_subject, SUBJECT);
    assert_eq!(usage[0].input_tokens, 40);
    assert_eq!(usage[0].cached_input_tokens, 4);
    assert_eq!(usage[0].output_tokens, 5);
    assert_eq!(usage[0].cost_microunits, Some(80));

    let counter = only_counter(&fixture.database).await;
    assert_eq!(counter.reserved_input_tokens, 0);
    assert_eq!(counter.committed_input_tokens, 40);
    assert_eq!(counter.committed_runs, 1);

    let next = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    fixture
        .service
        .reserve(
            &fixture.principal,
            request(
                next.0,
                next.1,
                next.2,
                60,
                "remaining-capacity",
                fixture.now,
            ),
        )
        .await
        .expect("proven unused capacity should be reusable");
}

#[tokio::test]
async fn uncertain_usage_remains_held_until_authoritative_commit() {
    let fixture = fixture(100).await;
    let run = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    let reservation = fixture
        .service
        .reserve(
            &fixture.principal,
            request(run.0, run.1, run.2, 80, "uncertain", fixture.now),
        )
        .await
        .expect("reservation should succeed");
    let uncertain = AiBudgetReconciliation {
        reservation_id: reservation.id(),
        attempt_id: run.2,
        lease_generation: 1,
        actual: None,
        cached_input_tokens: None,
        outcome: AiBudgetReconciliationOutcome::MarkUncertain,
    };
    let held = fixture
        .service
        .reconcile(&fixture.principal, uncertain.clone())
        .await
        .expect("uncertain external execution should remain held");
    assert_eq!(held.held.input_tokens, 80);
    assert_eq!(
        fixture
            .service
            .reconcile(&fixture.principal, uncertain)
            .await
            .expect("uncertain replay should be idempotent"),
        held
    );

    let blocked = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    assert!(matches!(
        fixture
            .service
            .reserve(
                &fixture.principal,
                request(blocked.0, blocked.1, blocked.2, 30, "blocked", fixture.now),
            )
            .await,
        Err(AiError::BudgetDenied)
    ));
    assert!(matches!(
        fixture
            .service
            .reconcile(
                &fixture.principal,
                AiBudgetReconciliation {
                    reservation_id: reservation.id(),
                    attempt_id: run.2,
                    lease_generation: 1,
                    actual: None,
                    cached_input_tokens: None,
                    outcome: AiBudgetReconciliationOutcome::ReleaseUnused,
                },
            )
            .await,
        Err(AiError::Conflict)
    ));

    fixture
        .service
        .reconcile(
            &fixture.principal,
            AiBudgetReconciliation {
                reservation_id: reservation.id(),
                attempt_id: run.2,
                lease_generation: 1,
                actual: Some(AiBudgetAmounts {
                    input_tokens: 50,
                    output_tokens: 5,
                    tool_units: 0,
                    image_units: 0,
                    cost_microunits: 80,
                    runs: 1,
                }),
                cached_input_tokens: Some(5),
                outcome: AiBudgetReconciliationOutcome::Commit,
            },
        )
        .await
        .expect("authoritative recovery usage should settle an uncertain call");

    let remaining = seed_running_run(&fixture.database, &fixture.principal, fixture.now).await;
    fixture
        .service
        .reserve(
            &fixture.principal,
            request(
                remaining.0,
                remaining.1,
                remaining.2,
                50,
                "after-recovery",
                fixture.now,
            ),
        )
        .await
        .expect("only authoritative unused capacity should be reusable");
}

#[test]
fn complete_actual_usage_can_exceed_reserved_estimate_without_truncation() {
    let reserved = AiBudgetAmounts {
        input_tokens: 16_384,
        output_tokens: 2_048,
        runs: 1,
        ..Default::default()
    };
    let actual = AiBudgetAmounts {
        input_tokens: 29_390,
        output_tokens: 3_000,
        runs: 1,
        ..Default::default()
    };
    assert_eq!(
        validate_reconciliation_actual(
            reserved,
            Some(actual),
            Some(17_152),
            AiBudgetReconciliationOutcome::Commit
        )
        .unwrap(),
        Some(actual)
    );
}
