//! Backend-parity run tests and the fixture shared by run-service tests.

use std::collections::BTreeSet;
use std::sync::Arc;

use agql_auth::{
    AccessTokenMetadata, AuthPrincipal, AuthUser, Clock, FixedClock, PrincipalReference,
    SessionContext,
};
use graphql_orm::db::Database;
use graphql_orm::graphql::errors::OrmPublicError;
#[cfg(feature = "sqlite")]
use graphql_orm::graphql::orm::ApplyOptions;
use graphql_orm::graphql::orm::{OrmSchemaModule, TransactionMode};
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use super::fencing::retry_backoff_delay;
use super::{
    AiRunServiceLimits, OrmAiRunService, PreparedProviderBlock, PreparedProviderOutput,
    canonical_second, final_output_checkpoint_hash,
};
use crate::persistence::{
    AiBudgetReservationRecord, AiRunAttemptOutcomeRecord, AiRunRecord, AiSessionRecord,
    AiStoredProviderResponseRecord, CreateAiBudgetReservationRecordInput, CreateAiRunRecordInput,
    CreateAiSessionRecordInput, UpdateAiRunRecordInput,
};
use crate::{AiOrmBackend, AiRunId, AiRunState, AiSessionId};

pub(super) struct Fixture {
    pub(super) service: OrmAiRunService,
    pub(super) database: Database<AiOrmBackend>,
    pub(super) clock: FixedClock,
    pub(super) principal_reference: PrincipalReference,
    #[cfg(not(feature = "sqlite"))]
    _server: crate::durable_database::OwnedServer,
}

pub(super) async fn fixture() -> Fixture {
    #[cfg(feature = "sqlite")]
    let database = Database::<AiOrmBackend>::connect_sqlite("sqlite::memory:")
        .await
        .expect("in-memory SQLite should open");
    #[cfg(not(feature = "sqlite"))]
    let (server, database) = crate::durable_database::owned_database()
        .await
        .expect("owned database is required for checkpoint parity");
    let module = crate::AiSchemaModule;
    let plan = database
        .schema()
        .plan_migration_to_entities("ai-run-test-v1", "AI run service test", module.entities())
        .await
        .expect("AI schema should plan");
    #[cfg(feature = "sqlite")]
    database
        .schema()
        .apply_migration(&plan, ApplyOptions::default())
        .await
        .expect("AI schema should apply");
    #[cfg(not(feature = "sqlite"))]
    crate::durable_database::apply_parity_migration(&server, &database, &plan).await;
    crate::orm_runtime_recovery::open_test_epoch(&database).await;

    let now =
        OffsetDateTime::from_unix_timestamp(1_800_000_000).expect("test timestamp should be valid");
    let clock = FixedClock::new(now);
    let principal = AuthPrincipal::from(
        AuthUser::new("run-user".to_owned(), Uuid::new_v4())
            .with_session(SessionContext::default())
            .with_token_claims(AccessTokenMetadata {
                expires_at: Some(time::OffsetDateTime::from_unix_timestamp(4_102_444_800).unwrap()),
                tenant_id: Some("tenant-run".to_owned()),
                ..AccessTokenMetadata::default()
            }),
    );
    // These tests pin recovery at the instant a lease expires; the
    // default clock-skew grace has its own test.
    let limits = AiRunServiceLimits::new(Duration::seconds(60), Duration::hours(1), 16, 2, 8)
        .and_then(|limits| limits.with_lease_recovery_grace(Duration::ZERO))
        .expect("test run limits should validate");
    let service = OrmAiRunService::new(database.clone(), Arc::new(clock.clone()), limits);
    Fixture {
        service,
        database,
        clock,
        principal_reference: principal.reference(),
        #[cfg(not(feature = "sqlite"))]
        _server: server,
    }
}

pub(super) async fn seed_queued(fixture: &Fixture) -> AiRunId {
    let run_id = AiRunId::new();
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
            id: run_id.0,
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
    run_id
}

pub(super) async fn run_record(fixture: &Fixture, run_id: AiRunId) -> AiRunRecord {
    AiRunRecord::find_by_id(&fixture.database, &run_id.0)
        .await
        .expect("run lookup should succeed")
        .expect("run should exist")
}

