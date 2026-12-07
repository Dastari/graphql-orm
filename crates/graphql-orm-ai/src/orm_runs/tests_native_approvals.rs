//! Native checkpoint, native approval preparation, and inline-fenced event tests.

use agql_auth::Clock;
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;
use time::Duration;
use uuid::Uuid;

use super::checkpoint_parity::{Fixture, attempt_outcomes, fixture, run_record, seed_queued};
use super::native_checkpoints;
use super::tests::{inbox_events, provider_dispatch_possible, seed_queued_with_id, session_events};
use super::{
    AiRunCompletion, AiRunLease, PreparedApprovalProviderWait, PreparedApprovalRequest,
    PreparedCoordinatorCheckpoint, PreparedLiveDeltaEvent, PreparedNativeCheckpointBinding,
    PreparedProviderActivityEvent, PreparedToolCallFinish, PreparedToolCallStart,
    PreparedToolLifecycleEvent, PreparedUiIntentEvent, coordinator_checkpoint_hash,
    lease_from_record, open_terminal_event_metadata,
};
use crate::orm_native_approvals::{
    PreparedNativeApprovalCandidate, PreparedNativeApprovalReceipt, PreparedNativeBlockedReceipt,
};
use crate::persistence::*;
use crate::{AiBudgetAmounts, AiError, AiRunState, AiToolCallId};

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

async fn native_budget(fixture: &Fixture, lease: &AiRunLease) -> Uuid {
    AiBudgetReservationRecord::insert(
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
            provider_model: "reviewed-model".to_owned(),
            reasoning_effort: "unspecified".to_owned(),
            pricing_policy_version: "pricing-v1".to_owned(),
            reserved_input_tokens: 10,
            reserved_output_tokens: 10,
            reserved_tool_units: 3,
            reserved_image_units: 0,
            reserved_cost_microunits: 10,
            reserved_runs: 1,
            actual_input_tokens: None,
            actual_cached_input_tokens: None,
            actual_output_tokens: None,
            actual_tool_units: None,
            actual_image_units: None,
            actual_cost_microunits: None,
            actual_runs: None,
            idempotency_key: Uuid::new_v4().to_string(),
            state: "uncertain".to_owned(),
            expires_at: (fixture.clock.now() + Duration::minutes(1)).unix_timestamp(),
            reconciled_at: None,
            settlement_examined_at: 0,
        },
    )
    .await
    .expect("budget")
    .id
}

fn native_call(budget: Uuid, risk: &str) -> PreparedToolCallStart {
    let id = Uuid::new_v4();
    PreparedToolCallStart {
        id,
        provider_call_key: id.to_string(),
        provider_call_id: id.to_string(),
        provider_kind: "openai".to_owned(),
        provider_model: "reviewed-model".to_owned(),
        provider_response_id: Some("native-response".to_owned()),
        budget_reservation_id: budget,
        provider_turn_index: 0,
        tool_call_index: 0,
        tool_id: "reviewed-action".to_owned(),
        tool_fingerprint: "descriptor-v1".to_owned(),
        execution_provenance: None,
        native_preflight_refusal: None,
        protected_arguments: serde_json::json!({"ciphertext":"arguments"}),
        argument_hash: "b".repeat(64),
        risk: risk.to_owned(),
        idempotency_key: None,
        correlation_id: "native-test".to_owned(),
        causation_id: "native-test".to_owned(),
        delegation_reference: None,
        started_event: None,
        expected_owner_principal_kind: "user".to_owned(),
        expected_owner_subject: "run-user".to_owned(),
        expected_scope_kind: "tenant".to_owned(),
        expected_scope_id: "tenant-run".to_owned(),
        expected_tenant_id: Some("tenant-run".to_owned()),
    }
}

fn native_candidate() -> PreparedNativeApprovalCandidate {
    PreparedNativeApprovalCandidate {
        binding_hash: "a".repeat(64),
        preview_hash: "c".repeat(64),
        protected_preparation: serde_json::json!({"ciphertext":"preparation"}),
        prepared_event: PreparedToolLifecycleEvent {
            event_id: Uuid::new_v4(),
            inbox_event_id: Uuid::new_v4(),
            protected_event: serde_json::json!({"ciphertext":"prepared-event"}),
            protected_inbox_event: serde_json::json!({"ciphertext":"prepared-inbox"}),
        },
    }
}

