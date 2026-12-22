//! Giving back the claim of a turn whose adapter refused to start (#1707).

use std::sync::Arc;

use agql_auth::Clock as _;
use graphql_orm::db::Database;
use uuid::Uuid;

use super::record::{AiProviderSessionBindingRecord, UpdateAiProviderSessionBindingRecordInput};
use super::tests_support::{
    ParkFixture, TestAccess, TestPrincipalResolver, TestProtection, parked_wait_fixture,
    parked_wait_fixture_on, update_binding,
};
use super::validation::claim_from_record;
use crate::persistence::{
    AiAuditEventRecord, AiBudgetReservationRecord, AiMessageRecord, AiRunRecord, AiSessionRecord,
    AiToolCallRecord, UpdateAiBudgetReservationRecordInput, UpdateAiRunRecordInput,
    UpdateAiSessionRecordInput,
};
use crate::{
    AiError, AiOrmBackend, AiProviderSessionClaim, AiProviderSessionService as _,
    AiProviderUnusedSessionReason as Reason, AiRunDispositionService as _,
};

/// A running first turn that claimed the session and was refused: its
/// reservation is released and it has neither a checkpoint nor output.
async fn refused_turn() -> ParkFixture {
    refused_turn_of(parked_wait_fixture().await).await
}

async fn refused_turn_of(mut fixture: ParkFixture) -> ParkFixture {
    update_reservation(&fixture, "released").await;
    update_run(
        &fixture,
        UpdateAiRunRecordInput {
            latest_checkpoint_id: Some(None),
            ..Default::default()
        },
    )
    .await;
    let run = AiRunRecord::find_by_id(&fixture.database, &fixture.lease.run_id().0)
        .await
        .unwrap()
        .unwrap();
    fixture.lease = crate::orm_runs::lease_from_record(&run).unwrap();
    fixture
}

async fn update_run(fixture: &ParkFixture, update: UpdateAiRunRecordInput) {
    AiRunRecord::update_by_id(&fixture.database, &fixture.lease.run_id().0, update)
        .await
        .unwrap()
        .unwrap();
}

async fn update_session(fixture: &ParkFixture, update: UpdateAiSessionRecordInput) {
    AiSessionRecord::update_by_id(&fixture.database, &fixture.lease.session_id().0, update)
        .await
        .unwrap()
        .unwrap();
}

async fn update_reservation(fixture: &ParkFixture, state: &str) {
    let rows = AiBudgetReservationRecord::query(fixture.database.pool())
        .limit(64)
        .fetch_all()
        .await
        .unwrap()
        .into_iter()
        .filter(|row| row.run_id == fixture.lease.run_id().0)
        .collect::<Vec<_>>();
    assert_eq!(rows.len(), 1);
    AiBudgetReservationRecord::update_by_id(
        &fixture.database,
        &rows[0].id,
        UpdateAiBudgetReservationRecordInput {
            state: Some(state.to_owned()),
            ..Default::default()
        },
    )
    .await
    .unwrap()
    .unwrap();
}

/// An answer that the run stored without moving the session's message head.
async fn insert_answer(fixture: &ParkFixture) -> Uuid {
    let id = Uuid::new_v4();
    AiMessageRecord::insert(
        &fixture.database,
        crate::persistence::CreateAiMessageRecordInput {
            id,
            session_id: fixture.lease.session_id().0,
            sequence: 2,
            message_role: "assistant".to_owned(),
            author_principal_kind: None,
            author_subject: None,
            client_message_id: None,
            content_hash: None,
            run_id: Some(fixture.lease.run_id().0),
            provider_kind: None,
            provider_model: None,
            protected_preview: None,
            block_count: 0,
            completion_state: "streaming".to_owned(),
            finalized_at: None,
            content_purged_at: None,
        },
    )
    .await
    .unwrap();
    id
}

async fn insert_tool_call(fixture: &ParkFixture) -> Uuid {
    let id = Uuid::new_v4();
    AiToolCallRecord::insert(
        &fixture.database,
        crate::persistence::CreateAiToolCallRecordInput {
            id,
            run_id: fixture.lease.run_id().0,
            provider_call_key: format!("key-{id}"),
            provider_call_id: format!("call-{id}"),
            provider_kind: None,
            provider_model: None,
            provider_response_id: None,
            budget_reservation_id: None,
            provider_turn_index: 0,
            tool_call_index: 0,
            tool_id: "records.read".to_owned(),
            tool_fingerprint: "e".repeat(64),
            provider_tool_id: None,
            provider_tool_fingerprint: None,
            execution_provenance: None,
            protected_arguments: None,
            argument_hash: "f".repeat(64),
            protected_result: None,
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
            idempotency_key: Some(id.to_string()),
            correlation_id: None,
            causation_id: None,
            delegation_reference: None,
            lease_generation: 1,
            state: "completed".to_owned(),
            completed_at: Some(1),
        },
    )
    .await
    .unwrap();
    id
}

