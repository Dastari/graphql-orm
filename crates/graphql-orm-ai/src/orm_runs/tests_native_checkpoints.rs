//! Native approval checkpoint tests.

use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::orm::TransactionMode;
use uuid::Uuid;

use super::checkpoint_parity::{Fixture, fixture, run_record, seed_queued};
use super::tests_native_approvals::{native_budget, native_call, native_candidate};
use super::{
    AiRunCompletion, AiRunLease, PreparedCoordinatorCheckpoint, PreparedNativeCheckpointBinding,
    PreparedToolCallFinish, coordinator_checkpoint_hash,
};
use crate::orm_native_approvals::PreparedNativeApprovalReceipt;
use crate::orm_runs::native_checkpoints;
use crate::persistence::{
    AiBudgetReservationRecord, AiEgressEventRecord, AiNativeApprovalCandidateRecord,
    AiRunCheckpointRecord, AiSessionRecord, AiToolCallRecord, CreateAiEgressEventRecordInput,
    UpdateAiBudgetReservationRecordInput, UpdateAiNativeApprovalCandidateRecordInput,
    UpdateAiSessionRecordInput,
};
use crate::{AiError, AiRunState};

async fn native_checkpoint_fixture() -> (Fixture, AiRunLease, Uuid, Uuid) {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let claim = fixture
        .service
        .claim_next("native-checkpoint-worker")
        .await
        .unwrap()
        .unwrap();
    let lease = fixture.service.start(&claim).await.unwrap();
    let budget = native_budget(&fixture, &lease).await;
    let prepared = fixture
        .service
        .prepare_native_approval(
            &lease,
            native_call(budget, "non_idempotent_write"),
            native_candidate(),
        )
        .await
        .unwrap();
    let id = prepared.tool_call_id().0;
    let decision_id = Uuid::new_v4();
    AiEgressEventRecord::insert(
        &fixture.database,
        CreateAiEgressEventRecordInput {
            id: decision_id,
            run_id: Some(lease.run_id().0),
            principal_subject: "run-user".to_owned(),
            scope_kind: "tenant".to_owned(),
            scope_id: "tenant-run".to_owned(),
            manifest_hash: "d".repeat(64),
            destination: "provider".to_owned(),
            capability: "tool_result".to_owned(),
            classification: "internal".to_owned(),
            outcome: "allow".to_owned(),
            reason_code: "fixture".to_owned(),
            policy_version: "fixture-v1".to_owned(),
            estimated_bytes: 16,
            estimated_tokens: 4,
        },
    )
    .await
    .unwrap();
    let renewed = fixture
        .service
        .persist_native_approval_receipt(
            prepared.lease(),
            prepared.tool_call_id(),
            PreparedNativeApprovalReceipt {
                receipt_hash: "e".repeat(64),
                protected_receipt: serde_json::json!({"protected":"receipt"}),
                egress_decision_id: decision_id,
                egress_manifest_hash: "d".repeat(64),
            },
        )
        .await
        .unwrap();
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.update_by_id::<AiBudgetReservationRecord>(
                    &budget,
                    UpdateAiBudgetReservationRecordInput {
                        state: Some("committed".to_owned()),
                        actual_input_tokens: Some(Some(1)),
                        actual_cached_input_tokens: Some(Some(0)),
                        actual_output_tokens: Some(Some(1)),
                        actual_tool_units: Some(Some(1)),
                        actual_image_units: Some(Some(0)),
                        actual_cost_microunits: Some(Some(1)),
                        actual_runs: Some(Some(1)),
                        reconciled_at: Some(Some(1_700_000_000)),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .unwrap();
    (fixture, renewed, id, budget)
}

fn native_source_checkpoint(
    lease: &AiRunLease,
    candidate_id: Uuid,
    budget: Uuid,
) -> PreparedCoordinatorCheckpoint {
    let id = Uuid::new_v4();
    let protected_state = serde_json::json!({"protected":"native-source-fixture"});
    let checkpoint_hash = coordinator_checkpoint_hash(
        lease.run_id(),
        lease.attempt_id(),
        lease.lease_generation(),
        id,
        native_checkpoints::SOURCE_KIND,
        "openai",
        "reviewed-model",
        Some("native-response"),
        budget,
        &protected_state,
    )
    .unwrap();
    PreparedCoordinatorCheckpoint {
        id,
        checkpoint_kind: native_checkpoints::SOURCE_KIND.to_owned(),
        provider_kind: "openai".to_owned(),
        provider_model: "reviewed-model".to_owned(),
        provider_response_id: Some("native-response".to_owned()),
        retained_response_profile: None,
        budget_reservation_id: budget,
        protected_state,
        checkpoint_hash,
        completed_tools: vec![],
        native_binding: Some(PreparedNativeCheckpointBinding::Source {
            candidate_id,
            pending_call_index: 0,
            callback_count: 1,
        }),
    }
}

#[tokio::test]
async fn native_source_checkpoint_is_never_generic_recovery_or_consumption_work() {
    let (fixture, lease, candidate_id, budget) = native_checkpoint_fixture().await;
    let source = native_source_checkpoint(&lease, candidate_id, budget);
    let id = source.id;
    let checkpointed = fixture
        .service
        .append_coordinator_checkpoint(&lease, source)
        .await
        .unwrap();
    assert!(matches!(
        fixture
            .service
            .consume_adoption_checkpoint(&checkpointed, id, native_checkpoints::SOURCE_KIND)
            .await,
        Err(AiError::Conflict)
    ));
    fixture.clock.advance_seconds(61);
    let report = fixture.service.recover_expired_leases().await.unwrap();
    assert_eq!(report.checkpoint_requeued, 0);
    assert_eq!(report.recovery_required, 1);
    assert_eq!(
        run_record(&fixture, lease.run_id()).await.state,
        "recovery_required"
    );
    assert!(
        fixture
            .service
            .claim_next("must-not-replay")
            .await
            .unwrap()
            .is_none()
    );
    let candidate = AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &candidate_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(candidate.state, "abandoned");
    assert!(candidate.final_approval_id.is_none());
}

#[tokio::test]
async fn native_source_append_rejects_changed_receipt_candidate_and_callback_shape() {
    let (fixture, lease, candidate_id, budget) = native_checkpoint_fixture().await;
    for (id, index, count) in [
        (Uuid::new_v4(), 0, 1),
        (candidate_id, 1, 1),
        (candidate_id, 0, 2),
    ] {
        let mut source = native_source_checkpoint(&lease, candidate_id, budget);
        source.native_binding = Some(PreparedNativeCheckpointBinding::Source {
            candidate_id: id,
            pending_call_index: index,
            callback_count: count,
        });
        assert!(
            fixture
                .service
                .append_coordinator_checkpoint(&lease, source)
                .await
                .is_err()
        );
    }
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                tx.update_by_id::<AiNativeApprovalCandidateRecord>(
                    &candidate_id,
                    UpdateAiNativeApprovalCandidateRecordInput {
                        control_receipt_hash: Some(None),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)?;
                Ok(())
            })
        })
        .await
        .unwrap();
    assert!(
        fixture
            .service
            .append_coordinator_checkpoint(
                &lease,
                native_source_checkpoint(&lease, candidate_id, budget)
            )
            .await
            .is_err()
    );
    assert!(
        run_record(&fixture, lease.run_id())
            .await
            .latest_checkpoint_id
            .is_none()
    );
    assert_eq!(
        AiRunCheckpointRecord::query(fixture.database.pool())
            .limit(2)
            .fetch_all()
            .await
            .unwrap()
            .len(),
        0
    );
}