#[tokio::test]
async fn native_preparation_keeps_lease_and_blocks_later_effect_admission() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let original = fixture
        .service
        .claim_next("native-worker")
        .await
        .unwrap()
        .unwrap();
    let original = fixture.service.start(&original).await.unwrap();
    let budget = native_budget(&fixture, &original).await;
    let call = native_call(budget, "consequential");
    let id = call.id;
    let prepared = fixture
        .service
        .prepare_native_approval(&original, call, native_candidate())
        .await
        .unwrap();
    assert_eq!(prepared.lease().state(), AiRunState::Running);
    assert_eq!(prepared.lease().attempt_id(), original.attempt_id());
    assert!(prepared.lease().row_version > original.row_version);
    let record = AiToolCallRecord::find_by_id(&fixture.database, &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(record.state, "approval_prepared");
    assert!(record.approval_id.is_none());
    assert!(record.protected_result.is_none());
    let run = run_record(&fixture, original.run_id()).await;
    assert!(run.lease_owner.is_some());
    assert!(matches!(
        fixture
            .service
            .prepare_native_approval(
                &original,
                native_call(budget, "consequential"),
                native_candidate()
            )
            .await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        fixture
            .service
            .begin_tool_call(prepared.lease(), native_call(budget, "consequential"))
            .await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        fixture
            .service
            .prepare_native_approval(
                prepared.lease(),
                native_call(budget, "consequential"),
                native_candidate()
            )
            .await,
        Err(AiError::Conflict)
    ));
    let mut read = native_call(budget, "read_only");
    read.tool_call_index = 1;
    assert!(
        fixture
            .service
            .begin_tool_call(prepared.lease(), read)
            .await
            .is_ok()
    );
    let events = session_events(&fixture).await;
    assert!(
        events
            .iter()
            .any(|event| event.event_type == "native_approval_prepared")
    );
    assert!(
        !events
            .iter()
            .any(|event| event.event_type == "application_tool_started")
    );
}

#[tokio::test]
async fn native_preparation_requires_exact_live_provider_budget_and_rolls_back() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let lease = fixture
        .service
        .claim_next("native-worker")
        .await
        .unwrap()
        .unwrap();
    let lease = fixture.service.start(&lease).await.unwrap();
    let call = native_call(Uuid::new_v4(), "consequential");
    let id = call.id;
    assert!(
        fixture
            .service
            .prepare_native_approval(&lease, call, native_candidate())
            .await
            .is_err()
    );
    assert!(
        AiToolCallRecord::find_by_id(&fixture.database, &id)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &id)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(
        run_record(&fixture, lease.run_id()).await.row_version,
        lease.row_version
    );
}

