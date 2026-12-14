//! What retention does in an active session with the open rows of a closed run,
//! while a row policy hides some of them and after they reappear (#1559).

use super::earlier_attempts::{HiddenAttempts, prune};
use super::leftovers::{APPROVALS, CALLS, RUNS, STEPS};
use super::*;
use crate::{AiRunCancellationService as _, AiSessionRetentionReport, CancelAiRunInput};

/// Before and after the raw period of 24 hours.
const SOON: Duration = Duration::minutes(5);
const LATER: Duration = Duration::days(2);

impl PurgeFixture {
    /// The linked rows as they are stored, hidden or not.
    async fn stored(
        &self,
        id: AiToolCallId,
    ) -> (
        AiToolCallRecord,
        AiRunStepRecord,
        Option<AiApprovalRecord>,
        Option<AiNativeApprovalCandidateRecord>,
    ) {
        let call = self.tool_call(id).await;
        let approval = match call.approval_id {
            Some(approval_id) => Some(self.approval(approval_id).await),
            None => None,
        };
        let candidate = AiNativeApprovalCandidateRecord::find_by_id(&self.database, &id.0)
            .await
            .unwrap();
        (call, self.step(id).await, approval, candidate)
    }

    async fn versions(&self, id: AiToolCallId) -> (i64, i64, Option<i64>, Option<i64>) {
        let (call, step, approval, candidate) = self.stored(id).await;
        (
            call.row_version,
            step.row_version,
            approval.map(|approval| approval.row_version),
            candidate.map(|candidate| candidate.row_version),
        )
    }

    async fn assert_payload_purged(&self, id: AiToolCallId, case: &str) {
        let (call, step, approval, candidate) = self.stored(id).await;
        assert!(call.payload_purged_at.is_some(), "{case}");
        assert!(call.protected_arguments.is_none(), "{case}");
        assert_eq!(step.state, call.state, "{case}");
        if let Some(approval) = approval {
            assert_eq!(approval.state, "expired", "{case}");
            assert!(approval.protected_action_preview.is_none(), "{case}");
        }
        if let Some(candidate) = candidate {
            assert_eq!(candidate.state, "abandoned", "{case}");
            assert!(candidate.protected_preparation.is_none(), "{case}");
        }
    }
}

fn assert_outcome(report: &AiSessionRetentionReport, blocked: u32, purged: u32, case: &str) {
    assert_eq!(report.sessions_failed, 0, "{case}: {report:?}");
    assert_eq!(
        report.raw_payload_purges_blocked, blocked,
        "{case}: {report:?}"
    );
    assert_eq!(
        report.expired_tool_payloads_purged, purged,
        "{case}: {report:?}"
    );
}

/// The owner cancels while the call is hidden: its step is cancelled and the
/// call stays open. When the call reappears, both say that the outcome is
/// unknown, and the payload expires.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_recovers_a_call_hidden_during_cancellation() {
    let fixture = PurgeFixture::new().await;
    for with_policy in [true, false] {
        let case = format!("with policy: {with_policy}");
        let (lease, call_id, _) = fixture.stage_executing_tool("high_impact").await;
        let hidden = HiddenAttempts::default();
        hidden.0.hide("AiToolCallRecord", call_id.0);
        let guarded = hidden.guard(&fixture.database);
        fixture
            .cancellation_service(hidden.0.guard(&fixture.database))
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id: lease.session_id().0,
                    run_id: lease.run_id().0,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .unwrap();
        assert_eq!(fixture.step(call_id).await.state, "cancelled", "{case}");
        let before = fixture.versions(call_id).await;
        assert_outcome(&prune(&fixture, &guarded, SOON, 1).await, 0, 0, &case);
        assert_eq!(fixture.versions(call_id).await, before, "{case}");

        hidden.0.show_all();
        let reader = if with_policy {
            &guarded
        } else {
            &fixture.database
        };
        assert_outcome(&prune(&fixture, reader, SOON, 1).await, 0, 0, &case);
        fixture
            .assert_unknown_outcome(call_id, "owner_cancelled_effect_uncertain", &case)
            .await;
        assert_outcome(&prune(&fixture, reader, LATER, 1).await, 0, 1, &case);
        fixture.assert_payload_purged(call_id, &case).await;
        assert_outcome(&prune(&fixture, reader, LATER, 2).await, 0, 0, &case);
    }
}

