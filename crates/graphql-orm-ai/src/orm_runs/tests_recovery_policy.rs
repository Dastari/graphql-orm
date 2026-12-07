//! Recovery scan rotation, host policy, and filtering-exclusion unit tests.

use std::sync::Arc;

use agql_auth::Clock;
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::orm::TransactionMode;
use graphql_orm::prelude::{Database, SqliteBackend};
use time::Duration;
use uuid::Uuid;

use super::checkpoint_parity::{Fixture, fixture, run_record};
use super::native_checkpoints;
use super::recovery::{
    BackendRowSecurity, filtering_excluded_decision, stamp_reservation_settlement_progress,
};
use super::tests::seed_queued_with_id;
use super::{
    AiRunServiceLimits, OrmAiRunService, recovery_filtering_excluded, stamp_run_recovery_progress,
};
use crate::persistence::*;
use crate::{AiOrmBackend, AiRunId, AiRunState};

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

/// A host entity policy that refuses session-event writes while `refuse`
/// is set, as a host callback might during an outage.
#[derive(Clone)]
struct RefuseSessionEvents {
    refuse: Arc<std::sync::atomic::AtomicBool>,
}

impl graphql_orm::graphql::orm::EntityPolicy<AiOrmBackend> for RefuseSessionEvents {
    fn can_access_entity<'a>(
        &'a self,
        _context: Option<&'a async_graphql::Context<'_>>,
        _database: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        kind: graphql_orm::graphql::orm::EntityAccessKind,
        surface: graphql_orm::graphql::orm::EntityAccessSurface,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let refused = entity_name == "AiSessionEventRecord"
            && kind == graphql_orm::graphql::orm::EntityAccessKind::Write
            && self.refuse.load(std::sync::atomic::Ordering::SeqCst);
        let allowed =
            surface == graphql_orm::graphql::orm::EntityAccessSurface::Repository && !refused;
        Box::pin(async move { Ok(allowed) })
    }
}

fn service_on(
    fixture: &Fixture,
    database: Database<SqliteBackend>,
    scan: usize,
) -> OrmAiRunService {
    OrmAiRunService::new(
        database,
        Arc::new(fixture.clock.clone()),
        AiRunServiceLimits::new(Duration::seconds(60), Duration::hours(1), scan, 2, 8)
            .and_then(|limits| limits.with_lease_recovery_grace(Duration::ZERO))
            .expect("run limits should validate"),
    )
}

async fn started_run(fixture: &Fixture, id: Uuid) -> AiRunId {
    let run = seed_queued_with_id(fixture, id).await;
    let lease = fixture
        .service
        .claim_next("worker-policy")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    fixture
        .service
        .start(&lease)
        .await
        .expect("run should start");
    run
}

/// A host field policy that refuses every repository field decision.
struct DenyEveryRepositoryField;
impl graphql_orm::graphql::orm::FieldPolicy<AiOrmBackend> for DenyEveryRepositoryField {
    fn can_read_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
    fn can_write_field<'a>(
        &'a self,
        _: &'a async_graphql::Context<'_>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
    fn can_read_repository_field<'a>(
        &'a self,
        _: Option<graphql_orm::graphql::auth::AccessContext<'a>>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
    fn can_write_repository_field<'a>(
        &'a self,
        _: Option<graphql_orm::graphql::auth::AccessContext<'a>>,
        _: &'a Database<AiOrmBackend>,
        _: &'static str,
        _: &'static str,
        _: Option<&'static str>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
        _: Option<&'a (dyn std::any::Any + Send + Sync)>,
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(false) })
    }
}

