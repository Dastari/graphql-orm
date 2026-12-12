//! Submissions whose session ended or whose store was restored.

use super::defects::{LATER, claimed};
use super::*;
use crate::runtime::ai_schema_module_fingerprint;
use crate::{AiError, OrmAiRestoreFactCollector, OrmAiRuntimeRecoveryService};

const ARCHIVED: &str = "state = 'archived', archived_at = 1800000000";
const DELETING: &str = "state = 'deleting', deleted_at = 1800000000";

impl Queue {
    async fn set_session(&self, seeded: &Seeded, assignment: &str) {
        self.change_linked(
            seeded,
            "session_id",
            &format!("UPDATE graphql_orm_ai_sessions SET {assignment}"),
        )
        .await;
    }
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_expiry_closes_the_run_of_an_archived_or_deleting_session() {
    let queue = Queue::new().await;
    let deadline = NOW + 10;
    let mut ended = Vec::new();
    for session in [ARCHIVED, DELETING] {
        let seeded = queue.seed_due(150, deadline).await;
        queue.set_session(&seeded, session).await;
        ended.push(seeded);
    }

    // Before the deadline the provider response is never retrieved for them.
    assert!(
        queue
            .service_at(deadline - 1, 8, MAXIMUM_RETRIES)
            .claim_next("reconciler")
            .await
            .is_err()
    );
    for seeded in &ended {
        let record = queue.submission(seeded.id).await;
        assert_eq!(record.state, "waiting_provider");
        assert_eq!(record.reconciliation_generation, 0);
    }

    let service = queue.service_at(deadline, 8, MAXIMUM_RETRIES);
    assert_eq!(service.close_expired().await.expect("expiry should run"), 2);
    for seeded in &ended {
        let record = queue.submission(seeded.id).await;
        assert_eq!(record.state, "recovery_required");
        assert_eq!(
            record.safe_error_code.as_deref(),
            Some("provider_response_deadline_expired")
        );
        assert_eq!(queue.run_state(seeded).await, "recovery_required");
    }
    assert_eq!(service.close_expired().await.expect("expiry should run"), 0);
}

/// Expiry accepts an ended session, not a mismatched one.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_expiry_keeps_every_other_session_check() {
    let queue = Queue::new().await;
    for session in [
        // Purged, or marked by something other than the session service.
        "state = 'deleted', deleted_at = 1800000000",
        "state = 'deleting'",
        "state = 'archived', deleted_at = 1800000000",
        "state = 'active', deleted_at = 1800000000",
        "state = 'archived', owner_subject = 'someone-else'",
        "state = 'deleting', deleted_at = 1800000000, scope_id = 'another-tenant'",
        "state = 'deleting', deleted_at = 1800000000, tenant_id = 'another-tenant'",
    ] {
        let seeded = queue.seed_due(150, NOW).await;
        queue.set_session(&seeded, session).await;
        assert!(queue.service(8).close_expired().await.is_err(), "{session}");
        assert_eq!(queue.run_state(&seeded).await, "waiting_provider");
        assert_eq!(queue.postponements(&seeded).await.len(), 1, "{session}");
    }
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_restore_closes_each_live_submission_with_its_run() {
    let queue = Queue::new().await;
    let waiting = queue.seed_due(150, LATER).await;
    let expired = queue.seed_due(150, NOW).await;
    let reconciling = queue.seed_due(150, LATER).await;
    queue
        .set_submission(
            &reconciling,
            &format!(
                "state = 'reconciling', reconciliation_owner = 'reconciler', \
                 reconciliation_generation = 1, reconciliation_lease_expires_at = {}, \
                 reconciliation_examine_after = {NOW}, reconciliation_failure_kinds = 1",
                NOW - 150
            ),
        )
        .await;
    let prepared = queue.seed_due(150, LATER).await;
    queue
        .set_submission(
            &prepared,
            "state = 'prepared', provider_response_id = NULL, provider_status = NULL, \
             provider_store = NULL, provider_created_at = NULL, submitted_at = NULL, \
             reconciliation_next_attempt_at = NULL, reconciliation_deadline = NULL",
        )
        .await;
    // Closed by a restore of a release that left the submission open.
    let earlier = queue.seed_due(150, LATER).await;
    queue
        .change_linked(
            &earlier,
            "run_id",
            "UPDATE graphql_orm_ai_runs SET state = 'recovery_required', attempt_id = NULL, \
             lease_generation = 2, error_code = 'restore_recovery_required'",
        )
        .await;
    let finished = queue.seed_due(150, LATER).await;
    queue.set_submission(&finished, "state = 'completed'").await;
    let finished_before = queue.submission(finished.id).await;

    let now = OffsetDateTime::from_unix_timestamp(NOW).expect("test time should be valid");
    let recovery =
        OrmAiRuntimeRecoveryService::new(queue.database.clone(), Arc::new(FixedClock::new(now)));
    let reconcile = || async {
        recovery
            .reconcile_restore(
                &OrmAiRestoreFactCollector::new(queue.database.clone()),
                ai_schema_module_fingerprint().expect("fingerprint"),
                None,
            )
            .await
            .expect("the closure should apply")
    };
    let applied = reconcile().await;
    assert_eq!(applied.closure().runs_recovery_required(), 5);
    assert_eq!(applied.closure().background_submissions_closed(), 5);
    for seeded in [&waiting, &expired, &reconciling, &prepared, &earlier] {
        let record = queue.submission(seeded.id).await;
        assert_eq!(record.state, "recovery_required");
        assert_eq!(
            record.safe_error_code.as_deref(),
            Some("restore_recovery_required")
        );
        assert_eq!(record.reconciliation_owner, None);
        assert_eq!(record.reconciliation_lease_expires_at, None);
        assert_eq!(record.reconciliation_next_attempt_at, None);
        assert_eq!(record.reconciliation_examine_after, 0);
        assert_eq!(record.reconciliation_failure_kinds, 0);
        assert_eq!(queue.run_state(seeded).await, "recovery_required");
        assert_eq!(
            queue
                .audits(
                    seeded,
                    "ai.provider_background_submission.recovery_required"
                )
                .await,
            [(
                "restore_recovery_required".to_owned(),
                "runtime-recovery".to_owned()
            )]
        );
    }
    assert_eq!(queue.submission(finished.id).await, finished_before);
    let repeated = reconcile().await;
    assert!(repeated.is_repeat());

    recovery
        .acknowledge_reviewed_restore(applied.epoch_id(), "operator", "reviewed")
        .await
        .expect("the closure should be acknowledged");
    // Nothing is left for the queue, now or after the deadlines.
    for now in [NOW, LATER] {
        let service = queue.service_at(now, 8, MAXIMUM_RETRIES);
        assert_eq!(claimed(&service, "reconciler").await, None);
        assert_eq!(service.close_expired().await.expect("expiry should run"), 0);
    }
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_restore_bound_covers_background_submissions() {
    let queue = Queue::new().await;
    for _ in 0..2 {
        let seeded = queue.seed_due(150, LATER).await;
        queue
            .change_linked(
                &seeded,
                "run_id",
                "UPDATE graphql_orm_ai_runs SET state = 'recovery_required'",
            )
            .await;
    }
    let now = OffsetDateTime::from_unix_timestamp(NOW).expect("test time should be valid");
    let recovery =
        OrmAiRuntimeRecoveryService::new(queue.database.clone(), Arc::new(FixedClock::new(now)))
            .with_limits(crate::AiRestoreCollectorLimits::new(1, 1, 1).expect("small limits"));
    let collector = OrmAiRestoreFactCollector::new(queue.database.clone());
    assert!(matches!(
        recovery
            .reconcile_restore(
                &collector,
                ai_schema_module_fingerprint().expect("fingerprint"),
                None,
            )
            .await,
        Err(AiError::InvalidConfiguration(_))
    ));
}
