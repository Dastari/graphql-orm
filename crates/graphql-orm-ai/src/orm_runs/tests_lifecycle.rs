//! Claim, heartbeat, quarantine, and retry-evidence tests.

use std::sync::Arc;

use agql_auth::{Clock, PrincipalReference};
use graphql_orm::graphql::errors::OrmPublicError;
use graphql_orm::graphql::filters::UuidFilter;
use graphql_orm::graphql::orm::TransactionMode;
use time::Duration;
use uuid::Uuid;

use super::checkpoint_parity::{Fixture, attempt_outcomes, fixture, run_record, seed_queued};
use super::tests_support::{inbox_events, seed_queued_with_id, session_events};
use super::{
    AiRunCompletion, AiRunLease, AiRunServiceLimits, OrmAiRunService, lease_from_record,
    open_terminal_event_metadata, run_provider_dispatch_possible,
    visible_provider_reservation_open,
};
use crate::persistence::{
    AiApprovalRecord, AiAuditEventRecord, AiBudgetReservationRecord, AiInboxEventRecord,
    AiInboxEventRecordWhereInput, AiRunAttemptRecord, AiRunRecord, AiRunRecordWhereInput,
    AiToolCallRecord, AiToolCallRecordWhereInput, CreateAiBudgetReservationRecordInput,
    CreateAiToolCallRecordInput, UpdateAiRunRecordInput,
};
use crate::{AiError, AiRunId, AiRunState, AiSessionId};

async fn provider_dispatch_possible(fixture: &Fixture, run_id: AiRunId) -> bool {
    fixture
        .database
        .transaction(TransactionMode::Default, move |tx| {
            Box::pin(async move { visible_provider_reservation_open(tx, run_id.0).await })
        })
        .await
        .expect("provider-dispatch evidence should query")
}

/// A reader that may not see every reservation proves no absence for a started
/// run, and needs none for a run that was never claimed (#1600).
#[tokio::test]
async fn retry_evidence_counts_a_started_run_as_dispatched_when_rows_may_be_hidden() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    let mut run = run_record(&fixture, run_id).await;
    for (generation, filtering_excluded, expected) in [
        (0, false, false),
        (0, true, false),
        (1, true, false),
        (1, false, true),
    ] {
        run.lease_generation = generation;
        let checked = run.clone();
        let possible = fixture
            .database
            .transaction(TransactionMode::Default, move |tx| {
                Box::pin(async move {
                    run_provider_dispatch_possible(tx, &checked, filtering_excluded).await
                })
            })
            .await
            .expect("provider-dispatch evidence should query");
        assert_eq!(possible, expected, "{generation}, {filtering_excluded}");
    }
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
    let owner = AuthPrincipal::from(
        AuthUser::new("run-user".to_owned(), Uuid::new_v4())
            .with_scopes(vec!["ai:chat".to_owned()])
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-run".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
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
            provider_tool_id: None,
            provider_tool_fingerprint: None,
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
    // The start of a consequential call records on the run that it may have
    // taken effect; a call still waiting for its approval has not started.
    if risk != "read_only" && state != "waiting_approval" {
        crate::seeded_rows::execute(
            &fixture.database,
            &format!(
                "UPDATE graphql_orm_ai_runs SET effect_free_generation = 0 WHERE id = '{}'",
                lease.run_id().0
            ),
        )
        .await;
    }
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
    let database = fixture.database.clone();
    let run_id = lease.run_id().0;
    let initial_expiry = lease.lease_expires_at().unix_timestamp();
    // Advance the simulated clock before starting the tool future so any
    // renewal extends the lease past its original expiry. Observe the durable
    // renewal from a separate task so `execution` never holds a pooled SQLite
    // connection while suspended inside `run_with_lease_heartbeat`'s `select!`.
    fixture.clock.advance_seconds(1);
    let observer = tokio::spawn(async move {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                let record = AiRunRecord::find_by_id(&database, &run_id)
                    .await
                    .expect("run lookup should succeed")
                    .expect("run should exist");
                if record
                    .lease_expires_at
                    .is_some_and(|expires| expires > initial_expiry)
                {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("lease heartbeat should renew the running lease");
    });
    let execution = async move {
        observer.await.expect("observer task should complete");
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
