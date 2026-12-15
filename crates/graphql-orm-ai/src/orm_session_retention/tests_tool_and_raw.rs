use std::sync::Arc;

use agql_auth::FixedClock;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;
use time::OffsetDateTime;
use uuid::Uuid;

use super::limits::AiSessionRetentionLimits;
use super::service::OrmAiSessionRetentionService;
use super::tests_support::*;
use crate::persistence::*;
use crate::{AiScope, AiSessionRetentionService};

#[tokio::test]
async fn deleting_session_tool_and_approval_payloads_precede_message_scrubbing() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, run_id) = seed_message(&database, session_id, "completed", false).await;
    let (call_id, approval_id) =
        seed_tool_call(&database, session_id, run_id, "completed", Some("consumed")).await;
    let checkpoint_ids = seed_run_checkpoints(&database, run_id, 1).await;
    mark_session_deleting(&database, session_id, 120).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let tool_pass = service
        .prune_session_content(None)
        .await
        .expect("retention should scrub terminal tool authority first");
    assert_eq!(tool_pass.sessions_changed, 1);
    assert_eq!(tool_pass.deleting_session_tool_payloads_purged, 1);
    assert_eq!(tool_pass.deleting_session_approval_payloads_purged, 1);
    assert_eq!(tool_pass.tool_payload_purges_blocked, 0);
    assert_eq!(tool_pass.message_contents_purged, 0);
    assert_eq!(
        tool_pass.deleting_session_run_checkpoint_references_cleared,
        0
    );
    assert_eq!(tool_pass.deleting_session_run_checkpoints_deleted, 0);
    let call = AiToolCallRecord::find_by_id(&database, &call_id)
        .await
        .expect("tool-call lookup should succeed")
        .expect("tool-call metadata should remain");
    assert_eq!(call.state, "completed");
    assert!(call.protected_arguments.is_none());
    assert!(call.protected_result.is_none());
    assert_eq!(call.payload_purged_at, Some(now().unix_timestamp()));
    assert_eq!(call.argument_hash, "argument-hash");
    let approval_id = approval_id.expect("approval should exist");
    let approval = AiApprovalRecord::find_by_id(&database, &approval_id)
        .await
        .expect("approval lookup should succeed")
        .expect("approval metadata should remain");
    assert_eq!(approval.state, "consumed");
    assert!(approval.protected_resource_bindings.is_none());
    assert!(approval.protected_action_preview.is_none());
    assert_eq!(approval.payload_purged_at, Some(now().unix_timestamp()));
    assert_eq!(approval.consumed_uses, 1);
    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("message lookup should succeed")
        .expect("message should remain");
    assert!(message.protected_preview.is_some());

    let message_pass = service
        .prune_session_content(None)
        .await
        .expect("later retention should scrub message content");
    assert_eq!(message_pass.deleting_session_tool_payloads_purged, 0);
    assert_eq!(message_pass.deleting_session_approval_payloads_purged, 0);
    assert_eq!(message_pass.message_contents_purged, 1);
    assert_eq!(
        message_pass.deleting_session_run_checkpoint_references_cleared,
        0
    );
    assert_eq!(message_pass.deleting_session_run_checkpoints_deleted, 0);

    let checkpoint_pass = service
        .prune_session_content(None)
        .await
        .expect("later retention should re-prove tombstones and purge checkpoints");
    assert_eq!(
        checkpoint_pass.deleting_session_run_checkpoint_references_cleared,
        1
    );
    assert_eq!(checkpoint_pass.deleting_session_run_checkpoints_deleted, 1);
    let checkpoints = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiRunCheckpointRecord>()
                    .filter(AiRunCheckpointRecordWhereInput {
                        id: Some(UuidFilter {
                            in_list: Some(checkpoint_ids),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("checkpoint proof should load");
    assert!(checkpoints.is_empty());
}

#[tokio::test]
async fn raw_payload_retention_purges_only_expired_orphaned_protected_checkpoints() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy_with_message_retention(&database, &scope, None).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, orphan_run_id) = seed_message(&database, session_id, "completed", false).await;
    let current_run_id = Uuid::new_v4();
    AiRunRecord::insert(
        &database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: current_run_id,
            session_id,
            input_message_id: message_id,
            principal_reference: serde_json::json!({"test": true}),
            state: "completed".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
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
    .expect("current-checkpoint run should seed");
    let final_run_id = Uuid::new_v4();
    AiRunRecord::insert(
        &database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: final_run_id,
            session_id,
            input_message_id: message_id,
            principal_reference: serde_json::json!({"test": true}),
            state: "completed".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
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
    .expect("final-output run should seed");
    let orphan =
        seed_protected_checkpoint_history(&database, session_id, orphan_run_id, false, true).await;
    let current =
        seed_protected_checkpoint_history(&database, session_id, current_run_id, true, true).await;
    let final_provider =
        seed_protected_checkpoint_history(&database, session_id, final_run_id, false, true).await;
    let final_checkpoint_id =
        seed_final_output_checkpoint(&database, session_id, final_run_id, &final_provider).await;
    let expired_call = seed_tool_call(&database, session_id, orphan_run_id, "completed", None)
        .await
        .0;
    bind_tool_call_to_checkpoint(&database, expired_call, &orphan).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("expired orphaned checkpoint retention should succeed");
    assert_eq!(report.sessions_changed, 1);
    assert_eq!(report.expired_tool_payloads_purged, 1);
    assert_eq!(report.expired_run_checkpoints_deleted, 2);
    assert_eq!(report.raw_checkpoint_purges_blocked, 0);
    assert!(
        AiRunCheckpointRecord::find_by_id(&database, &orphan.id)
            .await
            .expect("orphaned checkpoint lookup should succeed")
            .is_none()
    );
    assert!(
        AiRunCheckpointRecord::find_by_id(&database, &final_provider.id)
            .await
            .expect("final provider checkpoint lookup should succeed")
            .is_none()
    );
    assert!(
        AiRunCheckpointRecord::find_by_id(&database, &final_checkpoint_id)
            .await
            .expect("final output checkpoint lookup should succeed")
            .is_some()
    );
    let retained = AiRunCheckpointRecord::find_by_id(&database, &current.id)
        .await
        .expect("current checkpoint lookup should succeed")
        .expect("current protected checkpoint must remain");
    assert!(retained.protected_state.is_some());
    let current_run = AiRunRecord::find_by_id(&database, &current_run_id)
        .await
        .expect("current checkpoint run lookup should succeed")
        .expect("current checkpoint run should remain");
    assert_eq!(current_run.latest_checkpoint_id, Some(current.id));

    let replay = service
        .prune_session_content(None)
        .await
        .expect("expired checkpoint replay should be idempotent");
    assert_eq!(replay.sessions_changed, 0);
    assert_eq!(replay.expired_run_checkpoints_deleted, 0);
}

#[tokio::test]
async fn raw_checkpoint_retention_requires_exact_attempt_outcome_history() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy_with_message_retention(&database, &scope, None).await;
    let session_id = seed_session(&database, &scope).await;
    let (_, run_id) = seed_message(&database, session_id, "completed", false).await;
    let checkpoint =
        seed_protected_checkpoint_history(&database, session_id, run_id, false, false).await;
    let retention_now = OffsetDateTime::from_unix_timestamp(checkpoint.created_at + 90)
        .expect("blocked checkpoint retention clock should validate");
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(retention_now)),
        AiSessionRetentionLimits::default(),
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("missing outcome history should fail closed");
    assert_eq!(report.sessions_changed, 0);
    assert_eq!(report.expired_run_checkpoints_deleted, 0);
    assert_eq!(report.raw_checkpoint_purges_blocked, 1);
    assert!(
        AiRunCheckpointRecord::find_by_id(&database, &checkpoint.id)
            .await
            .expect("blocked checkpoint lookup should succeed")
            .is_some()
    );
}

/// The database stamps a checkpoint and the worker's clock stamps its attempt,
/// so a small difference between them is not a malformed row: the phase is
/// blocked and the session does not count as failed.
#[tokio::test]
async fn raw_checkpoint_retention_is_blocked_by_an_unproven_time_order() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy_with_message_retention(&database, &scope, None).await;
    let session_id = seed_session(&database, &scope).await;
    let (_, run_id) = seed_message(&database, session_id, "completed", false).await;
    let turn = seed_protected_checkpoint_history(&database, session_id, run_id, false, false).await;
    AiRunAttemptOutcomeRecord::insert(
        &database,
        CreateAiRunAttemptOutcomeRecordInput {
            attempt_id: turn.attempt_id,
            run_id,
            lease_generation: 1,
            worker_id: format!("checkpoint-retention-{run_id}"),
            final_state: "retry_scheduled".to_owned(),
            outcome_code: "provider_unavailable".to_owned(),
            provider_response_id: None,
            finished_at: turn.created_at - 1,
        },
    )
    .await
    .unwrap();
    let report = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    )
    .prune_session_content(None)
    .await
    .unwrap();
    assert_eq!(report.sessions_failed, 0, "{report:?}");
    assert_eq!(report.raw_checkpoint_purges_blocked, 1, "{report:?}");
    assert_eq!(report.expired_run_checkpoints_deleted, 0, "{report:?}");
}

