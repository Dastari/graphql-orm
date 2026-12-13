//! Retention of run checkpoints that an earlier attempt of their run wrote
//! (#1556).

use std::any::Any;

use graphql_orm::futures::future::BoxFuture;
use graphql_orm::graphql::orm::{EntityAccessSurface, ReadVisibility, RowPolicy};

use super::*;
use crate::{AiRunCompletion, AiRunState, AiSessionRetentionReport};

const TURN: &str = "provider_turn_persisted";

/// Hides run attempts from a retention worker. Checkpoints stay visible in
/// SQL: retention reads them as projections, which a policy that decides them
/// row by row refuses.
#[derive(Clone, Default)]
struct HiddenAttempts(HiddenRows);

impl HiddenAttempts {
    fn hide(&self, attempt_id: Uuid) {
        self.0.hide("AiRunAttemptRecord", attempt_id);
    }

    fn guard(&self, database: &Database<AiOrmBackend>) -> Database<AiOrmBackend> {
        let mut database = database.clone();
        database.set_row_policy(self.clone());
        database
    }
}

impl RowPolicy<AiOrmBackend> for HiddenAttempts {
    fn read_visibility<'a>(
        &'a self,
        _ctx: Option<&'a async_graphql::Context<'_>>,
        _db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        _policy_key: Option<&'static str>,
        _surface: EntityAccessSurface,
    ) -> BoxFuture<'a, async_graphql::Result<ReadVisibility>> {
        let visibility = if entity_name == "AiRunCheckpointRecord" {
            ReadVisibility::Unrestricted
        } else {
            ReadVisibility::CallbackOnly
        };
        Box::pin(async { Ok(visibility) })
    }

    fn can_read_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        self.0
            .can_read_row(ctx, db, entity_name, policy_key, surface, row)
    }

    fn can_write_row<'a>(
        &'a self,
        ctx: Option<&'a async_graphql::Context<'_>>,
        db: &'a Database<AiOrmBackend>,
        entity_name: &'static str,
        policy_key: Option<&'static str>,
        surface: EntityAccessSurface,
        row: &'a (dyn Any + Send + Sync),
    ) -> BoxFuture<'a, async_graphql::Result<bool>> {
        self.0
            .can_write_row(ctx, db, entity_name, policy_key, surface, row)
    }
}

impl PurgeFixture {
    /// Checkpoint times come from the database clock, so the checks of
    /// expired checkpoints need a service clock that follows it.
    fn follow_wall_clock(&self) {
        self.clock.set(OffsetDateTime::now_utc());
    }

    async fn open_session(&self) -> Uuid {
        let id = Uuid::new_v4();
        AiSessionRecord::insert(
            &self.database,
            CreateAiSessionRecordInput {
                execution_selection: None,
                id,
                owner_principal_kind: "user".to_owned(),
                owner_subject: self.principal.subject().to_owned(),
                tenant_id: self.scope.tenant_id.clone(),
                scope_kind: self.scope.kind.clone(),
                scope_id: self.scope.id.clone(),
                title: "Earlier attempts".to_owned(),
                title_revision: 0,
                title_source: "default".to_owned(),
                state: "active".to_owned(),
                stream_head: 0,
                message_head: 0,
                last_activity_at: self.clock.now().unix_timestamp(),
                archived_at: None,
                deleted_at: None,
            },
        )
        .await
        .unwrap();
        id
    }

    /// Queues a run and claims it. No other run may be claimable.
    async fn start_run(&self, session_id: Uuid) -> AiRunLease {
        AiRunRecord::insert(
            &self.database,
            CreateAiRunRecordInput {
                recovery_epoch_id: None,
                execution_selection: None,
                id: Uuid::new_v4(),
                session_id,
                input_message_id: Uuid::new_v4(),
                principal_reference: serde_json::to_value(self.principal.reference()).unwrap(),
                state: "queued".to_owned(),
                attempt_id: None,
                lease_owner: None,
                lease_generation: 0,
                lease_expires_at: None,
                lease_heartbeat_at: None,
                retry_count: 0,
                next_attempt_at: Some(self.clock.now().unix_timestamp()),
                error_code: None,
                latest_checkpoint_id: None,
                cancellation_request_id: None,
                cancellation_requested_at: None,
                recovery_examined_at: 0,
            },
        )
        .await
        .unwrap();
        self.claim().await
    }

    async fn claim(&self) -> AiRunLease {
        let lease = self
            .run_service
            .claim_next("earlier-attempts-worker")
            .await
            .unwrap()
            .expect("the run should be claimable");
        self.run_service.start(&lease).await.unwrap()
    }

