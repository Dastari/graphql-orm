//! Core SQLite unit tests for durable run leasing, recovery, and terminal completion.

use std::sync::Arc;

use agql_auth::{Clock, PrincipalReference};
use graphql_orm::graphql::errors::{OrmErrorCode, OrmPublicError};
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::{ConditionalUpdateOutcome, TransactionError, TransactionMode};
use time::Duration;
use uuid::Uuid;

use super::checkpoint_parity::{Fixture, attempt_outcomes, fixture, run_record, seed_queued};
use super::events::TERMINAL_EVENT_METADATA_FORMAT_V2;
use super::{
    AiRunCompletion, AiRunLease, AiRunRecoveryReport, AiRunServiceLimits, OrmAiRunService,
    PreparedCoordinatorCheckpoint, PreparedCoordinatorCheckpointTool, canonical_second,
    coordinator_checkpoint_hash, open_terminal_event_metadata, retry_transaction,
    run_provider_dispatch_possible,
};
use crate::orm_support::map_transaction;
use crate::persistence::*;
use crate::{AiError, AiRunId, AiRunState, AiSessionId};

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

pub(super) async fn provider_dispatch_possible(fixture: &Fixture, run_id: AiRunId) -> bool {
    fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move { run_provider_dispatch_possible(tx, run_id.0).await })
        })
        .await
        .expect("provider-dispatch evidence should query")
}

#[tokio::test]
async fn retry_evidence_treats_only_absent_or_released_reservations_as_no_dispatch() {
    let empty = fixture().await;
    let empty_run = seed_queued(&empty).await;
    assert!(!provider_dispatch_possible(&empty, empty_run).await);

    for (state, expected) in [
        ("released", false),
        ("expired", false),
        ("reserved", true),
        ("committed", true),
        ("uncertain", true),
        ("future_state", true),
    ] {
        let fixture = fixture().await;
        let run_id = seed_queued(&fixture).await;
        let run = run_record(&fixture, run_id).await;
        AiBudgetReservationRecord::insert(
            &fixture.database,
            CreateAiBudgetReservationRecordInput {
                budget_counter_ids: serde_json::json!([]),
                scope_kind: "tenant".to_owned(),
                scope_id: "tenant-run".to_owned(),
                tenant_id: Some("tenant-run".to_owned()),
                principal_kind: "user".to_owned(),
                principal_subject: "run-user".to_owned(),
                session_id: run.session_id,
                run_id: run.id,
                attempt_id: Uuid::new_v4(),
                lease_generation: 1,
                provider_kind: "openai".to_owned(),
                provider_model: "reviewed-model".to_owned(),
                reasoning_effort: "unspecified".to_owned(),
                pricing_policy_version: "pricing-v1".to_owned(),
                reserved_input_tokens: 1,
                reserved_output_tokens: 1,
                reserved_tool_units: 0,
                reserved_image_units: 0,
                reserved_cost_microunits: 1,
                reserved_runs: 1,
                actual_input_tokens: None,
                actual_cached_input_tokens: None,
                actual_output_tokens: None,
                actual_tool_units: None,
                actual_image_units: None,
                actual_cost_microunits: None,
                actual_runs: None,
                idempotency_key: format!("retry-evidence-{state}"),
                state: state.to_owned(),
                expires_at: (fixture.clock.now() + Duration::minutes(1)).unix_timestamp(),
                reconciled_at: None,
                settlement_examined_at: 0,
            },
        )
        .await
        .expect("test reservation should insert");
        assert_eq!(
            provider_dispatch_possible(&fixture, run_id).await,
            expected,
            "unexpected dispatch evidence for {state}",
        );
    }
}

#[tokio::test]
async fn concurrent_workers_cannot_claim_the_same_run() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;

    let (first, second) = tokio::join!(
        fixture.service.claim_next("worker-a"),
        fixture.service.claim_next("worker-b"),
    );
    let first = first.expect("first claim should not fail");
    let second = second.expect("second claim should not fail");
    let claims: Vec<_> = [first, second].into_iter().flatten().collect();
    assert_eq!(claims.len(), 1, "only one worker may own the run");
    assert_eq!(claims[0].run_id(), run_id);
    assert_eq!(claims[0].lease_generation(), 1);

    let attempts = fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiRunAttemptRecord>()
                    .limit(4)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("attempt history should query");
    assert_eq!(attempts.len(), 1, "one immutable claim fact is written");
    assert_eq!(attempts[0].id, claims[0].attempt_id());
}

#[tokio::test]
async fn heartbeat_rotates_row_version_and_rejects_the_old_lease() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let old = fixture
        .service
        .claim_next("worker-heartbeat")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    fixture.clock.advance_seconds(10);
    let renewed = fixture
        .service
        .heartbeat(&old)
        .await
        .expect("current lease should renew");
    assert!(renewed.lease_expires_at() > old.lease_expires_at());
    assert!(matches!(
        fixture.service.start(&old).await,
        Err(AiError::Conflict)
    ));
    let running = fixture
        .service
        .start(&renewed)
        .await
        .expect("renewed lease should start");
    assert_eq!(running.state(), AiRunState::Running);
}

