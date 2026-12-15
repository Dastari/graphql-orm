//! Backend-parity regression tests added for PR #1553 review findings 1–6.

#[cfg(not(feature = "_mssql"))]
use std::sync::Arc;

use agql_auth::Clock as _;
#[cfg(not(feature = "_mssql"))]
use agql_auth::FixedClock;
use graphql_orm::graphql::filters::StringFilter;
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
    AiError, AiRunCancellationService as _, AiRunDispositionService as _, AiRunState,
    CancelAiRunInput, OrmAiRestoreFactCollector, OrmAiRuntimeRecoveryService, RetryAiRunInput,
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
    let audits = AiAuditEventRecord::query(fixture.database.pool())
        .filter(AiAuditEventRecordWhereInput {
            action: Some(StringFilter {
                eq: Some("ai.session_retention.leftover_row_closed".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .fetch_all()
        .await
        .unwrap();
    assert!(
        audits.iter().any(|audit| {
            audit.resource_kind == "ai_run_step"
                && audit.resource_reference == call_reappear.0.to_string()
                && audit.reason_code == "expired_raw_leftover_step_closed"
        }),
        "expected expired_raw_leftover_step_closed audit, got {audits:?}"
    );
}

/// Major 1, Major 2, and Finding 7 (fault 5):
/// - Owner cancellation with a hidden executing tool call (or hidden call +
///   step) records `owner_cancelled_effect_uncertain` on the run so retry is
///   refused on all three backends without querying the audit table.
/// - Audits and uncertain runs from other runs/tenants (including > 4,096
///   `ai.run.cancel.linked_row_missing` audits on SQLite) never block a clean
///   run's retry.
/// - Step evidence in `dispatch.rs` refuses retry when a call was deleted from
///   an `owner_cancelled` run while its `application_tool` step remains.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_retry_evidence_treats_hidden_or_missing_call_as_possible() {
    let fixture = PurgeFixture::new().await;

    // 1. Real retry_run for high-impact tool in state `executing` on a `running`
    //    run across all three visibility combinations (all three backends):
    //    nothing hidden, call hidden, call + step both hidden.
    for mode in ["nothing", "call", "call_and_step"] {
        let (lease, call_id, _) = fixture.stage_executing_tool("high_impact").await;
        let session_id = lease.session_id().0;
        let run_id = lease.run_id().0;
        fixture.ensure_user_message(session_id, run_id).await;

        let hidden = HiddenRows::default();
        if mode == "call" || mode == "call_and_step" {
            hidden.hide("AiToolCallRecord", call_id.0);
        }
        if mode == "call_and_step" {
            hidden.hide("AiRunStepRecord", call_id.0);
        }
        let db_for_cancel = if mode == "nothing" {
            fixture.database.clone()
        } else {
            hidden.guard(&fixture.database)
        };
        fixture
            .cancellation_service(db_for_cancel.clone())
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id,
                    run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .unwrap_or_else(|err| panic!("{mode}: cancel failed: {err:?}"));

        // Retry under the same filtered DB must refuse as uncertain.
        let retry_filtered = fixture
            .disposition_service(db_for_cancel)
            .retry_run(
                &fixture.principal,
                RetryAiRunInput {
                    session_id,
                    run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await;
        assert!(
            matches!(
                retry_filtered,
                Err(AiError::RetryRefused(
                    crate::AiRetryRefusalReason::Uncertain
                ))
            ),
            "{mode}: retry under filtered DB must be refused as uncertain, got {retry_filtered:?}"
        );

        // Even if the hidden call + step are later deleted or the row policy is
        // removed before retry, `owner_cancelled_effect_uncertain` on the run
        // keeps retry refused.
        if mode == "call_and_step" {
            let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                run.error_code.as_deref(),
                Some("owner_cancelled_effect_uncertain"),
                "hidden call + step during running cancel must mark error_code uncertain"
            );
            crate::seeded_rows::execute(
                &fixture.database,
                &format!(
                    "DELETE FROM graphql_orm_ai_tool_calls WHERE id = '{}'",
                    call_id.0
                ),
            )
            .await;
            crate::seeded_rows::execute(
                &fixture.database,
                &format!(
                    "DELETE FROM graphql_orm_ai_run_steps WHERE id = '{}'",
                    call_id.0
                ),
            )
            .await;
            let retry_after_unhide = fixture
                .disposition_service(fixture.database.clone())
                .retry_run(
                    &fixture.principal,
                    RetryAiRunInput {
                        session_id,
                        run_id,
                        client_request_id: Uuid::new_v4(),
                    },
                )
                .await;
            assert!(
                matches!(
                    retry_after_unhide,
                    Err(AiError::RetryRefused(
                        crate::AiRetryRefusalReason::Uncertain
                    ))
                ),
                "retry must stay refused even on an unfiltered handle after call+step hidden cancel, got {retry_after_unhide:?}"
            );
        }
    }

    // 1b. Legacy plain `owner_cancelled` run (cancelled by an older version
    //     that did not stamp `owner_cancelled_effect_uncertain`) whose call and
    //     step are still hidden during retry: `!filtering_excluded` alone must
    //     refuse retry fail-closed on all three backends.
    {
        let (legacy_lease, legacy_call_id, _) = fixture.stage_executing_tool("high_impact").await;
        let legacy_session_id = legacy_lease.session_id().0;
        let legacy_run_id = legacy_lease.run_id().0;
        fixture
            .ensure_user_message(legacy_session_id, legacy_run_id)
            .await;
        AiRunRecord::update_by_id(
            &fixture.database,
            &legacy_run_id,
            UpdateAiRunRecordInput {
                state: Some("cancelled".to_owned()),
                lease_owner: Some(None),
                lease_expires_at: Some(None),
                lease_heartbeat_at: Some(None),
                error_code: Some(Some("owner_cancelled".to_owned())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let legacy_hidden = HiddenRows::default();
        legacy_hidden.hide("AiToolCallRecord", legacy_call_id.0);
        legacy_hidden.hide("AiRunStepRecord", legacy_call_id.0);
        let legacy_retry = fixture
            .disposition_service(legacy_hidden.guard(&fixture.database))
            .retry_run(
                &fixture.principal,
                RetryAiRunInput {
                    session_id: legacy_session_id,
                    run_id: legacy_run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await;
        assert!(
            matches!(
                legacy_retry,
                Err(AiError::RetryRefused(
                    crate::AiRetryRefusalReason::Uncertain
                ))
            ),
            "legacy plain owner_cancelled run with hidden call+step must refuse retry when filtering is not excluded, got {legacy_retry:?}"
        );
    }

    // 2. Major 1: audits and uncertain cancelled runs from other runs and
    //    other tenants must NOT affect a clean run's retry (no global 4,097-row
    //    audit cliff and scoped strictly to the target run).
    let other_tenant_session_id = Uuid::new_v4();
    let other_tenant_run_id = Uuid::new_v4();
    AiSessionRecord::insert(
        &fixture.database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id: other_tenant_session_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: "other-tenant-user".to_owned(),
            tenant_id: Some("tenant-other".to_owned()),
            scope_kind: "tenant".to_owned(),
            scope_id: "tenant-other".to_owned(),
            title: "Other tenant session".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 0,
            last_activity_at: fixture.clock.now().unix_timestamp(),
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .unwrap();
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: other_tenant_run_id,
            session_id: other_tenant_session_id,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::json!({"corrupted": true}),
            state: "cancelled".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 1,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: None,
            error_code: Some("owner_cancelled_effect_uncertain".to_owned()),
            latest_checkpoint_id: None,
            cancellation_request_id: Some(Uuid::new_v4()),
            cancellation_requested_at: Some(fixture.clock.now().unix_timestamp()),
            recovery_examined_at: 0,
        },
    )
    .await
    .unwrap();
    #[cfg(feature = "sqlite")]
    {
        // Insert 4,105 unrelated `ai.run.cancel.linked_row_missing` audits
        // across other runs/tenants to prove the old 4,097-row audit cliff is
        // completely gone.
        let now = fixture.clock.now().unix_timestamp();
        let mut sql = String::from(
            "INSERT INTO graphql_orm_ai_audit_events (id, actor_principal_kind, actor_subject, action, resource_kind, resource_reference, outcome, reason_code, correlation_id, causation_id, policy_version, created_at) VALUES ",
        );
        for i in 0..4_105usize {
            if i > 0 {
                sql.push(',');
            }
            let id = Uuid::new_v4();
            let ref_id = Uuid::new_v4();
            let corr = Uuid::new_v4();
            sql.push_str(&format!(
                "('{id}','user','other-tenant-user','ai.run.cancel.linked_row_missing','ai_tool_call','{ref_id}','skipped','owner_cancelled_tool_call_missing','{corr}','{other_tenant_run_id}',NULL,{now})"
            ));
        }
        crate::seeded_rows::execute(&fixture.database, &sql).await;
    }

    // A clean unstarted queued run cancelled by the owner must STILL admit
    // retry on all three backends (including SQL Server) despite uncertain
    // runs and > 4,096 audits from other runs/tenants.
    let clean_session_id = Uuid::new_v4();
    let clean_run_id = Uuid::new_v4();
    let clean_msg_id = Uuid::new_v4();
    AiSessionRecord::insert(
        &fixture.database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id: clean_session_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: fixture.principal.subject().to_owned(),
            tenant_id: fixture.scope.tenant_id.clone(),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            title: "Clean retry session".to_owned(),
            title_revision: 0,
            title_source: "default".to_owned(),
            state: "active".to_owned(),
            stream_head: 0,
            message_head: 0,
            last_activity_at: fixture.clock.now().unix_timestamp(),
            archived_at: None,
            deleted_at: None,
        },
    )
    .await
    .unwrap();
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: clean_run_id,
            session_id: clean_session_id,
            input_message_id: clean_msg_id,
            principal_reference: serde_json::to_value(fixture.principal.reference()).unwrap(),
            state: "queued".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: Some(fixture.clock.now().unix_timestamp()),
            error_code: None,
            latest_checkpoint_id: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .unwrap();
    fixture
        .ensure_user_message(clean_session_id, clean_run_id)
        .await;
    fixture
        .cancellation_service(fixture.database.clone())
        .request_cancellation(
            &fixture.principal,
            CancelAiRunInput {
                session_id: clean_session_id,
                run_id: clean_run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap();
    let retried_clean = fixture
        .disposition_service(fixture.database.clone())
        .retry_run(
            &fixture.principal,
            RetryAiRunInput {
                session_id: clean_session_id,
                run_id: clean_run_id,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .expect("clean queued run must admit retry despite other runs/tenants and >4096 audits");
    assert!(retried_clean.retry_run_id.is_some());

    // 3. On SQLite & PostgreSQL (where filtering is excluded on an unfiltered
    //    handle):
    //    (a) a started run with only a visible read-only call admits retry;
    //    (b) Fault 5: a cancelled run whose error_code is `owner_cancelled`
    //        (e.g. from an earlier version) and whose tool call row is absent
    //        while its `application_tool` step remains MUST still refuse retry!
    #[cfg(not(feature = "_mssql"))]
    {
        let (lease_ro, _, _) = fixture.stage_executing_tool("read_only").await;
        let ro_session_id = lease_ro.session_id().0;
        let ro_run_id = lease_ro.run_id().0;
        fixture.ensure_user_message(ro_session_id, ro_run_id).await;
        fixture
            .cancellation_service(fixture.database.clone())
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id: ro_session_id,
                    run_id: ro_run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .unwrap();
        let ro_run = AiRunRecord::find_by_id(&fixture.database, &ro_run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(ro_run.error_code.as_deref(), Some("owner_cancelled"));
        let retried_ro = fixture
            .disposition_service(fixture.database.clone())
            .retry_run(
                &fixture.principal,
                RetryAiRunInput {
                    session_id: ro_session_id,
                    run_id: ro_run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .expect("clean read_only run with filtering excluded must admit retry");
        assert!(retried_ro.retry_run_id.is_some());

        // Fault 5: step evidence alone refuses retry when call is missing and
        // run.error_code is plain `owner_cancelled` (no audit, no uncertain code).
        let (lease_step_only, call_step_only, _) = fixture.stage_executing_tool("read_only").await;
        let so_session_id = lease_step_only.session_id().0;
        let so_run_id = lease_step_only.run_id().0;
        fixture.ensure_user_message(so_session_id, so_run_id).await;
        fixture
            .cancellation_service(fixture.database.clone())
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id: so_session_id,
                    run_id: so_run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .unwrap();
        // Now delete the call row directly so only the `application_tool` step
        // remains on an `owner_cancelled` run, and drop the run's own evidence,
        // as a run of an earlier version has none, so the rows decide.
        crate::seeded_rows::execute(
            &fixture.database,
            &format!(
                "UPDATE graphql_orm_ai_runs SET effect_free_generation = NULL WHERE id = '{so_run_id}'"
            ),
        )
        .await;
        crate::seeded_rows::execute(
            &fixture.database,
            &format!(
                "DELETE FROM graphql_orm_ai_tool_calls WHERE id = '{}'",
                call_step_only.0
            ),
        )
        .await;
        let retry_missing_call = fixture
            .disposition_service(fixture.database.clone())
            .retry_run(
                &fixture.principal,
                RetryAiRunInput {
                    session_id: so_session_id,
                    run_id: so_run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await;
        assert!(
            matches!(
                retry_missing_call,
                Err(AiError::RetryRefused(
                    crate::AiRetryRefusalReason::Uncertain
                ))
            ),
            "missing tool call with visible application_tool step must refuse retry even with error_code=owner_cancelled, got {retry_missing_call:?}"
        );
    }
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
                effect_free_generation: None,
                assistant_output_generation: None,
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

/// Finding 5 + Finding 7 (fault 6):
/// - An orphaned pending approval whose call and step are permanently gone must
///   still expire and let the deleted session purge even when the session also
///   has an earlier `completed` run.
/// - While row filtering cannot be excluded and the tool call is hidden,
///   retention must NOT expire the approval.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_orphaned_approval_purges_even_with_earlier_completed_run() {
    let fixture = PurgeFixture::new().await;

    // Case A (Finding 5): earlier completed run + second run whose call & step
    // are deleted leaving a pending approval -> owner cancels and deletes ->
    // retention expires orphaned approval, audits it, and purges to `deleted`.
    let (wait, call_id, _) = fixture.stage_approval_wait().await;
    let session_id = wait.lease().session_id().0;
    let run_id = wait.lease().run_id().0;
    let approval_id = wait.approval_id().0;
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: Uuid::new_v4(),
            session_id,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::to_value(fixture.principal.reference()).unwrap(),
            state: "completed".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 1,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: None,
            error_code: None,
            latest_checkpoint_id: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .unwrap();
    crate::seeded_rows::execute(
        &fixture.database,
        &format!(
            "DELETE FROM graphql_orm_ai_tool_calls WHERE id = '{}'",
            call_id.0
        ),
    )
    .await;
    crate::seeded_rows::execute(
        &fixture.database,
        &format!(
            "DELETE FROM graphql_orm_ai_run_steps WHERE id = '{}'",
            call_id.0
        ),
    )
    .await;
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
    let approval_before = AiApprovalRecord::find_by_id(&fixture.database, &approval_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(approval_before.state, "pending");
    fixture.ensure_retention_policy().await;
    fixture.delete_session(session_id).await;
    assert!(
        fixture.purge_to_deleted(session_id).await,
        "orphaned approval with an earlier completed run must expire and purge"
    );
    let approval_after = AiApprovalRecord::find_by_id(&fixture.database, &approval_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(approval_after.state, "expired");
    let audits = AiAuditEventRecord::query(fixture.database.pool())
        .filter(AiAuditEventRecordWhereInput {
            action: Some(StringFilter {
                eq: Some("ai.session_retention.leftover_row_closed".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .fetch_all()
        .await
        .unwrap();
    assert!(
        audits.iter().any(|audit| {
            audit.resource_kind == "ai_approval"
                && audit.resource_reference == approval_id.to_string()
                && audit.reason_code == "deleting_session_leftover_approval_expired"
        }),
        "expected leftover approval audit, got {audits:?}"
    );

    // Case B (Fault 6 negative guard): while tool call is HIDDEN (`!filtering_excluded`),
    // retention must NOT expire the pending approval.
    let (wait_b, call_b, _) = fixture.stage_approval_wait().await;
    let session_b = wait_b.lease().session_id().0;
    let run_b = wait_b.lease().run_id().0;
    let approval_b = wait_b.approval_id().0;
    let hidden_b = HiddenRows::default();
    hidden_b.hide("AiToolCallRecord", call_b.0);
    hidden_b.hide("AiRunStepRecord", call_b.0);
    let filtered_b = hidden_b.guard(&fixture.database);
    fixture
        .cancellation_service(filtered_b.clone())
        .request_cancellation(
            &fixture.principal,
            CancelAiRunInput {
                session_id: session_b,
                run_id: run_b,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap();
    fixture.delete_session(session_b).await;
    let retention_b = OrmAiSessionRetentionService::new(
        filtered_b,
        Arc::new(FixedClock::new(fixture.clock.now() + Duration::minutes(5))),
        AiSessionRetentionLimits::default(),
    );
    let report_b = retention_b.prune_session_content(None).await.unwrap();
    assert_eq!(report_b.sessions_failed, 0);
    let approval_b_after = AiApprovalRecord::find_by_id(&fixture.database, &approval_b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        approval_b_after.state, "pending",
        "retention must NOT expire an approval whose call is hidden"
    );
    let session_b_after = AiSessionRecord::find_by_id(&fixture.database, &session_b)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(session_b_after.state, "deleting");
}

/// Finding 6 (#1530): owner cancellation and deleting-session retention must
/// handle a prepared native approval (`approval_prepared`) when its step,
/// tool call, or `AiNativeApprovalCandidateRecord` is hidden during cancel.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_prepared_native_approval_hidden_rows_cancel_and_purge() {
    let fixture = PurgeFixture::new().await;
    #[cfg(not(feature = "_mssql"))]
    fixture.ensure_retention_policy().await;

    for target in ["step", "call", "candidate"] {
        let (lease, call_id, _) = fixture.stage_prepared_native_approval().await;
        let session_id = lease.session_id().0;
        let run_id = lease.run_id().0;

        let hidden = HiddenRows::default();
        match target {
            "step" => hidden.hide("AiRunStepRecord", call_id.0),
            "call" => hidden.hide("AiToolCallRecord", call_id.0),
            "candidate" => hidden.hide("AiNativeApprovalCandidateRecord", call_id.0),
            _ => unreachable!(),
        }
        let filtered_db = hidden.guard(&fixture.database);
        fixture
            .cancellation_service(filtered_db.clone())
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id,
                    run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .unwrap_or_else(|err| {
                panic!("prepared native approval cancel with hidden {target} failed: {err:?}")
            });

        let run = AiRunRecord::find_by_id(&fixture.database, &run_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(run.state, "cancelled", "{target}");
        let call = AiToolCallRecord::find_by_id(&fixture.database, &call_id.0)
            .await
            .unwrap()
            .unwrap();
        let step = AiRunStepRecord::find_by_id(&fixture.database, &call_id.0)
            .await
            .unwrap()
            .unwrap();
        let candidate = AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &call_id.0)
            .await
            .unwrap()
            .unwrap();
        if target != "call" {
            assert_eq!(call.state, "cancelled", "{target}");
        }
        if target != "step" {
            assert_eq!(step.state, "cancelled", "{target}");
            let expected_step_error = if target == "candidate" {
                "native_approval_candidate_missing"
            } else {
                "native_approval_abandoned"
            };
            assert_eq!(
                step.error_code.as_deref(),
                Some(expected_step_error),
                "{target}: step error_code must be recorded"
            );
        }
        if target != "candidate" {
            assert_eq!(candidate.state, "abandoned", "{target}");
        } else {
            assert_eq!(
                call.authorization_code.as_deref(),
                Some("native_approval_candidate_missing")
            );
            let missing_audits = AiAuditEventRecord::query(fixture.database.pool())
                .filter(AiAuditEventRecordWhereInput {
                    action: Some(StringFilter {
                        eq: Some("ai.run.cancel.linked_row_missing".to_owned()),
                        ..Default::default()
                    }),
                    ..Default::default()
                })
                .fetch_all()
                .await
                .unwrap();
            assert!(
                missing_audits.iter().any(|audit| {
                    audit.resource_kind == "ai_native_approval_candidate"
                        && audit.resource_reference == call_id.0.to_string()
                        && audit.reason_code == "owner_cancelled_native_approval_candidate_missing"
                }),
                "hidden candidate during cancellation must be audited, got {missing_audits:?}"
            );
        }

        #[cfg(not(feature = "_mssql"))]
        {
            fixture.delete_session(session_id).await;
            let retention_hidden = OrmAiSessionRetentionService::new(
                filtered_db,
                Arc::new(FixedClock::new(fixture.clock.now() + Duration::minutes(5))),
                AiSessionRetentionLimits::default(),
            );
            let report = retention_hidden.prune_session_content(None).await.unwrap();
            assert_eq!(report.sessions_failed, 0, "{target}");
            let still_deleting = AiSessionRecord::find_by_id(&fixture.database, &session_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                still_deleting.state, "deleting",
                "{target}: must not purge while row is hidden"
            );
            if target == "candidate" {
                let call_while_hidden = AiToolCallRecord::find_by_id(&fixture.database, &call_id.0)
                    .await
                    .unwrap()
                    .unwrap();
                let candidate_while_hidden =
                    AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &call_id.0)
                        .await
                        .unwrap()
                        .unwrap();
                assert!(
                    call_while_hidden.payload_purged_at.is_none(),
                    "call must not be purged while its native candidate is hidden"
                );
                assert_eq!(candidate_while_hidden.state, "prepared");
                assert!(candidate_while_hidden.protected_preparation.is_some());
            }
            assert!(
                fixture.purge_to_deleted(session_id).await,
                "{target}: deleting session must purge once hidden native-approval row reappears"
            );
            let final_call = AiToolCallRecord::find_by_id(&fixture.database, &call_id.0)
                .await
                .unwrap()
                .unwrap();
            let final_step = AiRunStepRecord::find_by_id(&fixture.database, &call_id.0)
                .await
                .unwrap()
                .unwrap();
            let final_candidate =
                AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &call_id.0)
                    .await
                    .unwrap()
                    .unwrap();
            assert_eq!(final_call.state, "cancelled", "{target}");
            assert_eq!(final_step.state, "cancelled", "{target}");
            assert!(
                final_step.error_code.is_some(),
                "{target}: closed step must preserve error_code"
            );
            assert_eq!(final_candidate.state, "abandoned", "{target}");
            assert!(final_candidate.payload_purged_at.is_some(), "{target}");
            assert!(final_candidate.protected_preparation.is_none(), "{target}");
        }
    }

    // Active-session raw-payload case (r3 Finding 1): candidate hidden during
    // cancellation on an active session must NOT cause raw-payload retention to
    // fail once the raw-payload window expires and the candidate is visible.
    #[cfg(not(feature = "_mssql"))]
    {
        let (active_lease, active_call_id, _) = fixture.stage_prepared_native_approval().await;
        let active_session_id = active_lease.session_id().0;
        let active_run_id = active_lease.run_id().0;

        let hidden = HiddenRows::default();
        hidden.hide("AiNativeApprovalCandidateRecord", active_call_id.0);
        let filtered_db = hidden.guard(&fixture.database);
        fixture
            .cancellation_service(filtered_db.clone())
            .request_cancellation(
                &fixture.principal,
                CancelAiRunInput {
                    session_id: active_session_id,
                    run_id: active_run_id,
                    client_request_id: Uuid::new_v4(),
                },
            )
            .await
            .expect("active-session prepared native approval cancel with hidden candidate failed");

        // Advance past raw_payload_retention_seconds (86_400s) while keeping
        // the session active.
        let after_raw_window = fixture.clock.now() + Duration::days(2);

        // While the candidate is still hidden, raw-payload retention blocks the
        // tool-payload phase without purging the call or mutating the candidate
        // (under an ORM row policy the separate expired-checkpoint projection
        // phase fails independently).
        let hidden_raw_report = OrmAiSessionRetentionService::new(
            filtered_db,
            Arc::new(FixedClock::new(after_raw_window)),
            AiSessionRetentionLimits::default(),
        )
        .prune_session_content(None)
        .await
        .unwrap();
        assert!(hidden_raw_report.raw_payload_purges_blocked >= 1);
        let active_call_hidden = AiToolCallRecord::find_by_id(&fixture.database, &active_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let active_candidate_hidden =
            AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &active_call_id.0)
                .await
                .unwrap()
                .unwrap();
        assert!(active_call_hidden.payload_purged_at.is_none());
        assert_eq!(active_candidate_hidden.state, "prepared");
        assert!(active_candidate_hidden.protected_preparation.is_some());

        // Once the candidate is visible on the full handle, raw-payload
        // retention abandons the prepared candidate and scrubs its payload with
        // 0 failures.
        let visible_raw_report = OrmAiSessionRetentionService::new(
            fixture.database.clone(),
            Arc::new(FixedClock::new(after_raw_window)),
            AiSessionRetentionLimits::default(),
        )
        .prune_session_content(None)
        .await
        .unwrap();
        assert_eq!(
            visible_raw_report.sessions_failed, 0,
            "active-session raw-payload retention must not fail on leftover prepared candidate: {visible_raw_report:?}"
        );
        let active_call_after = AiToolCallRecord::find_by_id(&fixture.database, &active_call_id.0)
            .await
            .unwrap()
            .unwrap();
        let active_candidate_after =
            AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &active_call_id.0)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(active_call_after.state, "cancelled");
        assert!(active_call_after.payload_purged_at.is_some());
        assert_eq!(active_candidate_after.state, "abandoned");
        assert!(active_candidate_after.payload_purged_at.is_some());
        assert!(active_candidate_after.protected_preparation.is_none());
        let active_session_after =
            AiSessionRecord::find_by_id(&fixture.database, &active_session_id)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(active_session_after.state, "active");
        let raw_audits = AiAuditEventRecord::query(fixture.database.pool())
            .filter(AiAuditEventRecordWhereInput {
                action: Some(StringFilter {
                    eq: Some("ai.session_retention.leftover_row_closed".to_owned()),
                    ..Default::default()
                }),
                ..Default::default()
            })
            .fetch_all()
            .await
            .unwrap();
        assert!(
            raw_audits.iter().any(|audit| {
                audit.resource_kind == "ai_native_approval_candidate"
                    && audit.resource_reference == active_call_id.0.to_string()
                    && audit.reason_code == "expired_raw_leftover_native_candidate_abandoned"
            }),
            "expected expired_raw_leftover_native_candidate_abandoned audit, got {raw_audits:?}"
        );
    }
}

/// Finding 7 (faults 1, 2, 3, 4):
/// - Fault 4: while a step is hidden (`!filtering_excluded`), retention must
///   leave the visible open call untouched (not mutated to `recovery_required`)
///   and write no `leftover_row_closed` audit.
/// - Fault 2 + Fault 1: an orphaned open step whose tool call was deleted
///   (`filtering_excluded == true`) is closed to `recovery_required`, audited
///   as `deleting_session_leftover_orphan_step_closed`, and the session purges.
/// - Fault 3 + Fault 1: a pre-existing `call = recovery_required` + `step =
///   cancelled` mismatch is aligned to `recovery_required`, audited as
///   `deleting_session_leftover_step_aligned`, and the session purges.
#[cfg(not(feature = "_mssql"))]
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_retention_leftover_protections_and_audits() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    // 1. Fault 4: hidden step prevents mutating the visible open tool call.
    let (lease_hidden, call_hidden, _) = fixture.stage_executing_tool("high_impact").await;
    let session_hidden = lease_hidden.session_id().0;
    let run_hidden = lease_hidden.run_id().0;
    // Close the run directly as cancelled while leaving call+step executing.
    AiRunRecord::update_by_id(
        &fixture.database,
        &run_hidden,
        UpdateAiRunRecordInput {
            state: Some("cancelled".to_owned()),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            error_code: Some(Some("owner_cancelled".to_owned())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    fixture.delete_session(session_hidden).await;
    let hidden = HiddenRows::default();
    hidden.hide("AiRunStepRecord", call_hidden.0);
    let filtered_db = hidden.guard(&fixture.database);
    let retention_hidden = OrmAiSessionRetentionService::new(
        filtered_db,
        Arc::new(FixedClock::new(fixture.clock.now() + Duration::minutes(5))),
        AiSessionRetentionLimits::default(),
    );
    let report = retention_hidden.prune_session_content(None).await.unwrap();
    assert_eq!(report.sessions_failed, 0);
    assert!(report.tool_payload_purges_blocked >= 1);
    let call_untouched = AiToolCallRecord::find_by_id(&fixture.database, &call_hidden.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        call_untouched.state, "executing",
        "hidden step must prevent retention from mutating the open tool call"
    );
    assert!(call_untouched.completed_at.is_none());
    let hidden_audits = AiAuditEventRecord::query(fixture.database.pool())
        .filter(AiAuditEventRecordWhereInput {
            action: Some(StringFilter {
                eq: Some("ai.session_retention.leftover_row_closed".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .fetch_all()
        .await
        .unwrap();
    assert!(
        !hidden_audits
            .iter()
            .any(|audit| audit.resource_reference == call_hidden.0.to_string()),
        "hidden step must prevent writing leftover_row_closed audit: {hidden_audits:?}"
    );
    // Once unhidden, it closes cleanly and writes the leftover tool call audit.
    assert!(fixture.purge_to_deleted(session_hidden).await);

    // 2. Fault 2 + Fault 1: orphaned open step (call deleted) closes, audits
    //    `deleting_session_leftover_orphan_step_closed`, and purges.
    let (lease_orphan, call_orphan, _) = fixture.stage_executing_tool("high_impact").await;
    let session_orphan = lease_orphan.session_id().0;
    let run_orphan = lease_orphan.run_id().0;
    AiRunRecord::update_by_id(
        &fixture.database,
        &run_orphan,
        UpdateAiRunRecordInput {
            state: Some("cancelled".to_owned()),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            error_code: Some(Some("owner_cancelled".to_owned())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    crate::seeded_rows::execute(
        &fixture.database,
        &format!(
            "DELETE FROM graphql_orm_ai_tool_calls WHERE id = '{}'",
            call_orphan.0
        ),
    )
    .await;
    fixture.delete_session(session_orphan).await;
    assert!(fixture.purge_to_deleted(session_orphan).await);
    let step_orphan = AiRunStepRecord::find_by_id(&fixture.database, &call_orphan.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(step_orphan.state, "recovery_required");
    assert!(step_orphan.finished_at.is_some());
    assert_eq!(
        step_orphan.error_code.as_deref(),
        Some("owner_cancelled"),
        "shared step helper must write error_code on closed orphan step"
    );

    // 3. Fault 3 + Fault 1: pre-existing `call = recovery_required`, `step =
    //    cancelled` mismatch aligns, audits `deleting_session_leftover_step_aligned`,
    //    and purges.
    let (lease_align, call_align, _) = fixture.stage_executing_tool("high_impact").await;
    let session_align = lease_align.session_id().0;
    let run_align = lease_align.run_id().0;
    let now = fixture.clock.now().unix_timestamp();
    AiRunRecord::update_by_id(
        &fixture.database,
        &run_align,
        UpdateAiRunRecordInput {
            state: Some("recovery_required".to_owned()),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            lease_heartbeat_at: Some(None),
            error_code: Some(Some("lease_expired_after_start".to_owned())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiToolCallRecord::update_by_id(
        &fixture.database,
        &call_align.0,
        UpdateAiToolCallRecordInput {
            state: Some("recovery_required".to_owned()),
            authorization_code: Some(Some("lease_expired_after_start".to_owned())),
            completed_at: Some(Some(now)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    AiRunStepRecord::update_by_id(
        &fixture.database,
        &call_align.0,
        UpdateAiRunStepRecordInput {
            state: Some("cancelled".to_owned()),
            finished_at: Some(Some(now)),
            error_code: Some(Some("run_cancelled".to_owned())),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    fixture.delete_session(session_align).await;
    assert!(fixture.purge_to_deleted(session_align).await);
    let step_align = AiRunStepRecord::find_by_id(&fixture.database, &call_align.0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(step_align.state, "recovery_required");

    // Verify all expected `leftover_row_closed` audit events were persisted.
    let all_audits = AiAuditEventRecord::query(fixture.database.pool())
        .filter(AiAuditEventRecordWhereInput {
            action: Some(StringFilter {
                eq: Some("ai.session_retention.leftover_row_closed".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .fetch_all()
        .await
        .unwrap();
    assert!(
        all_audits.iter().any(|audit| {
            audit.resource_kind == "ai_tool_call"
                && audit.resource_reference == call_hidden.0.to_string()
                && audit.reason_code == "deleting_session_leftover_tool_call_closed"
        }),
        "missing tool_call leftover audit: {all_audits:?}"
    );
    assert!(
        all_audits.iter().any(|audit| {
            audit.resource_kind == "ai_run_step"
                && audit.resource_reference == call_orphan.0.to_string()
                && audit.reason_code == "deleting_session_leftover_orphan_step_closed"
        }),
        "missing orphan_step leftover audit: {all_audits:?}"
    );
    assert!(
        all_audits.iter().any(|audit| {
            audit.resource_kind == "ai_run_step"
                && audit.resource_reference == call_align.0.to_string()
                && audit.reason_code == "deleting_session_leftover_step_aligned"
        }),
        "missing step_aligned leftover audit: {all_audits:?}"
    );
}
