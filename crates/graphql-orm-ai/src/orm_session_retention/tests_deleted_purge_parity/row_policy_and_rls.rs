//! Retention under ORM row policies and PostgreSQL row-level security
//! (#1568, including its follow-up points from #1553 and #1566).

use super::earlier_attempts::prune;
use super::leftovers::{APPROVALS, CALLS, STEPS};
use super::*;
use crate::{AiRunCancellationService as _, AiSessionRetentionReport, CancelAiRunInput};

const LATER: Duration = Duration::days(2);

async fn prune_sum(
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
    let mut total = AiSessionRetentionReport::default();
    for _ in 0..passes {
        let mut cursor = None;
        loop {
            let page = retention.prune_session_content(cursor).await.unwrap();
            total.sessions_scanned += page.sessions_scanned;
            total.sessions_failed += page.sessions_failed;
            total.sessions_changed += page.sessions_changed;
            total.deleting_session_tool_payloads_purged +=
                page.deleting_session_tool_payloads_purged;
            total.expired_tool_payloads_purged += page.expired_tool_payloads_purged;
            total.deleting_sessions_finalized += page.deleting_sessions_finalized;
            total.tool_payload_purges_blocked += page.tool_payload_purges_blocked;
            total.raw_payload_purges_blocked += page.raw_payload_purges_blocked;
            total.raw_checkpoint_purges_blocked += page.raw_checkpoint_purges_blocked;
            total.run_checkpoint_purges_blocked += page.run_checkpoint_purges_blocked;
            cursor = page.next_session_cursor;
            if cursor.is_none() {
                break;
            }
        }
    }
    total
}

async fn prune_capturing_warnings(
    fixture: &PurgeFixture,
    database: &Database<AiOrmBackend>,
    after: Duration,
    passes: usize,
) -> (AiSessionRetentionReport, Vec<String>) {
    let capture = WarningCapture::default();
    let guard = tracing::subscriber::set_default(capture.clone());
    let report = prune(fixture, database, after, passes).await;
    drop(guard);
    let logs = capture.0.lock().unwrap().clone();
    (report, logs)
}

async fn insert_expired_completed_call(
    fixture: &PurgeFixture,
    run_id: Uuid,
    lease_generation: i64,
    completed_at: i64,
) -> Uuid {
    let call_id = Uuid::new_v4();
    AiToolCallRecord::insert(
        &fixture.database,
        CreateAiToolCallRecordInput {
            id: call_id,
            run_id,
            provider_call_key: format!("key-{call_id}"),
            provider_call_id: format!("call-{call_id}"),
            provider_kind: Some("local_harness".to_owned()),
            provider_model: Some("purge-test".to_owned()),
            provider_response_id: None,
            budget_reservation_id: None,
            provider_turn_index: 0,
            tool_call_index: 0,
            tool_id: "application.read".to_owned(),
            tool_fingerprint: fixture.tool_fingerprint.clone(),
            provider_tool_id: None,
            provider_tool_fingerprint: None,
            execution_provenance: None,
            protected_arguments: Some(serde_json::json!({"c": "args"})),
            argument_hash: "a".repeat(64),
            protected_result: Some(serde_json::json!({"c": "result"})),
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
            lease_generation,
            state: "completed".to_owned(),
            completed_at: Some(completed_at),
        },
    )
    .await
    .unwrap();
    AiRunStepRecord::insert(
        &fixture.database,
        CreateAiRunStepRecordInput {
            id: call_id,
            run_id,
            step_index: 99,
            step_kind: "application_tool".to_owned(),
            state: "completed".to_owned(),
            lease_generation,
            error_code: None,
            started_at: Some(completed_at - 1),
            finished_at: Some(completed_at),
        },
    )
    .await
    .unwrap();
    call_id
}