/// The recovery progress stamp is an ordinary ORM update of one of the
/// crate's own records. A host field policy that refuses every repository
/// field decision must not stop it, or the run recovery pass could never
/// rotate past a run it leaves behind.
#[tokio::test]
async fn the_recovery_stamp_is_written_under_a_host_field_policy_that_denies_every_repository_field()
 {
    let fixture = fixture().await;
    let run = started_run(&fixture, Uuid::new_v4()).await;
    let refuse = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut database = fixture.database.clone();
    database.set_entity_policy(RefuseSessionEvents {
        refuse: refuse.clone(),
    });
    database.set_field_policy(DenyEveryRepositoryField);
    fixture.clock.advance_seconds(61);
    let service = service_on(&fixture, database.clone(), 16);
    let refused = service
        .recover_expired_leases()
        .await
        .expect("the pass runs under the denying field policy");
    assert_eq!(refused.skipped, 1, "{refused:?}");
    assert_eq!(refused.quarantined, 0);
    assert!(run_record(&fixture, run).await.recovery_examined_at > 0);
    // The handle host code receives still carries the host's answer.
    let exposed = service
        .database()
        .ensure_repository_writable_field(
            None,
            "AiRunRecord",
            "recoveryExaminedAt",
            None,
            None,
            None,
        )
        .await
        .expect_err("the host handle does not carry the custody grant");
    assert_eq!(exposed.code, OrmErrorCode::Forbidden);
    // The host recovers; the run is then recovered normally.
    refuse.store(false, std::sync::atomic::Ordering::SeqCst);
    let recovered = service_on(&fixture, database, 16)
        .recover_expired_leases()
        .await
        .expect("recovery completes under the denying field policy");
    assert_eq!(recovered.skipped, 0, "{recovered:?}");
}

async fn expired_reservation(
    fixture: &Fixture,
    run: &AiRunRecord,
    session_id: Uuid,
    key: &str,
) -> AiBudgetReservationRecord {
    AiBudgetReservationRecord::insert(
        &fixture.database,
        CreateAiBudgetReservationRecordInput {
            budget_counter_ids: serde_json::json!([]),
            scope_kind: "tenant".to_owned(),
            scope_id: "tenant-run".to_owned(),
            tenant_id: Some("tenant-run".to_owned()),
            principal_kind: "user".to_owned(),
            principal_subject: "run-user".to_owned(),
            session_id,
            run_id: run.id,
            attempt_id: run.attempt_id.expect("a started run has an attempt"),
            lease_generation: run.lease_generation,
            provider_kind: "openai".to_owned(),
            provider_model: "custody-test".to_owned(),
            reasoning_effort: "unspecified".to_owned(),
            pricing_policy_version: "pricing-v1".to_owned(),
            reserved_input_tokens: 1,
            reserved_output_tokens: 1,
            reserved_tool_units: 0,
            reserved_image_units: 0,
            reserved_cost_microunits: 1,
            reserved_runs: 1,
            actual_input_tokens: None,
            actual_cached_input_tokens: None,
            actual_output_tokens: None,
            actual_tool_units: None,
            actual_image_units: None,
            actual_cost_microunits: None,
            actual_runs: None,
            idempotency_key: key.to_owned(),
            state: "reserved".to_owned(),
            expires_at: fixture.clock.now().unix_timestamp(),
            reconciled_at: None,
            settlement_examined_at: 0,
        },
    )
    .await
    .expect("test reservation should insert")
}

/// The settlement sweep stamps a reservation it leaves behind, both when
/// a live attempt still owns it and when settling it fails. Both stamps
/// are ORM updates of the crate's own record and must be written under a
/// host field policy that refuses every repository field decision, or
/// the sweep could never rotate past such a reservation.
#[tokio::test]
async fn the_settlement_stamp_is_written_under_a_host_field_policy_that_denies_every_repository_field()
 {
    let fixture = fixture().await;
    let run = started_run(&fixture, Uuid::new_v4()).await;
    let record = run_record(&fixture, run).await;
    // Owned: the run's lease is live, so the sweep stamps and moves on.
    let owned = expired_reservation(&fixture, &record, record.session_id, "owned").await;
    // Refused: the reservation names another session, so settlement
    // fails and the sweep stamps it as skipped.
    let refused = expired_reservation(&fixture, &record, Uuid::new_v4(), "refused").await;
    let mut database = fixture.database.clone();
    database.set_field_policy(DenyEveryRepositoryField);
    fixture.clock.advance_seconds(1);
    let report = service_on(&fixture, database, 16)
        .recover_expired_leases()
        .await
        .expect("the pass runs under the denying field policy");
    assert_eq!(report.skipped, 1, "{report:?}");
    assert_eq!(report.budget_reservations_settled, 0, "{report:?}");
    for reservation in [&owned, &refused] {
        let stamped = AiBudgetReservationRecord::find_by_id(&fixture.database, &reservation.id)
            .await
            .expect("reservation lookup should succeed")
            .expect("reservation should exist");
        assert!(
            stamped.settlement_examined_at > 0,
            "{} was not stamped",
            stamped.idempotency_key
        );
        assert_eq!(stamped.state, "reserved");
    }
}

