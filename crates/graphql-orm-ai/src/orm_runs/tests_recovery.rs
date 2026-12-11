//! Expired-lease recovery tests.

use std::sync::Arc;

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionMode};
use time::Duration;
use uuid::Uuid;

use super::checkpoint_parity::{attempt_outcomes, fixture, run_record, seed_queued};
use super::tests_support::{seed_completed_tool_batch, seed_queued_with_id};
use super::{AiRunRecoveryReport, AiRunServiceLimits, OrmAiRunService};
use crate::persistence::{
    AiRunRecord, AiRunRecordWhereInput, AiSessionRecord, UpdateAiRunRecordInput,
};
use crate::{AiError, AiRunState};

#[tokio::test]
async fn recovery_requeues_only_pre_provider_claims_and_fences_old_workers() {
    let fixture = fixture().await;
    let safe_run_id = seed_queued(&fixture).await;
    let safe_lease = fixture
        .service
        .claim_next("worker-safe")
        .await
        .expect("safe claim should succeed")
        .expect("safe run should be eligible");
    let uncertain_run_id = seed_queued(&fixture).await;
    let uncertain_lease = fixture
        .service
        .claim_next("worker-uncertain")
        .await
        .expect("uncertain claim should succeed")
        .expect("uncertain run should be eligible");
    let uncertain_lease = fixture
        .service
        .start(&uncertain_lease)
        .await
        .expect("uncertain claim should start");

    fixture.clock.advance_seconds(61);
    let report = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("expired leases should reconcile");
    assert_eq!(report.requeued, 1);
    assert_eq!(report.recovery_required, 1);
    assert_eq!(report.failed, 0);
    assert_eq!(report.completed, 0);
    assert_eq!(
        run_record(&fixture, safe_run_id).await.state,
        AiRunState::RetryScheduled.as_str()
    );
    assert_eq!(
        run_record(&fixture, uncertain_run_id).await.state,
        AiRunState::RecoveryRequired.as_str()
    );
    assert!(matches!(
        fixture.service.heartbeat(&safe_lease).await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        fixture.service.heartbeat(&uncertain_lease).await,
        Err(AiError::Conflict)
    ));

    let reclaimed = fixture
        .service
        .claim_next("worker-replacement")
        .await
        .expect("reclaim should succeed")
        .expect("safe retry should be eligible");
    assert_eq!(reclaimed.run_id(), safe_run_id);
    assert_eq!(reclaimed.lease_generation(), 2);
    let outcomes = attempt_outcomes(&fixture).await;
    assert_eq!(outcomes.len(), 2);
    assert!(
        outcomes
            .iter()
            .any(|outcome| outcome.outcome_code == "lease_expired_before_start")
    );
    assert!(
        outcomes
            .iter()
            .any(|outcome| outcome.outcome_code == "lease_expired_after_start")
    );
}

async fn assert_recovery_requeues_completed_tool_batch(provider_response_id: Option<&str>) {
    let fixture = fixture().await;
    let (run_id, checkpoint_id) = seed_completed_tool_batch(&fixture, provider_response_id).await;

    fixture.clock.advance_seconds(61);
    let report = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("exact tool checkpoint should requeue for adoption");
    assert_eq!(report.checkpoint_requeued, 1);
    assert_eq!(report.recovery_required, 0);
    let retry = run_record(&fixture, run_id).await;
    assert_eq!(retry.state, AiRunState::RetryScheduled.as_str());
    assert_eq!(retry.latest_checkpoint_id, Some(checkpoint_id));
    assert_eq!(
        retry.error_code.as_deref(),
        Some("checkpoint_adoption_ready")
    );

    let replacement = fixture
        .service
        .claim_next("worker-tool-adopter")
        .await
        .expect("replacement claim should succeed")
        .expect("checkpoint retry should be eligible");
    assert_eq!(replacement.lease_generation(), 2);
    assert_eq!(replacement.latest_checkpoint_id(), Some(checkpoint_id));
}

