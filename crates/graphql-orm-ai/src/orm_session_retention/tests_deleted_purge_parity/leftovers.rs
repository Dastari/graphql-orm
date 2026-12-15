//! What a retry, or a run that an earlier version closed, left open (#1559).

use graphql_orm::graphql::orm::TransactionMode;

use super::earlier_attempts::{HiddenAttempts, prune};
use super::*;
use crate::{AiRunCompletion, AiRunState};

pub(super) const CALLS: &str = "graphql_orm_ai_tool_calls";
pub(super) const STEPS: &str = "graphql_orm_ai_run_steps";
pub(super) const RUNS: &str = "graphql_orm_ai_runs";
pub(super) const APPROVALS: &str = "graphql_orm_ai_approvals";

impl PurgeFixture {
    pub(super) async fn tool_call(&self, id: AiToolCallId) -> AiToolCallRecord {
        AiToolCallRecord::find_by_id(&self.database, &id.0)
            .await
            .unwrap()
            .unwrap()
    }

    pub(super) async fn step(&self, id: AiToolCallId) -> AiRunStepRecord {
        AiRunStepRecord::find_by_id(&self.database, &id.0)
            .await
            .unwrap()
            .unwrap()
    }

    pub(super) async fn approval(&self, id: Uuid) -> AiApprovalRecord {
        AiApprovalRecord::find_by_id(&self.database, &id)
            .await
            .unwrap()
            .unwrap()
    }

    /// Writes columns that no service writes in this combination any more.
    pub(super) async fn set(&self, table: &str, id: Uuid, columns: &str) {
        crate::seeded_rows::execute(
            &self.database,
            &format!("UPDATE {table} SET {columns} WHERE id = '{id}'"),
        )
        .await;
    }

    /// Closes a run as earlier versions could: nothing else is closed.
    pub(super) async fn close_run_alone(&self, run_id: Uuid, state: &str) {
        self.set(
            RUNS,
            run_id,
            &format!(
                "state = '{state}', lease_owner = NULL, lease_expires_at = NULL, \
                 lease_heartbeat_at = NULL, next_attempt_at = NULL"
            ),
        )
        .await;
    }

    /// Turns the executing call into an action that a native provider only
    /// prepared.
    pub(super) async fn prepare_candidate(
        &self,
        lease: &AiRunLease,
        call_id: AiToolCallId,
        budget_id: Uuid,
    ) {
        for table in [CALLS, STEPS] {
            self.set(table, call_id.0, "state = 'approval_prepared'")
                .await;
        }
        AiNativeApprovalCandidateRecord::insert(
            &self.database,
            CreateAiNativeApprovalCandidateRecordInput {
                id: call_id.0,
                run_id: lease.run_id().0,
                attempt_id: lease.attempt_id(),
                lease_generation: lease.lease_generation(),
                budget_reservation_id: budget_id,
                binding_hash: "a".repeat(64),
                preview_hash: "b".repeat(64),
                protected_preparation: Some(serde_json::json!({"c": "preparation"})),
                protected_control_receipt: None,
                control_receipt_hash: None,
                control_egress_decision_id: None,
                control_egress_manifest_hash: None,
                state: "prepared".to_owned(),
                final_approval_id: None,
                settled_checkpoint_id: None,
                finalized_at: None,
                payload_purged_at: None,
            },
        )
        .await
        .unwrap();
    }

    async fn complete(&self, lease: &AiRunLease) {
        self.run_service
            .finish(
                lease,
                AiRunCompletion::new(AiRunState::Completed, "completed", None, None).unwrap(),
            )
            .await
            .unwrap();
    }

    /// What the tool calls of the run say. These tests change call rows
    /// directly, so they ask for the answer a `recovery_required` run gets,
    /// which never takes the run row's own evidence.
    async fn consequential_effect_possible(&self, run_id: AiRunId) -> bool {
        let run = self.run(run_id.0).await;
        self.database
            .transaction(TransactionMode::StateMachine, move |tx| {
                let run = run.clone();
                Box::pin(async move {
                    crate::orm_runs::run_consequential_tool_dispatch_possible(
                        tx,
                        &run,
                        crate::AiRunTerminalEvent::RecoveryRequired,
                        true,
                    )
                    .await
                })
            })
            .await
            .unwrap()
    }

