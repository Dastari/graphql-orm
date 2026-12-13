//! Waits whose run closed or gave up its lease before it used the outcome
//! (#1559).
#[cfg(not(feature = "_mssql"))]
use super::repair::delete_and_purge;
use super::*;
use crate::orm_subscription_waits::AiSubscriptionWaitWorkerOutcome;
use crate::persistence::{AiSubscriptionWaitAdoptionRecord, AiToolCallRecord};

impl WaitFixture {
    /// Registers a wait whose event arrives, and starts the run that resumes.
    async fn resumed(&self) -> (AiRegisteredSubscriptionWait, AiRunLease, Uuid) {
        let registered = self.register().await;
        self.source.push(self.event(1, "wanted"));
        assert!(matches!(
            self.service.process_next("leftover-wait-worker").await,
            Ok(AiSubscriptionWaitWorkerOutcome::Queued { .. })
        ));
        let lease = self.claim_and_start().await;
        assert_eq!(lease.run_id(), registered.run_id());
        let adoption_id = lease.latest_checkpoint_id().unwrap();
        (registered, lease, adoption_id)
    }

    async fn claim_and_start(&self) -> AiRunLease {
        let claimed = self
            .run_service
            .claim_next("leftover-run-worker")
            .await
            .unwrap()
            .unwrap();
        self.run_service.start(&claimed).await.unwrap()
    }

    async fn finish(&self, lease: &AiRunLease, state: AiRunState) {
        self.run_service
            .finish(
                lease,
                crate::AiRunCompletion::new(
                    state,
                    "leftover_test",
                    (state != AiRunState::Completed).then(|| "leftover_test".to_owned()),
                    None,
                )
                .unwrap(),
            )
            .await
            .unwrap();
    }
}

/// The next attempt no longer points at the outcome, so a retry ends the wait.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_retry_ends_the_wait_of_its_attempt() {
    for adopted in [false, true] {
        let fixture = wait_fixture().await;
        let (registered, lease, adoption_id) = fixture.resumed().await;
        if adopted {
            fixture
                .service
                .adopt_wait(&lease, adoption_id)
                .await
                .unwrap()
                .unwrap();
        }
        fixture
            .run_service
            .schedule_retry(&lease, Duration::ZERO, "provider_unavailable")
            .await
            .unwrap();
        let waiter = fixture.waiter(registered.waiter_id().0).await;
        assert_eq!(waiter.state, "recovery_required", "{adopted}");
        let adoption =
            AiSubscriptionWaitAdoptionRecord::find_by_id(&fixture.database, &adoption_id)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(adoption.state, "recovery_required", "{adopted}");
        assert!(adoption.consumed_at.is_none(), "{adopted}");
        let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.state, "recovery_required", "{adopted}");

        let next = fixture.claim_and_start().await;
        assert!(next.latest_checkpoint_id().is_none(), "{adopted}");
        fixture.finish(&next, AiRunState::Completed).await;
        #[cfg(not(feature = "_mssql"))]
        assert!(
            delete_and_purge(&fixture, lease.session_id().0, async |_| {}).await,
            "{adopted}"
        );
    }
}

/// A run can close between the arrival of the outcome and its use.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_retention_settles_the_wait_of_a_closed_run() {
    for (case, expected) in [
        ("failed_before_adoption", "recovery_required"),
        ("failed_after_adoption", "recovery_required"),
        ("cancelled_adoption", "cancelled"),
        ("still_waiting", "recovery_required"),
        ("expired_claim", "recovery_required"),
    ] {
        let fixture = wait_fixture().await;
        let (waiter_id, session_id) = if matches!(case, "still_waiting" | "expired_claim") {
            let registered = fixture.register().await;
            if case == "expired_claim" {
                fixture
                    .service
                    .claim_next("lost-wait-worker")
                    .await
                    .unwrap()
                    .unwrap();
            }
            crate::seeded_rows::execute(
                &fixture.database,
                &format!(
                    "UPDATE graphql_orm_ai_runs SET state = 'failed' WHERE id = '{}'",
                    registered.run_id().0
                ),
            )
            .await;
            let waiter = fixture.waiter(registered.waiter_id().0).await;
            (waiter.id, waiter.session_id)
        } else {
            let (registered, lease, adoption_id) = fixture.resumed().await;
            if case == "failed_after_adoption" {
                fixture
                    .service
                    .adopt_wait(&lease, adoption_id)
                    .await
                    .unwrap()
                    .unwrap();
            }
            if case == "cancelled_adoption" {
                // As an owner's cancellation leaves it.
                crate::seeded_rows::execute(
                    &fixture.database,
                    &format!(
                        "UPDATE graphql_orm_ai_subscription_wait_adoptions \
                         SET state = 'cancelled' WHERE id = '{adoption_id}'"
                    ),
                )
                .await;
            }
            fixture.finish(&lease, AiRunState::Failed).await;
            (registered.waiter_id().0, lease.session_id().0)
        };
        if case == "expired_claim" {
            // A worker that still holds the wait keeps it.
            assert!(!delete_and_purge(&fixture, session_id, async |_| {}).await);
            assert_eq!(fixture.waiter(waiter_id).await.state, "claimed");
            fixture.clock.advance(Duration::hours(1));
        }
        crate::AiSessionRetentionService::prune_session_content(
            &crate::OrmAiSessionRetentionService::new(
                fixture.database.clone(),
                fixture.clock.clone(),
                crate::AiSessionRetentionLimits::default(),
            ),
            None,
        )
        .await
        .unwrap();
        assert_eq!(fixture.waiter(waiter_id).await.state, expected, "{case}");
        assert!(
            delete_and_purge(&fixture, session_id, async |_| {}).await,
            "{case}"
        );
    }
}

/// A wait that closed as failed leaves nothing open.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_session_with_a_failed_wait_purges() {
    let fixture = wait_fixture().await;
    let registered = fixture.register().await;
    let waiter = fixture.waiter(registered.waiter_id().0).await;
    fixture.principal_active.store(false, Ordering::SeqCst);
    assert!(matches!(
        fixture.service.process_next("failed-wait-worker").await,
        Ok(AiSubscriptionWaitWorkerOutcome::Closed { .. })
    ));
    let call = AiToolCallRecord::find_by_id(&fixture.database, &registered.tool_call_id().0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.state, "failed");
    assert!(delete_and_purge(&fixture, waiter.session_id, async |_| {}).await);
}
