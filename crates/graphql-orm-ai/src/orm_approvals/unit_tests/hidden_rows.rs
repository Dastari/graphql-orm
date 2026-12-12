//! Linked rows that the approval workers cannot see, as opposed to rows that
//! are gone.

use std::sync::Arc;

use agql_auth::CurrentPrincipalResolver;
use time::Duration;
use uuid::Uuid;

use crate::hidden_rows_test_policy::HiddenRows;
use crate::persistence::{AiApprovalRecord, AiToolCallRecord};
use crate::{AiError, AiRequestedApproval};

use super::deleted_sessions::{NoPrincipal, approval, delete_session, purge, run};
use super::support::{
    Fixture, approved_wait, fixture, fixture_on, migrated_database, request_wait,
};

/// A fixture whose services read through `rows`, with an unfiltered
/// `database` for the assertions.
async fn filtered_fixture(rows: &HiddenRows) -> Fixture {
    let database = migrated_database().await;
    crate::orm_runtime_recovery::open_test_epoch(&database).await;
    let mut fixture = fixture_on(rows.guard(&database), true, None).await;
    fixture.database = database;
    fixture
}

/// The ID of the `entity` row linked to the wait of `requested`.
async fn linked_row(fixture: &Fixture, requested: &AiRequestedApproval, entity: &str) -> Uuid {
    let run = run(fixture, requested).await;
    let call_id = approval(fixture, requested).await.tool_call_id;
    match entity {
        "AiApprovalRecord" => requested.approval_id().0,
        "AiToolCallRecord" | "AiRunStepRecord" => call_id,
        "AiRunCheckpointRecord" => run.latest_checkpoint_id.unwrap(),
        "AiBudgetReservationRecord" => AiToolCallRecord::find_by_id(&fixture.database, &call_id)
            .await
            .unwrap()
            .unwrap()
            .budget_reservation_id
            .unwrap(),
        _ => run.id,
    }
}

const WAIT_ROWS: [&str; 5] = [
    "AiApprovalRecord",
    "AiToolCallRecord",
    "AiRunStepRecord",
    "AiRunCheckpointRecord",
    "AiBudgetReservationRecord",
];

#[tokio::test]
async fn an_unreadable_approval_stays_approved_and_does_not_block_the_next() {
    for entity in ["AiRunRecord", "AiToolCallRecord"] {
        let rows = HiddenRows::default();
        let fixture = filtered_fixture(&rows).await;
        let first = approved_wait(&fixture).await.1;
        let second = approved_wait(&fixture).await.1;
        // Claims examine approvals in this order.
        let mut ordered = [
            (approval(&fixture, &first).await, &first),
            (approval(&fixture, &second).await, &second),
        ];
        ordered.sort_by_key(|(approval, _)| (approval.created_at, approval.id));
        let [(_, hidden), (_, healthy)] = ordered;
        let before = run(&fixture, hidden).await;
        rows.hide(entity, linked_row(&fixture, hidden, entity).await);

        let claim = fixture
            .run_service
            .claim_next_approved("filtered-worker")
            .await
            .expect("the hidden row belongs to another approval")
            .expect("the readable approval should be claimed");
        assert_eq!(claim.approval_id(), healthy.approval_id(), "{entity}");
        for _ in 0..2 {
            assert!(
                matches!(
                    fixture
                        .run_service
                        .claim_next_approved("filtered-worker")
                        .await,
                    Err(AiError::PersistenceFailed)
                ),
                "{entity}"
            );
        }
        let kept = approval(&fixture, hidden).await;
        assert_eq!(kept.state, "approved", "{entity}");
        assert_eq!(kept.consumed_uses, 0, "{entity}");
        let after = run(&fixture, hidden).await;
        assert_eq!(after.state, "waiting_approval", "{entity}");
        assert_eq!(after.row_version, before.row_version, "{entity}");

        // An unreadable approval still ends at its own expiry.
        if entity == "AiRunRecord" {
            rows.show_all();
            let claim = fixture
                .run_service
                .claim_next_approved("worker")
                .await
                .unwrap()
                .expect("the approval should be claimed once readable");
            assert_eq!(claim.approval_id(), hidden.approval_id(), "{entity}");
        } else {
            fixture.clock.advance_seconds(31 * 60);
            assert!(
                fixture
                    .run_service
                    .claim_next_approved("worker")
                    .await
                    .unwrap()
                    .is_none()
            );
            assert_eq!(approval(&fixture, hidden).await.state, "expired");
        }
    }
}

#[tokio::test]
async fn reconciliation_skips_a_wait_with_a_hidden_linked_row() {
    for entity in WAIT_ROWS {
        let rows = HiddenRows::default();
        let fixture = filtered_fixture(&rows).await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
        rows.hide(entity, linked_row(&fixture, &requested, entity).await);
        for _ in 0..2 {
            let report = fixture
                .reconciliation_service
                .reconcile_waits("filtered-reconciler")
                .await
                .unwrap();
            assert_eq!(report.skipped, 1, "{entity}: {report:?}");
            assert_eq!(report.recovery_required, 0, "{entity}: {report:?}");
        }
        assert_eq!(
            run(&fixture, &requested).await.state,
            "waiting_approval",
            "{entity}"
        );
        assert_eq!(
            approval(&fixture, &requested).await.state,
            "pending",
            "{entity}"
        );

        rows.show_all();
        let report = fixture
            .reconciliation_service
            .reconcile_waits("reconciler")
            .await
            .unwrap();
        assert_eq!(report.skipped, 0, "{entity}: {report:?}");
        assert_eq!(report.recovery_required, 0, "{entity}: {report:?}");
    }
}

/// A hidden row keeps even a deleted session's wait open: closing it blind
/// could leave an approval or call behind. It closes once the row is readable.
#[tokio::test]
async fn a_deleted_session_with_a_hidden_row_closes_once_the_row_is_readable() {
    for entity in WAIT_ROWS {
        let rows = HiddenRows::default();
        let mut fixture = filtered_fixture(&rows).await;
        let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
        delete_session(&fixture, &requested).await;
        fixture.reconciliation_service.principal_resolver =
            (Arc::new(NoPrincipal) as Arc<dyn CurrentPrincipalResolver>).into();
        rows.hide(entity, linked_row(&fixture, &requested, entity).await);
        let report = fixture
            .reconciliation_service
            .reconcile_waits("filtered-reconciler")
            .await
            .unwrap();
        assert_eq!(report.skipped, 1, "{entity}: {report:?}");
        assert_eq!(run(&fixture, &requested).await.state, "waiting_approval");

        rows.show_all();
        let report = fixture
            .reconciliation_service
            .reconcile_waits("reconciler")
            .await
            .unwrap();
        assert_eq!(report.cancelled_expired, 1, "{entity}: {report:?}");
        let run = run(&fixture, &requested).await;
        assert_eq!(run.state, "cancelled", "{entity}");
        assert!(purge(&fixture, run.session_id).await, "{entity}");
    }
}

#[tokio::test]
async fn reconciliation_closes_a_wait_whose_linked_row_is_gone() {
    let fixture = fixture().await;
    let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
    AiApprovalRecord::delete_by_id(&fixture.database, &requested.approval_id().0)
        .await
        .expect("approval should delete");
    let report = fixture
        .reconciliation_service
        .reconcile_waits("missing-row-reconciler")
        .await
        .unwrap();
    assert_eq!(report.recovery_required, 1, "{report:?}");
    assert_eq!(run(&fixture, &requested).await.state, "recovery_required");
}