#[tokio::test]
async fn a_refusing_host_callback_never_quarantines_a_recoverable_run() {
    let fixture = fixture().await;
    let run = started_run(&fixture, Uuid::new_v4()).await;
    let refuse = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut database = fixture.database.clone();
    database.set_entity_policy(RefuseSessionEvents {
        refuse: refuse.clone(),
    });
    fixture.clock.advance_seconds(61);
    let refused = service_on(&fixture, database.clone(), 16)
        .recover_expired_leases()
        .await
        .expect("an operational refusal must not fail the pass");
    assert_eq!(refused.skipped, 1, "{refused:?}");
    assert_eq!(refused.quarantined, 0);
    let untouched = run_record(&fixture, run).await;
    assert_eq!(untouched.state, AiRunState::Running.as_str());
    assert!(untouched.lease_owner.is_some());
    assert!(untouched.recovery_examined_at > 0);
    // The host recovers; a fresh service recovers the run normally.
    refuse.store(false, std::sync::atomic::Ordering::SeqCst);
    let recovered = service_on(&fixture, database, 16)
        .recover_expired_leases()
        .await
        .expect("recovery should succeed");
    assert_eq!(recovered.recovery_required, 1, "{recovered:?}");
    assert_eq!(recovered.quarantined, 0);
    assert_eq!(
        run_record(&fixture, run).await.error_code.as_deref(),
        Some("lease_expired_after_start")
    );
}

#[tokio::test]
async fn a_permanently_refused_run_rotates_behind_healthy_runs_across_restarts() {
    let fixture = fixture().await;
    // The refused run sorts first; its terminal event is always refused.
    let refused_run = started_run(&fixture, Uuid::from_u128(1)).await;
    // The healthy run is only leased, so its requeue writes no event.
    let healthy = seed_queued_with_id(&fixture, Uuid::from_u128(u128::MAX)).await;
    fixture
        .service
        .claim_next("worker-healthy")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let mut database = fixture.database.clone();
    database.set_entity_policy(RefuseSessionEvents {
        refuse: Arc::new(std::sync::atomic::AtomicBool::new(true)),
    });
    fixture.clock.advance_seconds(61);
    let mut requeued = 0;
    for pass in 0..4 {
        // One candidate per pass, and a new service each time.
        let report = service_on(&fixture, database.clone(), 1)
            .recover_expired_leases()
            .await
            .expect("an operational refusal must not fail the pass");
        assert_eq!(report.quarantined, 0, "pass {pass}: {report:?}");
        requeued += report.requeued;
        fixture.clock.advance_seconds(1);
    }
    assert_eq!(requeued, 1);
    assert_eq!(
        run_record(&fixture, healthy).await.state,
        AiRunState::RetryScheduled.as_str()
    );
    let refused = run_record(&fixture, refused_run).await;
    assert_eq!(refused.state, AiRunState::Running.as_str());
    assert!(refused.error_code.is_none());
}