    /// The call and its step say that the outcome is unknown.
    pub(super) async fn assert_unknown_outcome(&self, id: AiToolCallId, reason: &str, case: &str) {
        let call = self.tool_call(id).await;
        assert_eq!(call.state, "recovery_required", "{case}");
        assert_eq!(call.authorization_code.as_deref(), Some(reason), "{case}");
        assert!(call.completed_at.is_some(), "{case}");
        let step = self.step(id).await;
        assert_eq!(step.state, "recovery_required", "{case}");
        assert_eq!(step.error_code.as_deref(), Some(reason), "{case}");
        assert!(step.finished_at.is_some(), "{case}");
    }
}

/// The worker gives up its lease when it schedules a retry. A call it leaves
/// open is closed with an unknown outcome, and stays so when the next attempt
/// succeeds.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_a_retry_closes_the_open_call_of_its_attempt() {
    let fixture = PurgeFixture::new().await;
    for (case, risk) in [
        ("executing", "read_only"),
        ("executing", "high_impact"),
        ("source_retained", "read_only"),
    ] {
        let (lease, call_id, _) = fixture.stage_executing_tool(risk).await;
        if case == "source_retained" {
            fixture
                .set(CALLS, call_id.0, "state = 'source_retained'")
                .await;
        }
        fixture
            .run_service
            .schedule_retry(&lease, Duration::ZERO, "provider_unavailable")
            .await
            .unwrap();
        fixture
            .assert_unknown_outcome(call_id, "provider_unavailable", case)
            .await;
        assert_eq!(
            fixture.consequential_effect_possible(lease.run_id()).await,
            risk != "read_only",
            "{case}"
        );

        let closed = fixture.tool_call(call_id).await;
        let next = fixture.claim().await;
        fixture.complete(&next).await;
        assert_eq!(
            fixture.tool_call(call_id).await.row_version,
            closed.row_version,
            "{case}"
        );
        let session_id = lease.session_id().0;
        fixture.delete_session(session_id).await;
        assert!(fixture.purge_to_deleted(session_id).await, "{case}");
        let purged = fixture.tool_call(call_id).await;
        assert_eq!(purged.state, "recovery_required", "{case}");
        assert!(purged.protected_arguments.is_none(), "{case}");
    }
}

/// A worker that resumed an approved call and gives up before it used the
/// approval ends the approval too. The unused approval still proves that the
/// call never started.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_a_retry_ends_the_unused_approval_of_its_attempt() {
    let fixture = PurgeFixture::new().await;
    for consumed in [false, true] {
        let case = format!("consumed: {consumed}");
        let (requested, call_id, _) = fixture.stage_approval_wait().await;
        let approval_id = requested.approval_id().0;
        fixture
            .set(
                RUNS,
                requested.lease().run_id().0,
                if consumed {
                    "state = 'running'"
                } else {
                    "state = 'waiting_tool'"
                },
            )
            .await;
        if consumed {
            fixture
                .set(
                    APPROVALS,
                    approval_id,
                    "state = 'consumed', consumed_uses = 1, consumed_at = 1800000000",
                )
                .await;
            for table in [CALLS, STEPS] {
                fixture.set(table, call_id.0, "state = 'executing'").await;
            }
        } else {
            fixture
                .set(APPROVALS, approval_id, "state = 'resume_claimed'")
                .await;
        }
        let lease = fixture.current_lease(requested.lease()).await;
        fixture
            .run_service
            .schedule_retry(&lease, Duration::ZERO, "provider_unavailable")
            .await
            .unwrap();
        fixture
            .assert_unknown_outcome(call_id, "provider_unavailable", &case)
            .await;
        assert_eq!(
            fixture.approval(approval_id).await.state,
            if consumed { "consumed" } else { "expired" }
        );
        assert_eq!(
            fixture
                .consequential_effect_possible(requested.lease().run_id())
                .await,
            consumed
        );
        let next = fixture.claim().await;
        fixture.complete(&next).await;
        let session_id = requested.lease().session_id().0;
        fixture.delete_session(session_id).await;
        assert!(fixture.purge_to_deleted(session_id).await, "{case}");
    }
}

