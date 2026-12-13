//! Submissions whose session ended or whose store was restored.

use super::defects::{LATER, SESSION_ENDED, claimed};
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
    // That is no error, and has its own audit reason.
    for now in [NOW, deadline - 1] {
        let service = queue.service_at(now, 8, MAXIMUM_RETRIES);
        assert_eq!(claimed(&service, "reconciler").await, None);
        for seeded in &ended {
            let record = queue.submission(seeded.id).await;
            assert_eq!(record.state, "waiting_provider");
            assert_eq!(record.reconciliation_generation, 0);
            assert_eq!(record.reconciliation_examine_after, deadline);
            assert_eq!(
                queue.postponements(seeded).await,
                [(SESSION_ENDED.to_owned(), "reconciler".to_owned())]
            );
        }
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

/// A defect beside the ended session is still reported as a defect, and each is
/// audited once.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_an_ended_session_does_not_hide_a_defect() {
    let queue = Queue::new().await;
    let seeded = queue.seed_due(150, LATER).await;
    queue.set_session(&seeded, ARCHIVED).await;
    assert_eq!(claimed(&queue.service(8), "reconciler").await, None);

    queue
        .change_linked(
            &seeded,
            "budget_reservation_id",
            "UPDATE graphql_orm_ai_budget_reservations SET state = 'released'",
        )
        .await;
    for pass in 1..=2 {
        let service = queue.service_at(NOW + pass * RETRY_DELAY, 8, MAXIMUM_RETRIES);
        assert!(matches!(
            service.claim_next("reconciler").await,
            Err(AiError::PersistenceFailed)
        ));
    }
    let mut reasons = queue
        .postponements(&seeded)
        .await
        .into_iter()
        .map(|(reason, _)| reason)
        .collect::<Vec<_>>();
    reasons.sort();
    assert_eq!(
        reasons,
        ["background_submission_claim_invalid", SESSION_ENDED]
    );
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

/// An earlier release could leave a submission open after its run was closed, and
/// a worker can still write one after a closure. Closing only that is a change,
/// so it needs its own epoch and is not a repeat.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_restore_that_closes_only_a_submission_is_not_a_repeat() {
    let queue = Queue::new().await;
    let seeded = queue.seed_due(150, LATER).await;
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
    let first = reconcile().await;
    assert!(!first.is_repeat());
    queue
        .set_submission(&seeded, "state = 'waiting_provider'")
        .await;

    let second = reconcile().await;
    assert_eq!(second.closure().runs_recovery_required(), 0);
    assert_eq!(second.closure().background_submissions_closed(), 1);
    assert!(!second.is_repeat());
    assert_ne!(second.epoch_id(), first.epoch_id());
    let third = reconcile().await;
    assert!(third.is_repeat());
    assert_eq!(third.epoch_id(), second.epoch_id());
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

/// #1531: Expired background submissions whose run has an unreadable
/// `principal_reference` close only when the session is being deleted; active
/// and archived sessions keep failing closed, and more defective ones than the
/// window holds do not block a deleting session behind them.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_background_expiry_closes_unreadable_principal_reference_only_when_deleting()
 {
    let queue = Queue::new().await;
    let deadline = NOW + 10;
    let mut kept = Vec::new();
    for (offset, session_sql) in [(0, None), (1, Some(ARCHIVED)), (2, None)] {
        let seeded = queue.seed_due(150, deadline + offset).await;
        if let Some(sql) = session_sql {
            queue.set_session(&seeded, sql).await;
        }
        queue
            .change_linked(
                &seeded,
                "run_id",
                "UPDATE graphql_orm_ai_runs SET principal_reference = '{\"damaged\":true}'",
            )
            .await;
        kept.push(seeded);
    }

    let deleting = queue.seed_due(150, deadline + 3).await;
    queue.set_session(&deleting, DELETING).await;
    queue
        .change_linked(
            &deleting,
            "run_id",
            "UPDATE graphql_orm_ai_runs SET principal_reference = '{\"damaged\":true}'",
        )
        .await;

    // Window 2 is smaller than the 3 active/archived unreadable submissions.
    let service = queue.service_at(deadline + 10, 2, MAXIMUM_RETRIES);
    // First pass postpones the first 2 active/archived submissions and returns Err.
    assert!(service.close_expired().await.is_err());
    // Second pass postpones the 3rd and closes the deleting one behind them.
    assert_eq!(
        service
            .close_expired()
            .await
            .expect("deleting submission behind window should close"),
        1
    );
    assert_eq!(
        queue.submission(deleting.id).await.state,
        "recovery_required"
    );
    assert_eq!(queue.run_state(&deleting).await, "recovery_required");
    for seeded in kept {
        assert_eq!(queue.submission(seeded.id).await.state, "waiting_provider");
        assert_eq!(queue.run_state(&seeded).await, "waiting_provider");
    }
}