    /// Writes one settled provider turn without tool calls.
    async fn write_turn(&self, lease: &AiRunLease) -> (AiRunLease, Uuid) {
        let id = Uuid::new_v4();
        let now = self.clock.now().unix_timestamp();
        let budget = AiBudgetReservationRecord::insert(
            &self.database,
            CreateAiBudgetReservationRecordInput {
                budget_counter_ids: serde_json::json!([]),
                scope_kind: self.scope.kind.clone(),
                scope_id: self.scope.id.clone(),
                tenant_id: self.scope.tenant_id.clone(),
                principal_kind: "user".to_owned(),
                principal_subject: self.principal.subject().to_owned(),
                session_id: lease.session_id().0,
                run_id: lease.run_id().0,
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                provider_kind: "local_harness".to_owned(),
                provider_model: "purge-test".to_owned(),
                reasoning_effort: "unspecified".to_owned(),
                pricing_policy_version: "purge-pricing-v1".to_owned(),
                reserved_input_tokens: 1,
                reserved_output_tokens: 1,
                reserved_tool_units: 1,
                reserved_image_units: 0,
                reserved_cost_microunits: 1,
                reserved_runs: 1,
                actual_input_tokens: Some(1),
                actual_cached_input_tokens: Some(0),
                actual_output_tokens: Some(1),
                actual_tool_units: Some(1),
                actual_image_units: Some(0),
                actual_cost_microunits: Some(1),
                actual_runs: Some(1),
                idempotency_key: format!("earlier-attempts-{id}"),
                state: "committed".to_owned(),
                expires_at: now + 3_600,
                reconciled_at: Some(now),
                settlement_examined_at: 0,
            },
        )
        .await
        .unwrap();
        let protected_state = serde_json::json!({"protection": "database_managed"});
        let response = format!("response-{id}");
        let checkpoint_hash = coordinator_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            id,
            TURN,
            "local_harness",
            "purge-test",
            Some(&response),
            budget.id,
            &protected_state,
        )
        .unwrap();
        let lease = self
            .run_service
            .append_coordinator_checkpoint(
                lease,
                PreparedCoordinatorCheckpoint {
                    native_binding: None,
                    id,
                    checkpoint_kind: TURN.to_owned(),
                    provider_kind: "local_harness".to_owned(),
                    provider_model: "purge-test".to_owned(),
                    provider_response_id: Some(response),
                    retained_response_profile: None,
                    budget_reservation_id: budget.id,
                    protected_state,
                    checkpoint_hash,
                    completed_tools: Vec::new(),
                },
            )
            .await
            .unwrap();
        (lease, id)
    }

    async fn retry(&self, lease: &AiRunLease, code: &str) {
        self.run_service
            .schedule_retry(lease, Duration::ZERO, code)
            .await
            .unwrap();
    }

    async fn fail(&self, lease: &AiRunLease) {
        self.run_service
            .finish(
                lease,
                AiRunCompletion::new(
                    AiRunState::Failed,
                    "provider_failed",
                    Some("provider_failed".to_owned()),
                    None,
                )
                .unwrap(),
            )
            .await
            .unwrap();
    }

    /// A failed run whose only checkpoint is from the attempt before.
    async fn retried_run(&self, session_id: Uuid) -> (AiRunLease, Uuid) {
        let first = self.start_run(session_id).await;
        let (first, checkpoint_id) = self.write_turn(&first).await;
        self.retry(&first, "provider_unavailable").await;
        let second = self.claim().await;
        assert_eq!(second.lease_generation(), first.lease_generation() + 1);
        self.fail(&second).await;
        (first, checkpoint_id)
    }

    async fn run(&self, id: Uuid) -> AiRunRecord {
        AiRunRecord::find_by_id(&self.database, &id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn checkpoint_exists(&self, id: Uuid) -> bool {
        AiRunCheckpointRecord::find_by_id(&self.database, &id)
            .await
            .unwrap()
            .is_some()
    }

    async fn session_state(&self, id: Uuid) -> String {
        AiSessionRecord::find_by_id(&self.database, &id)
            .await
            .unwrap()
            .unwrap()
            .state
    }

    async fn copy_checkpoint(&self, source: Uuid, change: impl FnOnce(&mut AiRunCheckpointRecord)) {
        let mut row = AiRunCheckpointRecord::find_by_id(&self.database, &source)
            .await
            .unwrap()
            .unwrap();
        row.id = Uuid::new_v4();
        change(&mut row);
        AiRunCheckpointRecord::insert(
            &self.database,
            CreateAiRunCheckpointRecordInput {
                id: row.id,
                run_id: row.run_id,
                attempt_id: row.attempt_id,
                lease_generation: row.lease_generation,
                checkpoint_kind: row.checkpoint_kind,
                provider_response_id: row.provider_response_id,
                budget_reservation_id: row.budget_reservation_id,
                assistant_message_id: row.assistant_message_id,
                protected_state: row.protected_state,
                checkpoint_hash: row.checkpoint_hash,
            },
        )
        .await
        .unwrap();
    }
}

/// Runs `passes` retention passes `after` the fixture's time and returns the
/// report of the last one.
async fn prune(
    fixture: &PurgeFixture,
    database: &Database<AiOrmBackend>,
    after: Duration,
    passes: usize,
) -> AiSessionRetentionReport {
    fixture.ensure_retention_policy().await;
    let retention = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(fixture.clock.now() + after)),
        AiSessionRetentionLimits::default(),
    );
    let mut report = AiSessionRetentionReport::default();
    for _ in 0..passes {
        report = retention.prune_session_content(None).await.unwrap();
        assert!(report.next_session_cursor.is_none());
    }
    report
}