async fn binding(fixture: &ParkFixture) -> AiProviderSessionBindingRecord {
    AiProviderSessionBindingRecord::find_by_id(&fixture.database, &fixture.binding_id)
        .await
        .unwrap()
        .unwrap()
}

async fn claim(fixture: &ParkFixture) -> AiProviderSessionClaim {
    claim_from_record(&binding(fixture).await, fixture.lease.principal_reference()).unwrap()
}

async fn release(fixture: &ParkFixture) -> Result<(), AiError> {
    let claim = claim(fixture).await;
    fixture
        .service
        .release_unused_claim(&fixture.lease, &claim, Reason::AtCapacity)
        .await
        .map(|_| ())
}

/// The release fails and the binding stays exactly as it was claimed.
async fn assert_denied(fixture: &ParkFixture, case: &str) {
    let before = binding(fixture).await;
    assert!(release(fixture).await.is_err(), "{case}");
    let after = binding(fixture).await;
    assert_eq!(after.state, "claimed", "{case}");
    assert_eq!(after.row_version, before.row_version, "{case}");
}

async fn set_binding(fixture: &ParkFixture, update: UpdateAiProviderSessionBindingRecordInput) {
    update_binding(&fixture.database, fixture.binding_id, update).await;
}

#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_an_unused_claim_returns_the_same_session_to_rest() {
    let fixture = refused_turn().await;
    let before = binding(&fixture).await;
    let first = claim(&fixture).await;
    let view = fixture
        .service
        .release_unused_claim(&fixture.lease, &first, Reason::SessionBusy)
        .await
        .unwrap();
    assert_eq!(view.state(), crate::AiProviderSessionState::Active);

    let at_rest = binding(&fixture).await;
    assert_eq!(at_rest.state, "active");
    assert!(at_rest.claimed_run_id.is_none() && at_rest.claimed_attempt_id.is_none());
    assert!(at_rest.claimed_run_lease_generation.is_none() && at_rest.claim_owner.is_none());
    assert!(at_rest.claim_expires_at.is_none() && at_rest.cleanup_reason_code.is_none());
    assert_eq!(at_rest.row_version, before.row_version + 1);
    assert_eq!(at_rest.claim_generation, before.claim_generation);
    assert_eq!(at_rest.cleanup_generation, before.cleanup_generation);
    assert_eq!(at_rest.owner_subject, before.owner_subject);
    assert_eq!(at_rest.cursor_fingerprint, before.cursor_fingerprint);
    assert_eq!(at_rest.protected_cursor, before.protected_cursor);
    assert_eq!(
        at_rest.through_message_sequence,
        before.through_message_sequence
    );
    assert_eq!(
        at_rest.transcript_fingerprint,
        before.transcript_fingerprint
    );
    assert_eq!(at_rest.idle_expires_at, before.idle_expires_at);
    assert_eq!(at_rest.absolute_expires_at, before.absolute_expires_at);

    let audits = AiAuditEventRecord::query(fixture.database.pool())
        .limit(64)
        .fetch_all()
        .await
        .unwrap()
        .into_iter()
        .filter(|event| event.action == "ai.provider_session.claim_released")
        .collect::<Vec<_>>();
    assert_eq!(audits.len(), 1);
    assert_eq!(audits[0].reason_code, Reason::SessionBusy.as_str());
    assert_eq!(audits[0].resource_reference, fixture.binding_id.to_string());

    // The spent claim has no authority over the session any more.
    assert!(
        fixture
            .service
            .release_unused_claim(&fixture.lease, &first, Reason::SessionBusy)
            .await
            .is_err()
    );
    assert!(
        fixture
            .service
            .require_cleanup(&first, "provider_session_pre_transport_failure")
            .await
            .is_err()
    );
    assert_eq!(binding(&fixture).await.row_version, at_rest.row_version);

    // The next claim is a new generation of the same session, and the old one
    // cannot give it back either.
    let second = fixture
        .service
        .claim_for_run(
            &fixture.lease,
            &first.descriptor,
            &first.transcript_fingerprint,
        )
        .await
        .unwrap();
    assert_eq!(second.binding_id, first.binding_id);
    assert_eq!(
        second.binding_claim_generation,
        first.binding_claim_generation + 1
    );
    assert!(
        fixture
            .service
            .release_unused_claim(&fixture.lease, &first, Reason::AtCapacity)
            .await
            .is_err()
    );
    assert_eq!(binding(&fixture).await.state, "claimed");
}