#[tokio::test]
async fn progress_stamps_are_refused_after_the_epoch_or_row_changes() {
    let fixture = fixture().await;
    let run = started_run(&fixture, Uuid::new_v4()).await;
    let record = run_record(&fixture, run).await;
    let stamp = |version: i64, state: String| {
        fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(
                    async move { stamp_run_recovery_progress(tx, run.0, version, &state, 7).await },
                )
            })
    };
    // A stale row version or state writes nothing.
    assert!(
        !stamp(record.row_version + 1, record.state.clone())
            .await
            .unwrap()
    );
    assert!(
        !stamp(record.row_version, "leased".to_owned())
            .await
            .unwrap()
    );
    assert_eq!(run_record(&fixture, run).await.recovery_examined_at, 0);
    let reservation = AiBudgetReservationRecord::insert(
        &fixture.database,
        CreateAiBudgetReservationRecordInput {
            budget_counter_ids: serde_json::json!([]),
            scope_kind: "tenant".to_owned(),
            scope_id: "tenant-run".to_owned(),
            tenant_id: Some("tenant-run".to_owned()),
            principal_kind: "user".to_owned(),
            principal_subject: "run-user".to_owned(),
            session_id: record.session_id,
            run_id: record.id,
            attempt_id: record.attempt_id.unwrap(),
            lease_generation: record.lease_generation,
            provider_kind: "openai".to_owned(),
            provider_model: "stamp-test".to_owned(),
            reasoning_effort: "unspecified".to_owned(),
            pricing_policy_version: "pricing-v1".to_owned(),
            reserved_input_tokens: 1,
            reserved_output_tokens: 1,
            reserved_tool_units: 0,
            reserved_image_units: 0,
            reserved_cost_microunits: 1,
            reserved_runs: 1,
            actual_input_tokens: None,
            actual_cached_input_tokens: None,
            actual_output_tokens: None,
            actual_tool_units: None,
            actual_image_units: None,
            actual_cost_microunits: None,
            actual_runs: None,
            idempotency_key: "stamp-test".to_owned(),
            state: "reserved".to_owned(),
            expires_at: fixture.clock.now().unix_timestamp(),
            reconciled_at: None,
            settlement_examined_at: 0,
        },
    )
    .await
    .expect("test reservation should insert");
    let stamp_reservation = |version: i64| {
        let id = reservation.id;
        fixture
            .database
            .transaction(TransactionMode::StateMachine, move |tx| {
                Box::pin(async move {
                    stamp_reservation_settlement_progress(tx, id, version, "reserved", 7).await
                })
            })
    };
    assert!(
        !stamp_reservation(reservation.row_version + 1)
            .await
            .unwrap()
    );
    // A restore closes the runtime between settlement and its stamp: both
    // stamps are refused outright.
    crate::orm_runtime_recovery::close_test_epoch(&fixture.database).await;
    let closed_reservation = stamp_reservation(reservation.row_version).await;
    assert!(closed_reservation.is_err_and(|error| {
        crate::orm_runtime_recovery::is_epoch_not_live(error.public_error())
    }));
    let unstamped = AiBudgetReservationRecord::find_by_id(&fixture.database, &reservation.id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(unstamped.settlement_examined_at, 0);
    assert_eq!(unstamped.row_version, reservation.row_version);
    let closed = stamp(record.row_version, record.state.clone()).await;
    assert!(
        closed.is_err_and(|error| crate::orm_runtime_recovery::is_epoch_not_live(
            error.public_error()
        ))
    );
    let after = run_record(&fixture, run).await;
    assert_eq!(after.recovery_examined_at, 0);
    assert_eq!(after.row_version, record.row_version);
}

/// A host row policy that decides AI run rows in Rust, row by row.
struct CallbackRunRows;