/// While a linked row may be hidden, the open call and every other row that
/// belongs to it stay as they are. Once all are visible the call is closed and
/// its payload expires. The next session is not held up.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_waits_for_a_hidden_row_of_an_open_call() {
    let fixture = PurgeFixture::new().await;
    for (case, entity) in [
        ("pending", "AiApprovalRecord"),
        ("approved", "AiApprovalRecord"),
        ("resume_claimed", "AiApprovalRecord"),
        ("pending", "AiRunStepRecord"),
        ("executing", "AiRunStepRecord"),
        ("prepared", "AiRunStepRecord"),
        ("prepared", "AiNativeApprovalCandidateRecord"),
    ] {
        for with_policy in [true, false] {
            let name = format!("{case}, {entity}, with policy: {with_policy}");
            let (lease, call_id) = match case {
                "executing" | "prepared" => {
                    let (lease, call_id, budget_id) =
                        fixture.stage_executing_tool("high_impact").await;
                    if case == "prepared" {
                        fixture.prepare_candidate(&lease, call_id, budget_id).await;
                    }
                    (lease, call_id)
                }
                state => {
                    let (requested, call_id, _) = fixture.stage_approval_wait().await;
                    fixture
                        .set(
                            APPROVALS,
                            requested.approval_id().0,
                            &format!("state = '{state}'"),
                        )
                        .await;
                    (requested.lease().clone(), call_id)
                }
            };
            fixture.close_run_alone(lease.run_id().0, "completed").await;
            let (healthy, healthy_call, _) = fixture.stage_executing_tool("high_impact").await;
            fixture
                .close_run_alone(healthy.run_id().0, "completed")
                .await;

            let hidden = HiddenAttempts::default();
            let hidden_id = if entity == "AiApprovalRecord" {
                fixture.tool_call(call_id).await.approval_id.unwrap()
            } else {
                call_id.0
            };
            hidden.0.hide(entity, hidden_id);
            let guarded = hidden.guard(&fixture.database);
            let before = fixture.versions(call_id).await;
            assert_outcome(&prune(&fixture, &guarded, SOON, 1).await, 1, 0, &name);
            assert_outcome(&prune(&fixture, &guarded, LATER, 1).await, 1, 1, &name);
            assert_eq!(fixture.versions(call_id).await, before, "{name}");
            fixture.assert_payload_purged(healthy_call, &name).await;

            hidden.0.show_all();
            let reader = if with_policy {
                &guarded
            } else {
                &fixture.database
            };
            assert_outcome(&prune(&fixture, reader, SOON, 1).await, 0, 0, &name);
            if case == "prepared" {
                assert_eq!(fixture.tool_call(call_id).await.state, "cancelled");
            } else {
                fixture
                    .assert_unknown_outcome(call_id, "run_closed_recovery_required", &name)
                    .await;
            }
            assert_outcome(&prune(&fixture, reader, LATER, 1).await, 0, 1, &name);
            fixture.assert_payload_purged(call_id, &name).await;
        }
    }
}

/// A call that was closed while its step or approval was hidden, or while its
/// step already said `cancelled`. Retention waits for hidden rows and then
/// brings them in line.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_repairs_a_call_closed_without_its_rows() {
    let fixture = PurgeFixture::new().await;
    let closed = fixture.clock.now().unix_timestamp();
    for (case, call_state) in [
        ("cancelled step", "recovery_required"),
        ("open step", "recovery_required"),
        ("open step", "cancelled"),
        ("open approval", "recovery_required"),
        ("open approval", "cancelled"),
    ] {
        let name = format!("{case}, {call_state}");
        let (lease, call_id, hidden_row) = if case == "open approval" {
            let (requested, call_id, _) = fixture.stage_approval_wait().await;
            let approval = ("AiApprovalRecord", requested.approval_id().0);
            (requested.lease().clone(), call_id, approval)
        } else {
            let (lease, call_id, _) = fixture.stage_executing_tool("high_impact").await;
            (lease, call_id, ("AiRunStepRecord", call_id.0))
        };
        fixture.close_run_alone(lease.run_id().0, "failed").await;
        fixture
            .set(
                CALLS,
                call_id.0,
                &format!("state = '{call_state}', completed_at = {closed}"),
            )
            .await;
        let step = match case {
            "cancelled step" => format!("state = 'cancelled', finished_at = {closed}"),
            "open approval" => format!("state = '{call_state}', finished_at = {closed}"),
            _ => "state = 'running'".to_owned(),
        };
        fixture.set(STEPS, call_id.0, &step).await;

        let hidden = HiddenAttempts::default();
        hidden.0.hide(hidden_row.0, hidden_row.1);
        let guarded = hidden.guard(&fixture.database);
        let before = fixture.versions(call_id).await;
        assert_outcome(&prune(&fixture, &guarded, LATER, 1).await, 1, 0, &name);
        assert_eq!(fixture.versions(call_id).await, before, "{name}");

        assert_outcome(
            &prune(&fixture, &fixture.database, LATER, 1).await,
            0,
            1,
            &name,
        );
        fixture.assert_payload_purged(call_id, &name).await;
        assert_eq!(fixture.tool_call(call_id).await.state, call_state);
    }
}