pub(super) async fn attempt_outcomes(fixture: &Fixture) -> Vec<AiRunAttemptOutcomeRecord> {
    fixture
        .database
        .transaction(TransactionMode::Default, |tx| {
            Box::pin(async move {
                tx.query::<AiRunAttemptOutcomeRecord>()
                    .limit(16)
                    .fetch_all()
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await
        .expect("attempt outcomes should query")
}

#[tokio::test]
#[cfg_attr(not(feature = "sqlite"), ignore = "requires a disposable database")]
async fn database_parity_recovery_finalizes_an_exact_persisted_output_checkpoint() {
    let fixture = fixture().await;
    let run_id = seed_queued(&fixture).await;
    let budget_refusal = fixture
        .database
        .transaction(TransactionMode::StateMachine, |tx| {
            Box::pin(async move {
                tx.query::<AiRunRecord>()
                    .limit(1)
                    .fetch_sql_page_with_byte_limit(1)
                    .await
                    .map_err(OrmPublicError::from)
            })
        })
        .await;
    assert!(
        budget_refusal.is_err(),
        "restore-sized read must refuse an over-budget row"
    );
    let lease = fixture
        .service
        .claim_next("worker-output-checkpoint")
        .await
        .expect("claim should succeed")
        .expect("run should be eligible");
    let lease = fixture
        .service
        .start(&lease)
        .await
        .expect("claim should start");
    let message_id = Uuid::new_v4();
    let provider_response_id = "response-checkpoint";
    let budget_reservation = AiBudgetReservationRecord::insert(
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
            reserved_tool_units: 0,
            reserved_image_units: 0,
            reserved_cost_microunits: 1,
            reserved_runs: 1,
            actual_input_tokens: Some(1),
            actual_cached_input_tokens: Some(0),
            actual_output_tokens: Some(1),
            actual_tool_units: Some(0),
            actual_image_units: Some(0),
            actual_cost_microunits: Some(1),
            actual_runs: Some(1),
            idempotency_key: "output-checkpoint-test".to_owned(),
            state: "committed".to_owned(),
            expires_at: (fixture.clock.now() + Duration::minutes(5)).unix_timestamp(),
            reconciled_at: Some(fixture.clock.now().unix_timestamp()),
            settlement_examined_at: 0,
        },
    )
    .await
    .expect("committed test budget should insert");
    let budget_reservation_id = budget_reservation.id;
    let checkpoint_hash = final_output_checkpoint_hash(
        lease.run_id(),
        lease.attempt_id(),
        lease.lease_generation(),
        message_id,
        Some(provider_response_id),
        budget_reservation_id,
    );
    fixture
        .service
        .append_provider_output(
            &lease,
            PreparedProviderOutput {
                message_id,
                event_id: Uuid::new_v4(),
                inbox_event_id: Uuid::new_v4(),
                provider_kind: "openai".to_owned(),
                provider_model: "checkpoint-test".to_owned(),
                protected_preview: serde_json::json!({"protected": true}),
                protected_event: serde_json::json!({"protected": true}),
                protected_inbox_event: serde_json::json!({"protected": true}),
                blocks: vec![PreparedProviderBlock {
                    id: Uuid::new_v4(),
                    kind: "text".to_owned(),
                    protected_content: serde_json::json!({"protected": true}),
                    byte_count: 4,
                    line_count: 1,
                }],
                correlation_id: budget_reservation_id.to_string(),
                provider_response_id: Some(provider_response_id.to_owned()),
                retained_response_profile: Some("profile-openai".to_owned()),
                budget_reservation_id,
                checkpoint_hash,
                expected_owner_principal_kind: "user".to_owned(),
                expected_owner_subject: "run-user".to_owned(),
                expected_scope_kind: "tenant".to_owned(),
                expected_scope_id: "tenant-run".to_owned(),
                expected_tenant_id: Some("tenant-run".to_owned()),
            },
        )
        .await
        .expect("output and checkpoint should commit atomically");
    // The retained response joined the stored-response ledger in the same
    // transaction, bound to its session and profile.
    let ledger = fixture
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
        .expect("ledger should load");
    assert_eq!(ledger.len(), 1);
    assert_eq!(ledger[0].session_id, lease.session_id().0);
    assert_eq!(ledger[0].provider_kind, "openai");
    assert_eq!(ledger[0].provider_profile_id, "profile-openai");
    assert_eq!(ledger[0].provider_response_id, provider_response_id);
    assert_eq!(ledger[0].cleanup_state, "retained");

    fixture.clock.advance_seconds(61);
    let report = fixture
        .service
        .recover_expired_leases()
        .await
        .expect("exact output checkpoint should reconcile");

    assert_eq!(report.completed, 1);
    assert_eq!(report.recovery_required, 0);
    assert_eq!(run_record(&fixture, run_id).await.state, "completed");
    let outcomes = attempt_outcomes(&fixture).await;
    assert_eq!(outcomes.len(), 1);
    assert_eq!(
        outcomes[0].outcome_code,
        "lease_expired_after_output_persisted"
    );
    assert_eq!(
        outcomes[0].provider_response_id.as_deref(),
        Some(provider_response_id)
    );
}

#[test]
fn retry_backoff_delay_is_bounded_and_jittered() {
    let mut distinct_retry_zero = BTreeSet::new();
    for _ in 0..16 {
        let delay = retry_backoff_delay(0);
        assert!(delay >= std::time::Duration::from_millis(1));
        assert!(delay <= std::time::Duration::from_millis(2));
        distinct_retry_zero.insert(delay);
    }
    assert!(
        distinct_retry_zero.len() > 1,
        "jittered backoff should spread concurrent retry delays"
    );
    let capped = retry_backoff_delay(12);
    assert!(capped >= std::time::Duration::from_millis(16));
    assert!(capped <= std::time::Duration::from_millis(32));
}

#[tokio::test]
async fn load_claim_candidates_combines_queued_and_due_retry_scheduled_runs() {
    let fixture = fixture().await;
    let now = canonical_second(fixture.clock.now());
    let queued_null = seed_queued(&fixture).await;
    let queued_due = seed_queued(&fixture).await;
    let retry_due = seed_queued(&fixture).await;
    let retry_future = seed_queued(&fixture).await;
    let running_null = seed_queued(&fixture).await;
    let running_due = seed_queued(&fixture).await;

    AiRunRecord::update_by_id(
        &fixture.database,
        &queued_due.0,
        UpdateAiRunRecordInput {
            next_attempt_at: Some(Some(now.unix_timestamp() - 5)),
            ..Default::default()
        },
    )
    .await
    .expect("queued_due update");
    AiRunRecord::update_by_id(
        &fixture.database,
        &retry_due.0,
        UpdateAiRunRecordInput {
            state: Some(AiRunState::RetryScheduled.as_str().to_owned()),
            next_attempt_at: Some(Some(now.unix_timestamp())),
            ..Default::default()
        },
    )
    .await
    .expect("retry_due update");
    AiRunRecord::update_by_id(
        &fixture.database,
        &retry_future.0,
        UpdateAiRunRecordInput {
            state: Some(AiRunState::RetryScheduled.as_str().to_owned()),
            next_attempt_at: Some(Some(now.unix_timestamp() + 60)),
            ..Default::default()
        },
    )
    .await
    .expect("retry_future update");
    AiRunRecord::update_by_id(
        &fixture.database,
        &running_null.0,
        UpdateAiRunRecordInput {
            state: Some(AiRunState::Running.as_str().to_owned()),
            next_attempt_at: Some(None),
            ..Default::default()
        },
    )
    .await
    .expect("running_null update");
    AiRunRecord::update_by_id(
        &fixture.database,
        &running_due.0,
        UpdateAiRunRecordInput {
            state: Some(AiRunState::Running.as_str().to_owned()),
            next_attempt_at: Some(Some(now.unix_timestamp() - 5)),
            ..Default::default()
        },
    )
    .await
    .expect("running_due update");

    let candidates = fixture
        .service
        .load_claim_candidates(now)
        .await
        .expect("claim candidates should load");
    let ids = candidates
        .into_iter()
        .map(|run| run.id)
        .collect::<BTreeSet<_>>();
    assert!(ids.contains(&queued_null.0));
    assert!(ids.contains(&queued_due.0));
    assert!(ids.contains(&retry_due.0));
    assert!(!ids.contains(&retry_future.0));
    assert!(!ids.contains(&running_null.0));
    assert!(!ids.contains(&running_due.0));
}