/// #1568: On a handle with an ORM row policy—whether it hides nothing or hides
/// a linked row—a deleted session waits without failing (`sessions_failed == 0`)
/// and never deletes checkpoints or finalizes, and the pass reports why.
/// An active session with a row policy also blocks expired checkpoint purges
/// without failing. Once retention runs on an unfiltered handle, the purge
/// finishes.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_row_policy_waits_without_failing_and_reports_why() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    // 1. Active session with an expired closed run checkpoint; policy hides nothing.
    //    Stage `retried_run` first because `start_run` aligns `fixture.clock` to wall time.
    let active_session = fixture.open_session().await;
    let (_, active_checkpoint) = fixture.retried_run(active_session).await;

    // 2. Deleted session with a closed run + checkpoint + tool call; policy hides nothing.
    let (lease_visible, call_visible, _) = fixture.stage_executing_tool("high_impact").await;
    let visible_session = lease_visible.session_id().0;
    let visible_run = lease_visible.run_id().0;
    let (_, checkpoint_visible) = fixture.write_turn(&lease_visible).await;
    fixture.close_run_alone(visible_run, "failed").await;
    fixture.delete_session(visible_session).await;

    // 3. Deleted session with a linked row hidden by the same ORM row policy.
    let (lease_hidden, call_hidden, _) = fixture.stage_executing_tool("high_impact").await;
    let hidden_session = lease_hidden.session_id().0;
    let hidden_run = lease_hidden.run_id().0;
    fixture.close_run_alone(hidden_run, "completed").await;
    fixture.delete_session(hidden_session).await;

    // Pass A: policy hides nothing (tests the "hides nothing" half of #1568).
    let policy_nothing = HiddenRows::default();
    let guarded_nothing = policy_nothing.guard(&fixture.database);
    let (report_nothing, logs_nothing) =
        prune_capturing_warnings(&fixture, &guarded_nothing, LATER, 4).await;
    assert_eq!(
        report_nothing.sessions_failed, 0,
        "row policy hiding nothing must wait rather than fail: {report_nothing:?}"
    );
    assert_eq!(
        report_nothing.deleting_sessions_finalized, 0,
        "row policy must never finalize a deleting session: {report_nothing:?}"
    );
    assert!(
        report_nothing.run_checkpoint_purges_blocked >= 1,
        "deleting session must report run_checkpoint_purges_blocked: {report_nothing:?}"
    );
    assert!(
        report_nothing.raw_checkpoint_purges_blocked >= 1,
        "active session must report raw_checkpoint_purges_blocked: {report_nothing:?}"
    );
    assert_eq!(fixture.session_state(visible_session).await, "deleting");
    assert!(fixture.checkpoint_exists(checkpoint_visible).await);
    assert_eq!(
        fixture.run(visible_run).await.latest_checkpoint_id,
        Some(checkpoint_visible),
        "checkpoint pointer must stay intact while filtering is not excluded"
    );
    assert!(fixture.checkpoint_exists(active_checkpoint).await);
    assert!(
        logs_nothing
            .iter()
            .any(|line| line.contains("orm_row_policy")),
        "pass must log why sessions waited under a row policy, got: {logs_nothing:?}"
    );

    // Pass B: policy hides a linked step row on `hidden_session`.
    let policy_hiding = HiddenRows::default();
    policy_hiding.hide("AiRunStepRecord", call_hidden.0);
    let guarded_hiding = policy_hiding.guard(&fixture.database);
    let before_hidden = fixture.tool_call(call_hidden).await.row_version;
    let (report_hiding, logs_hiding) =
        prune_capturing_warnings(&fixture, &guarded_hiding, LATER, 2).await;
    assert_eq!(
        report_hiding.sessions_failed, 0,
        "row policy hiding a linked row must wait rather than fail: {report_hiding:?}"
    );
    assert_eq!(report_hiding.deleting_sessions_finalized, 0);
    assert!(report_hiding.tool_payload_purges_blocked >= 1);
    assert_eq!(
        fixture.tool_call(call_hidden).await.row_version,
        before_hidden,
        "hidden linked row must prevent mutating the call"
    );
    assert_eq!(fixture.session_state(hidden_session).await, "deleting");
    assert!(
        logs_hiding
            .iter()
            .any(|line| line.contains("orm_row_policy")),
        "pass must report why sessions waited: {logs_hiding:?}"
    );

    // Unfiltered handle (`filtering_excluded == true`): both deleting sessions
    // finish and finalize, and the active session's expired checkpoint purges.
    let report_unfiltered = prune_sum(&fixture, &fixture.database, LATER, 6).await;
    assert_eq!(
        report_unfiltered.sessions_failed, 0,
        "{report_unfiltered:?}"
    );
    assert_eq!(
        report_unfiltered.deleting_sessions_finalized, 2,
        "{report_unfiltered:?}"
    );
    assert_eq!(fixture.session_state(visible_session).await, "deleted");
    assert_eq!(fixture.session_state(hidden_session).await, "deleted");
    assert!(!fixture.checkpoint_exists(checkpoint_visible).await);
    assert!(!fixture.checkpoint_exists(active_checkpoint).await);
    assert!(
        fixture
            .tool_call(call_visible)
            .await
            .payload_purged_at
            .is_some()
    );
    assert!(
        fixture
            .tool_call(call_hidden)
            .await
            .payload_purged_at
            .is_some()
    );
}