/// Changes one row at a time and restores it, so that each denial has a known
/// cause. The final release proves that nothing else was wrong.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_claim_is_released_only_with_the_whole_proof() {
    let fixture = refused_turn().await;
    let original = binding(&fixture).await;
    let now = fixture.clock.now().unix_timestamp();

    for (case, broken, repaired) in [
        ("a cancelled run", "cancelled", "running"),
        ("a run waiting for approval", "waiting_approval", "running"),
    ] {
        for state in [broken, repaired] {
            update_run(
                &fixture,
                UpdateAiRunRecordInput {
                    state: Some(state.to_owned()),
                    ..Default::default()
                },
            )
            .await;
            if state == broken {
                assert_denied(&fixture, case).await;
            }
        }
    }
    for generation in [2, 1] {
        update_run(
            &fixture,
            UpdateAiRunRecordInput {
                lease_generation: Some(generation),
                ..Default::default()
            },
        )
        .await;
        if generation == 2 {
            assert_denied(&fixture, "a lost lease").await;
        }
    }
    for checkpoint in [Some(fixture.source_checkpoint.id), None] {
        update_run(
            &fixture,
            UpdateAiRunRecordInput {
                latest_checkpoint_id: Some(checkpoint),
                ..Default::default()
            },
        )
        .await;
        if checkpoint.is_some() {
            assert_denied(&fixture, "a checkpoint").await;
        }
    }
    for state in ["reserved", "uncertain", "committed", "released"] {
        update_reservation(&fixture, state).await;
        if state != "released" {
            assert_denied(&fixture, state).await;
        }
    }
    for deleted_at in [Some(now), None] {
        update_session(
            &fixture,
            UpdateAiSessionRecordInput {
                deleted_at: Some(deleted_at),
                ..Default::default()
            },
        )
        .await;
        if deleted_at.is_some() {
            assert_denied(&fixture, "a deleted session").await;
        }
    }
    let owner = original.owner_subject.clone();
    for subject in [Uuid::new_v4().to_string(), owner] {
        let broken = subject != original.owner_subject;
        update_session(
            &fixture,
            UpdateAiSessionRecordInput {
                owner_subject: Some(subject),
                ..Default::default()
            },
        )
        .await;
        if broken {
            assert_denied(&fixture, "another owner").await;
        }
    }
    for message_head in [2, 1] {
        update_session(
            &fixture,
            UpdateAiSessionRecordInput {
                message_head: Some(message_head),
                ..Default::default()
            },
        )
        .await;
        if message_head == 2 {
            assert_denied(&fixture, "a later message").await;
        }
    }
    for role in ["assistant", "user"] {
        AiMessageRecord::update_by_id(
            &fixture.database,
            &fixture.lease.input_message_id(),
            crate::persistence::UpdateAiMessageRecordInput {
                message_role: Some(role.to_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .unwrap();
        if role == "assistant" {
            assert_denied(&fixture, "an input that the user did not write").await;
        }
    }

    let answer = insert_answer(&fixture).await;
    assert_denied(&fixture, "a stored answer").await;
    AiMessageRecord::delete_by_id(&fixture.database, &answer)
        .await
        .unwrap();
    let call = insert_tool_call(&fixture).await;
    assert_denied(&fixture, "a stored tool call").await;
    AiToolCallRecord::delete_by_id(&fixture.database, &call)
        .await
        .unwrap();

    for (case, broken, repaired) in [
        (
            "an expired claim",
            UpdateAiProviderSessionBindingRecordInput {
                claim_expires_at: Some(Some(now)),
                ..Default::default()
            },
            UpdateAiProviderSessionBindingRecordInput {
                claim_expires_at: Some(original.claim_expires_at),
                ..Default::default()
            },
        ),
        (
            "an idle session",
            UpdateAiProviderSessionBindingRecordInput {
                idle_expires_at: Some(now),
                ..Default::default()
            },
            UpdateAiProviderSessionBindingRecordInput {
                idle_expires_at: Some(original.idle_expires_at),
                ..Default::default()
            },
        ),
        (
            "an old session",
            UpdateAiProviderSessionBindingRecordInput {
                idle_expires_at: Some(now),
                absolute_expires_at: Some(now),
                ..Default::default()
            },
            UpdateAiProviderSessionBindingRecordInput {
                idle_expires_at: Some(original.idle_expires_at),
                absolute_expires_at: Some(original.absolute_expires_at),
                ..Default::default()
            },
        ),
        (
            "a session that the provider dropped",
            UpdateAiProviderSessionBindingRecordInput {
                provider_expires_at: Some(Some(now)),
                ..Default::default()
            },
            UpdateAiProviderSessionBindingRecordInput {
                provider_expires_at: Some(None),
                ..Default::default()
            },
        ),
        (
            "a session that has seen the message",
            UpdateAiProviderSessionBindingRecordInput {
                through_message_sequence: Some(1),
                ..Default::default()
            },
            UpdateAiProviderSessionBindingRecordInput {
                through_message_sequence: Some(0),
                ..Default::default()
            },
        ),
    ] {
        set_binding(&fixture, broken).await;
        assert_denied(&fixture, case).await;
        set_binding(&fixture, repaired).await;
    }

    // The claim was renewed meanwhile.
    let stale = claim(&fixture).await;
    fixture
        .service
        .heartbeat(&fixture.lease, &stale)
        .await
        .unwrap();
    assert!(
        fixture
            .service
            .release_unused_claim(&fixture.lease, &stale, Reason::AtCapacity)
            .await
            .is_err()
    );
    // Every condition holds again.
    release(&fixture).await.unwrap();
    assert_eq!(binding(&fixture).await.state, "active");
}

/// A host that stopped before it recorded the refusal leaves a claim that
/// expires. It cannot be given back later.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_a_claim_left_by_a_stopped_host_is_cleaned_up() {
    let fixture = refused_turn().await;
    let left = claim(&fixture).await;
    fixture.clock.advance_seconds(6 * 60);
    assert!(
        fixture
            .service
            .release_unused_claim(&fixture.lease, &left, Reason::AtCapacity)
            .await
            .is_err()
    );
    let cleanup = fixture
        .service
        .claim_cleanup("cleanup-worker")
        .await
        .unwrap();
    assert!(cleanup.is_some());
    assert_ne!(binding(&fixture).await.state, "active");
}

/// Owners who are refused at the same moment all keep their sessions. Their
/// transactions conflict, although no proof is missing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_simultaneous_refusals_keep_every_session() {
    const OWNERS: usize = 4;
    const ROUNDS: usize = 6;
    let mut fixtures = vec![refused_turn().await];
    while fixtures.len() < OWNERS {
        let next = parked_wait_fixture_on(fixtures[0].database.clone()).await;
        fixtures.push(refused_turn_of(next).await);
    }
    let mut failures = Vec::new();
    for round in 0..ROUNDS {
        let start = Arc::new(tokio::sync::Barrier::new(OWNERS));
        let mut releases = Vec::new();
        for fixture in &fixtures {
            let claim = claim(fixture).await;
            let (service, lease) = (fixture.service.clone(), fixture.lease.clone());
            let start = start.clone();
            releases.push(tokio::spawn(async move {
                start.wait().await;
                let released = service
                    .release_unused_claim(&lease, &claim, Reason::AtCapacity)
                    .await;
                (claim, released)
            }));
        }
        let mut outcomes = Vec::new();
        for release in releases {
            outcomes.push(release.await.unwrap());
        }
        for (fixture, (claim, released)) in fixtures.iter().zip(outcomes) {
            let state = binding(fixture).await.state;
            match released {
                Ok(_) => {
                    assert_eq!(state, "active");
                    // The next turn takes the session again.
                    fixture
                        .service
                        .claim_for_run(
                            &fixture.lease,
                            &claim.descriptor,
                            &claim.transcript_fingerprint,
                        )
                        .await
                        .unwrap();
                }
                Err(error) => {
                    assert_eq!(state, "claimed");
                    failures.push((round, error));
                }
            }
        }
    }
    assert!(failures.is_empty(), "{failures:?}");
    // Each release was recorded once, however often it was attempted.
    let releases = AiAuditEventRecord::query(fixtures[0].database.pool())
        .filter(crate::persistence::AiAuditEventRecordWhereInput {
            action: Some(graphql_orm::graphql::filters::StringFilter {
                eq: Some("ai.provider_session.claim_released".to_owned()),
                ..Default::default()
            }),
            ..Default::default()
        })
        .limit(64)
        .fetch_all()
        .await
        .unwrap()
        .len();
    assert_eq!(releases, OWNERS * ROUNDS);
}