#[tokio::test]
async fn recovery_requeues_only_pre_provider_claims_and_fences_old_workers() {
    let fixture = fixture().await;
    let safe_run_id = seed_queued(&fixture).await;
    let safe_lease = fixture
        .service
        .claim_next("worker-safe")
        .await
        .expect("safe claim should succeed")
        .expect("safe run should be eligible");
    let uncertain_run_id = seed_queued(&fixture).await;
    let uncertain_lease = fixture
        .service
        .claim_next("worker-uncertain")
        .await
        .expect("uncertain claim should succeed")
        .expect("uncertain run should be eligible");
    let uncertain_lease = fixture
        .service
        .start(&uncertain_lease)
        .await
        .expect("uncertain claim should start");

    fixture.clock.advance_seconds(61);
    let report = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("expired leases should reconcile");
    assert_eq!(report.requeued, 1);
    assert_eq!(report.recovery_required, 1);
    assert_eq!(report.failed, 0);
    assert_eq!(report.completed, 0);
    assert_eq!(
        run_record(&fixture, safe_run_id).await.state,
        AiRunState::RetryScheduled.as_str()
    );
    assert_eq!(
        run_record(&fixture, uncertain_run_id).await.state,
        AiRunState::RecoveryRequired.as_str()
    );
    assert!(matches!(
        fixture.service.heartbeat(&safe_lease).await,
        Err(AiError::Conflict)
    ));
    assert!(matches!(
        fixture.service.heartbeat(&uncertain_lease).await,
        Err(AiError::Conflict)
    ));

    let reclaimed = fixture
        .service
        .claim_next("worker-replacement")
        .await
        .expect("reclaim should succeed")
        .expect("safe retry should be eligible");
    assert_eq!(reclaimed.run_id(), safe_run_id);
    assert_eq!(reclaimed.lease_generation(), 2);
    let outcomes = attempt_outcomes(&fixture).await;
    assert_eq!(outcomes.len(), 2);
    assert!(
        outcomes
            .iter()
            .any(|outcome| outcome.outcome_code == "lease_expired_before_start")
    );
    assert!(
        outcomes
            .iter()
            .any(|outcome| outcome.outcome_code == "lease_expired_after_start")
    );
}

async fn assert_recovery_requeues_completed_tool_batch(provider_response_id: Option<&str>) {
    let fixture = fixture().await;
    let (run_id, checkpoint_id) = seed_completed_tool_batch(&fixture, provider_response_id).await;

    fixture.clock.advance_seconds(61);
    let report = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("exact tool checkpoint should requeue for adoption");
    assert_eq!(report.checkpoint_requeued, 1);
    assert_eq!(report.recovery_required, 0);
    let retry = run_record(&fixture, run_id).await;
    assert_eq!(retry.state, AiRunState::RetryScheduled.as_str());
    assert_eq!(retry.latest_checkpoint_id, Some(checkpoint_id));
    assert_eq!(
        retry.error_code.as_deref(),
        Some("checkpoint_adoption_ready")
    );

    let replacement = fixture
        .service
        .claim_next("worker-tool-adopter")
        .await
        .expect("replacement claim should succeed")
        .expect("checkpoint retry should be eligible");
    assert_eq!(replacement.lease_generation(), 2);
    assert_eq!(replacement.latest_checkpoint_id(), Some(checkpoint_id));
}

