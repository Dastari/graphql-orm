//! Backend-parity regression tests added for PR #1553 review findings 1–6.

#[cfg(not(feature = "_mssql"))]
use std::sync::Arc;

use agql_auth::Clock as _;
#[cfg(not(feature = "_mssql"))]
use agql_auth::FixedClock;
use graphql_orm::graphql::filters::StringFilter;
use graphql_orm::graphql::orm::TransactionMode;
use time::Duration;
use uuid::Uuid;

use super::tests_deleted_purge_parity::PurgeFixture;
use crate::hidden_rows_test_policy::HiddenRows;
use crate::orm_runs::AiRunCompletion;
use crate::persistence::*;
use crate::runtime::ai_schema_module_fingerprint;
#[cfg(not(feature = "_mssql"))]
use crate::{
    AiApprovalDecision, AiApprovalService as _, AiRunId, AiSessionId, AiSessionRetentionLimits,
    AiSessionRetentionService as _, DecideAiApprovalInput, OrmAiSessionRetentionService,
};
use crate::{
    AiError, AiRunCancellationService as _, AiRunState, CancelAiRunInput,
    OrmAiRestoreFactCollector, OrmAiRuntimeRecoveryService,
};

/// Finding 1: `reconcile_restore` must close all open runs and their open tool
/// calls even when one run has a missing step row, closing that call, auditing
/// the missing step, and continuing with healthy runs on all three backends.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_restore_closes_open_tool_calls_and_tolerates_missing_step() {
    let fixture = PurgeFixture::new().await;
    let (damaged_lease, damaged_call_id, _) = fixture.stage_executing_tool("high_impact").await;
    let (healthy_lease, healthy_call_id, _) = fixture.stage_executing_tool("high_impact").await;
    let damaged_run_id = damaged_lease.run_id().0;
    let healthy_run_id = healthy_lease.run_id().0;

    // Delete the step row for the damaged run so it cannot be found.
    crate::seeded_rows::execute(
        &fixture.database,
        &format!(
            "DELETE FROM graphql_orm_ai_run_steps WHERE id = '{}'",
            damaged_call_id.0
        ),
    )
    .await;

    let recovery =
        OrmAiRuntimeRecoveryService::new(fixture.database.clone(), fixture.clock.clone());
    let collector = OrmAiRestoreFactCollector::new(fixture.database.clone());
    let applied = recovery
        .reconcile_restore(
            &collector,
            ai_schema_module_fingerprint().expect("fingerprint"),
            None,
        )
        .await
        .expect("reconcile_restore must succeed even when one run's tool step is missing");
    assert_eq!(applied.closure().runs_recovery_required(), 2);

    for (run_id, call_id, has_step) in [
        (damaged_run_id, damaged_call_id.0, false),
        (healthy_run_id, healthy_call_id.0, true),
    ] {
        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "recovery_required", "run {run_id}");
        let call = AiToolCallRecord::find_by_id(&fixture.database, &call_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.state, "recovery_required", "call {call_id}");
        assert!(call.completed_at.is_some(), "call {call_id}");
        let step = AiRunStepRecord::find_by_id(&fixture.database, &call_id)
            .await
            .unwrap();
        if has_step {
            let step = step.expect("healthy step must still exist");
            assert_eq!(step.state, "recovery_required");
            assert!(step.finished_at.is_some());
        } else {
            assert!(step.is_none());
        }
    }

    let audits = AiAuditEventRecord::query(fixture.database.pool())
        .filter(AiAuditEventRecordWhereInput {
            action: Some(StringFilter {
                eq: Some("ai.runtime_recovery.restore_tool_step_missing".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(audits.len(), 1, "missing step must be audited once");
    assert_eq!(audits[0].resource_kind, "ai_run_step");
    assert_eq!(audits[0].resource_reference, damaged_call_id.0.to_string());
    assert_eq!(audits[0].outcome, "skipped");
    assert_eq!(audits[0].reason_code, "restore_tool_step_missing");
}

/// Finding 2: Every row hidden during owner cancellation (pending approval,
/// step, tool call, tool call + step, approved approval, checkpoint) must
/// remain blocked while still hidden under row filtering, and then purge
/// cleanly once visible again.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_owner_cancel_reappearing_rows_purge_on_deletion() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    for case in [
        "none",
        "pending_approval",
        "step",
        "tool_call",
        "tool_call_and_step",
        "approved_approval",
        "checkpoint",
    ] {
        let (requested, tool_call_id, _) = fixture.stage_approval_wait().await;
        let run_id = requested.lease().run_id().0;
        let session_id = requested.lease().session_id().0;
        let approval_id = requested.approval_id().0;
        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        let checkpoint_id = run.latest_checkpoint_id.expect("checkpoint exists");

        if case == "approved_approval" {
            let view = fixture
                .approval_service
                .approval(&fixture.principal, requested.approval_id())
                .await
                .unwrap()
                .unwrap();
            fixture
                .approval_service
                .decide_approval(
                    &fixture.principal,
                    DecideAiApprovalInput {
                        id: view.id,
                        decision: AiApprovalDecision::Approve,
                        expected_version: view.row_version,
                    },
                )
                .await
                .unwrap();
        }

        let hidden = HiddenRows::default();
        match case {
            "none" => {}
            "pending_approval" | "approved_approval" => {
                hidden.hide("AiApprovalRecord", approval_id);
            }
            "step" => {
                hidden.hide("AiRunStepRecord", tool_call_id.0);
            }
            "tool_call" => {
                hidden.hide("AiToolCallRecord", tool_call_id.0);
            }
            "tool_call_and_step" => {
                hidden.hide("AiToolCallRecord", tool_call_id.0);
                hidden.hide("AiRunStepRecord", tool_call_id.0);
            }
            "checkpoint" => {
                hidden.hide("AiRunCheckpointRecord", checkpoint_id);
            }
            _ => unreachable!(),
        }

        let filtered_db = hidden.guard(&fixture.database);
        let cancel_db = if case == "none" {
            fixture.database.clone()
        } else {
            filtered_db.clone()
        };
        fixture
            .cancellation_service(cancel_db)
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id,
                    run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .unwrap_or_else(|error| panic!("{case}: owner cancellation failed: {error:?}"));

        fixture.delete_session(session_id).await;

        // While the row is STILL hidden under a row policy (filtering_excluded == false),
        // retention must refuse to purge the session rather than trusting the missing row.
        if case != "none" {
            let filtered_retention = OrmAiSessionRetentionService::new(
                filtered_db.clone(),
                Arc::new(FixedClock::new(fixture.clock.now() + Duration::days(2))),
                AiSessionRetentionLimits::default(),
            );
            for _ in 0..3 {
                let _ = filtered_retention
                    .prune_session_content(None)
                    .await
                    .unwrap();
            }
            let still_deleting = AiSessionRecord::find_by_id(&fixture.database, &session_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                still_deleting.state, "deleting",
                "{case}: session must not purge while linked row is still hidden"
            );
        }

        // Unhide every row, then run ordinary retention (and purge_to_deleted).
        hidden.show_all();

        let retention = OrmAiSessionRetentionService::new(
            fixture.database.clone(),
            Arc::new(FixedClock::new(fixture.clock.now() + Duration::days(2))),
            AiSessionRetentionLimits::default(),
        );
        let mut purged = false;
        for _ in 0..10 {
            let mut cursor = None;
            loop {
                let report = retention.prune_session_content(cursor).await.unwrap();
                assert_eq!(
                    report.sessions_failed, 0,
                    "{case}: retention must not fail after rows reappear: {report:?}"
                );
                cursor = report.next_session_cursor;
                if cursor.is_none() {
                    break;
                }
            }
            let session = AiSessionRecord::find_by_id(&fixture.database, &session_id)
                .await
                .unwrap()
                .unwrap();
            if session.state == "deleted" && session.title.is_empty() {
                purged = true;
                break;
            }
        }
        assert!(
            purged,
            "{case}: deleted session must purge after hidden row becomes visible again"
        );
    }
}

/// Finding 3: Active worker `finish(Failed)` and `finish(RecoveryRequired)`
/// must still close the run and its open tool call when the step row is hidden
/// (auditing the missing step instead of returning `PersistenceFailed`).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_finish_closes_run_and_call_when_step_is_hidden() {
    let fixture = PurgeFixture::new().await;
    for (final_state, code) in [
        (AiRunState::Failed, "tool_execution_failed"),
        (
            AiRunState::RecoveryRequired,
            "consequential_recovery_required",
        ),
    ] {
        let (lease, call_id, _) = fixture.stage_executing_tool("high_impact").await;
        let run_id = lease.run_id().0;
        let hidden = HiddenRows::default();
        hidden.hide("AiRunStepRecord", call_id.0);
        let filtered_db = hidden.guard(&fixture.database);
        let filtered_runs = crate::OrmAiRunService::new(
            filtered_db,
            fixture.clock.clone(),
            crate::AiRunServiceLimits::new(Duration::hours(1), Duration::hours(1), 16, 2, 8)
                .unwrap(),
        );
        filtered_runs
            .finish(
                &lease,
                AiRunCompletion::new(final_state, code, Some(code.to_owned()), None).unwrap(),
            )
            .await
            .unwrap_or_else(|error| {
                panic!("finish({final_state:?}) with hidden step should succeed, got {error:?}")
            });

        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, final_state.as_str());
        let call = AiToolCallRecord::find_by_id(&fixture.database, &call_id.0)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(call.state, "recovery_required");
        assert!(call.completed_at.is_some());
    }

    let audits = AiAuditEventRecord::query(fixture.database.pool())
        .filter(AiAuditEventRecordWhereInput {
            action: Some(StringFilter {
                eq: Some("ai.run.finish.tool_step_missing".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .fetch_all()
        .await
        .unwrap();
    assert_eq!(
        audits.len(),
        2,
        "each finish with a missing step should write one audit event"
    );
}

/// Finding 4: Active-session raw-payload retention must not fail on every pass
/// after owner cancellation when the step row is proven gone, or when the step
/// row was hidden during cancellation and later reappears.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_raw_payload_retention_handles_missing_and_reappearing_step()
{
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    // Case A: step deleted for real before owner cancellation.
    let (lease_deleted, call_deleted, _) = fixture.stage_executing_tool("high_impact").await;
    crate::seeded_rows::execute(
        &fixture.database,
        &format!(
            "DELETE FROM graphql_orm_ai_run_steps WHERE id = '{}'",
            call_deleted.0
        ),
    )
    .await;
    fixture
        .cancellation_service(fixture.database.clone())
        .request_cancellation(
            &fixture.principal,
            CancelAiRunInput {
                session_id: lease_deleted.session_id().0,
                run_id: lease_deleted.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap();

    // Case B: step hidden during owner cancellation, then visible again.
    let (lease_reappear, call_reappear, _) = fixture.stage_executing_tool("high_impact").await;
    let hidden = HiddenRows::default();
    hidden.hide("AiRunStepRecord", call_reappear.0);
    let filtered_db = hidden.guard(&fixture.database);
    fixture
        .cancellation_service(filtered_db.clone())
        .request_cancellation(
            &fixture.principal,
            CancelAiRunInput {
                session_id: lease_reappear.session_id().0,
                run_id: lease_reappear.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap();

    // While step is still hidden under a row policy, active raw-payload retention
    // waits cleanly without failing or purging call_reappear.
    let future_clock = Arc::new(FixedClock::new(fixture.clock.now() + Duration::days(2)));
    let filtered_retention = OrmAiSessionRetentionService::new(
        filtered_db,
        future_clock.clone(),
        AiSessionRetentionLimits::default(),
    );
    let report_hidden = filtered_retention
        .prune_session_content(None)
        .await
        .unwrap();
    assert_eq!(
        report_hidden.raw_payload_purges_blocked, 2,
        "both active sessions must block raw-payload purge while filtering cannot be excluded: {report_hidden:?}"
    );
    let call_b_while_hidden = AiToolCallRecord::find_by_id(&fixture.database, &call_reappear.0)
        .await
        .unwrap()
        .unwrap();
    assert!(
        call_b_while_hidden.payload_purged_at.is_none(),
        "raw payload must wait while step is hidden under row policy"
    );

    // Unhide the step and run unfiltered retention: both active sessions purge
    // their expired raw payloads with zero failures.
    hidden.show_all();
    let retention = OrmAiSessionRetentionService::new(
        fixture.database.clone(),
        future_clock,
        AiSessionRetentionLimits::default(),
    );
    let mut cursor = None;
    loop {
        let report = retention.prune_session_content(cursor).await.unwrap();
        assert_eq!(report.sessions_failed, 0, "{report:?}");
        cursor = report.next_session_cursor;
        if cursor.is_none() {
            break;
        }
    }

    for (label, call_id) in [
        ("deleted_step", call_deleted.0),
        ("reappeared_step", call_reappear.0),
    ] {
        let call = AiToolCallRecord::find_by_id(&fixture.database, &call_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            call.payload_purged_at.is_some(),
            "{label}: expired raw tool payload should be purged on active session"
        );
        assert!(call.protected_arguments.is_none(), "{label}");
    }
    let step_b = AiRunStepRecord::find_by_id(&fixture.database, &call_reappear.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(step_b.state, "cancelled");
    assert!(step_b.finished_at.is_some());
}

/// Finding 5: `run_consequential_tool_dispatch_possible` must treat a hidden
/// or missing tool call (whether its application_tool step is visible or both
/// were hidden during owner cancellation) as possible, never as safe to retry.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_retry_evidence_treats_hidden_or_missing_call_as_possible() {
    let fixture = PurgeFixture::new().await;

    // Case A: high-impact executing call hidden while step is visible during cancel.
    let (lease_a, call_a, _) = fixture.stage_executing_tool("high_impact").await;
    let hidden_a = HiddenRows::default();
    hidden_a.hide("AiToolCallRecord", call_a.0);
    let filtered_a = hidden_a.guard(&fixture.database);
    fixture
        .cancellation_service(filtered_a.clone())
        .request_cancellation(
            &fixture.principal,
            CancelAiRunInput {
                session_id: lease_a.session_id().0,
                run_id: lease_a.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap();
    let run_a_id = lease_a.run_id().0;
    let possible_a = filtered_a
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                crate::orm_runs::run_consequential_tool_dispatch_possible(tx, run_a_id).await
            })
        })
        .await
        .unwrap();
    assert!(
        possible_a,
        "hidden executing tool call with visible application_tool step must report dispatch possible"
    );

    // Case B: both tool call and step hidden during owner cancellation of a wait.
    let (wait_b, call_b, _) = fixture.stage_approval_wait().await;
    let hidden_b = HiddenRows::default();
    hidden_b.hide("AiToolCallRecord", call_b.0);
    hidden_b.hide("AiRunStepRecord", call_b.0);
    let filtered_b = hidden_b.guard(&fixture.database);
    fixture
        .cancellation_service(filtered_b.clone())
        .request_cancellation(
            &fixture.principal,
            CancelAiRunInput {
                session_id: wait_b.lease().session_id().0,
                run_id: wait_b.lease().run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap();
    let run_b_id = wait_b.lease().run_id().0;
    let possible_b = filtered_b
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                crate::orm_runs::run_consequential_tool_dispatch_possible(tx, run_b_id).await
            })
        })
        .await
        .unwrap();
    assert!(
        possible_b,
        "owner_cancelled_tool_call_missing audit must report dispatch possible even when step is also hidden"
    );

    // Control: visible read-only tool call returns false.
    let (lease_ro, _, _) = fixture.stage_executing_tool("read_only").await;
    let run_ro_id = lease_ro.run_id().0;
    let possible_ro = fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                crate::orm_runs::run_consequential_tool_dispatch_possible(tx, run_ro_id).await
            })
        })
        .await
        .unwrap();
    assert!(
        !possible_ro,
        "visible read_only tool call must not report consequential dispatch possible"
    );
}

/// Finding 6: Both `quarantine_unclaimable_run` (`claim_next`) and
/// `lease_recovery_state_invalid` (`recover_expired_leases`) must close open
/// tool calls and steps to `recovery_required`.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_claim_quarantine_and_invalid_lease_recovery_close_open_tool_calls() {
    let fixture = PurgeFixture::new().await;

    // 1. Claim quarantine: queued run with malformed principal_reference and an
    //    open tool call + step.
    let (q_lease, q_call_id, _) = fixture.stage_executing_tool("high_impact").await;
    let q_run_id = q_lease.run_id().0;
    AiRunRecord::update_by_id(
        &fixture.database,
        &q_run_id,
        UpdateAiRunRecordInput {
            state: Some("queued".to_owned()),
            attempt_id: Some(None),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            next_attempt_at: Some(Some(fixture.clock.now().unix_timestamp() - 10)),
            principal_reference: Some(serde_json::json!({"corrupted": true})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(
        fixture
            .run_service
            .claim_next("quarantine-worker")
            .await
            .unwrap()
            .is_none()
    );
    let q_run = AiRunRecord::find_by_id(&fixture.database, &q_run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(q_run.state, "recovery_required");
    assert_eq!(q_run.error_code.as_deref(), Some("claim_state_invalid"));
    let q_call = AiToolCallRecord::find_by_id(&fixture.database, &q_call_id.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(q_call.state, "recovery_required");
    assert!(q_call.completed_at.is_some());
    let q_step = AiRunStepRecord::find_by_id(&fixture.database, &q_call_id.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(q_step.state, "recovery_required");
    assert!(q_step.finished_at.is_some());

    // 2. Lease recovery with invalid lease state (`lease_recovery_state_invalid`):
    //    expired running run with missing lease_owner and an open tool call + step.
    let (l_lease, l_call_id, _) = fixture.stage_executing_tool("high_impact").await;
    let l_run_id = l_lease.run_id().0;
    AiRunRecord::update_by_id(
        &fixture.database,
        &l_run_id,
        UpdateAiRunRecordInput {
            lease_owner: Some(None),
            lease_expires_at: Some(Some(fixture.clock.now().unix_timestamp() - 120)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let rec = fixture.run_service.recover_expired_leases().await.unwrap();
    assert_eq!(rec.quarantined, 1, "{rec:?}");
    let l_run = AiRunRecord::find_by_id(&fixture.database, &l_run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l_run.state, "recovery_required");
    assert_eq!(
        l_run.error_code.as_deref(),
        Some("lease_recovery_state_invalid")
    );
    let l_call = AiToolCallRecord::find_by_id(&fixture.database, &l_call_id.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l_call.state, "recovery_required");
    assert!(l_call.completed_at.is_some());
    let l_step = AiRunStepRecord::find_by_id(&fixture.database, &l_call_id.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(l_step.state, "recovery_required");
    assert!(l_step.finished_at.is_some());
}

/// Finding 6 (retention trusting missing rows): while a terminal approval or
/// tool call of a deleting session is hidden under a row policy, retention must
/// wait without purging its counterpart; once unhidden, retention purges the
/// session cleanly instead of failing permanently.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_retention_waits_when_approval_or_call_hidden_then_purges() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    for target_entity in ["AiApprovalRecord", "AiToolCallRecord"] {
        let (wait, call_id, _) = fixture.stage_approval_wait().await;
        let session_id = wait.lease().session_id().0;
        let run_id = wait.lease().run_id().0;
        let approval_id = wait.approval_id().0;
        fixture
            .cancellation_service(fixture.database.clone())
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id,
                    run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .unwrap();
        fixture.delete_session(session_id).await;

        let hidden = HiddenRows::default();
        let hidden_id = if target_entity == "AiApprovalRecord" {
            approval_id
        } else {
            call_id.0
        };
        hidden.hide(target_entity, hidden_id);
        let filtered_db = hidden.guard(&fixture.database);
        let future_clock = Arc::new(FixedClock::new(fixture.clock.now() + Duration::days(2)));
        let filtered_retention = OrmAiSessionRetentionService::new(
            filtered_db,
            future_clock.clone(),
            AiSessionRetentionLimits::default(),
        );
        for _ in 0..3 {
            let report = filtered_retention
                .prune_session_content(None)
                .await
                .unwrap();
            assert_eq!(report.sessions_failed, 0, "{target_entity}: {report:?}");
        }
        // Neither call nor approval may have been half-purged while the counterpart was hidden.
        let call = AiToolCallRecord::find_by_id(&fixture.database, &call_id.0)
            .await
            .unwrap()
            .unwrap();
        let approval = AiApprovalRecord::find_by_id(&fixture.database, &approval_id)
            .await
            .unwrap()
            .unwrap();
        assert!(
            call.payload_purged_at.is_none(),
            "{target_entity}: tool call payload must not purge while counterpart is hidden"
        );
        assert!(
            approval.payload_purged_at.is_none(),
            "{target_entity}: approval payload must not purge while counterpart is hidden"
        );

        // Once unhidden, ordinary retention purges the session cleanly to deleted.
        hidden.show_all();
        assert!(
            fixture.purge_to_deleted(session_id).await,
            "{target_entity}: session must purge cleanly after hidden row becomes visible"
        );
    }
}

/// Finding 6 (`run_owner_matches_session` isolation & unreadable-reference
/// approval subject mismatch):
/// 1. A deleting session whose ONLY mismatch is `run.principal_reference` (no
///    inbox events or approvals) must still be refused by retention for both a
///    subject mismatch and a tenant mismatch.
/// 2. A deleting session with an unreadable `run.principal_reference` whose
///    approval `principal_subject` disagrees with `session.owner_subject` must
///    be refused by `reconcile_waits`.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_run_owner_mismatch_alone_and_unreadable_ref_approval_subject_mismatch_refuse()
 {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    // 1. Deleting session with ONLY a closed run (no approvals, no inbox events)
    //    whose readable run.principal_reference disagrees on subject OR tenant.
    for mismatch_kind in ["subject", "tenant"] {
        let session_id = AiSessionId::new().0;
        let run_id = AiRunId::new().0;
        let now_unix = fixture.clock.now().unix_timestamp();
        AiSessionRecord::insert(
            &fixture.database,
            CreateAiSessionRecordInput {
                execution_selection: None,
                id: session_id,
                owner_principal_kind: "user".to_owned(),
                owner_subject: fixture.principal.subject().to_owned(),
                tenant_id: Some("tenant-purge".to_owned()),
                scope_kind: fixture.scope.kind.clone(),
                scope_id: fixture.scope.id.clone(),
                title: "Run-only mismatch secret".to_owned(),
                title_revision: 0,
                title_source: "default".to_owned(),
                state: "deleting".to_owned(),
                stream_head: 0,
                message_head: 0,
                last_activity_at: now_unix,
                archived_at: None,
                deleted_at: Some(now_unix - 120),
            },
        )
        .await
        .unwrap();
        let mut wrong_ref = fixture.principal.reference().clone();
        if mismatch_kind == "subject" {
            wrong_ref.subject = "other-user".to_owned();
        } else {
            wrong_ref.tenant_id = Some("other-tenant".to_owned());
        }
        AiRunRecord::insert(
            &fixture.database,
            CreateAiRunRecordInput {
                recovery_epoch_id: None,
                execution_selection: None,
                id: run_id,
                session_id,
                input_message_id: Uuid::new_v4(),
                principal_reference: serde_json::to_value(&wrong_ref).unwrap(),
                state: "failed".to_owned(),
                attempt_id: None,
                lease_owner: None,
                lease_generation: 1,
                lease_expires_at: None,
                lease_heartbeat_at: None,
                retry_count: 0,
                next_attempt_at: None,
                error_code: Some("failed".to_owned()),
                latest_checkpoint_id: None,
                cancellation_request_id: None,
                cancellation_requested_at: None,
                recovery_examined_at: 0,
            },
        )
        .await
        .unwrap();

        let retention = OrmAiSessionRetentionService::new(
            fixture.database.clone(),
            Arc::new(FixedClock::new(fixture.clock.now() + Duration::minutes(5))),
            AiSessionRetentionLimits::default(),
        );
        let report = retention.prune_session_content(None).await.unwrap();
        assert!(
            report.sessions_failed >= 1,
            "{mismatch_kind}: retention must fail closed on run-only owner/tenant mismatch: {report:?}"
        );
        let after = AiSessionRecord::find_by_id(&fixture.database, &session_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            after.state, "deleting",
            "{mismatch_kind}: mismatched session must not be finalized"
        );
        // Clean up this session so subsequent iterations see a clean page.
        AiRunRecord::update_by_id(
            &fixture.database,
            &run_id,
            UpdateAiRunRecordInput {
                principal_reference: Some(
                    serde_json::to_value(fixture.principal.reference()).unwrap(),
                ),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        assert!(fixture.purge_to_deleted(session_id).await);
    }

    // 2. Deleting session with unreadable run.principal_reference AND an approval
    //    whose principal_subject disagrees with session.owner_subject.
    let (wait, _, _) = fixture.stage_approval_wait().await;
    let session_id = wait.lease().session_id().0;
    let run_id = wait.lease().run_id().0;
    let approval_id = wait.approval_id().0;
    fixture.delete_session(session_id).await;
    AiRunRecord::update_by_id(
        &fixture.database,
        &run_id,
        UpdateAiRunRecordInput {
            principal_reference: Some(serde_json::json!({"corrupted": true})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiApprovalRecord::update_by_id(
        &fixture.database,
        &approval_id,
        UpdateAiApprovalRecordInput {
            principal_subject: Some("different-approval-owner".to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap();

    let report = fixture
        .reconciler(16)
        .reconcile_waits("unreadable-ref-mismatch-worker")
        .await
        .unwrap();
    assert_eq!(
        report.skipped, 1,
        "approval subject mismatch with unreadable run ref must be skipped: {report:?}"
    );
    assert_eq!(report.cancelled_expired, 0, "{report:?}");
    let run_after = AiRunRecord::find_by_id(&fixture.database, &run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run_after.state, "waiting_approval");
}

/// Finding 6 (assistant output guard when latest checkpoint is missing):
/// `request_cancellation` must refuse with `Conflict` when `latest_checkpoint`
/// is missing/hidden and the run has already persisted an assistant message.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_owner_cancel_refuses_when_checkpoint_missing_and_assistant_output_exists()
{
    let fixture = PurgeFixture::new().await;
    let (lease, _, _) = fixture.stage_executing_tool("high_impact").await;
    let session_id = lease.session_id().0;
    let run_id = lease.run_id().0;
    let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
        .await
        .unwrap()
        .unwrap();
    let checkpoint_id = run.latest_checkpoint_id.expect("checkpoint exists");

    // Persist an assistant message for this run, then delete the latest checkpoint.
    AiMessageRecord::insert(
        &fixture.database,
        CreateAiMessageRecordInput {
            id: Uuid::new_v4(),
            session_id,
            sequence: 1,
            message_role: "assistant".to_owned(),
            author_principal_kind: None,
            author_subject: None,
            client_message_id: None,
            content_hash: Some("assistant-digest-v1".to_owned()),
            run_id: Some(run_id),
            provider_kind: Some("local_harness".to_owned()),
            provider_model: Some("purge-test".to_owned()),
            protected_preview: None,
            block_count: 1,
            completion_state: "completed".to_owned(),
            finalized_at: Some(fixture.clock.now().unix_timestamp()),
            content_purged_at: None,
        },
    )
    .await
    .unwrap();
    let hidden = HiddenRows::default();
    hidden.hide("AiRunCheckpointRecord", checkpoint_id);
    let filtered_db = hidden.guard(&fixture.database);

    let err = fixture
        .cancellation_service(filtered_db)
        .request_cancellation(
            &fixture.principal,
            CancelAiRunInput {
                session_id,
                run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect_err("cancellation must refuse when assistant output already exists");
    assert!(
        matches!(err, AiError::Conflict),
        "expected Conflict, got {err:?}"
    );
    let run_after = AiRunRecord::find_by_id(&fixture.database, &run_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(run_after.state, "running");
}