/// #1568 comment 1, bullet 1: when a native approval candidate row is truly
/// absent and active-session retention runs under a row policy, only the
/// affected call waits; other expired tool payloads of the same active session
/// still purge.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_skips_only_missing_candidate_call_under_row_policy() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    let (lease, missing_call_id, _) = fixture.stage_prepared_native_approval().await;
    let session_id = lease.session_id().0;
    let run_id = lease.run_id().0;
    // Physically delete the candidate row before owner cancellation so the call
    // closes with `native_approval_candidate_missing`.
    crate::seeded_rows::execute(
        &fixture.database,
        &format!(
            "DELETE FROM graphql_orm_ai_native_approval_candidates WHERE id = '{}'",
            missing_call_id.0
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
    assert_eq!(
        fixture
            .tool_call(missing_call_id)
            .await
            .authorization_code
            .as_deref(),
        Some("native_approval_candidate_missing")
    );

    // Add an unrelated expired completed tool call in the SAME active session.
    let completed_at = fixture.clock.now().unix_timestamp();
    let other_call_id =
        insert_expired_completed_call(&fixture, run_id, lease.lease_generation(), completed_at)
            .await;

    // On a handle with a row policy, only `missing_call_id` stays blocked;
    // `other_call_id` purges cleanly with zero session failures.
    let policy = HiddenRows::default();
    let guarded = policy.guard(&fixture.database);
    let report = prune(&fixture, &guarded, LATER, 1).await;
    assert_eq!(report.sessions_failed, 0, "{report:?}");
    assert_eq!(
        report.raw_payload_purges_blocked, 1,
        "missing candidate under row policy must still be reported as blocked: {report:?}"
    );
    assert_eq!(
        report.expired_tool_payloads_purged, 1,
        "unrelated expired tool call in the same active session must still purge: {report:?}"
    );
    assert!(
        fixture
            .tool_call(other_call_id.into())
            .await
            .payload_purged_at
            .is_some(),
        "unrelated expired call should be purged"
    );
    assert!(
        fixture
            .tool_call(missing_call_id)
            .await
            .payload_purged_at
            .is_none(),
        "call with unprovably missing candidate must stay unpurged under row policy"
    );

    // On an unfiltered handle, the truly absent candidate is proven absent and
    // `missing_call_id` purges cleanly.
    let report_unfiltered = prune(&fixture, &fixture.database, LATER, 1).await;
    assert_eq!(
        report_unfiltered.sessions_failed, 0,
        "{report_unfiltered:?}"
    );
    assert_eq!(
        report_unfiltered.raw_payload_purges_blocked, 0,
        "{report_unfiltered:?}"
    );
    assert_eq!(
        report_unfiltered.expired_tool_payloads_purged, 1,
        "{report_unfiltered:?}"
    );
    assert!(
        fixture
            .tool_call(missing_call_id)
            .await
            .payload_purged_at
            .is_some()
    );
}

/// #1568 comment 1, bullet 2 (row policy): a candidate visible at cancellation
/// (`native_approval_abandoned`) and hidden only while retention runs must keep
/// its call unpurged until the candidate is readable again—in both active and
/// deleting sessions.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_candidate_hidden_only_during_retention_blocks_call_purge() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    // Active session case (with an unrelated expired call beside it).
    let (active_lease, active_call_id, _) = fixture.stage_prepared_native_approval().await;
    let active_run = active_lease.run_id().0;
    fixture
        .cancellation_service(fixture.database.clone())
        .request_cancellation(
            &fixture.principal,
            CancelAiRunInput {
                session_id: active_lease.session_id().0,
                run_id: active_run,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap();
    assert_eq!(
        fixture
            .tool_call(active_call_id)
            .await
            .authorization_code
            .as_deref(),
        Some("native_approval_abandoned")
    );
    let unrelated_call_id = insert_expired_completed_call(
        &fixture,
        active_run,
        active_lease.lease_generation(),
        fixture.clock.now().unix_timestamp(),
    )
    .await;

    // Deleting session case.
    let (deleting_lease, deleting_call_id, _) = fixture.stage_prepared_native_approval().await;
    let deleting_session = deleting_lease.session_id().0;
    fixture
        .cancellation_service(fixture.database.clone())
        .request_cancellation(
            &fixture.principal,
            CancelAiRunInput {
                session_id: deleting_session,
                run_id: deleting_lease.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap();
    fixture.delete_session(deleting_session).await;

    // Hide both candidates ONLY during retention.
    let hidden = HiddenRows::default();
    hidden.hide("AiNativeApprovalCandidateRecord", active_call_id.0);
    hidden.hide("AiNativeApprovalCandidateRecord", deleting_call_id.0);
    let guarded = hidden.guard(&fixture.database);

    let report = prune(&fixture, &guarded, LATER, 2).await;
    assert_eq!(report.sessions_failed, 0, "{report:?}");
    assert!(report.raw_payload_purges_blocked >= 1, "{report:?}");
    assert!(report.tool_payload_purges_blocked >= 1, "{report:?}");
    assert_eq!(report.deleting_sessions_finalized, 0, "{report:?}");
    // Unrelated active-session call still purged.
    assert!(
        fixture
            .tool_call(unrelated_call_id.into())
            .await
            .payload_purged_at
            .is_some()
    );
    // Both native-approval calls stay unpurged while their candidates are hidden.
    for call_id in [active_call_id, deleting_call_id] {
        let call = fixture.tool_call(call_id).await;
        assert!(
            call.payload_purged_at.is_none(),
            "call must not purge while its abandoned candidate is hidden: {call:?}"
        );
        assert!(call.protected_arguments.is_some());
        let candidate = AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &call_id.0)
            .await
            .unwrap()
            .unwrap();
        assert!(candidate.payload_purged_at.is_none());
        assert!(candidate.protected_preparation.is_some());
    }
    assert_eq!(fixture.session_state(deleting_session).await, "deleting");

    // Once retention runs on the unfiltered handle, both calls AND candidates
    // purge cleanly, and the deleting session finalizes.
    let final_report = prune_sum(&fixture, &fixture.database, LATER, 6).await;
    assert_eq!(final_report.sessions_failed, 0, "{final_report:?}");
    assert_eq!(
        final_report.deleting_sessions_finalized, 1,
        "{final_report:?}"
    );
    for call_id in [active_call_id, deleting_call_id] {
        let call = fixture.tool_call(call_id).await;
        assert!(call.payload_purged_at.is_some());
        assert!(call.protected_arguments.is_none());
        let candidate = AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &call_id.0)
            .await
            .unwrap()
            .unwrap();
        assert!(candidate.payload_purged_at.is_some());
        assert!(candidate.protected_preparation.is_none());
    }
    assert_eq!(fixture.session_state(deleting_session).await, "deleted");
}

/// #1568 comment 1, bullet 2 (real PostgreSQL RLS): when real PostgreSQL
/// row-level security hides a native approval candidate only during retention
/// (for a non-superuser role without `BYPASSRLS` and without any ORM row
/// policy), the deleting session is never finalized and never leaks candidate
/// content, and the pass logs `database_row_security`. Once RLS is inactive,
/// both call and candidate payloads purge and the session finalizes.
#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "uses test-owned disposable PostgreSQL container"]
async fn database_parity_postgres_rls_hidden_candidate_never_finalizes_or_leaks_content() {
    use graphql_orm::WriteBackend as _;

    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    // Session 1: abandoned native candidate hidden by RLS during retention.
    let (lease_abandoned, call_abandoned, _) = fixture.stage_prepared_native_approval().await;
    let session_abandoned = lease_abandoned.session_id().0;
    fixture
        .cancellation_service(fixture.database.clone())
        .request_cancellation(
            &fixture.principal,
            CancelAiRunInput {
                session_id: session_abandoned,
                run_id: lease_abandoned.run_id().0,
                client_request_id: Uuid::new_v4(),
            },
        )
        .await
        .unwrap();
    fixture.delete_session(session_abandoned).await;

    // Session 2: deleting session with nothing hidden, still under active RLS.
    let (lease_plain, _, _) = fixture.stage_executing_tool("high_impact").await;
    let session_plain = lease_plain.session_id().0;
    fixture
        .close_run_alone(lease_plain.run_id().0, "failed")
        .await;
    fixture.delete_session(session_plain).await;

    let pool = fixture.database.pool();
    for statement in [
        "CREATE ROLE ai_retention_rls_role LOGIN PASSWORD 'ai_retention_rls_pw' NOSUPERUSER NOBYPASSRLS"
            .to_owned(),
        "GRANT USAGE ON SCHEMA public TO ai_retention_rls_role".to_owned(),
        "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO ai_retention_rls_role"
            .to_owned(),
        "ALTER TABLE graphql_orm_ai_native_approval_candidates ENABLE ROW LEVEL SECURITY"
            .to_owned(),
        format!(
            "CREATE POLICY hide_one_candidate ON graphql_orm_ai_native_approval_candidates \
             USING (id <> '{}')",
            call_abandoned.0
        ),
    ] {
        AiOrmBackend::execute_with_binds(pool, &statement, &[])
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }

    let role_url = fixture._server.connection_url().replacen(
        &format!("{}:{}@", fixture._server.user, fixture._server.password),
        "ai_retention_rls_role:ai_retention_rls_pw@",
        1,
    );
    let role_db = Database::<AiOrmBackend>::connect_postgres(role_url)
        .await
        .expect("RLS worker role should connect");
    assert!(
        role_db.row_policy().is_none(),
        "this test exercises real PostgreSQL RLS with no ORM row policy"
    );

    let (report_rls, logs_rls) = prune_capturing_warnings(&fixture, &role_db, LATER, 6).await;
    assert_eq!(report_rls.sessions_failed, 0, "{report_rls:?}");
    assert_eq!(
        report_rls.deleting_sessions_finalized, 0,
        "PostgreSQL RLS must prevent finalizing any deleting session: {report_rls:?}"
    );
    assert!(
        report_rls.tool_payload_purges_blocked >= 1,
        "{report_rls:?}"
    );
    assert!(
        report_rls.run_checkpoint_purges_blocked >= 1,
        "{report_rls:?}"
    );
    assert!(
        logs_rls
            .iter()
            .any(|line| line.contains("database_row_security")),
        "pass must report database_row_security when RLS blocks retention, got: {logs_rls:?}"
    );

    // Neither session was finalized, and the hidden candidate's call & content remain intact.
    assert_eq!(fixture.session_state(session_abandoned).await, "deleting");
    assert_eq!(fixture.session_state(session_plain).await, "deleting");
    let call_during_rls = fixture.tool_call(call_abandoned).await;
    assert!(call_during_rls.payload_purged_at.is_none());
    let candidate_during_rls =
        AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &call_abandoned.0)
            .await
            .unwrap()
            .unwrap();
    assert!(candidate_during_rls.payload_purged_at.is_none());
    assert!(candidate_during_rls.protected_preparation.is_some());

    // Disable RLS: the same worker role now sees filtering excluded, purges both
    // the call and the candidate payload, and finalizes both sessions.
    AiOrmBackend::execute_with_binds(
        pool,
        "ALTER TABLE graphql_orm_ai_native_approval_candidates DISABLE ROW LEVEL SECURITY",
        &[],
    )
    .await
    .expect("RLS should disable");
    let report_after = prune_sum(&fixture, &role_db, LATER, 8).await;
    assert_eq!(report_after.sessions_failed, 0, "{report_after:?}");
    assert_eq!(
        report_after.deleting_sessions_finalized, 2,
        "{report_after:?}"
    );
    assert_eq!(fixture.session_state(session_abandoned).await, "deleted");
    assert_eq!(fixture.session_state(session_plain).await, "deleted");
    let candidate_after =
        AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &call_abandoned.0)
            .await
            .unwrap()
            .unwrap();
    assert!(candidate_after.payload_purged_at.is_some());
    assert!(candidate_after.protected_preparation.is_none());
}