/// A wait for a subscription ends its attempt while the run stays open. The
/// adoption checkpoint is written for that attempt afterwards, and the next
/// claim raises the run's generation (#1556). After any other end of the attempt
/// no such checkpoint can follow, whatever its time.
#[tokio::test]
async fn raw_checkpoint_retention_accepts_a_resumed_subscription_wait() {
    for (final_state, after_the_attempt, deleted) in [
        ("waiting_subscription", true, 2),
        ("failed", true, 0),
        ("failed", false, 0),
    ] {
        let database = database().await;
        let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
        seed_policy_with_message_retention(&database, &scope, None).await;
        let session_id = seed_session(&database, &scope).await;
        let (_, run_id) = seed_message(&database, session_id, "completed", false).await;
        let turn =
            seed_protected_checkpoint_history(&database, session_id, run_id, false, false).await;
        let call = seed_tool_call(&database, session_id, run_id, "completed", None)
            .await
            .0;
        bind_tool_call_to_checkpoint(&database, call, &turn).await;
        AiRunAttemptOutcomeRecord::insert(
            &database,
            CreateAiRunAttemptOutcomeRecordInput {
                attempt_id: turn.attempt_id,
                run_id,
                lease_generation: 1,
                worker_id: format!("checkpoint-retention-{run_id}"),
                final_state: final_state.to_owned(),
                outcome_code: "subscription_wait_registered".to_owned(),
                provider_response_id: None,
                finished_at: turn.created_at + if after_the_attempt { 0 } else { 60 },
            },
        )
        .await
        .unwrap();
        if after_the_attempt {
            wait_for_a_later_second().await;
        }
        let adopted = AiRunCheckpointRecord::insert(
            &database,
            CreateAiRunCheckpointRecordInput {
                id: Uuid::new_v4(),
                run_id,
                attempt_id: turn.attempt_id,
                lease_generation: 1,
                checkpoint_kind: "subscription_wait_adopted".to_owned(),
                provider_response_id: None,
                budget_reservation_id: turn.budget_reservation_id,
                assistant_message_id: None,
                protected_state: Some(serde_json::json!({"protected": "adoption"})),
                checkpoint_hash: "b".repeat(64),
            },
        )
        .await
        .unwrap();
        assert!(!after_the_attempt || adopted.created_at > turn.created_at);
        AiRunRecord::update_by_id(
            &database,
            &run_id,
            UpdateAiRunRecordInput {
                attempt_id: Some(Some(Uuid::new_v4())),
                lease_generation: Some(2),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let report = OrmAiSessionRetentionService::new(
            database.clone(),
            Arc::new(FixedClock::new(now())),
            AiSessionRetentionLimits::default(),
        )
        .prune_session_content(None)
        .await
        .unwrap();
        assert_eq!(
            report.sessions_failed, 0,
            "{final_state}, {after_the_attempt}: {report:?}"
        );
        assert_eq!(
            report.raw_checkpoint_purges_blocked,
            u32::from(deleted == 0),
            "{final_state}, {after_the_attempt}: {report:?}"
        );
        assert_eq!(
            report.expired_run_checkpoints_deleted, deleted,
            "{final_state}, {after_the_attempt}: {report:?}"
        );
    }
}

/// An approved call that another worker resumed carries a generation after that
/// of its turn. Nothing else moves a call away from its turn.
#[tokio::test]
async fn raw_checkpoint_retention_accepts_only_an_approved_call_of_a_later_generation() {
    for (case, approval, final_state, call_generation, run_generation, deleted) in [
        ("resumed", Some("consumed"), "waiting_approval", 2, 2, 1),
        (
            "resumed after a claim was given back",
            Some("consumed"),
            "waiting_approval",
            3,
            3,
            1,
        ),
        (
            "before its turn",
            Some("consumed"),
            "waiting_approval",
            0,
            2,
            0,
        ),
        (
            "above the run",
            Some("consumed"),
            "waiting_approval",
            2,
            1,
            0,
        ),
        ("without an approval", None, "waiting_approval", 2, 2, 0),
        (
            "without a wait",
            Some("consumed"),
            "retry_scheduled",
            2,
            2,
            0,
        ),
    ] {
        let database = database().await;
        let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
        seed_policy_with_message_retention(&database, &scope, None).await;
        let session_id = seed_session(&database, &scope).await;
        let (_, run_id) = seed_message(&database, session_id, "completed", false).await;
        let turn =
            seed_protected_checkpoint_history(&database, session_id, run_id, false, false).await;
        let call = seed_tool_call(&database, session_id, run_id, "completed", approval)
            .await
            .0;
        bind_tool_call_to_checkpoint(&database, call, &turn).await;
        AiRunAttemptOutcomeRecord::insert(
            &database,
            CreateAiRunAttemptOutcomeRecordInput {
                attempt_id: turn.attempt_id,
                run_id,
                lease_generation: 1,
                worker_id: format!("checkpoint-retention-{run_id}"),
                final_state: final_state.to_owned(),
                outcome_code: "test".to_owned(),
                provider_response_id: None,
                finished_at: turn.created_at,
            },
        )
        .await
        .unwrap();
        AiToolCallRecord::update_by_id(
            &database,
            &call,
            UpdateAiToolCallRecordInput {
                lease_generation: Some(call_generation),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        AiRunStepRecord::update_by_id(
            &database,
            &call,
            UpdateAiRunStepRecordInput {
                lease_generation: Some(call_generation),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        AiRunRecord::update_by_id(
            &database,
            &run_id,
            UpdateAiRunRecordInput {
                lease_generation: Some(run_generation),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let report = OrmAiSessionRetentionService::new(
            database.clone(),
            Arc::new(FixedClock::new(now())),
            AiSessionRetentionLimits::default(),
        )
        .prune_session_content(None)
        .await
        .unwrap();
        assert_eq!(report.sessions_failed, 0, "{case}: {report:?}");
        assert_eq!(report.expired_tool_payloads_purged, 1, "{case}: {report:?}");
        assert_eq!(
            report.expired_run_checkpoints_deleted, deleted,
            "{case}: {report:?}"
        );
        assert_eq!(
            report.raw_checkpoint_purges_blocked,
            u32::from(deleted == 0),
            "{case}: {report:?}"
        );
    }
}

#[tokio::test]
async fn raw_payload_retention_scrubs_only_age_expired_terminal_tool_authority() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy_with_message_retention(&database, &scope, None).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, run_id) = seed_message(&database, session_id, "completed", false).await;
    let expired =
        seed_tool_call(&database, session_id, run_id, "completed", Some("consumed")).await;
    let fresh_terminal =
        seed_tool_call_completed_seconds_ago(&database, session_id, run_id, "completed", None, 30)
            .await
            .0;
    let active_run_id = Uuid::new_v4();
    AiRunRecord::insert(
        &database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: active_run_id,
            session_id,
            input_message_id: message_id,
            principal_reference: serde_json::json!({"test": true}),
            state: "running".to_owned(),
            attempt_id: Some(Uuid::new_v4()),
            lease_owner: Some("active-retention-test".to_owned()),
            lease_generation: 1,
            lease_expires_at: Some(now().unix_timestamp() + 300),
            lease_heartbeat_at: Some(now().unix_timestamp()),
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
    .expect("active run should seed");
    let fresh = seed_tool_call(
        &database,
        session_id,
        active_run_id,
        "waiting_approval",
        Some("approved"),
    )
    .await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("raw payload retention should prune exact expired authority");
    assert_eq!(report.sessions_changed, 1);
    assert_eq!(report.expired_tool_payloads_purged, 1);
    assert_eq!(report.expired_approval_payloads_purged, 1);
    assert_eq!(report.raw_payload_purges_blocked, 0);
    assert_eq!(report.deleting_session_tool_payloads_purged, 0);
    assert_eq!(report.deleting_session_approval_payloads_purged, 0);

    let expired_call = AiToolCallRecord::find_by_id(&database, &expired.0)
        .await
        .expect("expired tool lookup should succeed")
        .expect("expired tool metadata should remain");
    assert!(expired_call.protected_arguments.is_none());
    assert!(expired_call.protected_result.is_none());
    assert_eq!(expired_call.payload_purged_at, Some(now().unix_timestamp()));
    let expired_approval = AiApprovalRecord::find_by_id(
        &database,
        &expired.1.expect("expired approval should exist"),
    )
    .await
    .expect("expired approval lookup should succeed")
    .expect("expired approval metadata should remain");
    assert!(expired_approval.protected_resource_bindings.is_none());
    assert!(expired_approval.protected_action_preview.is_none());
    assert_eq!(
        expired_approval.payload_purged_at,
        Some(now().unix_timestamp())
    );

    let fresh_terminal_call = AiToolCallRecord::find_by_id(&database, &fresh_terminal)
        .await
        .expect("fresh terminal tool lookup should succeed")
        .expect("fresh terminal tool should remain");
    assert!(fresh_terminal_call.protected_arguments.is_some());
    assert!(fresh_terminal_call.protected_result.is_some());
    assert!(fresh_terminal_call.payload_purged_at.is_none());

    let fresh_call = AiToolCallRecord::find_by_id(&database, &fresh.0)
        .await
        .expect("fresh tool lookup should succeed")
        .expect("fresh tool should remain");
    assert!(fresh_call.protected_arguments.is_some());
    assert!(fresh_call.protected_result.is_none());
    assert!(fresh_call.payload_purged_at.is_none());
    let fresh_approval =
        AiApprovalRecord::find_by_id(&database, &fresh.1.expect("fresh approval should exist"))
            .await
            .expect("fresh approval lookup should succeed")
            .expect("fresh approval should remain");
    assert!(fresh_approval.protected_resource_bindings.is_some());
    assert!(fresh_approval.protected_action_preview.is_some());
    assert!(fresh_approval.payload_purged_at.is_none());
}

#[tokio::test]
async fn raw_payload_lookahead_blocks_the_complete_session_proof() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy_with_message_retention(&database, &scope, None).await;
    let session_id = seed_session(&database, &scope).await;
    let (_, run_id) = seed_message(&database, session_id, "completed", false).await;
    let first = seed_tool_call(&database, session_id, run_id, "completed", None)
        .await
        .0;
    let second = seed_tool_call(&database, session_id, run_id, "completed", None)
        .await
        .0;
    let limits = AiSessionRetentionLimits::default()
        .with_tool_payload_limits(1, 100)
        .expect("raw tool lookahead limit should validate");
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        limits,
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("over-bound raw payloads should remain closed");
    assert_eq!(report.sessions_changed, 0);
    assert_eq!(report.raw_payload_purges_blocked, 1);
    assert_eq!(report.tool_payload_purges_blocked, 0);
    assert_eq!(report.expired_tool_payloads_purged, 0);
    for call_id in [first, second] {
        let call = AiToolCallRecord::find_by_id(&database, &call_id)
            .await
            .expect("tool-call lookup should succeed")
            .expect("over-bound raw tool call should remain");
        assert!(call.protected_arguments.is_some());
        assert!(call.protected_result.is_some());
        assert!(call.payload_purged_at.is_none());
    }
}

#[tokio::test]
async fn active_tool_authority_blocks_deleting_session_payload_retention() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (message_id, run_id) = seed_message(&database, session_id, "completed", false).await;
    let (call_id, approval_id) = seed_tool_call(
        &database,
        session_id,
        run_id,
        "waiting_approval",
        Some("approved"),
    )
    .await;
    AiRunRecord::update_by_id(
        &database,
        &run_id,
        UpdateAiRunRecordInput {
            state: Some("waiting_approval".to_owned()),
            ..Default::default()
        },
    )
    .await
    .expect("run should update")
    .expect("run should exist");
    mark_session_deleting(&database, session_id, 120).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("active tool authority should remain closed");
    assert_eq!(report.sessions_changed, 0);
    assert_eq!(report.tool_payload_purges_blocked, 1);
    assert_eq!(report.deleting_session_tool_payloads_purged, 0);
    assert_eq!(report.message_contents_purged, 0);
    let call = AiToolCallRecord::find_by_id(&database, &call_id)
        .await
        .expect("tool-call lookup should succeed")
        .expect("active tool call should remain");
    assert!(call.protected_arguments.is_some());
    assert!(call.payload_purged_at.is_none());
    let approval =
        AiApprovalRecord::find_by_id(&database, &approval_id.expect("approval should exist"))
            .await
            .expect("approval lookup should succeed")
            .expect("active approval should remain");
    assert!(approval.protected_action_preview.is_some());
    assert!(approval.payload_purged_at.is_none());
    let message = AiMessageRecord::find_by_id(&database, &message_id)
        .await
        .expect("message lookup should succeed")
        .expect("message should remain");
    assert!(message.protected_preview.is_some());
}

#[tokio::test]
async fn tool_lookahead_blocks_the_whole_deleting_session_set() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (_, run_id) = seed_message(&database, session_id, "completed", false).await;
    let first = seed_tool_call(&database, session_id, run_id, "completed", None)
        .await
        .0;
    let second = seed_tool_call(&database, session_id, run_id, "completed", None)
        .await
        .0;
    mark_session_deleting(&database, session_id, 120).await;
    let limits = AiSessionRetentionLimits::default()
        .with_tool_payload_limits(1, 100)
        .expect("tool lookahead limit should validate");
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        limits,
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("over-bound tools should remain closed");
    assert_eq!(report.sessions_changed, 0);
    assert_eq!(report.tool_payload_purges_blocked, 1);
    assert_eq!(report.deleting_session_tool_payloads_purged, 0);
    for call_id in [first, second] {
        let call = AiToolCallRecord::find_by_id(&database, &call_id)
            .await
            .expect("tool-call lookup should succeed")
            .expect("over-bound tool call should remain");
        assert!(call.protected_arguments.is_some());
        assert!(call.payload_purged_at.is_none());
    }
}

#[tokio::test]
async fn approval_lookahead_blocks_the_whole_deleting_session_set() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy(&database, &scope).await;
    let session_id = seed_session(&database, &scope).await;
    let (_, run_id) = seed_message(&database, session_id, "completed", false).await;
    let first = seed_tool_call(&database, session_id, run_id, "completed", Some("consumed")).await;
    let second = seed_tool_call(&database, session_id, run_id, "completed", Some("consumed")).await;
    mark_session_deleting(&database, session_id, 120).await;
    let limits = AiSessionRetentionLimits::default()
        .with_tool_payload_limits(100, 1)
        .expect("approval lookahead limit should validate");
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        limits,
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("over-bound approvals should remain closed");
    assert_eq!(report.sessions_changed, 0);
    assert_eq!(report.tool_payload_purges_blocked, 1);
    assert_eq!(report.deleting_session_tool_payloads_purged, 0);
    assert_eq!(report.deleting_session_approval_payloads_purged, 0);
    for (call_id, approval_id) in [first, second] {
        let call = AiToolCallRecord::find_by_id(&database, &call_id)
            .await
            .expect("tool-call lookup should succeed")
            .expect("over-bound tool call should remain");
        assert!(call.protected_arguments.is_some());
        assert!(call.payload_purged_at.is_none());
        let approval =
            AiApprovalRecord::find_by_id(&database, &approval_id.expect("approval should exist"))
                .await
                .expect("approval lookup should succeed")
                .expect("over-bound approval should remain");
        assert!(approval.protected_resource_bindings.is_some());
        assert!(approval.protected_action_preview.is_some());
        assert!(approval.payload_purged_at.is_none());
    }
}

#[tokio::test]
async fn nonterminal_run_blocks_checkpoint_detachment_and_purge() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy_with_message_retention(&database, &scope, None).await;
    let session_id = seed_session(&database, &scope).await;
    let run_id = Uuid::new_v4();
    AiRunRecord::insert(
        &database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: run_id,
            session_id,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::json!({"test": true}),
            state: "running".to_owned(),
            attempt_id: None,
            lease_owner: None,
            lease_generation: 0,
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
    .expect("nonterminal run should seed");
    let checkpoint_ids = seed_run_checkpoints(&database, run_id, 1).await;
    mark_session_deleting(&database, session_id, 120).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default(),
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("blocked run-checkpoint retention pass should be safe");
    assert_eq!(report.sessions_changed, 0);
    assert_eq!(report.tool_payload_purges_blocked, 1);
    assert_eq!(report.run_checkpoint_purges_blocked, 0);
    assert_eq!(report.deleting_session_run_checkpoint_references_cleared, 0);
    assert_eq!(report.deleting_session_run_checkpoints_deleted, 0);

    let run = AiRunRecord::find_by_id(&database, &run_id)
        .await
        .expect("run lookup should succeed")
        .expect("nonterminal run should remain");
    assert_eq!(run.latest_checkpoint_id, checkpoint_ids.first().copied());
    let checkpoints = database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.query::<AiRunCheckpointRecord>()
                    .filter(AiRunCheckpointRecordWhereInput {
                        id: Some(UuidFilter {
                            in_list: Some(checkpoint_ids),
                            ..Default::default()
                        }),
                        ..Default::default()
                    })
                    .limit(2)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("checkpoint proof should load");
    assert_eq!(checkpoints.len(), 1);
}

/// Checkpoint rows are append-only and `created_at` is database-assigned in
/// whole seconds, so two rows get distinct times by being written apart.
async fn wait_for_a_later_second() {
    tokio::time::sleep(std::time::Duration::from_millis(1_100)).await;
}

#[tokio::test]
async fn expired_checkpoint_scan_reaches_old_rows_behind_recent_lower_ids() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy_with_message_retention(&database, &scope, None).await;
    let session_id = seed_session(&database, &scope).await;
    // The older row has the higher ID.
    let mut checkpoints = Vec::new();
    for id in [2_u128, 1] {
        let run_id = Uuid::new_v4();
        seed_run_record(&database, session_id, run_id, "completed").await;
        checkpoints.push(
            seed_protected_checkpoint_history_with_id(
                &database,
                session_id,
                run_id,
                Uuid::from_u128(id),
                false,
                true,
            )
            .await,
        );
        wait_for_a_later_second().await;
    }
    let (expired, recent) = (&checkpoints[0], &checkpoints[1]);
    assert!(expired.created_at < recent.created_at);
    // A provider turn is orphaned only with a finished tool call bound to it.
    let call = seed_tool_call_completed_seconds_ago(
        &database,
        session_id,
        expired.run_id,
        "completed",
        None,
        now().unix_timestamp() - 1_000,
    )
    .await
    .0;
    bind_tool_call_to_checkpoint(&database, call, expired).await;
    // The raw-payload cutoff falls between the two rows.
    let policy = database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiRetentionPolicyRecord>()
                    .limit(1)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("retention policy should load")
        .remove(0);
    let clock = OffsetDateTime::from_unix_timestamp(
        expired.created_at + policy.raw_payload_retention_seconds,
    )
    .expect("retention time should validate");
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(clock)),
        AiSessionRetentionLimits::default(),
    );

    let report = service
        .prune_session_content(None)
        .await
        .expect("expired checkpoint retention should succeed");

    assert_eq!(report.expired_run_checkpoints_deleted, 1);
    assert!(
        AiRunCheckpointRecord::find_by_id(&database, &expired.id)
            .await
            .expect("expired checkpoint lookup should succeed")
            .is_none()
    );
    assert!(
        AiRunCheckpointRecord::find_by_id(&database, &recent.id)
            .await
            .expect("recent checkpoint lookup should succeed")
            .is_some()
    );
}

