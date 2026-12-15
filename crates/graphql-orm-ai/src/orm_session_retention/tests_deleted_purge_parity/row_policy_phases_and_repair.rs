//! Regression tests for M1-M3 (proposal, attachment/artifact, and waiter/adoption
//! gating under row filtering plus unfiltered repair of already-damaged rows),
//! D1 (operator warnings on blocked/failed/not_ready/Forbidden passes),
//! D2 (active sessions without candidates are not counted as checkpoint-blocked),
//! N1 (`eligible_call_ids` linked-row check), and hidden provider bindings,
//! waiters, message blocks, and runs (#1568).

use super::earlier_attempts::prune;
use super::leftovers::RUNS;
use super::*;
use crate::AiSessionRetentionReport;
use crate::orm_provider_session::{
    AiProviderSessionBindingRecord, CreateAiProviderSessionBindingRecordInput,
    UpdateAiProviderSessionBindingRecordInput,
};

const LATER: Duration = Duration::days(2);

async fn prune_capturing_warnings(
    fixture: &PurgeFixture,
    database: &Database<AiOrmBackend>,
    after: Duration,
    passes: usize,
) -> (AiSessionRetentionReport, Vec<String>) {
    capture_warnings_during(prune(fixture, database, after, passes)).await
}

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
            total.sessions_not_ready += page.sessions_not_ready;
            total.sessions_changed += page.sessions_changed;
            total.deleting_session_proposal_payloads_purged +=
                page.deleting_session_proposal_payloads_purged;
            total.deleting_session_attachment_cleanups_requested +=
                page.deleting_session_attachment_cleanups_requested;
            total.deleting_session_attachments_deleted += page.deleting_session_attachments_deleted;
            total.deleting_session_attachment_artifact_cleanups_requested +=
                page.deleting_session_attachment_artifact_cleanups_requested;
            total.deleting_session_attachment_artifacts_deleted +=
                page.deleting_session_attachment_artifacts_deleted;
            total.deleting_sessions_finalized += page.deleting_sessions_finalized;
            total.proposal_payload_purges_blocked += page.proposal_payload_purges_blocked;
            total.attachment_cleanups_blocked += page.attachment_cleanups_blocked;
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

async fn seed_proposal_with_item(
    fixture: &PurgeFixture,
    session_id: Uuid,
    run_id: Uuid,
    already_purged_parent: bool,
) -> (Uuid, Uuid) {
    let now = fixture.clock.now().unix_timestamp();
    let proposal_id = Uuid::new_v4();
    let item_id = Uuid::new_v4();
    AiProposalRecord::insert(
        &fixture.database,
        CreateAiProposalRecordInput {
            id: proposal_id,
            session_id,
            run_id,
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            proposal_type: "test.retention".to_owned(),
            schema_version: "v1".to_owned(),
            item_count: 1,
            protected_payload: (!already_purged_parent).then(|| serde_json::json!({"p": 1})),
            source_references: (!already_purged_parent).then(|| serde_json::json!([])),
            payload_purged_at: already_purged_parent.then_some(now - 10),
            state: if already_purged_parent {
                "expired".to_owned()
            } else {
                "pending_review".to_owned()
            },
            created_by_subject: fixture.principal.subject().to_owned(),
            reviewed_by_subject: None,
            applied_resource_ref: None,
            application_audit_ref: None,
            reviewed_at: None,
            expires_at: Some(now - 1),
        },
    )
    .await
    .unwrap();
    AiProposalItemRecord::insert(
        &fixture.database,
        CreateAiProposalItemRecordInput {
            id: item_id,
            proposal_id,
            item_index: 0,
            stable_path: "/title".to_owned(),
            protected_suggested_value: Some(serde_json::json!("suggested")),
            protected_rationale: Some(serde_json::json!("reason")),
            source_references: Some(serde_json::json!([])),
            review_decision: None,
            protected_review_value: Some(serde_json::json!("review")),
        },
    )
    .await
    .unwrap();
    (proposal_id, item_id)
}

async fn seed_attachment_with_artifact(
    fixture: &PurgeFixture,
    session_id: Uuid,
    message_id: Option<Uuid>,
) -> (Uuid, Uuid) {
    let now = fixture.clock.now().unix_timestamp();
    let att_id = Uuid::new_v4();
    let art_id = Uuid::new_v4();
    AiAttachmentRecord::insert(
        &fixture.database,
        CreateAiAttachmentRecordInput {
            id: att_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: fixture.principal.subject().to_owned(),
            session_id,
            message_id,
            blob_reference: Some(format!("opaque:att:{att_id}")),
            quarantine_blob_reference: None,
            safe_filename: "file.txt".to_owned(),
            declared_mime: Some("text/plain".to_owned()),
            detected_mime: Some("text/plain".to_owned()),
            expected_byte_count: Some(7),
            byte_count: Some(7),
            sha256: Some("0".repeat(64)),
            upload_token_hash: None,
            upload_expires_at: None,
            quarantine_state: "released".to_owned(),
            scan_state: "clean".to_owned(),
            processing_state: "ready".to_owned(),
            processing_expires_at: None,
            cleanup_generation: None,
            cleanup_lease_expires_at: None,
            cleanup_retry_count: None,
            cleanup_next_attempt_at: None,
            scanner_version: Some("v1".to_owned()),
            acceptance_policy_version: Some("v1".to_owned()),
            rejection_code: None,
            finalized_at: Some(now),
            deleted_at: None,
        },
    )
    .await
    .unwrap();
    AiAttachmentArtifactRecord::insert(
        &fixture.database,
        CreateAiAttachmentArtifactRecordInput {
            id: art_id,
            attachment_id: att_id,
            artifact_kind: "provider_file".to_owned(),
            blob_reference: Some(format!("opaque:art:{art_id}")),
            protected_content: Some(serde_json::json!({"ciphertext": "protected"})),
            detected_mime: Some("text/plain".to_owned()),
            byte_count: 9,
            sha256: Some("0".repeat(64)),
            provider_kind: Some("openai".to_owned()),
            provider_profile_id: Some("profile".to_owned()),
            provider_reference: Some(format!("provider:file:{art_id}")),
            provider_expires_at: None,
            provider_delete_requested_at: None,
            provider_delete_attempts: None,
            cleanup_state: None,
            cleanup_generation: None,
            cleanup_lease_expires_at: None,
            cleanup_retry_count: None,
            cleanup_next_attempt_at: None,
            deleted_at: None,
        },
    )
    .await
    .unwrap();
    (att_id, art_id)
}