/// The deleted sessions of the issue: a retry, a retry that keeps its
/// checkpoint for adoption, and several attempts with one checkpoint each.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_deleted_session_with_a_retried_run_purges() {
    let fixture = PurgeFixture::new().await;
    for case in ["retry", "adoption", "several"] {
        let session_id = fixture.open_session().await;
        let mut checkpoints = Vec::new();
        let mut lease = fixture.start_run(session_id).await;
        for _ in 0..if case == "several" { 2 } else { 1 } {
            let (renewed, checkpoint_id) = fixture.write_turn(&lease).await;
            checkpoints.push(checkpoint_id);
            let code = if case == "adoption" {
                "checkpoint_adoption_ready"
            } else {
                "provider_unavailable"
            };
            fixture.retry(&renewed, code).await;
            lease = fixture.claim().await;
        }
        if case == "several" {
            let (renewed, checkpoint_id) = fixture.write_turn(&lease).await;
            checkpoints.push(checkpoint_id);
            lease = renewed;
        }
        fixture.fail(&lease).await;

        let run = fixture.run(lease.run_id().0).await;
        assert_eq!(
            run.lease_generation,
            if case == "several" { 3 } else { 2 },
            "{case}"
        );
        assert_eq!(
            run.latest_checkpoint_id,
            match case {
                "retry" => None,
                _ => checkpoints.last().copied(),
            },
            "{case}"
        );
        fixture.delete_session(session_id).await;
        assert!(fixture.purge_to_deleted(session_id).await, "{case}");
        for checkpoint_id in checkpoints {
            assert!(!fixture.checkpoint_exists(checkpoint_id).await, "{case}");
        }
    }
}

/// A restore closes a run that waits for an approval under a new generation,
/// and its checkpoint keeps the one it was written under.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_deleted_session_with_a_restored_approval_wait_purges() {
    let fixture = PurgeFixture::new().await;
    let (requested, _, _) = fixture.stage_approval_wait().await;
    let session_id = requested.lease().session_id().0;
    let run_id = requested.lease().run_id().0;
    let recovery =
        crate::OrmAiRuntimeRecoveryService::new(fixture.database.clone(), fixture.clock.clone());
    let applied = recovery
        .reconcile_restore(
            &crate::OrmAiRestoreFactCollector::new(fixture.database.clone()),
            crate::runtime::ai_schema_module_fingerprint().unwrap(),
            Some("restore-operator".to_owned()),
        )
        .await
        .unwrap();
    assert_eq!(applied.closure().runs_recovery_required(), 1);
    recovery
        .acknowledge_reviewed_restore(applied.epoch_id(), "restore-operator", "reviewed")
        .await
        .unwrap();
    let run = fixture.run(run_id).await;
    assert_eq!(run.state, "recovery_required");
    assert_eq!(
        run.lease_generation,
        requested.lease().lease_generation() + 1
    );
    assert!(run.latest_checkpoint_id.is_some() && run.attempt_id.is_none());

    fixture.delete_session(session_id).await;
    fixture.clock.advance(Duration::days(40));
    assert!(fixture.purge_to_deleted(session_id).await);
}

