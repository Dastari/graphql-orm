//! Approvals that cannot be read never hide the ones behind them.

use std::collections::BTreeSet;

use graphql_orm::graphql::orm::{OrmBackend, SqlValue, WriteBackend};
use time::Duration;
use uuid::Uuid;

use super::support::{
    Fixture, approval, approved_wait, filtered_fixture, fixture, request_wait, run,
};
use crate::hidden_rows_test_policy::HiddenRows;
use crate::{AiError, AiOrmBackend, AiRequestedApproval, AiRunServiceLimits, OrmAiRunService};

const WINDOW: usize = 2;
/// More than one call can examine: the first window and three behind it.
const UNREADABLE: usize = 4 * WINDOW + 3;

/// A new run service, as after a restart, that examines `WINDOW` rows at once.
fn restarted_worker(fixture: &Fixture, rows: &HiddenRows) -> OrmAiRunService {
    OrmAiRunService::new(
        rows.guard(&fixture.database),
        fixture.clock.clone(),
        AiRunServiceLimits::new(Duration::hours(1), Duration::hours(1), WINDOW, 2, 8)
            .expect("small run limits should validate"),
    )
}

/// Sets the place of an approval in the claim order.
async fn set_created_at(fixture: &Fixture, requested: &AiRequestedApproval, created_at: i64) {
    AiOrmBackend::execute_with_binds(
        fixture.database.pool(),
        &format!(
            "UPDATE graphql_orm_ai_approvals SET created_at = {} WHERE id = {}",
            AiOrmBackend::placeholder(1),
            AiOrmBackend::placeholder(2)
        ),
        &[
            SqlValue::Int(created_at),
            SqlValue::Uuid(requested.approval_id().0),
        ],
    )
    .await
    .expect("creation time should update");
}

/// Deletes the tool call and the step of `requested` behind the ORM's back.
async fn delete_call(fixture: &Fixture, requested: &AiRequestedApproval) {
    let call_id = approval(fixture, requested).await.tool_call_id;
    for table in ["graphql_orm_ai_run_steps", "graphql_orm_ai_tool_calls"] {
        AiOrmBackend::execute_with_binds(
            fixture.database.pool(),
            &format!(
                "DELETE FROM {table} WHERE id = {}",
                AiOrmBackend::placeholder(1)
            ),
            &[SqlValue::Uuid(call_id)],
        )
        .await
        .expect("linked row should delete");
    }
}

