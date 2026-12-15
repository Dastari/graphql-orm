//! Shared fixtures for the SQLite run-service tests.

use agql_auth::Clock;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::TransactionMode;
use time::Duration;
use uuid::Uuid;

use super::checkpoint_parity::{Fixture, seed_queued};
use super::{
    PreparedCoordinatorCheckpoint, PreparedCoordinatorCheckpointTool, coordinator_checkpoint_hash,
};
use crate::persistence::{
    AiBudgetReservationRecord, AiInboxEventRecord, AiRunRecord, AiRunStepRecord,
    AiSessionEventRecord, AiSessionRecord, AiToolCallRecord, CreateAiBudgetReservationRecordInput,
    CreateAiRunRecordInput, CreateAiRunStepRecordInput, CreateAiSessionRecordInput,
    CreateAiToolCallRecordInput,
};
use crate::{AiRunId, AiRunState, AiSessionId};

pub(super) async fn session_events(fixture: &Fixture) -> Vec<AiSessionEventRecord> {
    fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiSessionEventRecord>()
                    .default_order()
                    .limit(32)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("session events should query")
}

pub(super) async fn inbox_events(fixture: &Fixture) -> Vec<AiInboxEventRecord> {
    fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiInboxEventRecord>()
                    .default_order()
                    .limit(32)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("inbox events should query")
}