#[tokio::test]
async fn deleting_session_checkpoint_batches_take_the_oldest_rows_first() {
    let database = database().await;
    let scope = AiScope::new("tenant", "retention").with_tenant_id("retention");
    seed_policy_with_message_retention(&database, &scope, None).await;
    let session_id = seed_session(&database, &scope).await;
    let (_, run_id) = seed_message(&database, session_id, "completed", false).await;
    // The older row has the higher ID.
    let (older, newer) = (Uuid::from_u128(2), Uuid::from_u128(1));
    seed_run_checkpoints_with_ids(&database, run_id, vec![older]).await;
    wait_for_a_later_second().await;
    seed_run_checkpoints_with_ids(&database, run_id, vec![newer]).await;
    mark_session_deleting(&database, session_id, 120).await;
    let service = OrmAiSessionRetentionService::new(
        database.clone(),
        Arc::new(FixedClock::new(now())),
        AiSessionRetentionLimits::default()
            .with_run_checkpoint_limits(10, 1)
            .expect("run-checkpoint retention limits should validate"),
    );

    let mut deleted = 0;
    for _ in 0..8 {
        deleted = service
            .prune_session_content(None)
            .await
            .expect("deleting-session pass should succeed")
            .deleting_session_run_checkpoints_deleted;
        if deleted != 0 {
            break;
        }
    }

    assert_eq!(deleted, 1);
    assert!(
        AiRunCheckpointRecord::find_by_id(&database, &older)
            .await
            .expect("older checkpoint lookup should succeed")
            .is_none()
    );
    assert!(
        AiRunCheckpointRecord::find_by_id(&database, &newer)
            .await
            .expect("newer checkpoint lookup should succeed")
            .is_some()
    );
}