async fn seed_purged_waiter_and_adoption(
    fixture: &PurgeFixture,
    session_id: Uuid,
    waiter_state: &str,
    adoption_state: &str,
    insert_waiter: bool,
) -> (Uuid, Uuid) {
    let now = fixture.clock.now().unix_timestamp();
    let run_id = Uuid::new_v4();
    let call_id = Uuid::new_v4();
    let waiter_id = Uuid::new_v4();
    let adoption_id = Uuid::new_v4();
    let msg_id = Uuid::new_v4();
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: run_id,
            session_id,
            input_message_id: msg_id,
            principal_reference: serde_json::to_value(fixture.principal.reference()).unwrap(),
            state: "completed".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 1,
            lease_expires_at: None,
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: None,
            latest_checkpoint_id: None,
            error_code: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .unwrap();
    AiRunStepRecord::insert(
        &fixture.database,
        CreateAiRunStepRecordInput {
            id: call_id,
            run_id,
            step_index: 0,
            step_kind: "subscription_wait".to_owned(),
            state: "completed".to_owned(),
            lease_generation: 1,
            error_code: None,
            started_at: Some(now - 100),
            finished_at: Some(now - 90),
        },
    )
    .await
    .unwrap();
    AiToolCallRecord::insert(
        &fixture.database,
        CreateAiToolCallRecordInput {
            id: call_id,
            run_id,
            provider_call_key: format!("wait:{call_id}"),
            provider_call_id: format!("call:{call_id}"),
            provider_kind: Some("local_harness".to_owned()),
            provider_model: Some("purge-test".to_owned()),
            provider_response_id: None,
            budget_reservation_id: None,
            provider_turn_index: 0,
            tool_call_index: 0,
            tool_id: "test.subscription_wait".to_owned(),
            tool_fingerprint: fixture.tool_fingerprint.clone(),
            provider_tool_id: None,
            provider_tool_fingerprint: None,
            execution_provenance: None,
            protected_arguments: None,
            argument_hash: "a".repeat(64),
            protected_result: None,
            protected_result_source: None,
            payload_purged_at: Some(now - 80),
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
            correlation_id: Some(format!("wait-corr-{waiter_id}")),
            causation_id: Some(format!("wait-cause-{waiter_id}")),
            delegation_reference: None,
            lease_generation: 1,
            state: "completed".to_owned(),
            completed_at: Some(now - 90),
        },
    )
    .await
    .unwrap();
    if insert_waiter {
        AiSubscriptionWaiterRecord::insert(
            &fixture.database,
            CreateAiSubscriptionWaiterRecordInput {
                id: waiter_id,
                run_id,
                session_id,
                tool_call_id: call_id,
                source_attempt_id: Uuid::new_v4(),
                source_lease_generation: 1,
                source_checkpoint_id: Uuid::new_v4(),
                source_checkpoint_fingerprint: format!("src-{waiter_id}"),
                parked_checkpoint_id: Uuid::new_v4(),
                parked_checkpoint_fingerprint: format!("park-{waiter_id}"),
                owner_principal_kind: "user".to_owned(),
                owner_subject: fixture.principal.subject().to_owned(),
                principal_reference: serde_json::json!({"test": true}),
                principal_reference_fingerprint: "p-fp".to_owned(),
                scope_key: crate::ai_scope_key(&fixture.scope),
                scope_kind: fixture.scope.kind.clone(),
                scope_id: fixture.scope.id.clone(),
                tenant_id: fixture.scope.tenant_id.clone(),
                target_id: "target".to_owned(),
                source_id: "source".to_owned(),
                source_registration_fingerprint: "srf".to_owned(),
                semantic_catalog_fingerprint: "scf".to_owned(),
                operation_fingerprint: "of".to_owned(),
                target_schema_fingerprint: "tsf".to_owned(),
                capability_fingerprint: "cf".to_owned(),
                plan_fingerprint: "pf".to_owned(),
                compiled_descriptor_fingerprint: "cdf".to_owned(),
                operation_name: "Op".to_owned(),
                operation_document_hash: "odh".to_owned(),
                result_projection_fingerprint: "rpf".to_owned(),
                disclosure_schema_fingerprint: "dsf".to_owned(),
                variables_fingerprint: "vf".to_owned(),
                condition_fingerprint: "cond".to_owned(),
                waiter_fingerprint: format!("waiter-{waiter_id}"),
                protected_request: None,
                cursor_fingerprint: format!("cursor-{waiter_id}"),
                protected_cursor: None,
                events_examined: 1,
                maximum_events: 1,
                expires_at: now - 60,
                state: waiter_state.to_owned(),
                claim_owner: None,
                claim_generation: 1,
                claim_expires_at: None,
                claim_failure_kinds: 0,
            },
        )
        .await
        .unwrap();
    }
    AiSubscriptionWaitAdoptionRecord::insert(
        &fixture.database,
        CreateAiSubscriptionWaitAdoptionRecordInput {
            id: adoption_id,
            waiter_id,
            run_id,
            tool_call_id: call_id,
            outcome_kind: "matched".to_owned(),
            source_event_fingerprint: Some(format!("evt-{adoption_id}")),
            cursor_fingerprint: format!("cursor-{waiter_id}"),
            outcome_fingerprint: format!("out-{adoption_id}"),
            checkpoint_fingerprint: format!("cp-{adoption_id}"),
            protected_outcome: None,
            state: adoption_state.to_owned(),
            queued_at: now - 90,
            claimed_attempt_id: Some(Uuid::new_v4()),
            claimed_lease_generation: Some(2),
            consumed_at: (adoption_state == "consumed").then_some(now - 80),
        },
    )
    .await
    .unwrap();
    (waiter_id, adoption_id)
}

async fn seed_provider_binding(fixture: &PurgeFixture, session_id: Uuid) -> Uuid {
    let now = fixture.clock.now().unix_timestamp();
    let id = Uuid::new_v4();
    AiProviderSessionBindingRecord::insert(
        &fixture.database,
        CreateAiProviderSessionBindingRecordInput {
            id,
            session_id,
            owner_principal_kind: "user".to_owned(),
            owner_subject: fixture.principal.subject().to_owned(),
            principal_reference: serde_json::json!({"test": true}),
            scope_key: crate::ai_scope_key(&fixture.scope),
            scope_kind: fixture.scope.kind.clone(),
            scope_id: fixture.scope.id.clone(),
            tenant_id: fixture.scope.tenant_id.clone(),
            provider_kind: "local_harness".to_owned(),
            provider_profile_id: "profile".to_owned(),
            provider_model: "purge-test".to_owned(),
            registration_fingerprint: "a".repeat(64),
            protocol_version: "test/v1".to_owned(),
            policy_fingerprint: "b".repeat(64),
            cursor_kind: "test.thread".to_owned(),
            cursor_fingerprint: "c".repeat(64),
            installed_offering_fingerprint: None,
            protected_cursor: Some(serde_json::json!({"protected": true})),
            through_message_sequence: 1,
            transcript_fingerprint: "d".repeat(64),
            last_run_id: None,
            last_assistant_message_id: None,
            state: "active".to_owned(),
            claimed_run_id: None,
            claimed_attempt_id: None,
            claimed_run_lease_generation: None,
            claim_owner: None,
            claim_generation: 1,
            claim_expires_at: None,
            parked_wait_kind: None,
            parked_wait_id: None,
            park_generation: 0,
            parked_source_checkpoint_id: None,
            parked_source_checkpoint_fingerprint: None,
            parked_checkpoint_id: None,
            parked_checkpoint_fingerprint: None,
            parked_continuation_fingerprint: None,
            parked_confirmed_at: None,
            parked_expires_at: None,
            parked_reclaimed_at: None,
            provider_expires_at: None,
            idle_expires_at: now + 600,
            absolute_expires_at: now + 1_200,
            cleanup_owner: None,
            cleanup_generation: 0,
            cleanup_lease_expires_at: None,
            cleanup_retry_count: 0,
            cleanup_next_attempt_at: None,
            cleanup_reason_code: None,
            provider_absence_observed_at: None,
        },
    )
    .await
    .unwrap();
    id
}