impl graphql_orm::graphql::orm::RowPolicy<AiOrmBackend> for CallbackRunRows {
    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: graphql_orm::graphql::orm::EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: graphql_orm::graphql::orm::EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[tokio::test]
async fn a_scan_refused_by_a_host_row_policy_budget_is_an_operational_failure() {
    let fixture = fixture().await;
    let mut runs = Vec::new();
    for _ in 0..3 {
        runs.push(started_run(&fixture, Uuid::new_v4()).await);
    }
    fixture.clock.advance_seconds(61);
    let mut database = fixture.database.clone();
    database.set_row_policy(CallbackRunRows);
    let narrow =
        database
            .clone()
            .with_pagination_config(graphql_orm::graphql::orm::PaginationConfig {
                max_scanned_rows: Some(1),
                ..Default::default()
            });
    // The candidate budget refuses the scan: the pass reports the failure
    // and changes and quarantines nothing.
    assert!(
        service_on(&fixture, narrow, 16)
            .recover_expired_leases()
            .await
            .is_err()
    );
    for run in &runs {
        assert_eq!(
            run_record(&fixture, *run).await.state,
            AiRunState::Running.as_str()
        );
    }
    // With the default budget the same row policy lets recovery proceed.
    let report = service_on(&fixture, database, 16)
        .recover_expired_leases()
        .await
        .expect("recovery under a callback row policy should succeed");
    assert_eq!(report.recovery_required, 3, "{report:?}");
    assert_eq!(report.quarantined, 0);
}

/// A host row policy that hides session rows while `hide` is set.
struct HideSessions {
    hide: Arc<std::sync::atomic::AtomicBool>,
}

impl graphql_orm::graphql::orm::RowPolicy<AiOrmBackend> for HideSessions {
    fn can_read_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: graphql_orm::graphql::orm::EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        let visible = !(entity_name == "AiSessionRecord"
            && self.hide.load(std::sync::atomic::Ordering::SeqCst));
        Box::pin(async move { Ok(visible) })
    }

    fn can_write_row<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: graphql_orm::graphql::orm::EntityAccessSurface,
        _row: &'a (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<bool>> {
        Box::pin(async { Ok(true) })
    }
}

#[tokio::test]
async fn a_session_hidden_by_a_row_policy_is_skipped_not_quarantined() {
    let fixture = fixture().await;
    let run = started_run(&fixture, Uuid::new_v4()).await;
    let hide = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let mut database = fixture.database.clone();
    database.set_row_policy(HideSessions { hide: hide.clone() });
    fixture.clock.advance_seconds(61);
    for _ in 0..3 {
        let report = service_on(&fixture, database.clone(), 16)
            .recover_expired_leases()
            .await
            .expect("a hidden linked row must not fail the pass");
        assert_eq!(report.skipped, 1, "{report:?}");
        assert_eq!(report.quarantined, 0);
        let untouched = run_record(&fixture, run).await;
        assert_eq!(untouched.state, AiRunState::Running.as_str());
        assert!(untouched.error_code.is_none());
    }
    hide.store(false, std::sync::atomic::Ordering::SeqCst);
    let recovered = service_on(&fixture, database, 16)
        .recover_expired_leases()
        .await
        .expect("recovery should succeed once the session is visible");
    assert_eq!(recovered.recovery_required, 1, "{recovered:?}");
    assert_eq!(recovered.quarantined, 0);
}

/// A host update hook that refuses every recovery progress stamp.
struct RefuseRecoveryStamps;

impl graphql_orm::graphql::orm::WriteInputTransform<AiOrmBackend> for RefuseRecoveryStamps {
    fn before_update<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        _entity_name: &'static str,
        _existing_row: Option<&'a (dyn std::any::Any + Send + Sync)>,
        input: &'a mut (dyn std::any::Any + Send + Sync),
    ) -> graphql_orm::futures::future::BoxFuture<'a, async_graphql::Result<()>> {
        let stamp = input
            .downcast_ref::<UpdateAiRunRecordInput>()
            .is_some_and(|update| update.recovery_examined_at.is_some());
        Box::pin(async move {
            if stamp {
                Err(async_graphql::Error::new("stamp refused"))
            } else {
                Ok(())
            }
        })
    }
}