/// One pass closes the open call of a run and expires the payload of another
/// call of the same run whose unused approval was still open. A live run of the
/// same session keeps its call and approval.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_purges_beside_open_and_live_calls() {
    let fixture = PurgeFixture::new().await;
    let closed = fixture.clock.now().unix_timestamp();
    let (requested, expired_call, _) = fixture.stage_approval_wait().await;
    let (other, open_call, _) = fixture.stage_executing_tool("high_impact").await;
    let (live, live_call, _) = fixture.stage_approval_wait().await;
    let session_id = requested.lease().session_id().0;
    let run_id = requested.lease().run_id().0;
    for table in [CALLS, STEPS] {
        fixture
            .set(table, open_call.0, &format!("run_id = '{run_id}'"))
            .await;
    }
    for (table, id) in [
        (RUNS, live.lease().run_id().0),
        (APPROVALS, live.approval_id().0),
    ] {
        fixture
            .set(table, id, &format!("session_id = '{session_id}'"))
            .await;
    }
    for id in [run_id, other.run_id().0] {
        fixture.close_run_alone(id, "completed").await;
    }
    fixture
        .set(
            CALLS,
            expired_call.0,
            &format!("state = 'recovery_required', completed_at = {closed}"),
        )
        .await;
    fixture
        .set(
            STEPS,
            expired_call.0,
            &format!("state = 'recovery_required', finished_at = {closed}"),
        )
        .await;
    let live_rows = fixture.versions(live_call).await;

    let report = prune(&fixture, &fixture.database, LATER, 1).await;
    assert_outcome(&report, 0, 1, "one pass");
    assert_eq!(report.expired_approval_payloads_purged, 1, "{report:?}");
    fixture
        .assert_payload_purged(expired_call, "closed call")
        .await;
    fixture
        .assert_unknown_outcome(open_call, "run_closed_recovery_required", "open call")
        .await;
    assert!(
        fixture
            .tool_call(open_call)
            .await
            .protected_arguments
            .is_some()
    );
    assert_eq!(fixture.versions(live_call).await, live_rows);
    assert_eq!(
        fixture.approval(live.approval_id().0).await.state,
        "pending"
    );
}

/// The configured limit decides how many calls retention handles, not the
/// smaller fixed bound of the code that closes a run.
#[cfg(feature = "sqlite")]
#[tokio::test]
async fn active_session_closes_an_open_call_beside_more_than_4096_calls() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;
    let (lease, call_id, _) = fixture.stage_executing_tool("high_impact").await;
    fixture.close_run_alone(lease.run_id().0, "completed").await;
    let open = fixture.tool_call(call_id).await;
    for index in 0..4_096 {
        fixture
            .closed_copy(&open, index, fixture.clock.now().unix_timestamp())
            .await;
    }
    let retention = |limit| {
        OrmAiSessionRetentionService::new(
            fixture.database.clone(),
            Arc::new(FixedClock::new(fixture.clock.now() + SOON)),
            AiSessionRetentionLimits::default()
                .with_tool_payload_limits(limit, limit)
                .unwrap(),
        )
    };
    let report = retention(4_096).prune_session_content(None).await.unwrap();
    assert_outcome(&report, 1, 0, "over the configured limit");
    assert_eq!(fixture.tool_call(call_id).await.state, "executing");

    let report = retention(5_000).prune_session_content(None).await.unwrap();
    assert_outcome(&report, 0, 0, "within the configured limit");
    fixture
        .assert_unknown_outcome(call_id, "run_closed_recovery_required", "many calls")
        .await;
}

#[cfg(feature = "sqlite")]
impl PurgeFixture {
    /// Another call of the same run, closed at `closed`.
    async fn closed_copy(&self, call: &AiToolCallRecord, index: i64, closed: i64) {
        let id = Uuid::new_v4();
        AiToolCallRecord::insert(
            &self.database,
            CreateAiToolCallRecordInput {
                id,
                run_id: call.run_id,
                provider_call_key: format!("many-calls:{id}"),
                provider_call_id: format!("provider-{id}"),
                provider_kind: call.provider_kind.clone(),
                provider_model: call.provider_model.clone(),
                provider_response_id: None,
                budget_reservation_id: call.budget_reservation_id,
                provider_turn_index: 1 + index,
                tool_call_index: 0,
                tool_id: call.tool_id.clone(),
                tool_fingerprint: call.tool_fingerprint.clone(),
                provider_tool_id: None,
                provider_tool_fingerprint: None,
                execution_provenance: None,
                protected_arguments: call.protected_arguments.clone(),
                argument_hash: call.argument_hash.clone(),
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
                lease_generation: call.lease_generation,
                state: "cancelled".to_owned(),
                completed_at: Some(closed),
            },
        )
        .await
        .unwrap();
    }
}