/// #1568 comment 1, bullet 3: the active-session raw-payload path must never
/// mark a `prepared` native approval candidate `abandoned` when its step is
/// hidden (or when any other linked row of an eligible call in the session is
/// hidden). Nothing changes until every linked row is visible.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_does_not_abandon_candidate_when_step_is_hidden() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    for call_already_cancelled in [true, false] {
        let case = format!("call_already_cancelled={call_already_cancelled}");
        let (lease, call_id, _) = fixture.stage_prepared_native_approval().await;
        if call_already_cancelled {
            let hide_candidate = HiddenRows::default();
            hide_candidate.hide("AiNativeApprovalCandidateRecord", call_id.0);
            fixture
                .cancellation_service(hide_candidate.guard(&fixture.database))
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
        } else {
            fixture.close_run_alone(lease.run_id().0, "failed").await;
        }
        let before_candidate =
            AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &call_id.0)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(before_candidate.state, "prepared", "{case}");
        let before_call = fixture.tool_call(call_id).await;

        // Candidate is visible, step is hidden during active-session retention.
        let hidden = HiddenRows::default();
        hidden.hide("AiRunStepRecord", call_id.0);
        let guarded = hidden.guard(&fixture.database);
        let report = prune(&fixture, &guarded, LATER, 1).await;
        assert_eq!(report.sessions_failed, 0, "{case}: {report:?}");
        assert_eq!(report.raw_payload_purges_blocked, 1, "{case}: {report:?}");
        assert_eq!(report.expired_tool_payloads_purged, 0, "{case}: {report:?}");

        let during_candidate =
            AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &call_id.0)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(
            during_candidate.state, "prepared",
            "{case}: candidate must not be marked abandoned while step is hidden"
        );
        assert_eq!(
            during_candidate.row_version, before_candidate.row_version,
            "{case}: candidate row_version must not change while step is hidden"
        );
        assert_eq!(
            fixture.tool_call(call_id).await.row_version,
            before_call.row_version,
            "{case}: call row_version must not change while step is hidden"
        );

        // Once run on the unfiltered handle, the candidate abandons and purges.
        let after_first = prune(&fixture, &fixture.database, LATER, 1).await;
        assert_eq!(after_first.sessions_failed, 0, "{case}: {after_first:?}");
        if !call_already_cancelled {
            let after_second = prune(&fixture, &fixture.database, LATER + LATER, 1).await;
            assert_eq!(after_second.sessions_failed, 0, "{case}: {after_second:?}");
        }
        let final_candidate =
            AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &call_id.0)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(final_candidate.state, "abandoned", "{case}");
        assert!(final_candidate.payload_purged_at.is_some(), "{case}");
        assert!(final_candidate.protected_preparation.is_none(), "{case}");
    }
}