/// A checkpoint that fits no attempt of its run is refused, a hidden attempt
/// is not treated as a missing one, and neither stops the next session.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_deleted_session_keeps_checkpoints_that_fit_no_attempt() {
    let fixture = PurgeFixture::new().await;
    fixture.follow_wall_clock();
    let other_session = fixture.open_session().await;
    let (other_run, _) = fixture.retried_run(other_session).await;
    for case in [
        "no_attempt",
        "attempt_of_another_generation",
        "attempt_of_another_run",
        "above_the_run",
        "above_the_run_current",
    ] {
        let session_id = fixture.open_session().await;
        let (first, checkpoint_id) = fixture.retried_run(session_id).await;
        let run = fixture.run(first.run_id().0).await;
        let second_attempt = run.attempt_id.unwrap();
        match case {
            "no_attempt" => {
                fixture
                    .copy_checkpoint(checkpoint_id, |row| row.attempt_id = Uuid::new_v4())
                    .await;
            }
            "attempt_of_another_generation" => {
                fixture
                    .copy_checkpoint(checkpoint_id, |row| row.attempt_id = second_attempt)
                    .await;
            }
            "attempt_of_another_run" => {
                fixture
                    .copy_checkpoint(checkpoint_id, |row| row.attempt_id = other_run.attempt_id())
                    .await;
            }
            _ => {
                // The checkpoint fits its attempt, but the run is behind it.
                let latest = (case == "above_the_run_current").then_some(checkpoint_id);
                AiRunRecord::update_by_id(
                    &fixture.database,
                    &run.id,
                    UpdateAiRunRecordInput {
                        lease_generation: Some(0),
                        latest_checkpoint_id: Some(latest),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            }
        }
        let healthy_session = fixture.open_session().await;
        fixture.retried_run(healthy_session).await;
        fixture.delete_session(session_id).await;
        fixture.delete_session(healthy_session).await;

        let report = prune(&fixture, &fixture.database, Duration::minutes(5), 8).await;
        assert_eq!(report.sessions_failed, 1, "{case}: {report:?}");
        assert_eq!(
            fixture.session_state(session_id).await,
            "deleting",
            "{case}"
        );
        assert!(fixture.checkpoint_exists(checkpoint_id).await, "{case}");
        assert_eq!(
            fixture.session_state(healthy_session).await,
            "deleted",
            "{case}"
        );
        // Out of the way of the next case.
        AiSessionRecord::update_by_id(
            &fixture.database,
            &session_id,
            UpdateAiSessionRecordInput {
                state: Some("deleted".to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_deleted_session_waits_for_a_hidden_attempt() {
    let fixture = PurgeFixture::new().await;
    for current in [false, true] {
        let session_id = fixture.open_session().await;
        let (first, checkpoint_id) = fixture.retried_run(session_id).await;
        AiRunRecord::update_by_id(
            &fixture.database,
            &first.run_id().0,
            UpdateAiRunRecordInput {
                latest_checkpoint_id: Some(current.then_some(checkpoint_id)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        fixture.delete_session(session_id).await;
        let hidden = HiddenAttempts::default();
        hidden.hide(first.attempt_id());
        let guarded = hidden.guard(&fixture.database);

        let report = prune(&fixture, &guarded, Duration::minutes(5), 8).await;
        assert_eq!(report.sessions_failed, 1, "{current}: {report:?}");
        assert!(fixture.checkpoint_exists(checkpoint_id).await, "{current}");
        assert_eq!(fixture.session_state(session_id).await, "deleting");

        hidden.0.show_all();
        let report = prune(&fixture, &guarded, Duration::minutes(5), 3).await;
        assert_eq!(report.sessions_failed, 0, "{current}: {report:?}");
        assert!(!fixture.checkpoint_exists(checkpoint_id).await, "{current}");
        assert_eq!(fixture.session_state(session_id).await, "deleted");
    }
}

/// A checkpoint of the run's last generation needs no readable attempt when
/// the run names it, or when the row is proven to be gone.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_deleted_session_purges_the_last_generation_without_its_attempt() {
    let fixture = PurgeFixture::new().await;
    for (named, hidden) in [(true, true), (false, false)] {
        let session_id = fixture.open_session().await;
        let lease = fixture.start_run(session_id).await;
        let (lease, checkpoint_id) = fixture.write_turn(&lease).await;
        fixture.fail(&lease).await;
        if !named {
            // Neither the run nor an attempt row vouches for this one.
            fixture
                .copy_checkpoint(checkpoint_id, |row| row.attempt_id = Uuid::new_v4())
                .await;
        }
        fixture.delete_session(session_id).await;
        let rows = HiddenAttempts::default();
        let database = if hidden {
            rows.hide(lease.attempt_id());
            rows.guard(&fixture.database)
        } else {
            fixture.database.clone()
        };
        let report = prune(&fixture, &database, Duration::minutes(5), 3).await;
        assert_eq!(report.sessions_failed, 0, "{named}: {report:?}");
        assert_eq!(fixture.session_state(session_id).await, "deleted");
    }
}

/// In an active session, the expired checkpoint of a closed run's earlier
/// attempt is purged, and runs that can still resume keep theirs.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_purges_expired_checkpoints_of_earlier_attempts() {
    let fixture = PurgeFixture::new().await;
    fixture.follow_wall_clock();
    let session_id = fixture.open_session().await;

    // Closed after a retry. The last turn stays the current checkpoint.
    let first = fixture.start_run(session_id).await;
    let (first, expired) = fixture.write_turn(&first).await;
    fixture.follow_wall_clock();
    fixture.retry(&first, "provider_unavailable").await;
    let second = fixture.claim().await;
    let (second, current) = fixture.write_turn(&second).await;
    fixture.follow_wall_clock();
    fixture.fail(&second).await;

    // Adopts the checkpoint of its first attempt right now.
    let adopting = fixture.start_run(session_id).await;
    let (adopting, adopted) = fixture.write_turn(&adopting).await;
    fixture.follow_wall_clock();
    fixture.retry(&adopting, "checkpoint_adoption_ready").await;
    let adopting = fixture.claim().await;
    assert_eq!(adopting.latest_checkpoint_id(), Some(adopted));

    // Waits for a worker that will adopt its checkpoint.
    let waiting = fixture.start_run(session_id).await;
    let (waiting, earlier) = fixture.write_turn(&waiting).await;
    let (waiting, resumable) = fixture.write_turn(&waiting).await;
    fixture.follow_wall_clock();
    fixture.retry(&waiting, "checkpoint_adoption_ready").await;

    let early = prune(&fixture, &fixture.database, Duration::hours(1), 1).await;
    assert_eq!(early.expired_run_checkpoints_deleted, 0, "{early:?}");
    assert_eq!(early.raw_checkpoint_purges_blocked, 0, "{early:?}");
    let report = prune(&fixture, &fixture.database, Duration::days(2), 1).await;
    assert_eq!(report.sessions_failed, 0, "{report:?}");
    assert_eq!(report.raw_checkpoint_purges_blocked, 0, "{report:?}");
    assert_eq!(report.expired_run_checkpoints_deleted, 1, "{report:?}");
    assert!(!fixture.checkpoint_exists(expired).await);
    for kept in [current, adopted, earlier, resumable] {
        assert!(fixture.checkpoint_exists(kept).await);
    }
    let resumed = fixture.claim().await;
    assert_eq!(resumed.run_id(), waiting.run_id());
    assert_eq!(resumed.latest_checkpoint_id(), Some(resumable));
}

/// A current checkpoint that fits no attempt still blocks the phase.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_blocks_on_a_current_checkpoint_without_an_attempt() {
    let fixture = PurgeFixture::new().await;
    fixture.follow_wall_clock();
    let session_id = fixture.open_session().await;
    let first = fixture.start_run(session_id).await;
    let (first, checkpoint_id) = fixture.write_turn(&first).await;
    fixture.follow_wall_clock();
    fixture.retry(&first, "checkpoint_adoption_ready").await;
    let second = fixture.claim().await;
    fixture.fail(&second).await;
    let (_, expired) = fixture.retried_run(session_id).await;

    let hidden = HiddenAttempts::default();
    hidden.hide(first.attempt_id());
    let report = prune(
        &fixture,
        &hidden.guard(&fixture.database),
        Duration::days(2),
        1,
    )
    .await;
    assert_eq!(report.raw_checkpoint_purges_blocked, 1, "{report:?}");
    assert!(fixture.checkpoint_exists(expired).await);

    let set_generation = async |generation| {
        AiRunRecord::update_by_id(
            &fixture.database,
            &first.run_id().0,
            UpdateAiRunRecordInput {
                lease_generation: Some(generation),
                ..Default::default()
            },
        )
        .await
        .unwrap();
    };
    set_generation(0).await;
    let report = prune(&fixture, &fixture.database, Duration::days(2), 1).await;
    assert_eq!(report.raw_checkpoint_purges_blocked, 1, "{report:?}");
    assert!(fixture.checkpoint_exists(expired).await);

    set_generation(second.lease_generation()).await;
    let report = prune(&fixture, &fixture.database, Duration::days(2), 1).await;
    assert_eq!(report.raw_checkpoint_purges_blocked, 0, "{report:?}");
    assert_eq!(report.expired_run_checkpoints_deleted, 1, "{report:?}");
    assert!(!fixture.checkpoint_exists(expired).await);
    assert!(fixture.checkpoint_exists(checkpoint_id).await);
}