#[tokio::test]
async fn native_receipt_is_exactly_idempotent_and_remains_non_approvable() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let lease = fixture
        .service
        .claim_next("native-worker")
        .await
        .unwrap()
        .unwrap();
    let lease = fixture.service.start(&lease).await.unwrap();
    let budget = native_budget(&fixture, &lease).await;
    let prepared = fixture
        .service
        .prepare_native_approval(
            &lease,
            native_call(budget, "consequential"),
            native_candidate(),
        )
        .await
        .unwrap();
    let egress = Uuid::new_v4();
    let receipt = || PreparedNativeApprovalReceipt {
        protected_receipt: serde_json::json!({"ciphertext":"closed-control-receipt"}),
        receipt_hash: "d".repeat(64),
        egress_decision_id: egress,
        egress_manifest_hash: "e".repeat(64),
    };
    let renewed = fixture
        .service
        .persist_native_approval_receipt(prepared.lease(), prepared.tool_call_id(), receipt())
        .await
        .unwrap();
    let retried = fixture
        .service
        .persist_native_approval_receipt(&renewed, prepared.tool_call_id(), receipt())
        .await
        .unwrap();
    assert_eq!(renewed, retried);
    let mut wrong = receipt();
    wrong.receipt_hash = "f".repeat(64);
    assert!(matches!(
        fixture
            .service
            .persist_native_approval_receipt(&renewed, prepared.tool_call_id(), wrong)
            .await,
        Err(AiError::Conflict)
    ));
    let candidate = fixture
        .service
        .load_prepared_native_approval(&renewed, prepared.tool_call_id())
        .await
        .unwrap();
    assert_eq!(candidate.state, "prepared");
    assert!(candidate.final_approval_id.is_none());
    assert!(candidate.settled_checkpoint_id.is_none());
    assert_eq!(run_record(&fixture, lease.run_id()).await.state, "running");
}
#[tokio::test]
async fn native_later_mutation_records_closed_control_without_approval_or_execution() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let claimed = fixture
        .service
        .claim_next("native-worker")
        .await
        .unwrap()
        .unwrap();
    let lease = fixture.service.start(&claimed).await.unwrap();
    let budget = native_budget(&fixture, &lease).await;
    let prepared = fixture
        .service
        .prepare_native_approval(
            &lease,
            native_call(budget, "consequential"),
            native_candidate(),
        )
        .await
        .unwrap();
    let receipt = || PreparedNativeApprovalReceipt {
        protected_receipt: serde_json::json!({"ciphertext":"control"}),
        receipt_hash: "d".repeat(64),
        egress_decision_id: Uuid::new_v4(),
        egress_manifest_hash: "e".repeat(64),
    };
    let renewed = fixture
        .service
        .persist_native_approval_receipt(prepared.lease(), prepared.tool_call_id(), receipt())
        .await
        .unwrap();
    let mut call = native_call(budget, "consequential");
    call.tool_call_index = 1;
    let id = call.id;
    let blocked = PreparedNativeBlockedReceipt {
        candidate_id: prepared.tool_call_id(),
        receipt: receipt(),
        disclosure_schema_fingerprint: "f".repeat(64),
        event: native_candidate().prepared_event,
    };
    let renewed = fixture
        .service
        .persist_blocked_native_call(&renewed, call, blocked)
        .await
        .unwrap();
    let call = AiToolCallRecord::find_by_id(&fixture.database, &id)
        .await
        .unwrap()
        .unwrap();
    let step = AiRunStepRecord::find_by_id(&fixture.database, &id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(call.state, "control_blocked");
    assert_eq!(step.state, "control_blocked");
    assert!(call.approval_id.is_none());
    assert!(call.protected_result.is_some());
    assert!(call.completed_at.is_some() && step.finished_at.is_some());
    assert_eq!(
        call.authorization_code.as_deref(),
        Some("native_consequential_paused")
    );
    assert!(
        fixture
            .service
            .begin_tool_call(&renewed, native_call(budget, "consequential"))
            .await
            .is_err()
    );
    assert_eq!(
        fixture
            .service
            .load_prepared_native_approval(&renewed, prepared.tool_call_id())
            .await
            .unwrap()
            .state,
        "prepared"
    );
    assert_eq!(renewed.state(), AiRunState::Running);
}

fn native_approval_request(fixture: &Fixture, id: AiToolCallId) -> PreparedApprovalRequest {
    PreparedApprovalRequest {
        id: Uuid::new_v4(),
        tool_call_id: id.0,
        principal_subject: "run-user".to_owned(),
        principal_reference_fingerprint: "1".repeat(64),
        delegated_actor_subject: None,
        delegation_reference: None,
        argument_hash: "b".repeat(64),
        tool_fingerprint: "descriptor-v1".to_owned(),
        binding_hash: "a".repeat(64),
        execution_target_id: "local-graphql".to_owned(),
        target_schema_fingerprint: "2".repeat(64),
        operation_name: "UpdateRecord".to_owned(),
        operation_document_hash: "3".repeat(64),
        result_projection_fingerprint: "4".repeat(64),
        disclosure_schema_fingerprint: "5".repeat(64),
        policy_version: "policy-v1".to_owned(),
        authorization_state_digest: "6".repeat(64),
        protected_resource_bindings: serde_json::json!({"ciphertext":"resources"}),
        protected_action_preview: serde_json::json!({"ciphertext":"preview"}),
        action_preview_hash: "c".repeat(64),
        recent_mfa_required: false,
        expires_at: (fixture.clock.now() + Duration::minutes(10)).unix_timestamp(),
        event_id: Uuid::new_v4(),
        protected_event: serde_json::json!({"ciphertext":"approval"}),
        correlation_id: "native-test".to_owned(),
        expected_owner_principal_kind: "user".to_owned(),
        expected_owner_subject: "run-user".to_owned(),
        expected_scope_kind: "tenant".to_owned(),
        expected_scope_id: "tenant-run".to_owned(),
        expected_tenant_id: Some("tenant-run".to_owned()),
        parked_provider_wait: None,
    }
}