/// Seeds a started run whose current attempt committed an exact completed
/// read-only tool-batch checkpoint, and returns its run and checkpoint IDs.
async fn seed_completed_tool_batch(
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

#[tokio::test]
async fn second_lease_expiry_before_adoption_requeues_again_without_aborting_the_pass() {
    for start_replacement in [false, true] {
        let fixture = fixture().await;
        let (run_id, checkpoint_id) =
            seed_completed_tool_batch(&fixture, Some("response-adoption-retry")).await;
        fixture.clock.advance_seconds(61);
        let first = fixture
            .service
            .recover_expired_leases()
            .await
            .expect("first recovery should requeue for adoption");
        assert_eq!(first.checkpoint_requeued, 1);
        let replacement = fixture
            .service
            .claim_next("worker-adopter")
            .await
            .expect("adoption claim should succeed")
            .expect("adoption retry should be eligible");
        assert_eq!(replacement.latest_checkpoint_id(), Some(checkpoint_id));
        if start_replacement {
            fixture
                .service
                .start(&replacement)
                .await
                .expect("adoption attempt should start");
        }
        // An unrelated run whose lease expires in the same pass.
        let other_run = seed_queued(&fixture).await;
        fixture
            .service
            .claim_next("worker-other")
            .await
            .expect("unrelated claim should succeed")
            .expect("unrelated run should be eligible");

        // The adopting attempt dies before consuming the checkpoint.
        fixture.clock.advance_seconds(61);
        let second = fixture
            .service
            .recover_expired_leases()
            .await
            .expect("a pre-adoption expiry must not abort the recovery pass");
        assert_eq!(second.checkpoint_requeued, 1, "start={start_replacement}");
        assert_eq!(second.requeued, 1, "start={start_replacement}");
        assert_eq!(second.quarantined, 0, "start={start_replacement}");
        let retry = run_record(&fixture, run_id).await;
        assert_eq!(retry.state, AiRunState::RetryScheduled.as_str());
        assert_eq!(retry.latest_checkpoint_id, Some(checkpoint_id));
        assert_eq!(
            retry.error_code.as_deref(),
            Some("checkpoint_adoption_ready")
        );
        assert_eq!(
            run_record(&fixture, other_run).await.state,
            AiRunState::RetryScheduled.as_str()
        );
    }
}

#[tokio::test]
async fn recovery_quarantines_a_malformed_row_and_still_recovers_the_rest() {
    let fixture = fixture().await;
    let broken = seed_queued(&fixture).await;
    let broken_lease = fixture
        .service
        .claim_next("worker-broken")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    fixture
        .service
        .start(&broken_lease)
        .await
        .expect("broken run should start");
    let healthy = seed_queued(&fixture).await;
    fixture
        .service
        .claim_next("worker-healthy")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    // Corrupt the running row: its checkpoint pointer names no checkpoint.
    let current = run_record(&fixture, broken).await;
    let outcome = fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.compare_and_swap::<AiRunRecord>(
                    &current.id,
                    current.row_version,
                    AiRunRecordWhereInput::default(),
                    UpdateAiRunRecordInput {
                        latest_checkpoint_id: Some(Some(Uuid::new_v4())),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("test corruption should commit");
    assert!(matches!(outcome, ConditionalUpdateOutcome::Updated(_)));

    fixture.clock.advance_seconds(61);
    let report = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("one malformed row must not abort the recovery pass");
    assert_eq!(report.requeued, 1);
    assert_eq!(report.quarantined, 1);
    assert_eq!(
        run_record(&fixture, healthy).await.state,
        AiRunState::RetryScheduled.as_str()
    );
    let quarantined = run_record(&fixture, broken).await;
    assert_eq!(quarantined.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        quarantined.error_code.as_deref(),
        Some("lease_recovery_state_invalid")
    );
    assert!(quarantined.lease_owner.is_none());
    assert!(quarantined.lease_expires_at.is_none());
    // The quarantined row leaves the scan, so the next pass is clean.
    let next = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("the next pass should succeed");
    assert_eq!(next, AiRunRecoveryReport::default());
}

#[tokio::test]
async fn recovery_quarantines_a_null_lease_expiry_and_still_recovers_the_rest() {
    let fixture = fixture().await;
    let broken = seed_queued(&fixture).await;
    let broken_lease = fixture
        .service
        .claim_next("worker-broken")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    fixture
        .service
        .start(&broken_lease)
        .await
        .expect("broken run should start");
    let healthy = seed_queued(&fixture).await;
    fixture
        .service
        .claim_next("worker-healthy")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    // A leased row with no expiry must be scanned, not silently omitted.
    let current = run_record(&fixture, broken).await;
    let outcome = fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.compare_and_swap::<AiRunRecord>(
                    &current.id,
                    current.row_version,
                    AiRunRecordWhereInput::default(),
                    UpdateAiRunRecordInput {
                        lease_expires_at: Some(None),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("test corruption should commit");
    assert!(matches!(outcome, ConditionalUpdateOutcome::Updated(_)));

    fixture.clock.advance_seconds(61);
    let report = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("one malformed row must not abort the recovery pass");
    assert_eq!(report.requeued, 1);
    assert_eq!(report.quarantined, 1);
    assert_eq!(
        run_record(&fixture, healthy).await.state,
        AiRunState::RetryScheduled.as_str()
    );
    let quarantined = run_record(&fixture, broken).await;
    assert_eq!(quarantined.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        quarantined.error_code.as_deref(),
        Some("lease_recovery_state_invalid")
    );
    assert!(quarantined.lease_owner.is_none());
    assert!(quarantined.lease_expires_at.is_none());
    // The quarantined row leaves the scan, so the next pass is clean.
    let next = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("the next pass should succeed");
    assert_eq!(next, AiRunRecoveryReport::default());
}

#[tokio::test]
async fn a_failed_legacy_terminal_event_cannot_block_a_healthy_claim() {
    let fixture = fixture().await;
    let one = seed_queued(&fixture).await;
    let two = seed_queued(&fixture).await;
    let one_row = run_record(&fixture, one).await;
    let two_row = run_record(&fixture, two).await;
    let (bad, healthy) = if (one_row.created_at, one_row.id) < (two_row.created_at, two_row.id) {
        (one, two)
    } else {
        (two, one)
    };
    let row = run_record(&fixture, bad).await;
    let reference = serde_json::from_value::<PrincipalReference>(row.principal_reference).unwrap();
    let narrowed = crate::principal_projection::test_delegated_references(&reference)
        .pop()
        .unwrap()
        .1;
    AiRunRecord::update_by_id(
        &fixture.database,
        &bad.0,
        UpdateAiRunRecordInput {
            session_id: Some(Uuid::new_v4()),
            principal_reference: Some(serde_json::to_value(narrowed).unwrap()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let mut host = fixture.database.clone();
    host.set_field_policy(crate::custody_field_policy::tests::DenyEverything);
    let service = OrmAiRunService::new(
        host,
        Arc::new(fixture.clock.clone()),
        fixture.service.limits,
    );
    let lease = service
        .claim_next("healthy-after-legacy-failure")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(lease.run_id(), healthy);
    let bad = run_record(&fixture, bad).await;
    assert!(bad.attempt_id.is_none() && bad.lease_owner.is_none());
}

#[tokio::test]
async fn a_malformed_queued_row_cannot_block_every_claim() {
    let fixture = fixture().await;
    // The malformed row sorts first by primary key and creation time.
    let broken = seed_queued_with_id(&fixture, Uuid::from_u128(1)).await;
    let current = run_record(&fixture, broken).await;
    fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.compare_and_swap::<AiRunRecord>(
                    &current.id,
                    current.row_version,
                    AiRunRecordWhereInput::default(),
                    UpdateAiRunRecordInput {
                        lease_owner: Some(Some("ghost-worker".to_owned())),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("test corruption should commit");
    let healthy = seed_queued_with_id(&fixture, Uuid::from_u128(2)).await;
    let lease = fixture
        .service
        .claim_next("worker-claim")
        .await
        .expect("one malformed row must not fail every claim")
        .expect("the healthy run should be claimed");
    assert_eq!(lease.run_id(), healthy);
    let quarantined = run_record(&fixture, broken).await;
    assert_eq!(quarantined.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        quarantined.error_code.as_deref(),
        Some("claim_state_invalid")
    );
}

#[tokio::test]
async fn quarantining_unclaimable_run_unsettles_pending_turn_end_triage() {
    use crate::{
        AiAccessDecision, AiAccessPolicy, AiScope, AiSessionAction, AiSessionSettledOverride,
        AiSessionTriageService, OrmAiSessionTriageService, SettleAiSessionInput,
    };
    use agql_auth::{AccessTokenMetadata, AuthPrincipal, AuthUser, SessionContext};

    struct AllowTriage;

    #[async_trait::async_trait]
    impl AiAccessPolicy for AllowTriage {
        async fn can_access_scope(
            &self,
            _: &AuthPrincipal,
            _: &AiScope,
            _: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("run-quarantine-triage-test", "v1")
        }

        async fn can_access_session(
            &self,
            _: &AuthPrincipal,
            _: AiSessionId,
            _: AiSessionAction,
        ) -> AiAccessDecision {
            AiAccessDecision::allow("run-quarantine-triage-test", "v1")
        }
    }

    let fixture = fixture().await;
    let broken = seed_queued_with_id(&fixture, Uuid::from_u128(101)).await;
    let current = run_record(&fixture, broken).await;
    let broken_session_id = current.session_id;
    let owner = AuthPrincipal::User(AuthUser {
        user_id: "run-user".to_owned(),
        session_id: Uuid::new_v4(),
        roles: vec![],
        scopes: vec!["ai:chat".to_owned()],
        session: SessionContext::default(),
        token_claims: AccessTokenMetadata {
            tenant_id: Some("tenant-run".to_owned()),
            ..AccessTokenMetadata::default()
        },
    });
    let triage = OrmAiSessionTriageService::new(
        fixture.database.clone(),
        Arc::new(AllowTriage),
        Arc::new(fixture.clock.clone()),
    );
    let pending = triage
        .settle_session(
            &owner,
            SettleAiSessionInput {
                session_id: broken_session_id,
            },
        )
        .await
        .expect("queued run session should record PendingTurnEnd");
    assert_eq!(
        pending.settled_override,
        Some(AiSessionSettledOverride::PendingTurnEnd)
    );

    // Corrupt claim linkage so claim_next must quarantine this run into RecoveryRequired.
    fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move {
                tx.compare_and_swap::<AiRunRecord>(
                    &current.id,
                    current.row_version,
                    AiRunRecordWhereInput::default(),
                    UpdateAiRunRecordInput {
                        lease_owner: Some(Some("ghost-worker".to_owned())),
                        ..Default::default()
                    },
                )
                .await
                .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("test corruption should commit");

    let healthy = seed_queued_with_id(&fixture, Uuid::from_u128(102)).await;
    let lease = fixture
        .service
        .claim_next("worker-quarantine-triage")
        .await
        .expect("claim_next should quarantine the malformed run and proceed")
        .expect("healthy run should still be claimed");
    assert_eq!(lease.run_id(), healthy);

    let quarantined = run_record(&fixture, broken).await;
    assert_eq!(quarantined.state, AiRunState::RecoveryRequired.as_str());
    assert_eq!(
        quarantined.error_code.as_deref(),
        Some("claim_state_invalid")
    );

    let after = triage
        .session_triage(&owner, AiSessionId(broken_session_id))
        .await
        .expect("triage read should succeed")
        .expect("session should be visible");
    assert!(!after.settled);
    assert_eq!(after.settled_at, None);
    assert_eq!(
        after.settled_override,
        Some(AiSessionSettledOverride::Unsettled)
    );
    assert!(after.unsettled_at.is_some());

    let events = AiInboxEventRecord::query(fixture.database.pool())
        .filter(AiInboxEventRecordWhereInput {
            session_id: Some(UuidFilter {
                eq: Some(broken_session_id),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(20)
        .fetch_all()
        .await
        .expect("inbox events should load");
    assert!(events.iter().any(|event| {
        event.event_type == crate::orm_session_triage::SESSION_TRIAGE_CHANGED_EVENT
            && event.protected_payload.as_ref().is_some_and(|payload| {
                payload["value"]["action"] == "unsettled"
                    && payload["value"]["reason"] == "run_recovery_required"
            })
    }));
}

async fn insert_tool_call(fixture: &Fixture, lease: &AiRunLease, risk: &str, state: &str) -> Uuid {
    let id = Uuid::new_v4();
    AiToolCallRecord::insert(
        &fixture.database,
        CreateAiToolCallRecordInput {
            id,
            run_id: lease.run_id().0,
            provider_call_key: format!("call-key-{id}"),
            provider_call_id: format!("call-{id}"),
            provider_kind: Some("openai".to_owned()),
            provider_model: Some("retry-evidence".to_owned()),
            provider_response_id: Some("response-retry-evidence".to_owned()),
            budget_reservation_id: None,
            provider_turn_index: 0,
            tool_call_index: 0,
            tool_id: "records.update".to_owned(),
            tool_fingerprint: "tool-fingerprint".to_owned(),
            execution_provenance: None,
            protected_arguments: None,
            argument_hash: "argument-hash".to_owned(),
            protected_result: None,
            protected_result_source: None,
            payload_purged_at: None,
            risk: risk.to_owned(),
            authorization_code: Some("allowed".to_owned()),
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
            lease_generation: lease.lease_generation(),
            state: state.to_owned(),
            completed_at: None,
        },
    )
    .await
    .expect("tool call should insert");
    id
}

#[tokio::test]
async fn a_cancelled_run_whose_mutation_may_have_run_is_not_retryable() {
    for (risk, state, admission) in [
        ("read_only", "completed", "allowed"),
        ("non_idempotent_write", "waiting_approval", "allowed"),
        ("non_idempotent_write", "completed", "refused_uncertain"),
        ("low_risk_write", "executing", "refused_uncertain"),
        // Cancellation of an executing call records `cancelled` with no
        // consumed approval proving it never reached the resolver.
        ("high_impact", "cancelled", "refused_uncertain"),
    ] {
        let fixture = fixture().await;
        seed_queued(&fixture).await;
        let lease = fixture
            .service
            .claim_next("worker-cancel-evidence")
            .await
            .expect("claim should succeed")
            .expect("run should be eligible");
        let lease = fixture
            .service
            .start(&lease)
            .await
            .expect("run should start");
        insert_tool_call(&fixture, &lease, risk, state).await;
        fixture
            .service
            .finish(
                &lease,
                AiRunCompletion::new(
                    AiRunState::Cancelled,
                    "owner_cancelled",
                    Some("owner_cancelled".to_owned()),
                    None,
                )
                .expect("cancellation should validate"),
            )
            .await
            .expect("cancellation should commit");
        let events = session_events(&fixture).await;
        assert_eq!(events.len(), 1);
        assert_eq!(
            events[0].protected_payload["value"]["failure"]["admission"],
            serde_json::json!(admission),
            "risk={risk} state={state}"
        );
    }
}

#[tokio::test]
async fn tool_execution_renews_the_lease_until_it_finishes() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    // A three-second lease renews every second.
    let service = OrmAiRunService::new(
        fixture.database.clone(),
        Arc::new(fixture.clock.clone()),
        AiRunServiceLimits::new(Duration::seconds(3), Duration::hours(1), 16, 2, 8)
            .expect("short lease limits should validate"),
    );
    let lease = service
        .claim_next("worker-tool-heartbeat")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let lease = service.start(&lease).await.expect("run should start");
    let clock = fixture.clock.clone();
    // A resolver that outlasts several heartbeat intervals. The clock
    // moves once, so any renewal extends the lease past its original
    // expiry; no timing race with the simulated clock is involved.
    let execution = async move {
        clock.advance_seconds(1);
        tokio::time::sleep(std::time::Duration::from_millis(4_500)).await;
        "done"
    };
    let (output, renewed) = service.run_with_lease_heartbeat(&lease, execution).await;
    assert_eq!(output, "done");
    assert!(renewed.lease_expires_at() > lease.lease_expires_at());
    // The renewal rotated the fence, so the pre-tool proof is stale.
    assert!(matches!(
        service.heartbeat(&lease).await,
        Err(AiError::Conflict)
    ));
    service
        .heartbeat(&renewed)
        .await
        .expect("the renewed proof stays current");
}

#[tokio::test]
async fn lease_recovery_grace_tolerates_a_fast_recovery_clock() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    fixture
        .service
        .claim_next("worker-grace")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let limits = fixture
        .service
        .limits
        .with_lease_recovery_grace(Duration::seconds(30))
        .expect("grace within the lease TTL should validate");
    assert!(
        fixture
            .service
            .limits
            .with_lease_recovery_grace(Duration::seconds(61))
            .is_err()
    );
    assert!(
        fixture
            .service
            .limits
            .with_lease_recovery_grace(Duration::seconds(-1))
            .is_err()
    );
    assert!(
        fixture
            .service
            .limits
            .with_lease_recovery_grace(Duration::MAX)
            .is_err()
    );
    assert!(
        fixture
            .service
            .limits
            .with_lease_recovery_grace(Duration::seconds(60))
            .is_ok()
    );
    let recovering = OrmAiRunService::new(
        fixture.database.clone(),
        Arc::new(fixture.clock.clone()),
        limits,
    );
    // The recovering process's clock runs 20 seconds past the lease.
    fixture.clock.advance_seconds(80);
    assert_eq!(
        recovering
            .recover_expired_leases()
            .await
            .expect("recovery should succeed")
            .requeued,
        0
    );
    assert_eq!(
        run_record(&fixture, run_id).await.state,
        AiRunState::Leased.as_str()
    );
    fixture.clock.advance_seconds(11);
    assert_eq!(
        recovering
            .recover_expired_leases()
            .await
            .expect("recovery should succeed")
            .requeued,
        1
    );
}

#[tokio::test]
async fn a_returned_retained_response_is_recorded_even_after_the_lease_is_lost() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    let lease = fixture
        .service
        .claim_next("worker-retained")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let ledger = || async {
        fixture
            .database
            .transaction(TransactionMode::Default, |tx| {
                Box::pin(async move {
                    tx.query::<AiStoredProviderResponseRecord>()
                        .limit(4)
                        .fetch_all()
                        .await
                        .map_err(OrmPublicError::from)
                })
            })
            .await
            .expect("ledger should load")
    };
    // A provider that did not store the response records nothing.
    let unstored = crate::AiProviderCallResult::test_result(&lease, None, "resp_kept", vec![]);
    fixture
        .service
        .record_retained_provider_response(&lease, &unstored)
        .await
        .expect("nothing to record");
    assert!(ledger().await.is_empty());

    // The lease expires and is recovered before the coordinator records.
    fixture.clock.advance_seconds(61);
    fixture.service.recover_expired_leases().await.unwrap();
    let stored = unstored.with_test_provider_retains_responses(true);
    fixture
        .service
        .record_retained_provider_response(&lease, &stored)
        .await
        .expect("recording needs no live lease");
    // Idempotent.
    fixture
        .service
        .record_retained_provider_response(&lease, &stored)
        .await
        .unwrap();
    let rows = ledger().await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, lease.session_id().0);
    assert_eq!(rows[0].provider_response_id, "resp_kept");
    assert_eq!(rows[0].cleanup_state, "retained");
}

async fn stored_response_rows(fixture: &Fixture) -> Vec<AiStoredProviderResponseRecord> {
    fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiStoredProviderResponseRecord>()
                    .limit(8)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("ledger should load")
}

#[tokio::test]
async fn a_retained_response_is_never_filed_under_another_run() {
    let fixture = fixture().await;
    seed_queued(&fixture).await;
    seed_queued(&fixture).await;
    let first = fixture
        .service
        .claim_next("worker-a")
        .await
        .unwrap()
        .unwrap();
    let second = fixture
        .service
        .claim_next("worker-b")
        .await
        .unwrap()
        .unwrap();
    assert_ne!(first.session_id(), second.session_id());
    let result = crate::AiProviderCallResult::test_result(&first, None, "resp_first", vec![])
        .with_test_provider_retains_responses(true);
    assert!(matches!(
        fixture
            .service
            .record_retained_provider_response(&second, &result)
            .await,
        Err(AiError::InvalidInput(_))
    ));
    assert!(stored_response_rows(&fixture).await.is_empty());
    fixture
        .service
        .record_retained_provider_response(&first, &result)
        .await
        .expect("the matching run records");
    let rows = stored_response_rows(&fixture).await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].session_id, first.session_id().0);
}

#[tokio::test]
async fn a_response_returned_after_session_deletion_is_due_at_once() {
    for state in ["deleting", "deleted"] {
        let fixture = fixture().await;
        seed_queued(&fixture).await;
        let lease = fixture
            .service
            .claim_next("worker-late")
            .await
            .unwrap()
            .unwrap();
        let session = AiSessionRecord::find_by_id(&fixture.database, &lease.session_id().0)
            .await
            .unwrap()
            .unwrap();
        AiSessionRecord::update_by_id(
            &fixture.database,
            &session.id,
            UpdateAiSessionRecordInput {
                state: Some(state.to_owned()),
                deleted_at: Some(Some(fixture.clock.now().unix_timestamp())),
                ..Default::default()
            },
        )
        .await
        .unwrap();
        let result = crate::AiProviderCallResult::test_result(&lease, None, "resp_late", vec![])
            .with_test_provider_retains_responses(true);
        fixture
            .service
            .record_retained_provider_response(&lease, &result)
            .await
            .expect("a late response still records");
        let rows = stored_response_rows(&fixture).await;
        assert_eq!(rows.len(), 1, "{state}");
        if state == "deleted" {
            // Retention releases only rows of deleting sessions, so a
            // finalized session's row is due at once instead of staying
            // retained forever.
            assert_eq!(rows[0].cleanup_state, "delete_required");
            assert_eq!(
                rows[0].cleanup_next_attempt_at,
                Some(fixture.clock.now().unix_timestamp())
            );
        } else {
            // A deleting session keeps its purge cutoff: retention
            // releases the row then, and finalization waits for it.
            assert_eq!(rows[0].cleanup_state, "retained");
        }
    }
}

#[tokio::test]
async fn default_limits_tolerate_a_recovery_clock_ahead_of_the_lease_holder() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    // A 60-second lease gets the default grace: a quarter of its TTL.
    let limits = AiRunServiceLimits::new(Duration::seconds(60), Duration::hours(1), 16, 2, 8)
        .expect("default limits should validate");
    assert_eq!(limits.lease_recovery_grace(), Duration::seconds(15));
    let service = OrmAiRunService::new(
        fixture.database.clone(),
        Arc::new(fixture.clock.clone()),
        limits,
    );
    service
        .claim_next("worker-default-grace")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    // The recovering process's clock is ten seconds ahead of the lease
    // holder's. By its clock the lease expired five seconds ago, while the
    // holder still has five seconds left to heartbeat.
    fixture.clock.advance_seconds(65);
    assert_eq!(
        service
            .recover_expired_leases()
            .await
            .expect("recovery should succeed")
            .requeued,
        0
    );
    assert_eq!(
        run_record(&fixture, run_id).await.state,
        AiRunState::Leased.as_str()
    );
    // Once the grace has also passed, the dead lease is recovered.
    fixture.clock.advance_seconds(11);
    assert_eq!(
        service
            .recover_expired_leases()
            .await
            .expect("recovery should succeed")
            .requeued,
        1
    );

    // The default is capped at 30 seconds, rounds down to whole seconds,
    // and a host can still opt out.
    let limits = |ttl| AiRunServiceLimits::new(ttl, Duration::hours(1), 16, 2, 8).unwrap();
    assert_eq!(
        limits(Duration::hours(1)).lease_recovery_grace(),
        Duration::seconds(30)
    );
    assert_eq!(
        limits(Duration::seconds(10)).lease_recovery_grace(),
        Duration::seconds(2)
    );
    assert_eq!(
        limits(Duration::seconds(3)).lease_recovery_grace(),
        Duration::ZERO
    );
    assert_eq!(
        limits(Duration::hours(1))
            .with_lease_recovery_grace(Duration::ZERO)
            .unwrap()
            .lease_recovery_grace(),
        Duration::ZERO
    );
}

#[tokio::test]
async fn a_retry_after_a_lost_commit_acknowledgement_does_not_repeat_the_transition() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    let lease = fixture
        .service
        .claim_next("worker-lost-ack")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let lease = fixture
        .service
        .start(&lease)
        .await
        .expect("run should start");
    let completion = AiRunCompletion::new(
        AiRunState::Failed,
        "provider_failed",
        Some("provider_failed".to_owned()),
        None,
    )
    .expect("completion should validate");
    let now = canonical_second(fixture.clock.now());
    let mut attempts = 0;
    let result = retry_transaction(2, || {
        attempts += 1;
        let first = attempts == 1;
        let attempt = fixture
            .service
            .finish_once(lease.clone(), completion.clone(), now);
        async move {
            let outcome = attempt.await;
            if first {
                // The first attempt committed, but its acknowledgement
                // was lost and surfaced as a retryable failure.
                outcome?;
                return Err(TransactionError::Retryable(OrmPublicError::new(
                    OrmErrorCode::ServiceUnavailable,
                )));
            }
            outcome
        }
    })
    .await;
    assert_eq!(attempts, 2, "the lost acknowledgement must be retried");
    assert!(
        matches!(result.map_err(map_transaction), Err(AiError::Conflict)),
        "the retried transition must be refused by its fence"
    );
    assert_eq!(
        run_record(&fixture, run_id).await.state,
        AiRunState::Failed.as_str()
    );
    assert_eq!(attempt_outcomes(&fixture).await.len(), 1);
    assert_eq!(session_events(&fixture).await.len(), 1);
    assert_eq!(inbox_events(&fixture).await.len(), 1);
}

#[tokio::test]
async fn recovery_requeues_stateful_and_stateless_completed_tool_batches() {
    assert_recovery_requeues_completed_tool_batch(Some("response-tool-checkpoint")).await;
    assert_recovery_requeues_completed_tool_batch(None).await;
}

#[tokio::test]
async fn terminal_completion_is_fenced_and_records_one_immutable_outcome() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    let leased = fixture
        .service
        .claim_next("worker-complete")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let running = fixture
        .service
        .start(&leased)
        .await
        .expect("run should start");
    let completion = AiRunCompletion::new(
        AiRunState::Completed,
        "provider_completed",
        None,
        Some("response-safe-reference".to_owned()),
    )
    .expect("completion should validate");
    fixture
        .service
        .finish(&running, completion)
        .await
        .expect("current fence should finish");

    let record = run_record(&fixture, run_id).await;
    assert_eq!(record.state, AiRunState::Completed.as_str());
    assert!(record.lease_owner.is_none());
    let outcomes = attempt_outcomes(&fixture).await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(outcomes[0].attempt_id, running.attempt_id());
    assert_eq!(outcomes[0].final_state, AiRunState::Completed.as_str());
    assert_eq!(
        outcomes[0].provider_response_id.as_deref(),
        Some("response-safe-reference")
    );
    let events = session_events(&fixture).await;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].event_type, "run_completed");
    assert_eq!(events[0].run_id, Some(run_id.0));
    assert_eq!(events[0].sequence, 1);
    assert_eq!(
        open_terminal_event_metadata(&events[0].event_type, &events[0].protected_payload)
            .expect("terminal metadata should validate")
            .expect("terminal event should use metadata-only envelope"),
        serde_json::json!({
            "format": TERMINAL_EVENT_METADATA_FORMAT_V2,
            "state": "completed",
            "failure": serde_json::Value::Null,
        })
    );
    let inbox = inbox_events(&fixture).await;
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0].event_type, "run_completed");
    assert_eq!(inbox[0].session_id, Some(running.session_id().0));
    assert!(matches!(
        fixture
            .service
            .finish(
                &running,
                AiRunCompletion::new(AiRunState::Failed, "late_failure", None, None)
                    .expect("failure should validate")
            )
            .await,
        Err(AiError::Conflict)
    ));
    assert_eq!(session_events(&fixture).await.len(), 1);
    assert_eq!(inbox_events(&fixture).await.len(), 1);
    assert_eq!(attempt_outcomes(&fixture).await.len(), 1);
}

#[tokio::test]
async fn failed_and_recovery_completions_publish_exact_canonical_events() {
    for (state, event_type, code) in [
        (AiRunState::Failed, "run_failed", "provider_failed"),
        (
            AiRunState::RecoveryRequired,
            "run_recovery_required",
            "provider_ambiguous",
        ),
    ] {
        let fixture = fixture().await;
        let run_id = seed_queued(&fixture).await;
        let lease = fixture
            .service
            .claim_next("worker-terminal-event")
            .await
            .expect("claim should succeed")
            .expect("run should be eligible");
        let lease = fixture
            .service
            .start(&lease)
            .await
            .expect("run should start");
        fixture
            .service
            .finish(
                &lease,
                AiRunCompletion::new(state, code, Some(code.to_owned()), None)
                    .expect("terminal completion should validate"),
            )
            .await
            .expect("terminal completion should commit");

        assert_eq!(run_record(&fixture, run_id).await.state, state.as_str());
        let events = session_events(&fixture).await;
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].event_type, event_type);
        assert_eq!(events[0].run_id, Some(run_id.0));
        let inbox = inbox_events(&fixture).await;
        assert_eq!(inbox.len(), 1);
        assert_eq!(inbox[0].event_type, event_type);
        assert_eq!(attempt_outcomes(&fixture).await.len(), 1);
    }
}

