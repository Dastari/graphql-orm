//! Candidates a pass could not handle for a reason that is not their defect.

use std::sync::atomic::{AtomicBool, Ordering};

use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::orm::{EntityAccessSurface, RowPolicy};

use super::super::defect::{MAXIMUM_CONSECUTIVE_REFUSALS, PassFailures};
use super::super::queue::{QueueCandidate, QueuePass};
use super::defects::{LATER, claimed};
use super::*;
use crate::AiError;
use crate::orm_inbox::inbox_stream_id;
use crate::persistence::{AiInboxStreamRecord, CreateAiInboxStreamRecordInput};

/// A host row policy that hides every row of one entity while `active`.
struct HideEntity {
    entity: &'static str,
    active: Arc<AtomicBool>,
}

impl RowPolicy<AiOrmBackend> for HideEntity {
    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        let visible = entity_name != self.entity || !self.active.load(Ordering::SeqCst);
        Box::pin(async move { Ok(visible) })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

/// A host row policy that refuses every write to the named submissions.
struct KeepSubmissions(Vec<Uuid>);

impl RowPolicy<AiOrmBackend> for KeepSubmissions {
    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
        row: &'a (dyn std::any::Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        let kept = row
            .downcast_ref::<AiProviderBackgroundSubmissionRecord>()
            .is_some_and(|submission| self.0.contains(&submission.id));
        Box::pin(async move { Ok(!kept) })
    }
}

impl Queue {
    /// Gives `owner` an inbox that cannot take another event, so no run of
    /// theirs can be closed.
    async fn fill_inbox(&self, owner: &str) -> Uuid {
        let id = inbox_stream_id("user", owner);
        AiInboxStreamRecord::insert(
            &self.database,
            CreateAiInboxStreamRecordInput {
                id,
                principal_kind: "user".to_owned(),
                principal_subject: owner.to_owned(),
                stream_head: i64::MAX,
                minimum_retained_sequence: 1,
                last_event_at: NOW,
            },
        )
        .await
        .expect("inbox stream should insert");
        id
    }

    /// Only SQLite stores a value that the column's type cannot decode.
    #[cfg(feature = "sqlite")]
    async fn seed_unreadable(&self, due: i64) -> Seeded {
        let seeded = self.seed_due(due, LATER).await;
        self.change_linked(
            &seeded,
            "run_id",
            "UPDATE graphql_orm_ai_runs SET principal_reference = 'not json'",
        )
        .await;
        seeded
    }