#[tokio::test]
async fn native_candidate_cannot_bypass_settlement_or_provider_parking() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let lease = fixture
        .service
        .claim_next("native-worker")
        .await
        .unwrap()
        .unwrap();
    let lease = fixture.service.start(&lease).await.unwrap();
    let budget = native_budget(&fixture, &lease).await;
    let prepared = fixture
        .service
        .prepare_native_approval(
            &lease,
            native_call(budget, "consequential"),
            native_candidate(),
        )
        .await
        .unwrap();
    let id = prepared.tool_call_id();
    assert!(matches!(
        fixture
            .service
            .request_approval(prepared.lease(), native_approval_request(&fixture, id))
            .await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        fixture
            .service
            .request_prepared_native_approval(
                prepared.lease(),
                native_approval_request(&fixture, id),
                id
            )
            .await,
        Err(AiError::Conflict)
    ));
    let mut unproven = native_approval_request(&fixture, id);
    unproven.parked_provider_wait = Some(PreparedApprovalProviderWait {
        source_checkpoint_id: Uuid::new_v4(),
        source_checkpoint_fingerprint: "1".repeat(64),
        parked_checkpoint_id: Uuid::new_v4(),
        parked_checkpoint_fingerprint: "2".repeat(64),
        protected_parked_checkpoint: serde_json::json!({"ciphertext":"unproven"}),
        provider_kind: "openai".to_owned(),
        provider_model: "reviewed-model".to_owned(),
        provider_response_id: Some("native-response".to_owned()),
        budget_reservation_id: budget,
    });
    let rejected_approval_id = unproven.id;
    assert!(matches!(
        fixture
            .service
            .request_prepared_native_approval(prepared.lease(), unproven, id)
            .await,
        Err(AiError::Conflict)
    ));
    assert!(
        AiApprovalRecord::find_by_id(&fixture.database, &rejected_approval_id)
            .await
            .unwrap()
            .is_none()
    );
    let stored = fixture
        .service
        .load_prepared_native_approval(prepared.lease(), id)
        .await
        .unwrap();
    assert_eq!(stored.state, "prepared");
    assert!(stored.final_approval_id.is_none());
    assert_eq!(
        run_record(&fixture, lease.run_id()).await.row_version,
        prepared.lease().row_version
    );
}
#[tokio::test]
async fn native_pending_action_blocks_success_and_abandons_on_failed_owner() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let claimed = fixture
        .service
        .claim_next("native-worker")
        .await
        .unwrap()
        .unwrap();
    let lease = fixture.service.start(&claimed).await.unwrap();
    let budget = native_budget(&fixture, &lease).await;
    let prepared = fixture
        .service
        .prepare_native_approval(
            &lease,
            native_call(budget, "consequential"),
            native_candidate(),
        )
        .await
        .unwrap();
    let success = AiRunCompletion::new(AiRunState::Completed, "done", None, None).unwrap();
    assert!(matches!(
        fixture.service.finish(prepared.lease(), success).await,
        Err(AiError::Conflict)
    ));
    assert_eq!(run_record(&fixture, lease.run_id()).await.state, "running");
    let failure = AiRunCompletion::new(
        AiRunState::RecoveryRequired,
        "native_provider_unsettled",
        Some("native_provider_unsettled".to_owned()),
        None,
    )
    .unwrap();
    fixture
        .service
        .finish(prepared.lease(), failure)
        .await
        .unwrap();
    let candidate =
        AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &prepared.tool_call_id().0)
            .await
            .unwrap()
            .unwrap();
    let call = AiToolCallRecord::find_by_id(&fixture.database, &prepared.tool_call_id().0)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(candidate.state, "abandoned");
    assert!(candidate.final_approval_id.is_none());
    assert_eq!(call.state, "cancelled");
    assert_eq!(
        call.authorization_code.as_deref(),
        Some("native_approval_abandoned")
    );
    assert!(call.approval_id.is_none());
    assert!(call.protected_result.is_none());
    assert!(
        fixture
            .service
            .load_prepared_native_approval(prepared.lease(), prepared.tool_call_id())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn inline_fenced_event_writes_refuse_a_closed_epoch() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let lease = fixture
        .service
        .claim_next("event-worker")
        .await
        .expect("claim should succeed")
        .expect("queued run should lease");
    let lease = fixture
        .service
        .start(&lease)
        .await
        .expect("run should start");
    let live = || PreparedLiveDeltaEvent {
        id: Uuid::new_v4(),
        event_type: "provider_live_delta".to_owned(),
        protected_payload: serde_json::json!({}),
        correlation_id: "live-correlation".to_owned(),
        provider_kind: "local_harness".to_owned(),
        provider_model: "event-model".to_owned(),
        budget_reservation_id: Uuid::new_v4(),
        expected_owner_principal_kind: "user".to_owned(),
        expected_owner_subject: "run-user".to_owned(),
        expected_scope_kind: "tenant".to_owned(),
        expected_scope_id: "tenant-run".to_owned(),
        expected_tenant_id: None,
    };
    let activity = || PreparedProviderActivityEvent {
        id: Uuid::new_v4(),
        inbox_event_id: Uuid::new_v4(),
        protected_payload: serde_json::json!({}),
        protected_inbox_payload: serde_json::json!({}),
        correlation_id: "activity-correlation".to_owned(),
        provider_kind: "local_harness".to_owned(),
        provider_model: "event-model".to_owned(),
        budget_reservation_id: Uuid::new_v4(),
        expected_owner_principal_kind: "user".to_owned(),
        expected_owner_subject: "run-user".to_owned(),
        expected_scope_kind: "tenant".to_owned(),
        expected_scope_id: "tenant-run".to_owned(),
        expected_tenant_id: None,
    };
    let ui = || PreparedUiIntentEvent {
        id: Uuid::new_v4(),
        inbox_event_id: Uuid::new_v4(),
        protected_payload: serde_json::json!({}),
        protected_inbox_payload: serde_json::json!({}),
        correlation_id: "ui-correlation".to_owned(),
        provider_kind: "local_harness".to_owned(),
        provider_model: "event-model".to_owned(),
        provider_response_id: None,
        budget_reservation_id: Uuid::new_v4(),
        usage: AiBudgetAmounts::default(),
        cached_input_tokens: 0,
        expected_owner_principal_kind: "user".to_owned(),
        expected_owner_subject: "run-user".to_owned(),
        expected_scope_kind: "tenant".to_owned(),
        expected_scope_id: "tenant-run".to_owned(),
        expected_tenant_id: None,
    };

    // While the epoch is live these writes get past the epoch check and
    // fail on their unrelated, deliberately invalid event bindings.
    let open = [
        fixture
            .service
            .append_live_delta_event(&lease, live())
            .await,
        fixture
            .service
            .append_provider_activity_event(&lease, activity())
            .await,
        fixture
            .service
            .append_ui_intent_event(&lease, ui())
            .await
            .map(|_| ()),
    ];
    for result in open {
        assert!(result.is_err());
        assert!(!matches!(result, Err(AiError::RuntimeNotReady)));
    }

    crate::orm_runtime_recovery::close_test_epoch(&fixture.database).await;
    assert!(matches!(
        fixture
            .service
            .append_live_delta_event(&lease, live())
            .await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        fixture
            .service
            .append_provider_activity_event(&lease, activity())
            .await,
        Err(AiError::RuntimeNotReady)
    ));
    assert!(matches!(
        fixture.service.append_ui_intent_event(&lease, ui()).await,
        Err(AiError::RuntimeNotReady)
    ));
}