/// The owner's retry of the ended run, read through `database`.
async fn retry(
    fixture: &ParkFixture,
    database: Database<AiOrmBackend>,
) -> Result<crate::AiRunDispositionView, AiError> {
    crate::OrmAiRunDispositionService::new(
        database,
        Arc::new(TestAccess),
        Arc::new(TestProtection),
        Arc::new(crate::DatabaseManagedContentProtector),
        Arc::new(TestPrincipalResolver {
            principal: fixture.principal.clone(),
            clock: fixture.clock.clone(),
        }),
        fixture.clock.clone(),
        crate::AiRunDispositionLimits::default(),
    )
    .retry_run(
        &fixture.principal,
        crate::RetryAiRunInput {
            session_id: fixture.lease.session_id().0,
            run_id: fixture.lease.run_id().0,
            client_request_id: Uuid::new_v4(),
        },
    )
    .await
}

fn assert_uncertain(result: Result<crate::AiRunDispositionView, AiError>, case: &str) {
    assert!(
        matches!(
            result,
            Err(AiError::RetryRefused(
                crate::AiRetryRefusalReason::Uncertain
            ))
        ),
        "{case}: {result:?}"
    );
}

/// The supervised coordinator ends a refused run. Its owner can retry it only
/// where no row of the run can be hidden from the reader.
#[tokio::test]
#[cfg_attr(
    not(feature = "sqlite"),
    ignore = "uses test-owned disposable database"
)]
async fn database_parity_the_owner_retries_a_refused_run_only_if_no_row_can_be_hidden() {
    let fixture = refused_turn().await;
    release(&fixture).await.unwrap();
    update_run(
        &fixture,
        UpdateAiRunRecordInput {
            state: Some("failed".to_owned()),
            error_code: Some(Some("provider_pre_transport_failed".to_owned())),
            lease_owner: Some(None),
            lease_expires_at: Some(None),
            ..Default::default()
        },
    )
    .await;

    // The policy hides nothing, but it could.
    let policy = crate::hidden_rows_test_policy::HiddenRows::default();
    let guarded = policy.guard(&fixture.database);
    assert_uncertain(retry(&fixture, guarded).await, "a row policy");
    #[cfg(feature = "postgres")]
    assert_uncertain(
        retry(&fixture, role_under_row_security(&fixture).await).await,
        "active row-level security",
    );

    let unfiltered = retry(&fixture, fixture.database.clone()).await;
    if cfg!(feature = "_mssql") {
        assert_uncertain(unfiltered, "SQL Server");
    } else {
        assert!(unfiltered.unwrap().retry_run_id.is_some());
    }
    assert_eq!(binding(&fixture).await.state, "active");
}