/// #1568 comment 2 (#1566 review minor finding): step 4 of
/// `reconcile_leftover_open_rows` must NOT expire an unconsumed open approval
/// beside a `completed`, `failed`, or `approval_denied` call (or beside a
/// `cancelled` call whose `approval_id` does not match that approval).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_inconsistent_finished_call_leaves_open_approval_untouched() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;
    let closed = fixture.clock.now().unix_timestamp();

    for (call_state, approval_state, clear_call_approval_id, deleting) in [
        ("completed", "approved", false, false),
        ("completed", "pending", false, true),
        ("failed", "approved", false, false),
        ("approval_denied", "pending", false, false),
        ("cancelled", "pending", true, false),
        ("recovery_required", "approved", true, true),
    ] {
        let case = format!(
            "call={call_state}, approval={approval_state}, clear_id={clear_call_approval_id}, deleting={deleting}"
        );
        let (requested, call_id, _) = fixture.stage_approval_wait().await;
        let session_id = requested.lease().session_id().0;
        let run_id = requested.lease().run_id().0;
        let approval_id = requested.approval_id().0;

        fixture.close_run_alone(run_id, "completed").await;
        let call_sql = if call_state == "completed" {
            format!(
                "state = '{call_state}', completed_at = {closed}, \
                 protected_result = protected_arguments"
            )
        } else if clear_call_approval_id {
            format!("state = '{call_state}', completed_at = {closed}, approval_id = NULL")
        } else {
            format!("state = '{call_state}', completed_at = {closed}")
        };
        fixture.set(CALLS, call_id.0, &call_sql).await;
        fixture
            .set(
                STEPS,
                call_id.0,
                &format!("state = '{call_state}', finished_at = {closed}"),
            )
            .await;
        fixture
            .set(
                APPROVALS,
                approval_id,
                &format!("state = '{approval_state}'"),
            )
            .await;
        if deleting {
            fixture.delete_session(session_id).await;
        }

        let before = fixture.approval(approval_id).await;
        let report = prune(&fixture, &fixture.database, LATER, 1).await;
        assert_eq!(report.sessions_failed, 0, "{case}: {report:?}");
        if deleting {
            assert_eq!(report.tool_payload_purges_blocked, 1, "{case}: {report:?}");
        } else {
            assert_eq!(report.raw_payload_purges_blocked, 1, "{case}: {report:?}");
        }
        let after = fixture.approval(approval_id).await;
        assert_eq!(
            after.state, approval_state,
            "{case}: open approval beside incompatible call must not be expired"
        );
        assert_eq!(
            after.row_version, before.row_version,
            "{case}: approval row_version must remain untouched"
        );
        let expired_audits = AiAuditEventRecord::query(fixture.database.pool())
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
            !expired_audits
                .iter()
                .any(|audit| audit.resource_reference == approval_id.to_string()),
            "{case}: must not audit leftover_approval_expired for untouched approval"
        );

        // Move session out of the way for subsequent loop iterations.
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