/// A step that the worker cannot read does not keep it from giving up its
/// lease. Retention closes the step once it can be read, also after a success.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_a_retry_leaves_a_hidden_step_to_retention() {
    let fixture = PurgeFixture::new().await;
    let (lease, call_id, _) = fixture.stage_executing_tool("high_impact").await;
    let hidden = HiddenAttempts::default();
    hidden.0.hide("AiRunStepRecord", call_id.0);
    OrmAiRunService::new(
        hidden.guard(&fixture.database),
        fixture.clock.clone(),
        AiRunServiceLimits::new(Duration::hours(1), Duration::hours(1), 2, 2, 8).unwrap(),
    )
    .schedule_retry(&lease, Duration::ZERO, "provider_unavailable")
    .await
    .unwrap();
    assert_eq!(fixture.tool_call(call_id).await.state, "recovery_required");
    assert_eq!(fixture.step(call_id).await.state, "running");
    let audits = AiAuditEventRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .unwrap();
    assert!(
        audits
            .iter()
            .any(|audit| audit.action == "ai.run.retry.tool_step_missing"
                && audit.resource_reference == call_id.0.to_string())
    );

    let next = fixture.claim().await;
    fixture.complete(&next).await;
    let session_id = lease.session_id().0;
    fixture.delete_session(session_id).await;
    assert!(fixture.purge_to_deleted(session_id).await);
    fixture
        .assert_unknown_outcome(call_id, "provider_unavailable", "hidden step")
        .await;
}

/// The sessions that are stuck today: an earlier version closed the run and
/// left its records open. A live run beside them keeps everything.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_retention_settles_what_a_closed_run_left_open() {
    let fixture = PurgeFixture::new().await;
    let (live, live_call, _) = fixture.stage_executing_tool("high_impact").await;
    let live_session = live.session_id().0;
    fixture.delete_session(live_session).await;
    let untouched = fixture.tool_call(live_call).await;

    for (case, run_state) in [
        ("executing", "completed"),
        ("executing", "failed"),
        ("source_retained", "cancelled"),
        ("prepared", "completed"),
        ("prepared", "recovery_required"),
        ("pending", "completed"),
        ("approved", "completed"),
        ("resume_claimed", "failed"),
    ] {
        let mut approval_id = None;
        let (lease, call_id) = match case {
            "executing" | "source_retained" | "prepared" => {
                let (lease, call_id, budget_id) = fixture.stage_executing_tool("high_impact").await;
                if case == "source_retained" {
                    fixture
                        .set(CALLS, call_id.0, "state = 'source_retained'")
                        .await;
                }
                if case == "prepared" {
                    fixture.prepare_candidate(&lease, call_id, budget_id).await;
                }
                (lease, call_id)
            }
            state => {
                let (requested, call_id, _) = fixture.stage_approval_wait().await;
                let id = requested.approval_id().0;
                fixture
                    .set(APPROVALS, id, &format!("state = '{state}'"))
                    .await;
                approval_id = Some(id);
                (requested.lease().clone(), call_id)
            }
        };
        fixture.close_run_alone(lease.run_id().0, run_state).await;
        let session_id = lease.session_id().0;
        fixture.delete_session(session_id).await;
        assert!(
            fixture.purge_to_deleted(session_id).await,
            "{case}, {run_state}"
        );

        let run = fixture.run(lease.run_id().0).await;
        assert_eq!(run.state, run_state, "{case}");
        if case == "prepared" {
            // Nothing may run a prepared action before it has an approval.
            assert_eq!(fixture.tool_call(call_id).await.state, "cancelled");
        } else {
            fixture
                .assert_unknown_outcome(call_id, "run_closed_recovery_required", case)
                .await;
        }
        if let Some(id) = approval_id {
            assert_eq!(fixture.approval(id).await.state, "expired", "{case}");
        }
        let audits = AiAuditEventRecord::query(fixture.database.pool())
            .fetch_all()
            .await
            .unwrap()
            .into_iter()
            .filter(|audit| {
                audit.action == "ai.session_retention.leftover_row_closed"
                    && audit.resource_reference == call_id.0.to_string()
            })
            .count();
        // A prepared action is closed together with its call and step.
        let expected = if case == "prepared" { 3 } else { 1 };
        assert_eq!(audits, expected, "{case}");
    }

    let kept = fixture.tool_call(live_call).await;
    assert_eq!(
        (kept.state.as_str(), kept.row_version, kept.completed_at),
        ("executing", untouched.row_version, None)
    );
    assert_eq!(fixture.step(live_call).await.state, "running");
    assert_eq!(fixture.session_state(live_session).await, "deleting");
}

