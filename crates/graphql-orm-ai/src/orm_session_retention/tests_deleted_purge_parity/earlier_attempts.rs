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
pub(super) struct HiddenAttempts(pub(super) HiddenRows);

impl HiddenAttempts {
    fn hide(&self, attempt_id: Uuid) {
        self.0.hide("AiRunAttemptRecord", attempt_id);
    }

    pub(super) fn guard(&self, database: &Database<AiOrmBackend>) -> Database<AiOrmBackend> {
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
    /// The database stamps checkpoints with its own clock, in whole seconds.
    /// Attempts start clearly before that time and end clearly after it.
    pub(super) fn set_clock(&self, seconds_from_now: i64) {
        self.clock
            .set(OffsetDateTime::now_utc() + Duration::seconds(seconds_from_now));
    }

    pub(super) async fn open_session(&self) -> Uuid {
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
    pub(super) async fn start_run(&self, session_id: Uuid) -> AiRunLease {
        self.set_clock(-2);
        AiRunRecord::insert(
            &self.database,
            CreateAiRunRecordInput {
                effect_free_generation: None,
                assistant_output_generation: None,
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

    pub(super) async fn claim(&self) -> AiRunLease {
        let lease = self
            .run_service
            .claim_next("earlier-attempts-worker")
            .await
            .unwrap()
            .expect("the run should be claimable");
        self.run_service.start(&lease).await.unwrap()
    }

    /// Writes one settled provider turn without tool calls.
    pub(super) async fn write_turn(&self, lease: &AiRunLease) -> (AiRunLease, Uuid) {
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

    /// Writes the final answer of the turn and makes it the run's checkpoint.
    async fn write_output(&self, lease: &AiRunLease, turn: Uuid) -> (AiRunLease, Uuid) {
        let turn = AiRunCheckpointRecord::find_by_id(&self.database, &turn)
            .await
            .unwrap()
            .unwrap();
        let budget_id = turn.budget_reservation_id.unwrap();
        let id = Uuid::new_v4();
        AiMessageRecord::insert(
            &self.database,
            CreateAiMessageRecordInput {
                id,
                session_id: lease.session_id().0,
                run_id: Some(lease.run_id().0),
                sequence: 1,
                message_role: "assistant".to_owned(),
                author_principal_kind: None,
                author_subject: None,
                client_message_id: None,
                content_hash: None,
                protected_preview: Some(serde_json::json!({"protection": "database_managed"})),
                block_count: 1,
                content_purged_at: None,
                provider_kind: Some("local_harness".to_owned()),
                provider_model: Some("purge-test".to_owned()),
                completion_state: "complete".to_owned(),
                finalized_at: Some(self.clock.now().unix_timestamp()),
            },
        )
        .await
        .unwrap();
        AiSessionRecord::update_by_id(
            &self.database,
            &lease.session_id().0,
            UpdateAiSessionRecordInput {
                message_head: Some(1),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let checkpoint_hash = crate::orm_runs::final_output_checkpoint_hash(
            lease.run_id(),
            lease.attempt_id(),
            lease.lease_generation(),
            id,
            turn.provider_response_id.as_deref(),
            budget_id,
        );
        AiRunCheckpointRecord::insert(
            &self.database,
            CreateAiRunCheckpointRecordInput {
                id,
                run_id: lease.run_id().0,
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                checkpoint_kind: "assistant_output_persisted".to_owned(),
                provider_response_id: turn.provider_response_id,
                budget_reservation_id: Some(budget_id),
                assistant_message_id: Some(id),
                protected_state: None,
                checkpoint_hash,
            },
        )
        .await
        .unwrap();
        AiRunRecord::update_by_id(
            &self.database,
            &lease.run_id().0,
            UpdateAiRunRecordInput {
                latest_checkpoint_id: Some(Some(id)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        (self.current_lease(lease).await, id)
    }

    /// The lease as the run stores it now, after a test changed the run.
    pub(super) async fn current_lease(&self, lease: &AiRunLease) -> AiRunLease {
        crate::orm_runs::lease_from_record(&self.run(lease.run_id().0).await).unwrap()
    }

    pub(super) async fn retry(&self, lease: &AiRunLease, code: &str) {
        self.set_clock(2);
        self.run_service
            .schedule_retry(lease, Duration::ZERO, code)
            .await
            .unwrap();
    }

    pub(super) async fn fail(&self, lease: &AiRunLease) {
        self.set_clock(2);
        self.finish_failed(lease).await;
    }

    async fn finish_failed(&self, lease: &AiRunLease) {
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
    pub(super) async fn retried_run(&self, session_id: Uuid) -> (AiRunLease, Uuid) {
        let first = self.start_run(session_id).await;
        let (first, checkpoint_id) = self.write_turn(&first).await;
        self.retry(&first, "provider_unavailable").await;
        let second = self.claim().await;
        assert_eq!(second.lease_generation(), first.lease_generation() + 1);
        self.fail(&second).await;
        (first, checkpoint_id)
    }

    pub(super) async fn run(&self, id: Uuid) -> AiRunRecord {
        AiRunRecord::find_by_id(&self.database, &id)
            .await
            .unwrap()
            .unwrap()
    }

    pub(super) async fn checkpoint_exists(&self, id: Uuid) -> bool {
        AiRunCheckpointRecord::find_by_id(&self.database, &id)
            .await
            .unwrap()
            .is_some()
    }

    pub(super) async fn session_state(&self, id: Uuid) -> String {
        AiSessionRecord::find_by_id(&self.database, &id)
            .await
            .unwrap()
            .unwrap()
            .state
    }

    /// An open call of the turn that `checkpoint_id` stores.
    async fn open_call(&self, checkpoint_id: Uuid) -> Uuid {
        let turn = AiRunCheckpointRecord::find_by_id(&self.database, &checkpoint_id)
            .await
            .unwrap()
            .unwrap();
        let id = Uuid::new_v4();
        AiToolCallRecord::insert(
            &self.database,
            CreateAiToolCallRecordInput {
                id,
                run_id: turn.run_id,
                provider_call_key: format!("earlier-attempts:{id}"),
                provider_call_id: format!("provider-{id}"),
                provider_kind: Some("local_harness".to_owned()),
                provider_model: Some("purge-test".to_owned()),
                provider_response_id: turn.provider_response_id,
                budget_reservation_id: turn.budget_reservation_id,
                provider_turn_index: 0,
                tool_call_index: 0,
                tool_id: "test.read".to_owned(),
                tool_fingerprint: "tool-fingerprint".to_owned(),
                provider_tool_id: None,
                provider_tool_fingerprint: None,
                execution_provenance: None,
                protected_arguments: Some(serde_json::json!({"protected": "arguments"})),
                argument_hash: "argument-hash".to_owned(),
                protected_result: None,
                protected_result_source: None,
                payload_purged_at: None,
                risk: "read_only".to_owned(),
                authorization_code: None,
                authorization_policy_version: None,
                authorization_state_digest: None,
                disclosure_schema_fingerprint: None,
                result_classification: None,
                result_egress_decision_id: None,
                result_egress_manifest_hash: None,
                application_audit_ref: None,
                approval_id: None,
                idempotency_key: None,
                correlation_id: None,
                causation_id: None,
                delegation_reference: None,
                lease_generation: turn.lease_generation,
                state: "executing".to_owned(),
                completed_at: None,
            },
        )
        .await
        .unwrap();
        id
    }

    async fn copy_checkpoint(
        &self,
        source: Uuid,
        change: impl FnOnce(&mut AiRunCheckpointRecord),
    ) -> Uuid {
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
        .unwrap()
        .id
    }
}

/// Runs `passes` retention passes `after` the fixture's time and returns the
/// report of the last one.
pub(super) async fn prune(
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
    let other_session = fixture.open_session().await;
    let (other_run, _) = fixture.retried_run(other_session).await;
    for case in [
        "no_attempt",
        "attempt_of_another_generation",
        "attempt_of_another_run",
        "without_a_generation",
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
            "without_a_generation" => {
                // As if its run had never been claimed.
                let unclaimed = fixture.start_run(session_id).await;
                fixture.fail(&unclaimed).await;
                AiRunRecord::update_by_id(
                    &fixture.database,
                    &unclaimed.run_id().0,
                    UpdateAiRunRecordInput {
                        lease_generation: Some(0),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
                fixture
                    .copy_checkpoint(checkpoint_id, |row| {
                        row.run_id = unclaimed.run_id().0;
                        row.attempt_id = Uuid::new_v4();
                        row.lease_generation = 0;
                    })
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
        assert_eq!(report.sessions_failed, 0, "{current}: {report:?}");
        assert!(
            report.run_checkpoint_purges_blocked >= 1,
            "{current}: {report:?}"
        );
        assert!(fixture.checkpoint_exists(checkpoint_id).await, "{current}");
        assert_eq!(fixture.session_state(session_id).await, "deleting");

        // Even once the policy hides nothing, a handle with a row policy cannot
        // exclude filtering and keeps waiting without failing (#1568).
        hidden.0.show_all();
        let report_still_filtered = prune(&fixture, &guarded, Duration::minutes(5), 3).await;
        assert_eq!(
            report_still_filtered.sessions_failed, 0,
            "{current}: {report_still_filtered:?}"
        );
        assert!(
            report_still_filtered.run_checkpoint_purges_blocked >= 1,
            "{current}: {report_still_filtered:?}"
        );
        assert!(fixture.checkpoint_exists(checkpoint_id).await, "{current}");
        assert_eq!(fixture.session_state(session_id).await, "deleting");

        // On an unfiltered handle (`filtering_excluded == true`), the purge finishes.
        let report = prune(&fixture, &fixture.database, Duration::minutes(5), 3).await;
        assert_eq!(report.sessions_failed, 0, "{current}: {report:?}");
        assert!(!fixture.checkpoint_exists(checkpoint_id).await, "{current}");
        assert_eq!(fixture.session_state(session_id).await, "deleted");
    }
}

/// A checkpoint of the run's last generation needs no readable attempt. Its run
/// and generation name the attempt, also when the run does not any more and a
/// row policy hides the row, or when the row is gone.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_deleted_session_purges_the_last_generation_without_its_attempt() {
    let fixture = PurgeFixture::new().await;
    for (named, hidden) in [(true, true), (false, true), (false, false)] {
        let session_id = fixture.open_session().await;
        let lease = fixture.start_run(session_id).await;
        let (lease, checkpoint_id) = fixture.write_turn(&lease).await;
        fixture.fail(&lease).await;
        if !named {
            // As lease recovery and a denied approval leave the run.
            AiRunRecord::update_by_id(
                &fixture.database,
                &lease.run_id().0,
                UpdateAiRunRecordInput {
                    attempt_id: Some(None),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
        if !hidden {
            // No attempt row vouches for this one.
            fixture
                .copy_checkpoint(checkpoint_id, |row| row.attempt_id = Uuid::new_v4())
                .await;
        }
        fixture.delete_session(session_id).await;
        let rows = HiddenAttempts::default();
        if hidden {
            rows.hide(lease.attempt_id());
            let guarded = rows.guard(&fixture.database);
            // Under a row policy, filtering cannot be excluded so the deleting
            // session waits without failing or finalizing (#1568).
            let report = prune(&fixture, &guarded, Duration::minutes(5), 3).await;
            assert_eq!(report.sessions_failed, 0, "{named}, {hidden}: {report:?}");
            assert!(
                report.run_checkpoint_purges_blocked >= 1,
                "{named}, {hidden}: {report:?}"
            );
            assert_eq!(fixture.session_state(session_id).await, "deleting");
            // On an unfiltered handle, the last generation purges and finalizes.
            let report = prune(&fixture, &fixture.database, Duration::minutes(5), 3).await;
            assert_eq!(report.sessions_failed, 0, "{named}, {hidden}: {report:?}");
            assert_eq!(fixture.session_state(session_id).await, "deleted");
        } else {
            let report = prune(&fixture, &fixture.database, Duration::minutes(5), 3).await;
            assert_eq!(report.sessions_failed, 0, "{named}, {hidden}: {report:?}");
            assert_eq!(fixture.session_state(session_id).await, "deleted");
        }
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
    let session_id = fixture.open_session().await;

    // Closed after a retry. The last turn stays the current checkpoint.
    let first = fixture.start_run(session_id).await;
    let (first, expired) = fixture.write_turn(&first).await;
    fixture.retry(&first, "provider_unavailable").await;
    let second = fixture.claim().await;
    let (second, current) = fixture.write_turn(&second).await;
    fixture.fail(&second).await;

    // Adopts the checkpoint of its first attempt right now.
    let adopting = fixture.start_run(session_id).await;
    let (adopting, adopted) = fixture.write_turn(&adopting).await;
    fixture.retry(&adopting, "checkpoint_adoption_ready").await;
    let adopting = fixture.claim().await;
    assert_eq!(adopting.latest_checkpoint_id(), Some(adopted));

    // Waits for a worker that will adopt its checkpoint.
    let waiting = fixture.start_run(session_id).await;
    let (waiting, earlier) = fixture.write_turn(&waiting).await;
    let (waiting, resumable) = fixture.write_turn(&waiting).await;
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
    let session_id = fixture.open_session().await;
    let first = fixture.start_run(session_id).await;
    let (first, checkpoint_id) = fixture.write_turn(&first).await;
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

/// Both databases stamp a checkpoint in whole seconds. PostgreSQL rounds its
/// clock, so that the stored time can be one second above the second in which
/// the attempt ended. SQLite cuts the fraction off.
const STAMPED_AHEAD: i64 = if cfg!(feature = "postgres") { 1 } else { 0 };

/// A checkpoint time that only the rounding put after the end of its attempt
/// does not keep the checkpoint. One second more still does.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_rounded_checkpoint_times_do_not_keep_a_turn() {
    // Fails with a division by zero if PostgreSQL does not round up.
    #[cfg(feature = "postgres")]
    crate::seeded_rows::execute(
        &PurgeFixture::new().await.database,
        "SELECT 1 / (EXTRACT(EPOCH FROM TIMESTAMPTZ '2030-01-01 00:00:00.5+00')::bigint \
         - 1893456000)",
    )
    .await;
    for (with_output, ahead) in [(false, 0), (false, 1), (false, 2), (true, 1), (true, 2)] {
        let fixture = PurgeFixture::new().await;
        let case = format!("output: {with_output}, {ahead} s ahead");
        let session_id = fixture.open_session().await;
        let lease = fixture.start_run(session_id).await;
        let (mut lease, turn) = fixture.write_turn(&lease).await;
        let mut last = turn;
        if with_output {
            (lease, last) = fixture.write_output(&lease, turn).await;
        }
        let stamped = AiRunCheckpointRecord::find_by_id(&fixture.database, &last)
            .await
            .unwrap()
            .unwrap()
            .created_at;
        fixture
            .clock
            .set(OffsetDateTime::from_unix_timestamp(stamped - ahead).unwrap());
        if with_output {
            fixture
                .run_service
                .finish(
                    &lease,
                    AiRunCompletion::new(AiRunState::Completed, "completed", None, None).unwrap(),
                )
                .await
                .unwrap();
        } else {
            fixture
                .run_service
                .schedule_retry(&lease, Duration::ZERO, "provider_unavailable")
                .await
                .unwrap();
            let second = fixture.claim().await;
            fixture.fail(&second).await;
        }

        let report = prune(&fixture, &fixture.database, Duration::days(2), 1).await;
        assert_eq!(report.sessions_failed, 0, "{case}: {report:?}");
        let kept = ahead > STAMPED_AHEAD;
        assert_eq!(
            report.raw_checkpoint_purges_blocked,
            u32::from(kept),
            "{case}: {report:?}"
        );
        assert_eq!(fixture.checkpoint_exists(turn).await, kept, "{case}");
        if with_output {
            assert!(fixture.checkpoint_exists(last).await, "{case}");
        }
    }
}

/// A closed run that still points at its parked approval wait keeps its own
/// checkpoints. It does not keep those of the session's other runs.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_a_parked_approval_wait_keeps_only_its_own_checkpoints() {
    let fixture = PurgeFixture::new().await;
    for run_state in ["failed", "waiting_approval"] {
        let session_id = fixture.open_session().await;
        let lease = fixture.start_run(session_id).await;
        let (lease, source) = fixture.write_turn(&lease).await;
        let parked = fixture
            .copy_checkpoint(source, |row| {
                row.checkpoint_kind = "approval_wait_parked".to_owned();
            })
            .await;
        fixture.fail(&lease).await;
        AiRunRecord::update_by_id(
            &fixture.database,
            &lease.run_id().0,
            UpdateAiRunRecordInput {
                state: Some(run_state.to_owned()),
                attempt_id: Some(None),
                latest_checkpoint_id: Some(Some(parked)),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let (_, expired) = fixture.retried_run(session_id).await;

        let report = prune(&fixture, &fixture.database, Duration::days(2), 1).await;
        assert_eq!(report.sessions_failed, 0, "{run_state}: {report:?}");
        assert_eq!(
            report.expired_run_checkpoints_deleted, 1,
            "{run_state}: {report:?}"
        );
        assert!(!fixture.checkpoint_exists(expired).await, "{run_state}");

        // What the closed wait keeps is still reported once nothing else is left.
        let report = prune(&fixture, &fixture.database, Duration::days(2), 1).await;
        assert_eq!(
            report.raw_checkpoint_purges_blocked,
            u32::from(run_state == "failed"),
            "{run_state}: {report:?}"
        );
        assert!(fixture.checkpoint_exists(source).await, "{run_state}");
        assert!(fixture.checkpoint_exists(parked).await, "{run_state}");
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

/// A turn that was given up for a retry is only purged when it is certain that
/// it requested no call: neither an open call nor one that a row policy may
/// hide.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_keeps_a_given_up_turn_whose_calls_are_unproven() {
    for case in ["open", "open_for_another_response", "hidden", "filtered"] {
        let fixture = PurgeFixture::new().await;
        let session_id = fixture.open_session().await;
        let (_, checkpoint_id) = fixture.retried_run(session_id).await;
        let policy = HiddenAttempts::default();
        let mut database = fixture.database.clone();
        if case != "filtered" {
            let call_id = fixture.open_call(checkpoint_id).await;
            if case == "open_for_another_response" {
                AiToolCallRecord::update_by_id(
                    &fixture.database,
                    &call_id,
                    UpdateAiToolCallRecordInput {
                        provider_response_id: Some(Some("another-response".to_owned())),
                        ..Default::default()
                    },
                )
                .await
                .unwrap();
            }
            policy.0.hide("AiToolCallRecord", call_id);
        }
        if matches!(case, "hidden" | "filtered") {
            database = policy.guard(&fixture.database);
        }
        let report = prune(&fixture, &database, Duration::days(2), 1).await;
        assert_eq!(report.sessions_failed, 0, "{case}: {report:?}");
        assert_eq!(
            report.raw_checkpoint_purges_blocked, 1,
            "{case}: {report:?}"
        );
        assert!(fixture.checkpoint_exists(checkpoint_id).await, "{case}");
    }
}

/// The checkpoints of a subscription wait belong to exactly one call. They stay
/// while it is open, and also when it cannot be read.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_keeps_wait_checkpoints_of_an_unpurged_call() {
    for kind in ["subscription_wait_parked", "subscription_wait_adopted"] {
        for hidden in [false, true] {
            let case = format!("{kind}, hidden: {hidden}");
            let fixture = PurgeFixture::new().await;
            let session_id = fixture.open_session().await;
            let lease = fixture.start_run(session_id).await;
            // The turn is the current checkpoint, so only the wait is selected.
            let (lease, turn) = fixture.write_turn(&lease).await;
            fixture
                .copy_checkpoint(turn, |row| {
                    row.checkpoint_kind = kind.to_owned();
                    if kind == "subscription_wait_adopted" {
                        row.provider_response_id = None;
                    }
                })
                .await;
            fixture.fail(&lease).await;
            let call_id = fixture.open_call(turn).await;
            let policy = HiddenAttempts::default();
            let mut database = fixture.database.clone();
            if hidden {
                policy.0.hide("AiToolCallRecord", call_id);
                database = policy.guard(&fixture.database);
            }
            let report = prune(&fixture, &database, Duration::days(2), 1).await;
            assert_eq!(report.sessions_failed, 0, "{case}: {report:?}");
            assert_eq!(
                report.raw_checkpoint_purges_blocked, 1,
                "{case}: {report:?}"
            );
            assert_eq!(
                report.expired_run_checkpoints_deleted, 0,
                "{case}: {report:?}"
            );
        }
    }
}

/// A checkpoint that the database stamped before the worker's clock says that
/// its attempt began blocks the phase, and the session does not count as failed.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_blocks_on_a_checkpoint_before_its_attempt() {
    let fixture = PurgeFixture::new().await;
    let session_id = fixture.open_session().await;
    let first = fixture.start_run(session_id).await;
    fixture.retry(&first, "provider_unavailable").await;
    fixture.set_clock(60);
    let ahead = fixture.claim().await;
    let (ahead, checkpoint_id) = fixture.write_turn(&ahead).await;
    fixture
        .run_service
        .schedule_retry(&ahead, Duration::ZERO, "provider_unavailable")
        .await
        .unwrap();
    let last = fixture.claim().await;
    fixture.finish_failed(&last).await;

    let report = prune(&fixture, &fixture.database, Duration::days(2), 1).await;
    assert_eq!(report.sessions_failed, 0, "{report:?}");
    assert_eq!(report.raw_checkpoint_purges_blocked, 1, "{report:?}");
    assert!(fixture.checkpoint_exists(checkpoint_id).await);
}