#[tokio::test]
async fn native_cancel_or_archive_before_finalization_keeps_completed_effect_evidence() {
    for archive in [false, true] {
        let (fixture, lease, candidate_id, budget) = native_checkpoint_fixture().await;
        // A completed application result is durable evidence, not work to replay.
        let mut prior = native_call(budget, "read_only");
        prior.tool_call_index = 1;
        let prior_id = prior.id;
        let key = prior.provider_call_key.clone();
        let fingerprint = prior.tool_fingerprint.clone();
        let lease = fixture
            .service
            .begin_tool_call(&lease, prior)
            .await
            .unwrap();
        let lease = fixture
            .service
            .finish_tool_call(
                &lease,
                PreparedToolCallFinish {
                    id: prior_id,
                    state: "completed".to_owned(),
                    protected_result: serde_json::json!({"protected":"prior-result"}),
                    authorization_code: "allowed".to_owned(),
                    authorization_policy_version: Some("policy-v1".to_owned()),
                    authorization_state_digest: Some("f".repeat(64)),
                    disclosure_schema_fingerprint: "a".repeat(64),
                    result_classification: "internal".to_owned(),
                    result_egress_decision_id: Some(Uuid::new_v4()),
                    result_egress_manifest_hash: Some("b".repeat(64)),
                    application_audit_ref: Some("prior-effect".to_owned()),
                    event_id: Uuid::new_v4(),
                    inbox_event_id: Uuid::new_v4(),
                    protected_event: serde_json::json!({"protected":true}),
                    protected_inbox_event: serde_json::json!({"protected":true}),
                    correlation_id: "fixture".to_owned(),
                    expected_provider_call_key: key,
                    expected_tool_fingerprint: fingerprint,
                    expected_owner_principal_kind: "user".to_owned(),
                    expected_owner_subject: "run-user".to_owned(),
                    expected_scope_kind: "tenant".to_owned(),
                    expected_scope_id: "tenant-run".to_owned(),
                    expected_tenant_id: Some("tenant-run".to_owned()),
                },
            )
            .await
            .unwrap();
        let before = AiToolCallRecord::find_by_id(&fixture.database, &prior_id)
            .await
            .unwrap()
            .unwrap();
        if archive {
            let session_id = lease.session_id().0;
            fixture
                .database
                .transaction(TransactionMode::StateMachine, move |tx| {
                    Box::pin(async move {
                        tx.update_by_id::<AiSessionRecord>(
                            &session_id,
                            UpdateAiSessionRecordInput {
                                state: Some("archived".to_owned()),
                                archived_at: Some(Some(1_700_000_000)),
                                ..Default::default()
                            },
                        )
                        .await
                        .map_err(OrmPublicError::from)?;
                        Ok(())
                    })
                })
                .await
                .unwrap();
        }
        let completion = AiRunCompletion::new(
            if archive {
                AiRunState::RecoveryRequired
            } else {
                AiRunState::Cancelled
            },
            if archive {
                "session_archived"
            } else {
                "owner_cancelled"
            },
            None,
            None,
        )
        .unwrap();
        fixture.service.finish(&lease, completion).await.unwrap();
        assert_eq!(
            AiToolCallRecord::find_by_id(&fixture.database, &prior_id)
                .await
                .unwrap()
                .unwrap(),
            before
        );
        let candidate =
            AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &candidate_id)
                .await
                .unwrap()
                .unwrap();
        assert_eq!(candidate.state, "abandoned");
        assert!(candidate.final_approval_id.is_none());
        assert!(
            fixture
                .service
                .append_coordinator_checkpoint(
                    &lease,
                    native_source_checkpoint(&lease, candidate_id, budget)
                )
                .await
                .is_err()
        );
        assert!(
            fixture
                .service
                .claim_next_approved("must-not-execute")
                .await
                .unwrap()
                .is_none()
        );
    }
}