    /// Asserts that a refusal left `seeded` due, open and unaudited.
    async fn assert_still_due(&self, seeded: &Seeded, context: &str) {
        let after = self.submission(seeded.id).await;
        assert_eq!(after.state, "waiting_provider", "{context}");
        assert!(after.reconciliation_examine_after <= NOW, "{context}");
        assert_eq!(after.reconciliation_failure_kinds, 0, "{context}");
        assert!(self.postponements(seeded).await.is_empty(), "{context}");
        assert_eq!(self.run_state(seeded).await, "waiting_provider");
    }
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_hidden_linked_row_is_not_a_defect_and_recovers_at_once() {
    let queue = Queue::new().await;
    for entity in [
        "AiRunRecord",
        "AiSessionRecord",
        "AiRunAttemptRecord",
        "AiBudgetReservationRecord",
        "AiEgressEventRecord",
    ] {
        let due = queue.seed_due(150, LATER).await;
        let expired = queue.seed_due(150, NOW).await;
        let active = Arc::new(AtomicBool::new(true));
        let mut database = queue.database.clone();
        database.set_row_policy(HideEntity {
            entity,
            active: active.clone(),
        });
        let service = queue.service_on(database, NOW, 8, MAXIMUM_RETRIES);
        for _ in 0..2 {
            let claim = service.claim_next("reconciler").await;
            assert!(
                matches!(claim, Err(AiError::PersistenceFailed)),
                "{entity}: {:?}",
                claim.map(|claim| claim.is_some())
            );
            assert!(
                matches!(
                    service.close_expired().await,
                    Err(AiError::PersistenceFailed)
                ),
                "{entity}"
            );
        }
        queue.assert_still_due(&due, entity).await;
        queue.assert_still_due(&expired, entity).await;

        // The policy is corrected within the same second.
        active.store(false, Ordering::SeqCst);
        assert_eq!(
            claimed(&service, "reconciler").await,
            Some(due.id),
            "{entity}"
        );
        assert_eq!(
            service.close_expired().await.expect("expiry should run"),
            1,
            "{entity}"
        );
        assert_eq!(
            queue.submission(expired.id).await.state,
            "recovery_required",
            "{entity}"
        );
    }
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_refused_submissions_do_not_hold_the_window() {
    let queue = Queue::new().await;
    let inbox = queue.fill_inbox("full-inbox").await;
    let mut refused = Vec::new();
    for position in 0..3 {
        let seeded = queue.seed_for("full-inbox").await;
        queue
            .set_times(
                &seeded,
                Times {
                    created_at: NOW - 300,
                    next_attempt_at: Some(NOW - 150),
                    deadline: Some(NOW - 100 + position),
                },
            )
            .await;
        refused.push(seeded);
    }
    let healthy = queue.seed_due(150, NOW).await;

    // One place in the window, and three older refused submissions.
    let service = queue.service(1);
    for _ in 0..=refused.len() {
        assert!(matches!(
            service.close_expired().await,
            Err(AiError::PersistenceFailed)
        ));
    }
    assert_eq!(
        queue.submission(healthy.id).await.state,
        "recovery_required"
    );
    for seeded in &refused {
        queue.assert_still_due(seeded, "a refused close").await;
    }

    // Once the inbox works again, they close without waiting.
    queue
        .execute(&format!(
            "UPDATE graphql_orm_ai_inbox_streams SET stream_head = 0 WHERE principal_subject = \
             'full-inbox' AND stream_head = {}",
            i64::MAX
        ))
        .await;
    assert_ne!(inbox, Uuid::nil());
    assert_eq!(
        queue
            .service(8)
            .close_expired()
            .await
            .expect("expiry should run"),
        refused.len()
    );
}

/// A pass ends after a few refusals, so more refused submissions than that in
/// front of a healthy one must not be met again before it: that would be #1518.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_more_refused_submissions_than_end_a_pass_do_not_hold_it() {
    const REFUSED: usize = 2 * MAXIMUM_CONSECUTIVE_REFUSALS + 1;
    let queue = Queue::new().await;
    queue.fill_inbox("full-inbox").await;
    let mut refused = Vec::new();
    for position in 0..REFUSED as i64 {
        let seeded = queue.seed_for("full-inbox").await;
        queue
            .set_times(
                &seeded,
                Times {
                    created_at: NOW - 300,
                    next_attempt_at: Some(NOW - 150),
                    deadline: Some(NOW - 100 + position),
                },
            )
            .await;
        refused.push(seeded);
    }
    let healthy = queue.seed_due(150, NOW - 1).await;
    for pass in 1..=REFUSED.div_ceil(MAXIMUM_CONSECUTIVE_REFUSALS) {
        assert_eq!(
            queue.submission(healthy.id).await.state,
            "waiting_provider",
            "before pass {pass}"
        );
        // Later passes run later, as they do for a worker.
        let service = queue.service_at(NOW + pass as i64, 64, MAXIMUM_RETRIES);
        assert!(matches!(
            service.close_expired().await,
            Err(AiError::PersistenceFailed)
        ));
    }
    assert_eq!(
        queue.submission(healthy.id).await.state,
        "recovery_required"
    );
    for seeded in &refused {
        assert_eq!(queue.run_state(seeded).await, "waiting_provider");
        assert!(queue.postponements(seeded).await.is_empty());
    }
}

/// Refusals with a close between them are not a general failure: one owner with
/// a full inbox does not slow down the others.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_refusals_that_are_not_in_a_row_do_not_end_a_pass() {
    let queue = Queue::new().await;
    queue.fill_inbox("full-inbox").await;
    let mut healthy = Vec::new();
    for position in 0..=MAXIMUM_CONSECUTIVE_REFUSALS as i64 {
        let refused = queue.seed_for("full-inbox").await;
        queue
            .set_times(
                &refused,
                Times {
                    created_at: NOW - 300,
                    next_attempt_at: Some(NOW - 150),
                    deadline: Some(NOW - 100 + 2 * position),
                },
            )
            .await;
        healthy.push(queue.seed_due(150, NOW - 99 + 2 * position).await);
    }
    assert!(matches!(
        queue.service(64).close_expired().await,
        Err(AiError::PersistenceFailed)
    ));
    for seeded in &healthy {
        assert_eq!(queue.submission(seeded.id).await.state, "recovery_required");
    }
}