/// Calls until `worker` claims an approval, and returns how many calls failed.
async fn claim_within(worker: &OrmAiRunService, name: &str, maximum_calls: usize) -> (Uuid, usize) {
    for failed in 0..maximum_calls {
        match worker.claim_next_approved(name).await {
            Ok(Some(claim)) => return (claim.approval_id().0, failed),
            // Nothing was claimed, and something could not be read.
            Err(AiError::PersistenceFailed) => {}
            other => panic!("{name}: {:?}", other.map(|claim| claim.is_some())),
        }
    }
    panic!("{name}: no approval was claimed in {maximum_calls} calls");
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_unreadable_approvals_never_hide_claimable_ones() {
    let rows = HiddenRows::default();
    let fixture = filtered_fixture(&rows).await;
    let base = 1_700_000_000;
    let mut unreadable = Vec::new();
    for index in 0..UNREADABLE {
        let requested = approved_wait(&fixture).await.1;
        set_created_at(&fixture, &requested, base + index as i64).await;
        // With a row policy on the handle, and on SQL Server in any case, a
        // row that is really gone looks the same as one that is hidden.
        if index % 2 == 0 {
            rows.hide("AiRunRecord", requested.lease().run_id().0);
        } else {
            delete_call(&fixture, &requested).await;
        }
        unreadable.push(requested);
    }
    let mut healthy = Vec::new();
    for index in 0..7 {
        let requested = approved_wait(&fixture).await.1;
        set_created_at(&fixture, &requested, base + 100 + index).await;
        healthy.push(requested.approval_id().0);
    }

    // The sweep crosses the unreadable ones in bounded steps, then claims
    // the oldest healthy approvals in order.
    let worker = restarted_worker(&fixture, &rows);
    assert_eq!(claim_within(&worker, "first", 4).await, (healthy[0], 1));
    // An approval granted behind the sweep does not wait for the queue to empty.
    let behind = approved_wait(&fixture).await.1;
    set_created_at(&fixture, &behind, base + 5).await;
    assert_eq!(claim_within(&worker, "first", 1).await, (healthy[1], 0));
    assert_eq!(
        claim_within(&worker, "first", 1).await,
        (behind.approval_id().0, 0)
    );
    // A clone is the same worker process and goes on from the same place.
    assert_eq!(
        claim_within(&worker.clone(), "clone", 2).await.0,
        healthy[2]
    );

    // An older approval that becomes claimable goes first again.
    let older = approved_wait(&fixture).await.1;
    set_created_at(&fixture, &older, base - 1).await;
    assert_eq!(
        claim_within(&worker, "first", 1).await,
        (older.approval_id().0, 0)
    );

    // A restarted worker starts over and still gets there.
    let restarted = restarted_worker(&fixture, &rows);
    assert_eq!(claim_within(&restarted, "second", 4).await.0, healthy[3]);

    // Two workers at the same time never block each other or share a claim.
    let others = (
        restarted_worker(&fixture, &rows),
        restarted_worker(&fixture, &rows),
    );
    let raced = tokio::join!(
        claim_within(&others.0, "third", 12),
        claim_within(&others.1, "fourth", 12),
    );
    assert_eq!(
        BTreeSet::from([raced.0.0, raced.1.0]),
        BTreeSet::from([healthy[4], healthy[5]])
    );
    assert_eq!(claim_within(&restarted, "second", 4).await.0, healthy[6]);

    // What could not be read is still approved, unused and waiting.
    for requested in &unreadable {
        let kept = approval(&fixture, requested).await;
        assert_eq!(kept.state, "approved");
        assert_eq!(kept.consumed_uses, 0);
        assert_eq!(run(&fixture, requested).await.state, "waiting_approval");
    }
    for _ in 0..4 {
        assert!(matches!(
            worker.claim_next_approved("first").await,
            Err(AiError::PersistenceFailed)
        ));
    }

    // Once its run is visible again, an approval is claimed, oldest first.
    rows.show_all();
    for requested in unreadable.iter().step_by(2).take(2) {
        assert_eq!(
            claim_within(&worker, "first", 4).await.0,
            requested.approval_id().0
        );
    }

    // All of them end at their expiry.
    fixture.clock.advance_seconds(31 * 60);
    for _ in 0..4 {
        let _ = worker.claim_next_approved("first").await;
    }
    for requested in unreadable.iter().skip(1).step_by(2) {
        assert_eq!(approval(&fixture, requested).await.state, "expired");
    }
    assert!(
        worker
            .claim_next_approved("first")
            .await
            .expect("nothing is left to read")
            .is_none()
    );
}

/// The position of the sweep follows approvals that leave the queue, and the
/// sweep starts over at its end. Every call claims exactly what it should.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_the_approval_sweep_keeps_its_exact_place() {
    const HIDDEN: usize = 12;
    let rows = HiddenRows::default();
    let fixture = filtered_fixture(&rows).await;
    let base = 1_700_000_000;
    let mut queue = Vec::new();
    for index in 0..HIDDEN + 2 {
        let requested = approved_wait(&fixture).await.1;
        set_created_at(&fixture, &requested, base + index as i64).await;
        if index < HIDDEN {
            rows.hide("AiRunRecord", requested.lease().run_id().0);
        }
        queue.push(requested);
    }
    let id = |index: usize| queue[index].approval_id().0;
    let show = |index: usize| rows.show("AiRunRecord", queue[index].lease().run_id().0);
    let claim = async |worker: &OrmAiRunService| {
        worker
            .claim_next_approved("exact-worker")
            .await
            .map(|claim| claim.map(|claim| claim.approval_id().0))
    };

    // One call examines eight approvals. Claiming one at the front moves the
    // others by one place, not by a window, so the third call reaches 12.
    let worker = restarted_worker(&fixture, &rows);
    assert!(claim(&worker).await.is_err());
    let older = approved_wait(&fixture).await.1;
    set_created_at(&fixture, &older, base - 1).await;
    assert_eq!(claim(&worker).await.unwrap(), Some(older.approval_id().0));
    assert_eq!(claim(&worker).await.unwrap(), Some(id(HIDDEN)));

    // Two approvals that expire at the front move the others by two, so the
    // sweep goes on at 8 and not behind it.
    let worker = restarted_worker(&fixture, &rows);
    assert!(claim(&worker).await.is_err());
    for requested in &queue[..2] {
        AiOrmBackend::execute_with_binds(
            fixture.database.pool(),
            &format!(
                "UPDATE graphql_orm_ai_approvals SET expires_at = {} WHERE id = {}",
                AiOrmBackend::placeholder(1),
                AiOrmBackend::placeholder(2)
            ),
            &[
                SqlValue::Int(fixture.now.unix_timestamp() - 1),
                SqlValue::Uuid(requested.approval_id().0),
            ],
        )
        .await
        .expect("expiry should update");
    }
    show(8);
    assert_eq!(claim(&worker).await.unwrap(), Some(id(8)));
    assert_eq!(approval(&fixture, &queue[0]).await.state, "expired");
    assert_eq!(claim(&worker).await.unwrap(), Some(id(HIDDEN + 1)));

    // Nine approvals are left. The second call reaches the end, so the third
    // starts over and finds one behind the first window that became readable.
    let worker = restarted_worker(&fixture, &rows);
    for _ in 0..2 {
        assert!(claim(&worker).await.is_err());
    }
    show(7);
    assert_eq!(claim(&worker).await.unwrap(), Some(id(7)));
}

/// Reconciliation closes a wait whose tool call is certainly gone. SQL Server
/// cannot tell, so there the wait is skipped, also after its expiry.
#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_a_wait_without_its_tool_call_closes_only_with_evidence() {
    let fixture = fixture().await;
    let (requested, _) = request_wait(&fixture, fixture.now + Duration::hours(2)).await;
    delete_call(&fixture, &requested).await;
    for hours in [0, 3] {
        fixture.clock.advance_seconds(hours * 60 * 60);
        let report = fixture
            .reconciliation_service
            .reconcile_waits("missing-call-worker")
            .await
            .expect("one wait should not fail the pass");
        let after = run(&fixture, &requested).await;
        if cfg!(feature = "_mssql") {
            assert_eq!(report.skipped, 1, "{report:?}");
            assert_eq!(after.state, "waiting_approval");
            assert!(after.error_code.is_none());
        } else {
            assert_eq!(report.skipped, 0, "{report:?}");
            assert_eq!(after.state, "recovery_required");
        }
    }
}
