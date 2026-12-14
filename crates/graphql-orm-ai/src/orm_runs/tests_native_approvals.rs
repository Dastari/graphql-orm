//! Native approval preparation, receipt, and request tests.

use agql_auth::Clock;
use time::Duration;
use uuid::Uuid;

use super::checkpoint_parity::{Fixture, fixture, run_record, seed_queued};
use super::tests_support::session_events;
use super::{
    AiRunCompletion, AiRunLease, PreparedApprovalProviderWait, PreparedApprovalRequest,
    PreparedLiveDeltaEvent, PreparedProviderActivityEvent, PreparedToolCallStart,
    PreparedToolLifecycleEvent, PreparedUiIntentEvent,
};
use crate::orm_native_approvals::{
    PreparedNativeApprovalCandidate, PreparedNativeApprovalReceipt, PreparedNativeBlockedReceipt,
};
use crate::persistence::{
    AiApprovalRecord, AiBudgetReservationRecord, AiNativeApprovalCandidateRecord, AiRunStepRecord,
    AiToolCallRecord, CreateAiBudgetReservationRecordInput,
};
use crate::{AiBudgetAmounts, AiError, AiRunState, AiToolCallId};

pub(super) async fn native_budget(fixture: &Fixture, lease: &AiRunLease) -> Uuid {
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

pub(super) fn native_call(budget: Uuid, risk: &str) -> PreparedToolCallStart {
    let id = Uuid::new_v4();
    PreparedToolCallStart {
        awaits_approval: false,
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
        provider_tool_id: None,
        provider_tool_fingerprint: None,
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

pub(super) fn native_candidate() -> PreparedNativeApprovalCandidate {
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
    // Neither the prepared nor the blocked action ran, so the run keeps its
    // proof that nothing was changed.
    assert_eq!(
        run_record(&fixture, lease.run_id())
            .await
            .effect_free_generation,
        Some(lease.lease_generation())
    );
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

/// A prepared action belongs to the attempt that prepared it. Left behind by a
/// retry, it would refuse every later write and the success of the run.
#[tokio::test]
async fn a_retry_abandons_the_prepared_action_of_its_attempt() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let mut lease = None;
    let mut prepared_calls = Vec::new();
    for _ in 0..2 {
        let claimed = fixture
            .service
            .claim_next("native-worker")
            .await
            .unwrap()
            .unwrap();
        let running = fixture.service.start(&claimed).await.unwrap();
        let budget = native_budget(&fixture, &running).await;
        let prepared = fixture
            .service
            .prepare_native_approval(
                &running,
                native_call(budget, "consequential"),
                native_candidate(),
            )
            .await
            .expect("no earlier attempt holds a prepared action");
        fixture
            .service
            .schedule_retry(prepared.lease(), Duration::ZERO, "provider_unavailable")
            .await
            .unwrap();
        prepared_calls.push(prepared.tool_call_id().0);
        lease = Some(running);
    }
    for id in prepared_calls {
        let candidate = AiNativeApprovalCandidateRecord::find_by_id(&fixture.database, &id)
            .await
            .unwrap()
            .unwrap();
        let call = AiToolCallRecord::find_by_id(&fixture.database, &id)
            .await
            .unwrap()
            .unwrap();
        let step = AiRunStepRecord::find_by_id(&fixture.database, &id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(candidate.state, "abandoned");
        assert_eq!(
            (call.state.as_str(), step.state.as_str()),
            ("cancelled", "cancelled")
        );
    }
    let claimed = fixture
        .service
        .claim_next("native-worker")
        .await
        .unwrap()
        .unwrap();
    let last = fixture.service.start(&claimed).await.unwrap();
    let success = AiRunCompletion::new(AiRunState::Completed, "done", None, None).unwrap();
    fixture.service.finish(&last, success).await.unwrap();
    assert_eq!(
        run_record(&fixture, lease.unwrap().run_id()).await.state,
        "completed"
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