/// `refusals` in the warning is the number of submissions. One that can neither
/// be handled nor moved back, or whose postponement is refused, is still one.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_submission_that_cannot_be_moved_back_is_counted_once() {
    let queue = Queue::new().await;
    let healthy = queue.seed_due(150, LATER).await;
    let defective = queue.seed_due(150, LATER).await;
    queue
        .set_submission(&defective, "provider_model = 'another-model'")
        .await;
    let mut database = queue.database.clone();
    database.set_row_policy(KeepSubmissions(vec![healthy.id, defective.id]));
    let service = queue.service_on(database, NOW, 8, MAXIMUM_RETRIES);
    let now = OffsetDateTime::from_unix_timestamp(NOW).expect("test time should be valid");
    let mut failures = PassFailures::default();
    for (count, seeded) in [(1, &healthy), (2, &defective)] {
        let candidate = QueueCandidate {
            submission_id: seeded.id,
            row_version: queue.submission(seeded.id).await.row_version,
        };
        let Err(error) = service
            .claim_candidate_once("reconciler".to_owned(), candidate, now)
            .await
        else {
            panic!("the claim should be refused");
        };
        service
            .set_aside(
                QueuePass::Claim,
                candidate,
                "reconciler",
                now,
                error,
                &mut failures,
            )
            .await
            .expect("a refusal does not end the pass");
        assert_eq!(failures.refusal_summary(), Some(("FORBIDDEN", count)));
    }
}

/// Several passes can run within one second. A submission that an earlier one
/// moved back keeps its place then. If it counted, each pass would end at the
/// same submissions and not reach a postponed one that is due behind them.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_submissions_moved_in_the_same_second_do_not_end_a_pass() {
    let queue = Queue::new().await;
    queue.fill_inbox("full-inbox").await;
    let mut refused = Vec::new();
    for position in 0..=MAXIMUM_CONSECUTIVE_REFUSALS as i64 {
        let seeded = queue.seed_for("full-inbox").await;
        queue
            .set_times(
                &seeded,
                Times {
                    created_at: NOW - 300,
                    next_attempt_at: Some(NOW - 150),
                    deadline: Some(NOW - 100 + position),
                },
            )
            .await;
        refused.push(seeded);
    }
    let postponed = queue.seed_due(150, NOW).await;
    for seeded in refused.iter().chain([&postponed]) {
        queue
            .set_submission(seeded, &format!("reconciliation_examine_after = {NOW}"))
            .await;
    }
    let mut before = Vec::new();
    for seeded in &refused {
        before.push(queue.submission(seeded.id).await);
    }

    assert!(matches!(
        queue.service(64).close_expired().await,
        Err(AiError::PersistenceFailed)
    ));
    assert_eq!(
        queue.submission(postponed.id).await.state,
        "recovery_required"
    );
    // The longer pass wrote nothing to them.
    for (seeded, before) in refused.iter().zip(before) {
        assert_eq!(queue.submission(seeded.id).await, before);
    }

    // The scan window still bounds such a pass: it holds only the first two.
    let behind = queue.seed_due(150, NOW).await;
    queue
        .set_submission(&behind, &format!("reconciliation_examine_after = {NOW}"))
        .await;
    assert!(queue.service(2).close_expired().await.is_err());
    assert_eq!(queue.submission(behind.id).await.state, "waiting_provider");
}

/// Submissions that cannot even be moved back keep their place. If they ended
/// the pass, every pass would end there.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_submissions_that_cannot_be_moved_back_do_not_end_a_pass() {
    let queue = Queue::new().await;
    let mut kept = Vec::new();
    for position in 0..=MAXIMUM_CONSECUTIVE_REFUSALS as i64 {
        kept.push(queue.seed_due(150 - position, LATER).await);
        kept.push(queue.seed_due(150, NOW - 100 + position).await);
    }
    let healthy = queue.seed_due(20, LATER).await;
    let expired = queue.seed_due(150, NOW).await;
    let mut before = Vec::new();
    for seeded in &kept {
        before.push(queue.submission(seeded.id).await);
    }
    let mut database = queue.database.clone();
    database.set_row_policy(KeepSubmissions(
        kept.iter().map(|seeded| seeded.id).collect(),
    ));
    let service = queue.service_on(database, NOW, 64, MAXIMUM_RETRIES);
    assert_eq!(claimed(&service, "reconciler").await, Some(healthy.id));
    assert!(service.close_expired().await.is_err());
    assert_eq!(
        queue.submission(expired.id).await.state,
        "recovery_required"
    );
    for (seeded, before) in kept.iter().zip(before) {
        assert_eq!(queue.submission(seeded.id).await, before);
    }
}