#[tokio::test]
async fn second_lease_expiry_before_adoption_requeues_again_without_aborting_the_pass() {
    for start_replacement in [false, true] {
        let fixture = fixture().await;
        let (run_id, checkpoint_id) =
            seed_completed_tool_batch(&fixture, Some("response-adoption-retry")).await;
        fixture.clock.advance_seconds(61);
        let first = fixture
            .service
            .recover_expired_leases()
            .await
            .expect("first recovery should requeue for adoption");
        assert_eq!(first.checkpoint_requeued, 1);
        let replacement = fixture
            .service
            .claim_next("worker-adopter")
            .await
            .expect("adoption claim should succeed")
            .expect("adoption retry should be eligible");
        assert_eq!(replacement.latest_checkpoint_id(), Some(checkpoint_id));
        if start_replacement {
            fixture
                .service
                .start(&replacement)
                .await
                .expect("adoption attempt should start");
        }
        // An unrelated run whose lease expires in the same pass.
        let other_run = seed_queued(&fixture).await;
        fixture
            .service
            .claim_next("worker-other")
            .await
            .expect("unrelated claim should succeed")
            .expect("unrelated run should be eligible");

        // The adopting attempt dies before consuming the checkpoint.
        fixture.clock.advance_seconds(61);
        let second = fixture
            .service
            .recover_expired_leases()
            .await
            .expect("a pre-adoption expiry must not abort the recovery pass");
        assert_eq!(second.checkpoint_requeued, 1, "start={start_replacement}");
        assert_eq!(second.requeued, 1, "start={start_replacement}");
        assert_eq!(second.quarantined, 0, "start={start_replacement}");
        let retry = run_record(&fixture, run_id).await;
        assert_eq!(retry.state, AiRunState::RetryScheduled.as_str());
        assert_eq!(retry.latest_checkpoint_id, Some(checkpoint_id));
        assert_eq!(
            retry.error_code.as_deref(),
            Some("checkpoint_adoption_ready")
        );
        assert_eq!(
            run_record(&fixture, other_run).await.state,
            AiRunState::RetryScheduled.as_str()
        );
    }
}