/// A role to which row-level security applies, with a policy that shows every
/// row.
#[cfg(feature = "postgres")]
async fn role_under_row_security(fixture: &ParkFixture) -> Database<AiOrmBackend> {
    for statement in [
        "CREATE ROLE ai_retry_rls_role LOGIN PASSWORD 'ai_retry_rls_pw' NOSUPERUSER NOBYPASSRLS",
        "GRANT USAGE ON SCHEMA public TO ai_retry_rls_role",
        "GRANT SELECT, INSERT, UPDATE, DELETE ON ALL TABLES IN SCHEMA public TO ai_retry_rls_role",
        "ALTER TABLE graphql_orm_ai_budget_reservations ENABLE ROW LEVEL SECURITY",
        "CREATE POLICY show_all ON graphql_orm_ai_budget_reservations USING (true)",
    ] {
        crate::seeded_rows::execute(&fixture.database, statement).await;
    }
    let server = fixture._server.as_ref().unwrap().postgres();
    let url = server.connection_url().replacen(
        &format!("{}:{}@", server.user, server.password),
        "ai_retry_rls_role:ai_retry_rls_pw@",
        1,
    );
    let database = Database::<AiOrmBackend>::connect_postgres(url)
        .await
        .unwrap();
    assert!(database.row_policy().is_none());
    database
}