/// A missing row stops nobody: it says that the statements work.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_missing_bound_rows_do_not_end_a_pass() {
    let queue = Queue::new().await;
    let mut missing = Vec::new();
    for position in 0..=MAXIMUM_CONSECUTIVE_REFUSALS as i64 {
        let seeded = queue.seed_due(150 - position, LATER).await;
        queue
            .set_submission(&seeded, "egress_decision_id = budget_reservation_id")
            .await;
        missing.push(seeded);
    }
    let healthy = queue.seed_due(20, LATER).await;
    // A row policy, even one that hides nothing, makes absence unprovable.
    let mut database = queue.database.clone();
    database.set_row_policy(HideEntity {
        entity: "AiEgressEventRecord",
        active: Arc::new(AtomicBool::new(false)),
    });
    let service = queue.service_on(database, NOW, 64, MAXIMUM_RETRIES);
    assert_eq!(claimed(&service, "reconciler").await, Some(healthy.id));
    for seeded in &missing {
        queue.assert_still_due(seeded, "a missing row").await;
    }
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_expiry_passes_a_refused_submission_in_the_same_pass() {
    let queue = Queue::new().await;
    queue.fill_inbox("full-inbox").await;
    let refused = queue.seed_for("full-inbox").await;
    queue
        .set_times(
            &refused,
            Times {
                created_at: NOW - 300,
                next_attempt_at: Some(NOW - 150),
                deadline: Some(NOW - 100),
            },
        )
        .await;
    let healthy = queue.seed_due(150, NOW).await;

    // The pass reports the refusal, and has closed the rest.
    assert!(matches!(
        queue.service(8).close_expired().await,
        Err(AiError::PersistenceFailed)
    ));
    assert_eq!(
        queue.submission(healthy.id).await.state,
        "recovery_required"
    );
    assert_eq!(queue.run_state(&healthy).await, "recovery_required");
    queue.assert_still_due(&refused, "a refused close").await;
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn more_unreadable_submissions_than_end_a_pass_do_not_stop_claims() {
    const UNREADABLE: usize = 2 * MAXIMUM_CONSECUTIVE_REFUSALS + 1;
    let queue = Queue::new().await;
    for position in 0..UNREADABLE as i64 {
        queue.seed_unreadable(150 - position).await;
    }
    let healthy = queue.seed_due(20, LATER).await;
    for pass in 1..UNREADABLE.div_ceil(MAXIMUM_CONSECUTIVE_REFUSALS) {
        let service = queue.service_at(NOW + pass as i64, 64, MAXIMUM_RETRIES);
        assert!(matches!(
            service.claim_next("reconciler").await,
            Err(AiError::PersistenceFailed)
        ));
    }
    // Work that arrived meanwhile does not delay it further.
    queue.seed_due(-1, LATER).await;
    let service = queue.service_at(NOW + 10, 64, MAXIMUM_RETRIES);
    assert_eq!(claimed(&service, "reconciler").await, Some(healthy.id));
}

#[cfg(feature = "sqlite")]
#[tokio::test]
async fn a_linked_row_that_cannot_be_decoded_does_not_stop_other_claims() {
    let queue = Queue::new().await;
    let mut unreadable = Vec::new();
    for position in 0..3 {
        unreadable.push(queue.seed_unreadable(150 - position).await);
    }
    let healthy = queue.seed_due(20, LATER).await;

    // With one place in the window, it takes a pass for each older one.
    let service = queue.service(1);
    for _ in 0..unreadable.len() {
        assert!(matches!(
            service.claim_next("reconciler").await,
            Err(AiError::PersistenceFailed)
        ));
    }
    assert_eq!(claimed(&service, "reconciler").await, Some(healthy.id));

    // With more places, the same pass reaches the healthy one.
    unreadable.push(queue.seed_unreadable(150).await);
    let healthy = queue.seed_due(10, LATER).await;
    assert_eq!(
        claimed(&queue.service(8), "reconciler").await,
        Some(healthy.id)
    );
    // Nothing else is due, so the pass reports them.
    assert!(matches!(
        service.claim_next("reconciler").await,
        Err(AiError::PersistenceFailed)
    ));
    for seeded in &unreadable {
        let after = queue.submission(seeded.id).await;
        assert_eq!(after.state, "waiting_provider");
        assert!(after.reconciliation_examine_after <= NOW);
        assert_eq!(after.reconciliation_failure_kinds, 0);
        assert!(queue.postponements(seeded).await.is_empty());
    }
}