#[tokio::test]
async fn requeued_runs_clear_the_scan_stamp_and_keep_their_claim_order() {
    let fixture = fixture().await;
    let original = seed_queued_with_id(&fixture, Uuid::from_u128(1)).await;
    AiRunRecord::update_by_id(
        &fixture.database,
        &original.0,
        UpdateAiRunRecordInput {
            recovery_examined_at: Some(123),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let lease = fixture.service.claim_next("first").await.unwrap().unwrap();
    assert_eq!(lease.run_id(), original);
    assert_eq!(
        run_record(&fixture, original).await.recovery_examined_at,
        0,
        "claim clears stale scan history"
    );
    fixture.service.start(&lease).await.unwrap();
    // Seed legacy scan history, then reconstruct its current test fence.
    let record = AiRunRecord::update_by_id(
        &fixture.database,
        &original.0,
        UpdateAiRunRecordInput {
            recovery_examined_at: Some(234),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
    let lease = lease_from_record(&record).unwrap();
    fixture
        .service
        .schedule_retry(&lease, Duration::ZERO, "retry")
        .await
        .unwrap();
    assert_eq!(
        run_record(&fixture, original).await.recovery_examined_at,
        0,
        "requeue clears scan history"
    );
    fixture.clock.advance_seconds(1);
    for index in 2..10 {
        seed_queued_with_id(&fixture, Uuid::from_u128(index)).await;
    }
    assert_eq!(
        fixture
            .service
            .claim_next("next")
            .await
            .unwrap()
            .unwrap()
            .run_id(),
        original,
        "fresh backlog cannot starve a requeued run"
    );
}

#[tokio::test]
async fn legacy_delegated_queued_runs_fail_closed_at_claim() {
    let mut fixture = fixture().await;
    let ordinary = fixture.principal_reference.clone();
    let mut legacy = Vec::new();
    for (index, (kind, reference)) in
        crate::principal_projection::test_delegated_references(&ordinary)
            .into_iter()
            .enumerate()
    {
        // Legacy rows, inserted directly, as a pre-0.130.0 release
        // persisted them. One is a scheduled retry.
        fixture.principal_reference = reference;
        let run_id = seed_queued(&fixture).await;
        if index == 1 {
            let run = run_record(&fixture, run_id).await;
            AiRunRecord::update_by_id(
                &fixture.database,
                &run.id,
                UpdateAiRunRecordInput {
                    state: Some(AiRunState::RetryScheduled.as_str().to_owned()),
                    retry_count: Some(1),
                    ..Default::default()
                },
            )
            .await
            .expect("legacy retry should update");
        }
        legacy.push((kind, run_id));
        fixture.clock.advance_seconds(1);
    }
    fixture.principal_reference = ordinary.clone();
    let current = seed_queued(&fixture).await;

    // Rows created in the same second are ordered by ID, so claim until
    // empty: exactly one lease is ever issued, for the ordinary run.
    let mut leases = Vec::new();
    for _ in 0..8 {
        match fixture
            .service
            .claim_next("claim-worker")
            .await
            .expect("claim should succeed")
        {
            Some(lease) => leases.push(lease),
            None => break,
        }
    }
    assert_eq!(leases.len(), 1);
    let lease = leases.remove(0);
    assert_eq!(lease.run_id(), current);
    assert_eq!(lease.principal_reference(), &ordinary);

    let outcomes = attempt_outcomes(&fixture).await;
    let events = session_events(&fixture).await;
    let inbox = inbox_events(&fixture).await;
    let audits = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiAuditEventRecord>()
                    .limit(32)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("audits should query");
    let code = crate::principal_projection::DELEGATED_REFERENCE_CODE;
    for (kind, run_id) in legacy {
        let run = run_record(&fixture, run_id).await;
        assert_eq!(run.state, AiRunState::Failed.as_str(), "{kind}");
        assert_eq!(run.error_code.as_deref(), Some(code), "{kind}");
        assert!(run.lease_owner.is_none() && run.lease_expires_at.is_none());
        assert!(run.next_attempt_at.is_none(), "{kind} is not rescheduled");
        assert!(
            !provider_dispatch_possible(&fixture, run_id).await,
            "{kind} reserved no provider budget"
        );
        let outcome = outcomes
            .iter()
            .find(|outcome| outcome.run_id == run_id.0)
            .expect("the refused attempt has one outcome");
        assert_eq!(outcome.final_state, AiRunState::Failed.as_str());
        assert_eq!(outcome.outcome_code, code);
        assert!(outcome.provider_response_id.is_none());
        let terminal = events
            .iter()
            .find(|event| event.run_id == Some(run_id.0))
            .expect("a canonical terminal event is written");
        assert_eq!(terminal.event_type, "run_failed", "{kind}");
        let metadata =
            open_terminal_event_metadata(&terminal.event_type, &terminal.protected_payload)
                .expect("terminal metadata should open")
                .expect("terminal metadata is content-free");
        assert_eq!(metadata["failure"]["code"], code);
        assert_eq!(metadata["failure"]["retryable"], false);
        assert_eq!(metadata["failure"]["admission"], "refused_uncertain");
        assert_eq!(
            inbox
                .iter()
                .filter(|event| event.event_type == "run_failed"
                    && event.session_id == Some(run.session_id))
                .count(),
            1
        );
        assert!(audits.iter().any(|audit| {
            audit.action == "ai.run.principal_refused"
                && audit.resource_reference == run_id.0.to_string()
                && audit.reason_code == code
        }));
        let (tool_calls, approvals) = fixture
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    let calls = tx
                        .query::<AiToolCallRecord>()
                        .filter(AiToolCallRecordWhereInput {
                            run_id: Some(UuidFilter {
                                eq: Some(run_id.0),
                                ..Default::default()
                            }),
                            ..Default::default()
                        })
                        .limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    let approvals = tx
                        .query::<AiApprovalRecord>()
                        .limit(1)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)?;
                    Ok((calls, approvals))
                })
            })
            .await
            .expect("tool and approval rows should query");
        assert!(tool_calls.is_empty() && approvals.is_empty(), "{kind}");
    }
    fixture
        .service
        .heartbeat(&lease)
        .await
        .expect("the ordinary lease remains current");
}