#[tokio::test]
async fn recovery_quarantines_a_malformed_row_and_still_recovers_the_rest() {
    let fixture = fixture().await;
    let broken = seed_queued(&fixture).await;
    let broken_lease = fixture
        .service
        .claim_next("worker-broken")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    fixture
        .service
        .start(&broken_lease)
        .await
        .expect("broken run should start");
    let healthy = seed_queued(&fixture).await;
    fixture
        .service
        .claim_next("worker-healthy")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    // Corrupt the running row: its checkpoint pointer names no checkpoint.
    let current = run_record(&fixture, broken).await;
    let outcome = fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.compare_and_swap::<AiRunRecord>(
                    &current.id,
                    current.row_version,
                    AiRunRecordWhereInput::default(),
                    UpdateAiRunRecordInput {
                        latest_checkpoint_id: Some(Some(Uuid::new_v4())),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("test corruption should commit");
    assert!(matches!(outcome, ConditionalUpdateOutcome::Updated(_)));

    fixture.clock.advance_seconds(61);
    let report = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("one malformed row must not abort the recovery pass");
    assert_eq!(report.requeued, 1);
    assert_eq!(report.quarantined, 1);
    assert_eq!(
        run_record(&fixture, healthy).await.state,
        AiRunState::RetryScheduled.as_str()
    );
    let quarantined = run_record(&fixture, broken).await;
    assert_eq!(quarantined.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        quarantined.error_code.as_deref(),
        Some("lease_recovery_state_invalid")
    );
    assert!(quarantined.lease_owner.is_none());
    assert!(quarantined.lease_expires_at.is_none());
    // The quarantined row leaves the scan, so the next pass is clean.
    let next = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("the next pass should succeed");
    assert_eq!(next, AiRunRecoveryReport::default());
}

#[tokio::test]
async fn recovery_quarantines_a_null_lease_expiry_and_still_recovers_the_rest() {
    let fixture = fixture().await;
    let broken = seed_queued(&fixture).await;
    let broken_lease = fixture
        .service
        .claim_next("worker-broken")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    fixture
        .service
        .start(&broken_lease)
        .await
        .expect("broken run should start");
    let healthy = seed_queued(&fixture).await;
    fixture
        .service
        .claim_next("worker-healthy")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    // A leased row with no expiry must be scanned, not silently omitted.
    let current = run_record(&fixture, broken).await;
    let outcome = fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.compare_and_swap::<AiRunRecord>(
                    &current.id,
                    current.row_version,
                    AiRunRecordWhereInput::default(),
                    UpdateAiRunRecordInput {
                        lease_expires_at: Some(None),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("test corruption should commit");
    assert!(matches!(outcome, ConditionalUpdateOutcome::Updated(_)));

    fixture.clock.advance_seconds(61);
    let report = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("one malformed row must not abort the recovery pass");
    assert_eq!(report.requeued, 1);
    assert_eq!(report.quarantined, 1);
    assert_eq!(
        run_record(&fixture, healthy).await.state,
        AiRunState::RetryScheduled.as_str()
    );
    let quarantined = run_record(&fixture, broken).await;
    assert_eq!(quarantined.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        quarantined.error_code.as_deref(),
        Some("lease_recovery_state_invalid")
    );
    assert!(quarantined.lease_owner.is_none());
    assert!(quarantined.lease_expires_at.is_none());
    // The quarantined row leaves the scan, so the next pass is clean.
    let next = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("the next pass should succeed");
    assert_eq!(next, AiRunRecoveryReport::default());
}

#[tokio::test]
async fn lease_recovery_grace_tolerates_a_fast_recovery_clock() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    fixture
        .service
        .claim_next("worker-grace")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let limits = fixture
        .service
        .limits
        .with_lease_recovery_grace(Duration::seconds(30))
        .expect("grace within the lease TTL should validate");
    assert!(
        fixture
            .service
            .limits
            .with_lease_recovery_grace(Duration::seconds(61))
            .is_err()
    );
    assert!(
        fixture
            .service
            .limits
            .with_lease_recovery_grace(Duration::seconds(-1))
            .is_err()
    );
    assert!(
        fixture
            .service
            .limits
            .with_lease_recovery_grace(Duration::MAX)
            .is_err()
    );
    assert!(
        fixture
            .service
            .limits
            .with_lease_recovery_grace(Duration::seconds(60))
            .is_ok()
    );
    let recovering = OrmAiRunService::new(
        fixture.database.clone(),
        Arc::new(fixture.clock.clone()),
        limits,
    );
    // The recovering process's clock runs 20 seconds past the lease.
    fixture.clock.advance_seconds(80);
    assert_eq!(
        recovering
            .recover_expired_leases()
            .await
            .expect("recovery should succeed")
            .requeued,
        0
    );
    assert_eq!(
        run_record(&fixture, run_id).await.state,
        AiRunState::Leased.as_str()
    );
    fixture.clock.advance_seconds(11);
    assert_eq!(
        recovering
            .recover_expired_leases()
            .await
            .expect("recovery should succeed")
            .requeued,
        1
    );
}

#[tokio::test]
async fn default_limits_tolerate_a_recovery_clock_ahead_of_the_lease_holder() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    // A 60-second lease gets the default grace: a quarter of its TTL.
    let limits = AiRunServiceLimits::new(Duration::seconds(60), Duration::hours(1), 16, 2, 8)
        .expect("default limits should validate");
    assert_eq!(limits.lease_recovery_grace(), Duration::seconds(15));
    let service = OrmAiRunService::new(
        fixture.database.clone(),
        Arc::new(fixture.clock.clone()),
        limits,
    );
    service
        .claim_next("worker-default-grace")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    // The recovering process's clock is ten seconds ahead of the lease
    // holder's. By its clock the lease expired five seconds ago, while the
    // holder still has five seconds left to heartbeat.
    fixture.clock.advance_seconds(65);
    assert_eq!(
        service
            .recover_expired_leases()
            .await
            .expect("recovery should succeed")
            .requeued,
        0
    );
    assert_eq!(
        run_record(&fixture, run_id).await.state,
        AiRunState::Leased.as_str()
    );
    // Once the grace has also passed, the dead lease is recovered.
    fixture.clock.advance_seconds(11);
    assert_eq!(
        service
            .recover_expired_leases()
            .await
            .expect("recovery should succeed")
            .requeued,
        1
    );

    // The default is capped at 30 seconds, rounds down to whole seconds,
    // and a host can still opt out.
    let limits = |ttl| AiRunServiceLimits::new(ttl, Duration::hours(1), 16, 2, 8).unwrap();
    assert_eq!(
        limits(Duration::hours(1)).lease_recovery_grace(),
        Duration::seconds(30)
    );
    assert_eq!(
        limits(Duration::seconds(10)).lease_recovery_grace(),
        Duration::seconds(2)
    );
    assert_eq!(
        limits(Duration::seconds(3)).lease_recovery_grace(),
        Duration::ZERO
    );
    assert_eq!(
        limits(Duration::hours(1))
            .with_lease_recovery_grace(Duration::ZERO)
            .unwrap()
            .lease_recovery_grace(),
        Duration::ZERO
    );
}

#[tokio::test]
async fn runs_whose_session_is_gone_are_quarantined_without_holding_the_window() {
    let fixture = fixture().await;
    let scan = fixture.service.limits.maximum_candidate_scan();
    // A full window of the oldest expired rows whose recovery always
    // fails: their sessions are gone, so the terminal event cannot write.
    let mut broken = Vec::new();
    for index in 0..scan {
        let run = seed_queued_with_id(&fixture, Uuid::from_u128(index as u128 + 1)).await;
        let lease = fixture
            .service
            .claim_next("worker-broken")
            .await
            .expect("claim should succeed")
            .expect("run should be eligible");
        fixture
            .service
            .start(&lease)
            .await
            .expect("run should start");
        broken.push(run);
    }
    let healthy = seed_queued_with_id(&fixture, Uuid::from_u128(u128::MAX)).await;
    let lease = fixture
        .service
        .claim_next("worker-healthy")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    fixture
        .service
        .start(&lease)
        .await
        .expect("run should start");
    for run in &broken {
        let session = run_record(&fixture, *run).await.session_id;
        AiSessionRecord::delete_by_id(&fixture.database, &session)
            .await
            .expect("test session delete should succeed");
    }
    fixture.clock.advance_seconds(61);
    let first = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("failing rows must not fail the pass");
    // A missing session is a durable defect of the run's own linkage, so
    // they are closed for manual recovery instead of holding the window.
    assert_eq!(first.quarantined as usize, scan, "{first:?}");
    assert_eq!(first.skipped, 0);
    for run in &broken {
        let record = run_record(&fixture, *run).await;
        assert_eq!(record.state, AiRunState::RecoveryRequired.as_str());
        assert_eq!(
            record.error_code.as_deref(),
            Some("lease_recovery_state_invalid")
        );
    }
    // A fresh service, as after a restart, carries no scan state.
    let restarted = OrmAiRunService::new(
        fixture.database.clone(),
        Arc::new(fixture.clock.clone()),
        fixture.service.limits,
    );
    let second = restarted
        .recover_expired_leases()
        .await
        .expect("the next pass should reach the healthy row");
    assert_eq!(second.recovery_required, 1, "{second:?}");
    assert_eq!(
        run_record(&fixture, healthy).await.state,
        AiRunState::RecoveryRequired.as_str()
    );
}

#[tokio::test]
async fn recovery_scan_finds_an_expired_lease_behind_a_full_window_of_live_leases() {
    let fixture = fixture().await;
    // The expired run sorts after every live run by primary key.
    let expired = seed_queued_with_id(&fixture, Uuid::from_u128(u128::MAX)).await;
    fixture
        .service
        .claim_next("worker-expired")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    fixture.clock.advance_seconds(30);
    let scan = fixture.service.limits.maximum_candidate_scan();
    for index in 0..=scan {
        seed_queued_with_id(&fixture, Uuid::from_u128(index as u128 + 1)).await;
        fixture
            .service
            .claim_next("worker-live")
            .await
            .expect("claim should succeed")
            .expect("run should be eligible");
    }
    fixture.clock.advance_seconds(31);
    let report = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("recovery should succeed");
    assert_eq!(report.requeued, 1);
    assert_eq!(
        run_record(&fixture, expired).await.state,
        AiRunState::RetryScheduled.as_str()
    );
}

#[tokio::test]
async fn recovery_requeues_stateful_and_stateless_completed_tool_batches() {
    assert_recovery_requeues_completed_tool_batch(Some("response-tool-checkpoint")).await;
    assert_recovery_requeues_completed_tool_batch(None).await;
}