#[tokio::test]
async fn terminal_event_failure_rolls_back_run_outcome_and_watermarks() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    let lease = fixture
        .service
        .claim_next("worker-terminal-rollback")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let lease = fixture
        .service
        .start(&lease)
        .await
        .expect("run should start");
    let session = AiSessionRecord::find_by_id(&fixture.database, &lease.session_id().0)
        .await
        .expect("session lookup should succeed")
        .expect("session should exist");
    fixture
        .database
        .transaction(TransactionMode::StateMachine, move |tx| {
            Box::pin(async move {
                let outcome = tx
                    .compare_and_swap::<AiSessionRecord>(
                        &session.id,
                        session.row_version,
                        AiSessionRecordWhereInput::default(),
                        UpdateAiSessionRecordInput {
                            stream_head: Some(i64::MAX),
                            ..Default::default()
                        },
                    )
                    .await
                    .map_err(OrmPublicError::from)?;
                if matches!(outcome, ConditionalUpdateOutcome::Updated(_)) {
                    Ok(())
                } else {
                    Err(OrmPublicError::new(OrmErrorCode::Conflict))
                }
            })
        })
        .await
        .expect("test should inject a terminal-event sequence overflow");

    assert!(matches!(
        fixture
            .service
            .finish(
                &lease,
                AiRunCompletion::new(
                    AiRunState::RecoveryRequired,
                    "terminal_event_failure",
                    Some("terminal_event_failure".to_owned()),
                    None,
                )
                .expect("completion should validate"),
            )
            .await,
        Err(AiError::PersistenceFailed)
    ));
    assert_eq!(
        run_record(&fixture, run_id).await.state,
        AiRunState::Running.as_str()
    );
    assert!(attempt_outcomes(&fixture).await.is_empty());
    assert!(session_events(&fixture).await.is_empty());
    assert!(inbox_events(&fixture).await.is_empty());
}

#[tokio::test]
async fn scheduled_retry_relinquishes_fence_and_uses_a_new_generation() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    let running = fixture
        .service
        .claim_next("worker-retry")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let running = fixture
        .service
        .start(&running)
        .await
        .expect("run should start");
    fixture
        .service
        .schedule_retry(&running, Duration::seconds(30), "provider_unavailable")
        .await
        .expect("bounded retry should schedule");
    assert_eq!(
        run_record(&fixture, run_id).await.state,
        AiRunState::RetryScheduled.as_str()
    );
    assert!(
        fixture
            .service
            .claim_next("worker-too-early")
            .await
            .expect("early claim should query")
            .is_none()
    );
    fixture.clock.advance_seconds(30);
    let retry = fixture
        .service
        .claim_next("worker-retry-next")
        .await
        .expect("retry claim should succeed")
        .expect("retry should now be eligible");
    assert_eq!(retry.run_id(), run_id);
    assert_eq!(retry.retry_count(), 1);
    assert_eq!(retry.lease_generation(), 2);
}