/// M1, M2, M3 prevention and unfiltered repair (#1568):
/// - Hidden attachment artifact: filtered handle blocks attachment cleanup and
///   never deletes the parent attachment; unfiltered handle cleans artifact
///   through confirmed path before deleting attachment and finalizing.
/// - Hidden proposal item: filtered handle blocks proposal purge and never sets
///   `payload_purged_at`; unfiltered handle purges both proposal and item, AND
///   repairs a pre-damaged proposal whose `payload_purged_at` was already set.
/// - Hidden subscription wait adoption: filtered handle blocks waiter cleanup
///   and never deletes the parent waiter; unfiltered handle removes both, AND
///   repairs orphaned adoptions whose waiter was already removed in `cancelled`,
///   `recovery_required`, and `queued` states.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_filtered_handle_blocks_proposals_attachments_and_waiters_and_repairs_damaged_rows()
 {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    // --- M1: hidden artifact ---
    let (att_lease, _, _) = fixture.stage_executing_tool("high_impact").await;
    let att_session = att_lease.session_id().0;
    fixture
        .close_run_alone(att_lease.run_id().0, "failed")
        .await;
    let (att_id, art_id) = seed_attachment_with_artifact(&fixture, att_session, None).await;
    fixture.delete_session(att_session).await;

    // --- M2 prevention: hidden proposal item ---
    let (prop_lease, _, _) = fixture.stage_executing_tool("high_impact").await;
    let prop_session = prop_lease.session_id().0;
    fixture
        .close_run_alone(prop_lease.run_id().0, "failed")
        .await;
    let (prop_id, prop_item_id) =
        seed_proposal_with_item(&fixture, prop_session, prop_lease.run_id().0, false).await;
    fixture.delete_session(prop_session).await;

    // --- M2 repair: pre-damaged proposal marked purged with unpurged item ---
    let (damaged_prop_lease, _, _) = fixture.stage_executing_tool("high_impact").await;
    let damaged_prop_session = damaged_prop_lease.session_id().0;
    fixture
        .close_run_alone(damaged_prop_lease.run_id().0, "failed")
        .await;
    let (_, damaged_item_id) = seed_proposal_with_item(
        &fixture,
        damaged_prop_session,
        damaged_prop_lease.run_id().0,
        true,
    )
    .await;
    fixture.delete_session(damaged_prop_session).await;

    // --- M3 prevention: hidden adoption (cancelled & recovery_required) ---
    let m3_cancelled_session = fixture.open_session().await;
    let (w_cancelled, a_cancelled) = seed_purged_waiter_and_adoption(
        &fixture,
        m3_cancelled_session,
        "cancelled",
        "cancelled",
        true,
    )
    .await;
    fixture.delete_session(m3_cancelled_session).await;

    let m3_recovery_session = fixture.open_session().await;
    let (w_recovery, a_recovery) = seed_purged_waiter_and_adoption(
        &fixture,
        m3_recovery_session,
        "recovery_required",
        "recovery_required",
        true,
    )
    .await;
    fixture.delete_session(m3_recovery_session).await;

    // --- M3 repair: orphaned adoptions whose waiter row was already deleted ---
    let mut orphaned_sessions = Vec::new();
    for state in ["cancelled", "recovery_required", "queued"] {
        let s = fixture.open_session().await;
        let (_, a) = seed_purged_waiter_and_adoption(&fixture, s, state, state, false).await;
        fixture.delete_session(s).await;
        orphaned_sessions.push((state, s, a));
    }

    // Filtered passes: hide artifact, proposal item, and adoptions.
    let hidden = HiddenRows::default();
    hidden.hide("AiAttachmentArtifactRecord", art_id);
    hidden.hide("AiProposalItemRecord", prop_item_id);
    hidden.hide("AiSubscriptionWaitAdoptionRecord", a_cancelled);
    hidden.hide("AiSubscriptionWaitAdoptionRecord", a_recovery);
    let guarded = hidden.guard(&fixture.database);

    let (report_filtered, logs_filtered) =
        prune_capturing_warnings(&fixture, &guarded, LATER, 3).await;
    assert_eq!(report_filtered.sessions_failed, 0, "{report_filtered:?}");
    assert_eq!(
        report_filtered.deleting_sessions_finalized, 0,
        "{report_filtered:?}"
    );
    assert!(
        report_filtered.proposal_payload_purges_blocked >= 1,
        "M2 must block proposal purge under row policy: {report_filtered:?}"
    );
    assert!(
        report_filtered.attachment_cleanups_blocked >= 1,
        "M1 must block attachment cleanup under row policy: {report_filtered:?}"
    );
    assert!(
        report_filtered.tool_payload_purges_blocked >= 1,
        "M3 must block waiter cleanup under row policy: {report_filtered:?}"
    );
    assert!(
        logs_filtered.iter().any(|l| l.contains("orm_row_policy")),
        "filtered pass must log orm_row_policy warning: {logs_filtered:?}"
    );

    // M1: attachment was neither requested for cleanup nor deleted.
    let att_after_filtered = AiAttachmentRecord::find_by_id(&fixture.database, &att_id)
        .await
        .unwrap()
        .expect("M1: attachment row must stay intact under filtered handle");
    assert_eq!(att_after_filtered.quarantine_state, "released");
    assert!(
        AiAttachmentArtifactRecord::find_by_id(&fixture.database, &art_id)
            .await
            .unwrap()
            .is_some()
    );
    // M2: proposal was NOT marked purged.
    let prop_after_filtered = AiProposalRecord::find_by_id(&fixture.database, &prop_id)
        .await
        .unwrap()
        .unwrap();
    assert!(prop_after_filtered.payload_purged_at.is_none());
    // M3: waiters were NOT deleted.
    assert!(
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &w_cancelled)
            .await
            .unwrap()
            .is_some()
    );
    assert!(
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &w_recovery)
            .await
            .unwrap()
            .is_some()
    );

    // Now run on the unfiltered handle:
    // 1. M2 (both normal and pre-damaged repair) and M3 (both normal and
    //    orphaned-adoption repair) finish and finalize cleanly.
    // 2. M1 requests artifact cleanup first, keeps attachment intact until
    //    artifact external cleanup is confirmed, then requests/confirms
    //    attachment cleanup and finalizes.
    let unfiltered_step1 = prune_sum(&fixture, &fixture.database, LATER, 6).await;
    assert_eq!(unfiltered_step1.sessions_failed, 0, "{unfiltered_step1:?}");
    assert_eq!(fixture.session_state(prop_session).await, "deleted");
    assert_eq!(fixture.session_state(damaged_prop_session).await, "deleted");
    assert_eq!(fixture.session_state(m3_cancelled_session).await, "deleted");
    assert_eq!(fixture.session_state(m3_recovery_session).await, "deleted");
    for (label, s, a) in &orphaned_sessions {
        assert_eq!(
            fixture.session_state(*s).await,
            "deleted",
            "orphaned {label} adoption session must finalize"
        );
        assert!(
            AiSubscriptionWaitAdoptionRecord::find_by_id(&fixture.database, a)
                .await
                .unwrap()
                .is_none(),
            "orphaned {label} adoption row must be deleted"
        );
    }
    for item_id in [prop_item_id, damaged_item_id] {
        let item = AiProposalItemRecord::find_by_id(&fixture.database, &item_id)
            .await
            .unwrap()
            .unwrap();
        assert!(item.protected_suggested_value.is_none());
        assert!(item.protected_rationale.is_none());
        assert!(item.source_references.is_none());
        assert!(item.protected_review_value.is_none());
    }

    // M1: artifact is now in cleanup_required, NOT deleted without external confirmation.
    assert_eq!(fixture.session_state(att_session).await, "deleting");
    let art_requested = AiAttachmentArtifactRecord::find_by_id(&fixture.database, &art_id)
        .await
        .unwrap()
        .expect("artifact must remain until confirmed external cleanup");
    assert_eq!(
        art_requested.cleanup_state.as_deref(),
        Some("cleanup_required")
    );
    assert!(
        AiAttachmentRecord::find_by_id(&fixture.database, &att_id)
            .await
            .unwrap()
            .is_some(),
        "attachment must remain while artifact cleanup is pending"
    );

    // Simulate confirmed external artifact cleanup, then confirmed attachment cleanup.
    let now = (fixture.clock.now() + LATER).unix_timestamp();
    AiAttachmentArtifactRecord::update_by_id(
        &fixture.database,
        &art_id,
        UpdateAiAttachmentArtifactRecordInput {
            blob_reference: Some(None),
            protected_content: Some(None),
            provider_kind: Some(None),
            provider_profile_id: Some(None),
            provider_reference: Some(None),
            provider_expires_at: Some(None),
            cleanup_state: Some(Some("complete".to_owned())),
            cleanup_generation: Some(Some(1)),
            cleanup_lease_expires_at: Some(None),
            cleanup_next_attempt_at: Some(None),
            deleted_at: Some(Some(now)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let after_art = prune_sum(&fixture, &fixture.database, LATER, 2).await;
    assert_eq!(after_art.sessions_failed, 0, "{after_art:?}");
    assert!(
        AiAttachmentArtifactRecord::find_by_id(&fixture.database, &art_id)
            .await
            .unwrap()
            .is_none(),
        "confirmed artifact row should be deleted"
    );
    let att_req = AiAttachmentRecord::find_by_id(&fixture.database, &att_id)
        .await
        .unwrap()
        .expect("attachment should now be awaiting its own confirmed cleanup");
    assert_eq!(att_req.quarantine_state, "deleting");

    AiAttachmentRecord::update_by_id(
        &fixture.database,
        &att_id,
        UpdateAiAttachmentRecordInput {
            blob_reference: Some(None),
            quarantine_blob_reference: Some(None),
            quarantine_state: Some("deleted".to_owned()),
            processing_state: Some("complete".to_owned()),
            cleanup_generation: Some(Some(1)),
            cleanup_lease_expires_at: Some(None),
            cleanup_next_attempt_at: Some(None),
            deleted_at: Some(Some(now)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let final_report = prune_sum(&fixture, &fixture.database, LATER, 4).await;
    assert_eq!(final_report.sessions_failed, 0, "{final_report:?}");
    assert_eq!(fixture.session_state(att_session).await, "deleted");
    assert!(
        AiAttachmentRecord::find_by_id(&fixture.database, &att_id)
            .await
            .unwrap()
            .is_none()
    );
}

/// Covers remaining phase-table entities (hidden provider-session binding,
/// hidden subscription waiter, hidden message block, hidden run, hidden
/// retention policy, hidden session) and D1 operator warning in every failure
/// and Forbidden case (#1568).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_hidden_provider_binding_waiter_blocks_runs_and_d1_warnings() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    // 1. Hidden provider-session binding on a deleting session.
    let binding_session = fixture.open_session().await;
    let binding_id = seed_provider_binding(&fixture, binding_session).await;
    fixture.delete_session(binding_session).await;

    // 2. Hidden subscription waiter on a deleting session.
    let waiter_session = fixture.open_session().await;
    let (waiter_id, adoption_id) =
        seed_purged_waiter_and_adoption(&fixture, waiter_session, "adopted", "consumed", true)
            .await;
    fixture.delete_session(waiter_session).await;

    // 3. Hidden message block and hidden run on deleting sessions (D1: warns on sessions_failed).
    let (block_lease, _, _) = fixture.stage_executing_tool("high_impact").await;
    let block_session = block_lease.session_id().0;
    fixture
        .close_run_alone(block_lease.run_id().0, "completed")
        .await;
    let block_msg = fixture
        .ensure_user_message(block_session, block_lease.run_id().0)
        .await;
    let block_id = Uuid::new_v4();
    AiMessageBlockRecord::insert(
        &fixture.database,
        CreateAiMessageBlockRecordInput {
            id: block_id,
            message_id: block_msg,
            block_index: 0,
            block_kind: "text".to_owned(),
            protected_content: serde_json::json!({"c": "block"}),
            byte_count: 5,
            line_count: 1,
        },
    )
    .await
    .unwrap();
    fixture
        .set(
            "graphql_orm_ai_messages",
            block_msg,
            "protected_preview = '{}'",
        )
        .await;
    fixture
        .set("graphql_orm_ai_sessions", block_session, "message_head = 1")
        .await;
    fixture.delete_session(block_session).await;

    let (run_lease, _, _) = fixture.stage_executing_tool("high_impact").await;
    let run_session = run_lease.session_id().0;
    let hidden_run_id = run_lease.run_id().0;
    fixture.close_run_alone(hidden_run_id, "completed").await;
    let run_msg = fixture
        .ensure_user_message(run_session, hidden_run_id)
        .await;
    AiMessageBlockRecord::insert(
        &fixture.database,
        CreateAiMessageBlockRecordInput {
            id: Uuid::new_v4(),
            message_id: run_msg,
            block_index: 0,
            block_kind: "text".to_owned(),
            protected_content: serde_json::json!({"c": "run-block"}),
            byte_count: 9,
            line_count: 1,
        },
    )
    .await
    .unwrap();
    fixture
        .set(
            "graphql_orm_ai_messages",
            run_msg,
            "protected_preview = '{}'",
        )
        .await;
    fixture
        .set("graphql_orm_ai_sessions", run_session, "message_head = 1")
        .await;
    fixture.delete_session(run_session).await;

    // Run under row policy hiding binding, waiter, message block, and run.
    let hidden = HiddenRows::default();
    hidden.hide("AiProviderSessionBindingRecord", binding_id);
    hidden.hide("AiSubscriptionWaiterRecord", waiter_id);
    hidden.hide("AiMessageBlockRecord", block_id);
    hidden.hide("AiRunRecord", hidden_run_id);
    let guarded = hidden.guard(&fixture.database);

    // Run enough passes to drain inbox/tool payloads and reach Phase 7 (messages),
    // where the hidden message block and hidden run fail their sessions.
    let (report_hidden, logs_hidden) = prune_capturing_warnings(&fixture, &guarded, LATER, 3).await;
    assert_eq!(
        report_hidden.deleting_sessions_finalized, 0,
        "{report_hidden:?}"
    );
    assert!(
        report_hidden.sessions_failed >= 2,
        "hidden message block and hidden run should count as failed sessions: {report_hidden:?}"
    );
    assert!(
        logs_hidden
            .iter()
            .any(|l| l.contains("orm_row_policy") && l.contains("cannot exclude row filtering")),
        "D1: operator warning must fire when hidden rows cause sessions_failed: {logs_hidden:?}"
    );

    // D1: hidden retention policy (`sessions_not_ready`) must also emit warning.
    let policy_row = AiRetentionPolicyRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .unwrap()
        .remove(0);
    let hide_policy = HiddenRows::default();
    hide_policy.hide("AiRetentionPolicyRecord", policy_row.id);
    let (report_not_ready, logs_not_ready) =
        prune_capturing_warnings(&fixture, &hide_policy.guard(&fixture.database), LATER, 1).await;
    assert!(
        report_not_ready.sessions_not_ready >= 1,
        "{report_not_ready:?}"
    );
    assert!(
        logs_not_ready
            .iter()
            .any(|l| l.contains("orm_row_policy") && l.contains("cannot exclude row filtering")),
        "D1: operator warning must fire when hidden retention policy yields sessions_not_ready: {logs_not_ready:?}"
    );

    // D1: hidden AiSessionRecord fails the pass with Forbidden AND emits warning.
    let hide_session = HiddenRows::default();
    hide_session.hide("AiSessionRecord", binding_session);
    let (res, forbidden_logs) = capture_warnings_during(
        OrmAiSessionRetentionService::new(
            hide_session.guard(&fixture.database),
            Arc::new(FixedClock::new(fixture.clock.now() + LATER)),
            AiSessionRetentionLimits::default(),
        )
        .prune_session_content(None),
    )
    .await;
    let err = res.unwrap_err();
    assert!(matches!(err, AiError::Forbidden), "got {err:?}");
    assert!(
        forbidden_logs
            .iter()
            .any(|l| l.contains("orm_row_policy") && l.contains("cannot exclude row filtering")),
        "D1: operator warning must fire when pass fails with Forbidden: {forbidden_logs:?}"
    );

    // Unfiltered passes: waiter, block, and run sessions all finish and finalize;
    // provider-session binding moves to cleanup_required, waits for confirmed deletion, then finalizes.
    let step1 = prune_sum(&fixture, &fixture.database, LATER, 6).await;
    assert_eq!(step1.sessions_failed, 0, "{step1:?}");
    assert_eq!(fixture.session_state(waiter_session).await, "deleted");
    assert!(
        AiSubscriptionWaiterRecord::find_by_id(&fixture.database, &waiter_id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        AiSubscriptionWaitAdoptionRecord::find_by_id(&fixture.database, &adoption_id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(fixture.session_state(block_session).await, "deleted");
    assert_eq!(fixture.session_state(run_session).await, "deleted");

    let binding = AiProviderSessionBindingRecord::find_by_id(&fixture.database, &binding_id)
        .await
        .unwrap()
        .expect("provider binding must stay until confirmed provider deletion");
    assert_eq!(binding.state, "cleanup_required");
    assert_eq!(fixture.session_state(binding_session).await, "deleting");

    let now = (fixture.clock.now() + LATER).unix_timestamp();
    AiProviderSessionBindingRecord::update_by_id(
        &fixture.database,
        &binding_id,
        UpdateAiProviderSessionBindingRecordInput {
            state: Some("deleted".to_owned()),
            protected_cursor: Some(None),
            provider_absence_observed_at: Some(Some(now)),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let step2 = prune_sum(&fixture, &fixture.database, LATER, 4).await;
    assert_eq!(step2.sessions_failed, 0, "{step2:?}");
    assert_eq!(fixture.session_state(binding_session).await, "deleted");
}

/// D2: an active session on a filtered handle is counted in
/// `raw_checkpoint_purges_blocked` ONLY when it actually has expired checkpoint
/// candidates to purge—not when it has no runs or only fresh checkpoints.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_active_session_empty_or_fresh_not_counted_as_checkpoint_blocked() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    let empty_session = fixture.open_session().await;
    let active_with_run = fixture.open_session().await;
    let (_, checkpoint_id) = fixture.retried_run(active_with_run).await;

    let policy = HiddenRows::default();
    let guarded = policy.guard(&fixture.database);

    // At current time (before raw retention cutoff), neither session has expired checkpoints.
    let (fresh_report, fresh_logs) =
        prune_capturing_warnings(&fixture, &guarded, Duration::ZERO, 1).await;
    assert_eq!(fresh_report.sessions_scanned, 2, "{fresh_report:?}");
    assert_eq!(fresh_report.sessions_failed, 0, "{fresh_report:?}");
    assert_eq!(
        fresh_report.raw_checkpoint_purges_blocked, 0,
        "D2: empty/fresh active sessions must not count as checkpoint-blocked: {fresh_report:?}"
    );
    assert!(
        fresh_logs.iter().any(|l| l.contains("orm_row_policy")),
        "D1: misconfigured filtered handle still warns once per pass: {fresh_logs:?}"
    );

    // Once the raw retention cutoff passes, ONLY `active_with_run` (not `empty_session`)
    // is counted as `raw_checkpoint_purges_blocked`.
    let (expired_report, _) = prune_capturing_warnings(&fixture, &guarded, LATER, 1).await;
    assert_eq!(expired_report.sessions_failed, 0, "{expired_report:?}");
    assert_eq!(
        expired_report.raw_checkpoint_purges_blocked, 1,
        "D2: only the active session with an expired checkpoint counts as blocked: {expired_report:?}"
    );
    assert!(fixture.checkpoint_exists(checkpoint_id).await);
    assert_eq!(fixture.session_state(empty_session).await, "active");
}

/// N1: dropping the `eligible_call_ids` half of `linked_row_is_missing` in
/// `reconcile_leftovers.rs` must fail a test. A terminal run that still carries
/// a `lease_owner` is in `terminal_runs` (so its expired completed tool call is
/// in `eligible_call_ids`) but NOT in `closed_runs` (so it is not in
/// `selected_call_ids`). Hiding its step under a row policy must block cleanly
/// (`sessions_failed == 0`, `raw_payload_purges_blocked == 1`) without mutating
/// a sibling closed run's prepared native approval candidate.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_eligible_call_ids_check_blocks_when_terminal_leased_run_step_hidden() {
    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    // Run 1: closed run with a prepared native approval candidate that step 1
    // would abandon if `linked_row_is_missing` missed Run 2's hidden step.
    let (closed_lease, cand_call_id, _) = fixture.stage_prepared_native_approval().await;
    let session_id = closed_lease.session_id().0;
    fixture
        .close_run_alone(closed_lease.run_id().0, "failed")
        .await;

    // Run 2 in the SAME active session: terminal (`completed`) but still has a
    // `lease_owner`, so it is in `terminal_runs` (not `closed_runs`), with an
    // expired completed tool call whose step we hide.
    let now = fixture.clock.now().unix_timestamp();
    let leased_run_id = Uuid::new_v4();
    let leased_call_id = Uuid::new_v4();
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: leased_run_id,
            session_id,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::to_value(fixture.principal.reference()).unwrap(),
            state: "completed".to_owned(),
            attempt_id: None,
            lease_owner: Some("stale-worker".to_owned()),
            lease_generation: 1,
            lease_expires_at: Some(now + 60),
            lease_heartbeat_at: None,
            retry_count: 0,
            next_attempt_at: None,
            latest_checkpoint_id: None,
            error_code: None,
            cancellation_request_id: None,
            cancellation_requested_at: None,
            recovery_examined_at: 0,
        },
    )
    .await
    .unwrap();
    AiToolCallRecord::insert(
        &fixture.database,
        CreateAiToolCallRecordInput {
            id: leased_call_id,
            run_id: leased_run_id,
            provider_call_key: format!("leased-key-{leased_call_id}"),
            provider_call_id: format!("leased-call-{leased_call_id}"),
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
            protected_arguments: Some(serde_json::json!({"a": 1})),
            argument_hash: "a".repeat(64),
            protected_result: Some(serde_json::json!({"r": 1})),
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
            lease_generation: 1,
            state: "completed".to_owned(),
            completed_at: Some(now - 90),
        },
    )
    .await
    .unwrap();
    AiRunStepRecord::insert(
        &fixture.database,
        CreateAiRunStepRecordInput {
            id: leased_call_id,
            run_id: leased_run_id,
            step_index: 0,
            step_kind: "application_tool".to_owned(),
            state: "completed".to_owned(),
            lease_generation: 1,
            error_code: None,
            started_at: Some(now - 100),
            finished_at: Some(now - 90),
        },
    )
    .await
    .unwrap();
    // Ensure Run 2 has lease_owner set (confirming it stays out of closed_runs).
    assert!(
        AiRunRecord::find_by_id(&fixture.database, &leased_run_id)
            .await
            .unwrap()
            .unwrap()
            .lease_owner
            .is_some()
    );
    let _ = RUNS;

    let before_cand =
        AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &cand_call_id.0)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(before_cand.state, "prepared");

    let hidden = HiddenRows::default();
    hidden.hide("AiRunStepRecord", leased_call_id);
    let (report, _) =
        prune_capturing_warnings(&fixture, &hidden.guard(&fixture.database), LATER, 1).await;
    assert_eq!(
        report.sessions_failed, 0,
        "N1: missing step of eligible_call_ids row must block cleanly, not fail: {report:?}"
    );
    assert_eq!(
        report.raw_payload_purges_blocked, 1,
        "N1: must report raw_payload_purges_blocked: {report:?}"
    );
    let during_cand =
        AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &cand_call_id.0)
            .await
            .unwrap()
            .unwrap();
    assert_eq!(
        during_cand.state, "prepared",
        "N1: sibling prepared candidate must not be abandoned when eligible_call_ids step is hidden"
    );
    assert_eq!(during_cand.row_version, before_cand.row_version);
}

/// Real PostgreSQL RLS regression test for M1 (hidden attachment artifact) and
/// M2 (hidden proposal item), plus D2 (empty active session under RLS) (#1568).
#[cfg(feature = "postgres")]
#[tokio::test]
#[ignore = "uses test-owned disposable PostgreSQL container"]
async fn database_parity_postgres_rls_hidden_proposal_item_and_artifact_never_leak() {
    use graphql_orm::WriteBackend as _;

    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;

    // Empty active session for D2 under real RLS.
    let empty_active = fixture.open_session().await;

    // M2 session: proposal with item.
    let (prop_lease, _, _) = fixture.stage_executing_tool("high_impact").await;
    let prop_session = prop_lease.session_id().0;
    fixture
        .close_run_alone(prop_lease.run_id().0, "failed")
        .await;
    let (prop_id, prop_item_id) =
        seed_proposal_with_item(&fixture, prop_session, prop_lease.run_id().0, false).await;
    fixture.delete_session(prop_session).await;

    // M1 session: attachment with artifact.
    let (att_lease, _, _) = fixture.stage_executing_tool("high_impact").await;
    let att_session = att_lease.session_id().0;
    fixture
        .close_run_alone(att_lease.run_id().0, "failed")
        .await;
    let (att_id, art_id) = seed_attachment_with_artifact(&fixture, att_session, None).await;
    fixture.delete_session(att_session).await;

    let pool = fixture.database.pool();
    for statement in [
        "CREATE ROLE ai_rls_m1m2 LOGIN PASSWORD 'pw' NOSUPERUSER NOBYPASSRLS",
        "GRANT USAGE ON SCHEMA public TO ai_rls_m1m2",
        "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO ai_rls_m1m2",
        "ALTER TABLE graphql_orm_ai_proposal_items ENABLE ROW LEVEL SECURITY",
        "ALTER TABLE graphql_orm_ai_attachment_artifacts ENABLE ROW LEVEL SECURITY",
    ] {
        AiOrmBackend::execute_with_binds(pool, statement, &[])
            .await
            .unwrap_or_else(|error| panic!("{statement}: {error}"));
    }
    let role_url = fixture._server.connection_url().replacen(
        &format!("{}:{}@", fixture._server.user, fixture._server.password),
        "ai_rls_m1m2:pw@",
        1,
    );
    let role_db = Database::<AiOrmBackend>::connect_postgres(role_url)
        .await
        .unwrap();

    let (rls_report, rls_logs) = prune_capturing_warnings(&fixture, &role_db, LATER, 2).await;
    assert_eq!(rls_report.sessions_failed, 0, "{rls_report:?}");
    assert_eq!(rls_report.deleting_sessions_finalized, 0, "{rls_report:?}");
    assert_eq!(
        rls_report.raw_checkpoint_purges_blocked, 0,
        "D2: empty active session must not count as checkpoint-blocked under RLS: {rls_report:?}"
    );
    assert!(
        rls_report.proposal_payload_purges_blocked >= 1,
        "{rls_report:?}"
    );
    assert!(
        rls_report.attachment_cleanups_blocked >= 1,
        "{rls_report:?}"
    );
    assert!(
        rls_logs.iter().any(|l| l.contains("database_row_security")),
        "D1: RLS pass must warn with database_row_security: {rls_logs:?}"
    );
    assert!(
        AiProposalRecord::find_by_id(&fixture.database, &prop_id)
            .await
            .unwrap()
            .unwrap()
            .payload_purged_at
            .is_none()
    );
    assert!(
        AiAttachmentRecord::find_by_id(&fixture.database, &att_id)
            .await
            .unwrap()
            .is_some()
    );

    // Disable RLS: proposal session finishes and finalizes; artifact cleanup is requested.
    for statement in [
        "ALTER TABLE graphql_orm_ai_proposal_items DISABLE ROW LEVEL SECURITY",
        "ALTER TABLE graphql_orm_ai_attachment_artifacts DISABLE ROW LEVEL SECURITY",
    ] {
        AiOrmBackend::execute_with_binds(pool, statement, &[])
            .await
            .unwrap();
    }
    let after = prune_sum(&fixture, &role_db, LATER, 6).await;
    assert_eq!(after.sessions_failed, 0, "{after:?}");
    assert_eq!(fixture.session_state(prop_session).await, "deleted");
    assert_eq!(fixture.session_state(empty_active).await, "active");
    let item = AiProposalItemRecord::find_by_id(&fixture.database, &prop_item_id)
        .await
        .unwrap()
        .unwrap();
    assert!(item.protected_suggested_value.is_none());
    let art = AiAttachmentArtifactRecord::find_by_id(&fixture.database, &art_id)
        .await
        .unwrap()
        .expect("artifact must await confirmed external cleanup");
    assert_eq!(art.cleanup_state.as_deref(), Some("cleanup_required"));
    assert_eq!(fixture.session_state(att_session).await, "deleting");
}

/// F1: `AiProposalRecord.item_count` is the logical item count of the proposal
/// payload; `accept_edited` updates `item_count` without modifying
/// `AiProposalItemRecord` rows. Retention must still purge both proposal and
/// item content and finalize the deleting session when `item_count` differs
/// from the number of materialized item rows (higher or lower, unpurged or
/// already-purged parent).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_accept_edited_proposal_item_count_mismatch_still_purges_and_finalizes() {
    for (state, edited_item_count, already_purged_parent) in [
        ("applied", 2_i64, false),
        ("applied", 2_i64, true),
        ("expired", 3_i64, false),
        ("applied", 0_i64, false),
    ] {
        let fixture = PurgeFixture::new().await;
        fixture.ensure_retention_policy().await;
        let (lease, _, _) = fixture.stage_executing_tool("high_impact").await;
        fixture.close_run_alone(lease.run_id().0, "failed").await;
        let session_id = lease.session_id().0;
        let (proposal_id, item_id) = seed_proposal_with_item(
            &fixture,
            session_id,
            lease.run_id().0,
            already_purged_parent,
        )
        .await;
        fixture
            .set(
                "graphql_orm_ai_proposals",
                proposal_id,
                &format!("state = '{state}', item_count = {edited_item_count}"),
            )
            .await;
        fixture.delete_session(session_id).await;

        let report = prune_sum(&fixture, &fixture.database, LATER, 6).await;
        assert_eq!(
            report.sessions_failed, 0,
            "F1 (state={state}, item_count={edited_item_count}, purged={already_purged_parent}): {report:?}"
        );
        assert_eq!(
            fixture.session_state(session_id).await,
            "deleted",
            "F1: session must finalize (state={state}, item_count={edited_item_count}, purged={already_purged_parent})"
        );
        let proposal = AiProposalRecord::find_by_id(&fixture.database, &proposal_id)
            .await
            .unwrap()
            .unwrap();
        assert!(proposal.payload_purged_at.is_some());
        assert!(proposal.protected_payload.is_none());
        assert!(proposal.source_references.is_none());
        let item = AiProposalItemRecord::find_by_id(&fixture.database, &item_id)
            .await
            .unwrap()
            .unwrap();
        assert!(item.protected_suggested_value.is_none());
        assert!(item.protected_rationale.is_none());
        assert!(item.source_references.is_none());
        assert!(item.protected_review_value.is_none());
    }
}

async fn seed_stored_provider_response(
    fixture: &PurgeFixture,
    session_id: Uuid,
    cleanup_state: &str,
) -> Uuid {
    let id = Uuid::new_v4();
    let now = fixture.clock.now().unix_timestamp();
    AiStoredProviderResponseRecord::insert(
        &fixture.database,
        CreateAiStoredProviderResponseRecordInput {
            id,
            session_id,
            provider_kind: "openai".to_owned(),
            provider_profile_id: "default".to_owned(),
            provider_response_id: format!("resp_{id}"),
            cleanup_state: cleanup_state.to_owned(),
            cleanup_generation: 0,
            cleanup_lease_expires_at: None,
            cleanup_next_attempt_at: (cleanup_state != "retained").then_some(now),
            provider_delete_requested_at: None,
            provider_delete_attempts: 0,
        },
    )
    .await
    .unwrap();
    id
}

async fn seed_messages_with_blocks(
    fixture: &PurgeFixture,
    session_id: Uuid,
    run_id: Uuid,
) -> ([Uuid; 2], [Uuid; 2]) {
    let now = fixture.clock.now().unix_timestamp();
    let first = fixture.ensure_user_message(session_id, run_id).await;
    let second = Uuid::new_v4();
    AiMessageRecord::insert(
        &fixture.database,
        CreateAiMessageRecordInput {
            id: second,
            session_id,
            sequence: 2,
            message_role: "assistant".to_owned(),
            author_principal_kind: None,
            author_subject: None,
            client_message_id: None,
            content_hash: Some("1".repeat(64)),
            run_id: Some(run_id),
            provider_kind: None,
            provider_model: None,
            protected_preview: Some(serde_json::json!({"preview": "assistant"})),
            block_count: 1,
            completion_state: "complete".to_owned(),
            finalized_at: Some(now),
            content_purged_at: None,
        },
    )
    .await
    .unwrap();
    let mut block_ids = [Uuid::nil(); 2];
    for (idx, msg_id) in [first, second].into_iter().enumerate() {
        let block_id = Uuid::new_v4();
        AiMessageBlockRecord::insert(
            &fixture.database,
            CreateAiMessageBlockRecordInput {
                id: block_id,
                message_id: msg_id,
                block_index: 0,
                block_kind: "text".to_owned(),
                protected_content: serde_json::json!({"text": "protected-block"}),
                byte_count: 15,
                line_count: 1,
            },
        )
        .await
        .unwrap();
        block_ids[idx] = block_id;
    }
    fixture
        .set(
            "graphql_orm_ai_messages",
            first,
            "protected_preview = '{\"preview\":\"user\"}'",
        )
        .await;
    fixture
        .set("graphql_orm_ai_sessions", session_id, "message_head = 2")
        .await;
    ([first, second], block_ids)
}

async fn simulate_external_cleanup_workers(fixture: &PurgeFixture) {
    let now = (fixture.clock.now() + LATER).unix_timestamp();
    for artifact in AiAttachmentArtifactRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .unwrap()
    {
        if artifact.cleanup_state.as_deref() == Some("cleanup_required") {
            AiAttachmentArtifactRecord::update_by_id(
                &fixture.database,
                &artifact.id,
                UpdateAiAttachmentArtifactRecordInput {
                    blob_reference: Some(None),
                    protected_content: Some(None),
                    provider_kind: Some(None),
                    provider_profile_id: Some(None),
                    provider_reference: Some(None),
                    provider_expires_at: Some(None),
                    cleanup_state: Some(Some("complete".to_owned())),
                    cleanup_generation: Some(Some(1)),
                    cleanup_lease_expires_at: Some(None),
                    cleanup_next_attempt_at: Some(None),
                    deleted_at: Some(Some(now)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
    }
    for attachment in AiAttachmentRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .unwrap()
    {
        if attachment.quarantine_state == "deleting" {
            AiAttachmentRecord::update_by_id(
                &fixture.database,
                &attachment.id,
                UpdateAiAttachmentRecordInput {
                    blob_reference: Some(None),
                    quarantine_blob_reference: Some(None),
                    quarantine_state: Some("deleted".to_owned()),
                    processing_state: Some("complete".to_owned()),
                    cleanup_generation: Some(Some(1)),
                    cleanup_lease_expires_at: Some(None),
                    cleanup_next_attempt_at: Some(None),
                    deleted_at: Some(Some(now)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
    }
    for binding in AiProviderSessionBindingRecord::query(fixture.database.pool())
        .fetch_all()
        .await
        .unwrap()
    {
        if binding.state == "cleanup_required" {
            AiProviderSessionBindingRecord::update_by_id(
                &fixture.database,
                &binding.id,
                UpdateAiProviderSessionBindingRecordInput {
                    state: Some("deleted".to_owned()),
                    protected_cursor: Some(None),
                    provider_absence_observed_at: Some(Some(now)),
                    ..Default::default()
                },
            )
            .await
            .unwrap();
        }
    }
}

/// F2 / G1: every read-only SQL audit query documented in
/// `docs/session-retention.md` runs verbatim on both SQLite and PostgreSQL,
/// returns zero false positives on active, archived, deleting (before and
/// mid-purge), and cleanly purged `deleted` sessions, and returns the exact
/// leftover rows of already-`deleted` sessions (and orphaned artifacts).
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable PostgreSQL container"
)]
async fn database_parity_documented_deleted_session_audit_queries_return_exact_leftovers() {
    use std::collections::BTreeSet;

    let doc = include_str!("../../../docs/session-retention.md");
    let section = doc
        .split("#### Auditing leftovers of sessions already finalized to `deleted`")
        .nth(1)
        .expect("audit section heading must exist")
        .split("#### What to do with the audit results")
        .next()
        .expect("follow-up heading must exist");
    let queries: Vec<&str> = section
        .split("```sql")
        .skip(1)
        .map(|chunk| chunk.split("```").next().unwrap().trim())
        .collect();
    assert_eq!(
        queries.len(),
        18,
        "expected exactly 18 documented SQL audit queries"
    );

    let fixture = PurgeFixture::new().await;
    fixture.ensure_retention_policy().await;
    let now = fixture.clock.now().unix_timestamp();

    // --- Control B: cleanly purged `deleted` sessions holding every row kind ---
    // Must produce 0 rows across all 18 queries after clean retention + workers,
    // including a released (`delete_required`) stored provider response and
    // purged message/inbox/proposal/tool/approval/candidate shells.
    let (clean_cand, _, _) = fixture.stage_prepared_native_approval().await;
    let (clean_appr, _, _) = fixture.stage_approval_wait().await;
    let (clean_lease, _, _) = fixture.stage_executing_tool("high_impact").await;
    fixture.write_turn(&clean_lease).await;
    fixture
        .close_run_alone(clean_cand.run_id().0, "completed")
        .await;
    fixture
        .close_run_alone(clean_appr.lease().run_id().0, "completed")
        .await;
    fixture
        .close_run_alone(clean_lease.run_id().0, "failed")
        .await;
    let clean_session = clean_lease.session_id().0;
    let (clean_msgs, _) =
        seed_messages_with_blocks(&fixture, clean_session, clean_lease.run_id().0).await;
    let _ = seed_proposal_with_item(&fixture, clean_session, clean_lease.run_id().0, false).await;
    let _ = seed_attachment_with_artifact(&fixture, clean_session, Some(clean_msgs[0])).await;
    let _ =
        seed_purged_waiter_and_adoption(&fixture, clean_session, "adopted", "consumed", true).await;
    let _ = seed_provider_binding(&fixture, clean_session).await;
    let _ = seed_stored_provider_response(&fixture, clean_session, "retained").await;
    AiContextCheckpointRecord::insert(
        &fixture.database,
        CreateAiContextCheckpointRecordInput {
            id: Uuid::new_v4(),
            session_id: clean_session,
            through_sequence: 1,
            source_hash: "clean-hash".to_owned(),
            token_estimate: 10,
            provider_kind: "local_harness".to_owned(),
            provider_model: "purge-test".to_owned(),
            protected_summary: serde_json::json!({"summary": "clean"}),
            invalidated_at: None,
        },
    )
    .await
    .unwrap();
    let clean_sessions = [
        clean_cand.session_id().0,
        clean_appr.lease().session_id().0,
        clean_session,
    ];
    for sid in clean_sessions {
        fixture.delete_session(sid).await;
    }
    for _ in 0..9 {
        let report = prune_sum(&fixture, &fixture.database, LATER, 1).await;
        assert_eq!(report.sessions_failed, 0, "{report:?}");
        simulate_external_cleanup_workers(&fixture).await;
    }
    for sid in clean_sessions {
        assert_eq!(fixture.session_state(sid).await, "deleted");
    }

    // --- Controls A1 (active), A2 (archived), A3 (deleting) holding every kind ---
    // None of these may trigger any of the 18 queries (before or mid-purge).
    let mut non_deleted_sessions = Vec::new();
    for state in ["active", "archived", "deleting"] {
        let (cand, _, _) = fixture.stage_prepared_native_approval().await;
        let (appr, _, _) = fixture.stage_approval_wait().await;
        let (lease, _, _) = fixture.stage_executing_tool("high_impact").await;
        fixture.write_turn(&lease).await;
        let s = lease.session_id().0;
        let r = lease.run_id().0;
        if state == "deleting" {
            fixture.close_run_alone(cand.run_id().0, "completed").await;
            fixture
                .close_run_alone(appr.lease().run_id().0, "completed")
                .await;
            fixture.close_run_alone(r, "failed").await;
        }
        let (msgs, _) = seed_messages_with_blocks(&fixture, s, r).await;
        let _ = seed_proposal_with_item(&fixture, s, r, false).await;
        let _ = seed_attachment_with_artifact(&fixture, s, Some(msgs[0])).await;
        let _ = seed_purged_waiter_and_adoption(&fixture, s, "adopted", "consumed", true).await;
        let _ = seed_provider_binding(&fixture, s).await;
        let _ = seed_stored_provider_response(&fixture, s, "retained").await;
        AiContextCheckpointRecord::insert(
            &fixture.database,
            CreateAiContextCheckpointRecordInput {
                id: Uuid::new_v4(),
                session_id: s,
                through_sequence: 1,
                source_hash: format!("{state}-hash"),
                token_estimate: 10,
                provider_kind: "local_harness".to_owned(),
                provider_model: "purge-test".to_owned(),
                protected_summary: serde_json::json!({"summary": state}),
                invalidated_at: None,
            },
        )
        .await
        .unwrap();
        for sid in [cand.session_id().0, appr.lease().session_id().0, s] {
            match state {
                "active" => {}
                "archived" => {
                    fixture
                        .set(
                            "graphql_orm_ai_sessions",
                            sid,
                            "state = 'archived', deleted_at = NULL",
                        )
                        .await;
                }
                "deleting" => {
                    fixture.delete_session(sid).await;
                }
                _ => unreachable!(),
            }
            non_deleted_sessions.push((state, sid));
        }
    }

    // Verify zero false positives before any pass on active/archived/deleting + clean deleted.
    for (idx, sql) in queries.iter().enumerate() {
        let actual = crate::seeded_rows::query_first_column_uuids(&fixture.database, sql).await;
        assert!(
            actual.is_empty(),
            "documented audit query #{} had false positives on non-deleted / cleanly-deleted sessions: {actual:?}\nSQL:\n{sql}",
            idx + 1
        );
    }
    // Run one partial retention pass without workers so the `deleting` control is mid-purge.
    let mid_report = prune_sum(&fixture, &fixture.database, LATER, 1).await;
    assert_eq!(mid_report.sessions_failed, 0, "{mid_report:?}");
    for (idx, sql) in queries.iter().enumerate() {
        let actual = crate::seeded_rows::query_first_column_uuids(&fixture.database, sql).await;
        assert!(
            actual.is_empty(),
            "documented audit query #{} had false positives mid-purge: {actual:?}\nSQL:\n{sql}",
            idx + 1
        );
    }
    let _ = non_deleted_sessions;

    // --- Target: already-`deleted` sessions with leftovers of ALL 18 kinds ---
    let (del_cand, del_cand_call, _) = fixture.stage_prepared_native_approval().await;
    let (del_appr, del_appr_call, _) = fixture.stage_approval_wait().await;
    let del_approval_id = del_appr.approval_id().0;
    let (del_lease, del_tool_call, _) = fixture.stage_executing_tool("high_impact").await;
    let (_, del_checkpoint) = fixture.write_turn(&del_lease).await;
    let del_session = del_lease.session_id().0;
    let del_run = del_lease.run_id().0;
    let (del_msgs, del_msg_blocks) =
        seed_messages_with_blocks(&fixture, del_session, del_run).await;
    let (del_prop_unpurged, del_item_on_unpurged) =
        seed_proposal_with_item(&fixture, del_session, del_run, false).await;
    let (del_prop_purged_with_item, del_item_on_purged) =
        seed_proposal_with_item(&fixture, del_session, del_run, true).await;
    let (del_attachment, del_artifact_linked) =
        seed_attachment_with_artifact(&fixture, del_session, Some(del_msgs[0])).await;
    let (del_waiter_adopted, del_adoption_adopted) =
        seed_purged_waiter_and_adoption(&fixture, del_session, "adopted", "consumed", true).await;
    let (del_waiter_cancelled, del_adoption_cancelled) =
        seed_purged_waiter_and_adoption(&fixture, del_session, "cancelled", "cancelled", true)
            .await;
    let del_provider_binding = seed_provider_binding(&fixture, del_session).await;
    let del_stored_resp_retained =
        seed_stored_provider_response(&fixture, del_session, "retained").await;
    // Also seed a released (`delete_required`) response on the same `deleted`
    // session: Query 18 must NOT return it because it is already released to
    // the stored-response cleanup worker.
    let _del_stored_resp_released =
        seed_stored_provider_response(&fixture, del_session, "delete_required").await;
    let del_context_checkpoint = Uuid::new_v4();
    AiContextCheckpointRecord::insert(
        &fixture.database,
        CreateAiContextCheckpointRecordInput {
            id: del_context_checkpoint,
            session_id: del_session,
            through_sequence: 1,
            source_hash: "deleted-hash".to_owned(),
            token_estimate: 10,
            provider_kind: "local_harness".to_owned(),
            provider_model: "purge-test".to_owned(),
            protected_summary: serde_json::json!({"summary": "leftover"}),
            invalidated_at: None,
        },
    )
    .await
    .unwrap();
    // Orphaned artifact whose parent attachment row was deleted (Query 9).
    let (orphan_att, orphan_artifact) =
        seed_attachment_with_artifact(&fixture, del_session, None).await;
    crate::seeded_rows::execute(
        &fixture.database,
        &format!("DELETE FROM graphql_orm_ai_attachments WHERE id = '{orphan_att}'"),
    )
    .await;

    // Force all three target sessions to `deleted` (simulating an earlier release
    // finalizing around RLS-hidden rows).
    let target_sessions = [
        del_cand.session_id().0,
        del_appr.lease().session_id().0,
        del_session,
    ];
    for sid in target_sessions {
        fixture.delete_session(sid).await;
        fixture
            .set(
                "graphql_orm_ai_sessions",
                sid,
                &format!("state = 'deleted', title = '', deleted_at = {now}"),
            )
            .await;
    }

    let pool = fixture.database.pool();
    let target_run_ids: BTreeSet<Uuid> = AiRunRecord::query(pool)
        .fetch_all()
        .await
        .unwrap()
        .into_iter()
        .filter(|run| target_sessions.contains(&run.session_id))
        .map(|run| run.id)
        .collect();
    let expected_run_checkpoints: BTreeSet<Uuid> = AiRunCheckpointRecord::query(pool)
        .fetch_all()
        .await
        .unwrap()
        .into_iter()
        .filter(|cp| target_run_ids.contains(&cp.run_id))
        .map(|cp| cp.id)
        .collect();
    assert!(expected_run_checkpoints.contains(&del_checkpoint));

    let expected_session_events: BTreeSet<Uuid> = AiSessionEventRecord::query(pool)
        .fetch_all()
        .await
        .unwrap()
        .into_iter()
        .filter(|event| target_sessions.contains(&event.session_id))
        .map(|event| event.id)
        .collect();
    assert!(
        !expected_session_events.is_empty(),
        "target deleted sessions must include leftover session events"
    );

    let expected_inbox_events: BTreeSet<Uuid> = AiInboxEventRecord::query(pool)
        .fetch_all()
        .await
        .unwrap()
        .into_iter()
        .filter(|event| {
            event
                .session_id
                .is_some_and(|sid| target_sessions.contains(&sid))
                && (event.payload_purged_at.is_none() || event.protected_payload.is_some())
        })
        .map(|event| event.id)
        .collect();
    assert!(
        !expected_inbox_events.is_empty(),
        "target deleted sessions must include unpurged inbox events"
    );

    let expected_unpurged_messages: BTreeSet<Uuid> = AiMessageRecord::query(pool)
        .fetch_all()
        .await
        .unwrap()
        .into_iter()
        .filter(|msg| {
            target_sessions.contains(&msg.session_id)
                && (msg.content_purged_at.is_none()
                    || msg.protected_preview.is_some()
                    || msg.block_count != 0)
        })
        .map(|msg| msg.id)
        .collect();
    assert!(expected_unpurged_messages.contains(&del_msgs[0]));
    assert!(expected_unpurged_messages.contains(&del_msgs[1]));

    let expected_unpurged_calls: BTreeSet<Uuid> =
        [del_cand_call.0, del_appr_call.0, del_tool_call.0]
            .into_iter()
            .collect();
    let expected_by_query: [(&str, BTreeSet<Uuid>); 18] = [
        ("1. proposals", BTreeSet::from([del_prop_unpurged])),
        (
            "2. proposal_items",
            BTreeSet::from([del_item_on_unpurged, del_item_on_purged]),
        ),
        ("3. tool_calls", expected_unpurged_calls),
        ("4. approvals", BTreeSet::from([del_approval_id])),
        (
            "5. native_approval_candidates",
            BTreeSet::from([del_cand_call.0]),
        ),
        (
            "6. subscription_wait_adoptions",
            BTreeSet::from([del_adoption_adopted, del_adoption_cancelled]),
        ),
        ("7. attachments", BTreeSet::from([del_attachment])),
        (
            "8. attachment_artifacts (linked)",
            BTreeSet::from([del_artifact_linked]),
        ),
        (
            "9. attachment_artifacts (orphaned)",
            BTreeSet::from([orphan_artifact]),
        ),
        ("10. run_checkpoints", expected_run_checkpoints),
        (
            "11. context_checkpoints",
            BTreeSet::from([del_context_checkpoint]),
        ),
        ("12. messages (unpurged)", expected_unpurged_messages),
        (
            "13. message_blocks",
            BTreeSet::from([del_msg_blocks[0], del_msg_blocks[1]]),
        ),
        ("14. session_events", expected_session_events),
        ("15. inbox_events (unpurged)", expected_inbox_events),
        (
            "16. subscription_waiters",
            BTreeSet::from([del_waiter_adopted, del_waiter_cancelled]),
        ),
        (
            "17. provider_session_bindings",
            BTreeSet::from([del_provider_binding]),
        ),
        (
            "18. stored_provider_responses (retained)",
            BTreeSet::from([del_stored_resp_retained]),
        ),
    ];
    let _ = del_prop_purged_with_item;

    for (sql, (label, expected)) in queries.iter().zip(expected_by_query.iter()) {
        let actual: BTreeSet<Uuid> =
            crate::seeded_rows::query_first_column_uuids(&fixture.database, sql)
                .await
                .into_iter()
                .collect();
        assert_eq!(
            &actual, expected,
            "documented audit query `{label}` did not return the exact expected leftovers\nSQL:\n{sql}"
        );
    }
}