/// A step that a row policy may hide is not treated as gone: its call stays
/// open until the step can be read. The next session is not held up.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_retention_waits_for_a_hidden_step() {
    let fixture = PurgeFixture::new().await;
    let mut sessions = Vec::new();
    for _ in 0..2 {
        let (lease, call_id, _) = fixture.stage_executing_tool("high_impact").await;
        fixture.close_run_alone(lease.run_id().0, "completed").await;
        fixture.delete_session(lease.session_id().0).await;
        sessions.push((lease.session_id().0, call_id));
    }
    let [(held, held_call), (healthy, healthy_call)] = sessions[..] else {
        unreachable!()
    };
    let hidden = HiddenAttempts::default();
    hidden.0.hide("AiRunStepRecord", held_call.0);
    let guarded = hidden.guard(&fixture.database);

    let report = prune(&fixture, &guarded, Duration::minutes(5), 8).await;
    assert_eq!(report.sessions_failed, 0, "{report:?}");
    assert!(report.tool_payload_purges_blocked >= 1, "{report:?}");
    assert!(report.run_checkpoint_purges_blocked >= 1, "{report:?}");
    assert_eq!(fixture.tool_call(held_call).await.state, "executing");
    assert_eq!(fixture.session_state(held).await, "deleting");
    // Under a row policy, `healthy` still settles its visible tool call without
    // being held up by `held`, and waits at checkpoint/finalization until an
    // unfiltered handle runs (#1568).
    assert_eq!(fixture.session_state(healthy).await, "deleting");
    assert!(
        fixture
            .tool_call(healthy_call)
            .await
            .payload_purged_at
            .is_some()
    );

    let report_unfiltered = prune(&fixture, &fixture.database, Duration::minutes(5), 8).await;
    assert_eq!(
        report_unfiltered.sessions_failed, 0,
        "{report_unfiltered:?}"
    );
    assert_eq!(fixture.session_state(held).await, "deleted");
    assert_eq!(fixture.session_state(healthy).await, "deleted");
}

/// In an active session the settled call waits for its own raw period.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_expires_the_payload_of_a_settled_call() {
    let fixture = PurgeFixture::new().await;
    let (lease, call_id, _) = fixture.stage_executing_tool("high_impact").await;
    fixture.close_run_alone(lease.run_id().0, "completed").await;
    let (_, live_call, _) = fixture.stage_executing_tool("high_impact").await;

    let report = prune(&fixture, &fixture.database, Duration::minutes(5), 1).await;
    assert_eq!(report.sessions_failed, 0, "{report:?}");
    fixture
        .assert_unknown_outcome(call_id, "run_closed_recovery_required", "active")
        .await;
    assert!(
        fixture
            .tool_call(call_id)
            .await
            .protected_arguments
            .is_some()
    );

    let report = prune(&fixture, &fixture.database, Duration::days(2), 1).await;
    assert_eq!(report.expired_tool_payloads_purged, 1, "{report:?}");
    assert!(
        fixture
            .tool_call(call_id)
            .await
            .protected_arguments
            .is_none()
    );
    let live = fixture.tool_call(live_call).await;
    assert_eq!(live.state, "executing");
    assert!(live.protected_arguments.is_some());
}