/// Seeds a started run whose current attempt committed an exact completed
/// read-only tool-batch checkpoint, and returns its run and checkpoint IDs.
pub(super) async fn seed_completed_tool_batch(
    fixture: &Fixture,
    provider_response_id: Option<&str>,
) -> (AiRunId, Uuid) {
    let run_id = seed_queued(fixture).await;
    let lease = fixture
        .service
        .claim_next("worker-tool-checkpoint")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let lease = fixture
        .service
        .start(&lease)
        .await
        .expect("claim should start");
    let reservation = AiBudgetReservationRecord::insert(
        &fixture.database,
        CreateAiBudgetReservationRecordInput {
            budget_counter_ids: serde_json::json!([]),
            scope_kind: "tenant".to_owned(),
            scope_id: "tenant-run".to_owned(),
            tenant_id: Some("tenant-run".to_owned()),
            principal_kind: "user".to_owned(),
            principal_subject: "run-user".to_owned(),
            session_id: lease.session_id().0,
            run_id: lease.run_id().0,
            attempt_id: lease.attempt_id(),
            lease_generation: lease.lease_generation(),
            provider_kind: "openai".to_owned(),
            provider_model: "checkpoint-test".to_owned(),
            reasoning_effort: "unspecified".to_owned(),
            pricing_policy_version: "checkpoint-pricing-v1".to_owned(),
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
            idempotency_key: "tool-checkpoint-test".to_owned(),
            state: "committed".to_owned(),
            expires_at: (fixture.clock.now() + Duration::minutes(5)).unix_timestamp(),
            reconciled_at: Some(fixture.clock.now().unix_timestamp()),
            settlement_examined_at: 0,
        },
    )
    .await
    .expect("committed test budget should insert");
    let tool_call_id = Uuid::new_v4();
    AiRunStepRecord::insert(
        &fixture.database,
        CreateAiRunStepRecordInput {
            id: tool_call_id,
            run_id: lease.run_id().0,
            step_index: 0,
            step_kind: "application_tool".to_owned(),
            state: "completed".to_owned(),
            lease_generation: lease.lease_generation(),
            started_at: Some(fixture.clock.now().unix_timestamp()),
            finished_at: Some(fixture.clock.now().unix_timestamp()),
            error_code: None,
        },
    )
    .await
    .expect("completed tool step should insert");
    AiToolCallRecord::insert(
        &fixture.database,
        CreateAiToolCallRecordInput {
            id: tool_call_id,
            run_id: lease.run_id().0,
            provider_call_key: "tool-checkpoint-call-key".to_owned(),
            provider_call_id: "call-tool-checkpoint".to_owned(),
            provider_kind: Some("openai".to_owned()),
            provider_model: Some("checkpoint-test".to_owned()),
            provider_response_id: provider_response_id.map(str::to_owned),
            budget_reservation_id: Some(reservation.id),
            provider_turn_index: 0,
            tool_call_index: 0,
            tool_id: "records.read".to_owned(),
            tool_fingerprint: "tool-fingerprint".to_owned(),
            provider_tool_id: None,
            provider_tool_fingerprint: None,
            execution_provenance: None,
            protected_arguments: Some(serde_json::json!({"protected": true})),
            argument_hash: "argument-hash".to_owned(),
            protected_result: Some(serde_json::json!({"protected": true})),
            protected_result_source: None,
            payload_purged_at: None,
            risk: "read_only".to_owned(),
            authorization_code: Some("allowed".to_owned()),
            authorization_policy_version: Some("tool-policy-v1".to_owned()),
            authorization_state_digest: Some("authorization-state".to_owned()),
            disclosure_schema_fingerprint: Some("disclosure-v1".to_owned()),
            result_classification: Some("internal".to_owned()),
            result_egress_decision_id: Some(Uuid::new_v4()),
            result_egress_manifest_hash: Some("manifest-hash".to_owned()),
            application_audit_ref: Some("application-audit".to_owned()),
            approval_id: None,
            idempotency_key: None,
            correlation_id: Some("tool-checkpoint-correlation".to_owned()),
            causation_id: Some(lease.input_message_id().to_string()),
            delegation_reference: None,
            lease_generation: lease.lease_generation(),
            state: "completed".to_owned(),
            completed_at: Some(fixture.clock.now().unix_timestamp()),
        },
    )
    .await
    .expect("completed tool call should insert");
    let checkpoint_id = Uuid::new_v4();
    let protected_state = serde_json::json!({
        "protection": "database_managed",
        "value": {"bounded": true},
    });
    let checkpoint_hash = coordinator_checkpoint_hash(
        lease.run_id(),
        lease.attempt_id(),
        lease.lease_generation(),
        checkpoint_id,
        "tool_batch_persisted",
        "openai",
        "checkpoint-test",
        provider_response_id,
        reservation.id,
        &protected_state,
    )
    .expect("checkpoint hash should encode");
    let checkpointed = fixture
        .service
        .append_coordinator_checkpoint(
            &lease,
            PreparedCoordinatorCheckpoint {
                id: checkpoint_id,
                checkpoint_kind: "tool_batch_persisted".to_owned(),
                provider_kind: "openai".to_owned(),
                provider_model: "checkpoint-test".to_owned(),
                provider_response_id: provider_response_id.map(str::to_owned),
                retained_response_profile: None,
                budget_reservation_id: reservation.id,
                protected_state,
                checkpoint_hash,
                native_binding: None,
                completed_tools: vec![PreparedCoordinatorCheckpointTool {
                    id: tool_call_id,
                    provider_call_id: "call-tool-checkpoint".to_owned(),
                    tool_id: "records.read".to_owned(),
                    result_egress_manifest_hash: "manifest-hash".to_owned(),
                }],
            },
        )
        .await
        .expect("tool batch checkpoint should commit");
    assert_eq!(checkpointed.latest_checkpoint_id(), Some(checkpoint_id));
    (run_id, checkpoint_id)
}

/// Inserts a queued run with a chosen ID into a fresh session.
pub(super) async fn seed_queued_with_id(fixture: &Fixture, run_id: Uuid) -> AiRunId {
    let session_id = AiSessionId::new();
    AiSessionRecord::insert(
        &fixture.database,
        CreateAiSessionRecordInput {
            execution_selection: None,
            id: session_id.0,
            owner_principal_kind: "user".to_owned(),
            owner_subject: "run-user".to_owned(),
            tenant_id: Some("tenant-run".to_owned()),
            scope_kind: "tenant".to_owned(),
            scope_id: "tenant-run".to_owned(),
            title: "Run service test".to_owned(),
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
    .expect("test session should insert");
    AiRunRecord::insert(
        &fixture.database,
        CreateAiRunRecordInput {
            effect_free_generation: None,
            assistant_output_generation: None,
            recovery_epoch_id: None,
            execution_selection: None,
            id: run_id,
            session_id: session_id.0,
            input_message_id: Uuid::new_v4(),
            principal_reference: serde_json::to_value(&fixture.principal_reference)
                .expect("principal reference should serialize"),
            state: AiRunState::Queued.as_str().to_owned(),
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
    .expect("queued test run should insert");
    AiRunId(run_id)
}