#[tokio::test]
async fn a_refused_progress_stamp_fails_the_pass_after_its_other_work() {
    let fixture = fixture().await;
    let refused = started_run(&fixture, Uuid::from_u128(1)).await;
    let healthy = seed_queued_with_id(&fixture, Uuid::from_u128(u128::MAX)).await;
    fixture
        .service
        .claim_next("worker-healthy")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let mut database = fixture.database.clone();
    database.set_entity_policy(RefuseSessionEvents {
        refuse: Arc::new(std::sync::atomic::AtomicBool::new(true)),
    });
    database.set_write_input_transform(RefuseRecoveryStamps);
    fixture.clock.advance_seconds(61);
    let result = service_on(&fixture, database, 16)
        .recover_expired_leases()
        .await;
    assert!(result.is_err(), "a refused stamp must fail the pass");
    // The rest of the page was still processed.
    assert_eq!(
        run_record(&fixture, healthy).await.state,
        AiRunState::RetryScheduled.as_str()
    );
    let untouched = run_record(&fixture, refused).await;
    assert_eq!(untouched.state, AiRunState::Running.as_str());
    assert_eq!(untouched.recovery_examined_at, 0);
}

#[tokio::test]
async fn progress_stamps_rotate_every_row_within_one_second() {
    let fixture = fixture().await;
    let mut runs = Vec::new();
    for index in 1..=3u128 {
        runs.push(started_run(&fixture, Uuid::from_u128(index)).await);
    }
    let mut database = fixture.database.clone();
    database.set_entity_policy(RefuseSessionEvents {
        refuse: Arc::new(std::sync::atomic::AtomicBool::new(true)),
    });
    fixture.clock.advance_seconds(61);
    // The clock stays fixed for every pass; each pass sees two rows.
    let mut examined = [0u32; 3];
    for _ in 0..6 {
        let mut before = Vec::new();
        for run in &runs {
            before.push(run_record(&fixture, *run).await.recovery_examined_at);
        }
        let report = service_on(&fixture, database.clone(), 2)
            .recover_expired_leases()
            .await
            .expect("an operational refusal must not fail the pass");
        assert_eq!(report.skipped, 2, "{report:?}");
        for (index, run) in runs.iter().enumerate() {
            if run_record(&fixture, *run).await.recovery_examined_at != before[index] {
                examined[index] += 1;
            }
        }
    }
    assert_eq!(examined.iter().sum::<u32>(), 12);
    assert!(examined.iter().all(|count| *count >= 3), "{examined:?}");
}

#[test]
fn filtering_is_excluded_only_without_any_possible_filter() {
    use BackendRowSecurity::{Active, Inactive, Unknown};
    for (row_policy, backend, excluded) in [
        (false, Inactive, true),
        (false, Active, false),
        (false, Unknown, false),
        (true, Inactive, false),
        (true, Active, false),
        (true, Unknown, false),
    ] {
        assert_eq!(
            filtering_excluded_decision(row_policy, backend),
            excluded,
            "row_policy={row_policy} backend={backend:?}"
        );
    }
}

#[tokio::test]
async fn sqlite_recovery_excludes_filtering_only_without_a_row_policy() {
    let fixture = fixture().await;
    assert!(recovery_filtering_excluded(&fixture.database).await);
    let mut database = fixture.database.clone();
    database.set_row_policy(CallbackRunRows);
    assert!(!recovery_filtering_excluded(&database).await);
}

#[test]
fn native_check_kinds_keep_their_previous_outward_errors() {
    use native_checkpoints::NativeCheckError;
    for (error, code) in [
        (NativeCheckError::Contradiction, OrmErrorCode::Conflict),
        (NativeCheckError::Incomplete, OrmErrorCode::Conflict),
        (NativeCheckError::Missing, OrmErrorCode::NotFound),
        (
            NativeCheckError::Operational(OrmPublicError::new(OrmErrorCode::ServiceUnavailable)),
            OrmErrorCode::ServiceUnavailable,
        ),
    ] {
        let outward = OrmPublicError::from(error);
        assert_eq!(outward.code, code);
        assert_eq!(outward.message, OrmPublicError::new(code).message);
    }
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
